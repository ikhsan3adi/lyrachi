//! Players of every connected browser, and the one Lyrachi follows.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::position::Position;
use super::protocol::{Command, Message, Update};
use crate::core::clock::PlaybackStatus;
use crate::media::composite::player_matches;
use crate::media::diff::{PollState, diff};
use crate::media::{
    BackendKind, ControlError, MediaEvent, PlayerCommand, PlayerKind, PlayerSnapshot, TrackMeta,
};

/// Sites fill in a new song over several samples, the duration often last.
const TRACK_SETTLE: Duration = Duration::from_millis(300);
const DURATION_WAIT: Duration = Duration::from_secs(1);
const DURATION_TOLERANCE_MS: u64 = 2_000;

#[derive(Debug)]
pub enum Input {
    Connected {
        connection: u64,
        outgoing: mpsc::Sender<String>,
    },
    Message {
        connection: u64,
        message: Message,
    },
    Disconnected {
        connection: u64,
    },
    Command {
        player: PlayerSnapshot,
        command: PlayerCommand,
        reply: Reply,
    },
}

type Reply = oneshot::Sender<Result<(), ControlError>>;

/// A command the extension has not answered yet.
#[derive(Debug)]
struct Pending {
    key: Key,
    command: Command,
    reply: Reply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    connection: u64,
    player: u64,
}

/// A value and the time the browser published it. Messages that carry a new
/// cover wait for its download, so newer ones can overtake them.
#[derive(Debug, Clone, Default)]
struct Stamped<T> {
    value: T,
    at: u64,
}

impl<T> Stamped<T> {
    fn set(&mut self, value: Option<T>, at: u64) -> bool {
        match value {
            Some(value) if at >= self.at => {
                *self = Self { value, at };
                true
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
struct Player {
    name: Stamped<String>,
    title: Stamped<String>,
    artist: Stamped<String>,
    album: Stamped<String>,
    duration_secs: Stamped<u64>,
    playing: Stamped<bool>,
    volume: Stamped<u64>,
    can_set_state: Stamped<bool>,
    can_skip_previous: Stamped<bool>,
    can_skip_next: Stamped<bool>,
    can_set_position: Stamped<bool>,
    position_at: u64,
    position: Position,
    active_at: u64,
    updated_at: u64,
}

impl Player {
    fn new(now: Instant) -> Self {
        Self {
            name: Stamped::default(),
            title: Stamped::default(),
            artist: Stamped::default(),
            album: Stamped::default(),
            duration_secs: Stamped::default(),
            playing: Stamped::default(),
            volume: Stamped::default(),
            can_set_state: Stamped::default(),
            can_skip_previous: Stamped::default(),
            can_skip_next: Stamped::default(),
            can_set_position: Stamped::default(),
            position_at: 0,
            position: Position::new(now),
            active_at: 0,
            updated_at: 0,
        }
    }

    fn apply(&mut self, update: Update, now: Instant) {
        let at = update.updated_at.unwrap_or(self.updated_at);
        self.updated_at = self.updated_at.max(at);
        self.active_at = self.active_at.max(update.active_at.unwrap_or(0));
        self.name.set(update.name, at);
        self.title.set(update.title, at);
        self.artist.set(update.artist, at);
        self.album.set(update.album, at);
        self.duration_secs.set(update.duration_secs, at);
        self.volume.set(update.volume, at);
        self.can_set_state.set(update.can_set_state, at);
        self.can_skip_previous.set(update.can_skip_previous, at);
        self.can_skip_next.set(update.can_skip_next, at);
        self.can_set_position.set(update.can_set_position, at);

        let playing = update
            .playback
            .map(|playback| playback == PlaybackStatus::Playing);
        if self.playing.set(playing, at) {
            self.position.set_playing(self.playing.value, now);
        }
        if let Some(secs) = update.position_secs
            && at >= self.position_at
        {
            self.position_at = at;
            self.position.observe(secs, now);
        }
    }

    fn command(&self, command: &PlayerCommand, now: Instant) -> Result<Command, ControlError> {
        let allowed = |flag: &Stamped<bool>, action| {
            flag.value
                .then_some(())
                .ok_or(ControlError::NotAllowed(action))
        };
        // The extension only seeks to whole seconds.
        let secs = match command {
            PlayerCommand::PlayPause => {
                allowed(&self.can_set_state, "remote control")?;
                return Ok(Command::SetPlaying(!self.playing.value));
            }
            PlayerCommand::Next => {
                allowed(&self.can_skip_next, "skipping forward")?;
                return Ok(Command::Next);
            }
            PlayerCommand::Previous => {
                allowed(&self.can_skip_previous, "skipping back")?;
                return Ok(Command::Previous);
            }
            PlayerCommand::SeekBy { delta_ms } => {
                let target_ms = self.position.at(now).saturating_add_signed(*delta_ms);
                target_ms.saturating_add(500) / 1_000
            }
            PlayerCommand::SeekTo { position_ms, track } => {
                if !self.track().is_same_song(track) {
                    return Err(ControlError::TrackChanged);
                }
                // Rounding up would skip the start of the line.
                position_ms / 1_000
            }
        };
        allowed(&self.can_set_position, "seeking")?;
        let secs = match self.duration_secs.value {
            0 => secs,
            duration => secs.min(duration),
        };
        Ok(Command::SetPosition { secs })
    }

    /// Buffering is reported as stopped, which would reset the lyrics.
    fn playback(&self) -> PlaybackStatus {
        if self.playing.value {
            PlaybackStatus::Playing
        } else {
            PlaybackStatus::Paused
        }
    }

    fn track(&self) -> TrackMeta {
        let duration_ms = self.duration_secs.value.saturating_mul(1_000);
        TrackMeta {
            title: self.title.value.clone(),
            artist: self.artist.value.clone(),
            album: Some(self.album.value.clone()).filter(|album| !album.is_empty()),
            duration_ms: Some(duration_ms).filter(|duration| *duration > 0),
            track_id: None,
            url: None,
        }
    }
}

#[derive(Debug)]
struct Followed {
    key: Key,
    track: TrackMeta,
    duration_corrected: bool,
}

/// Holds the state without doing any I/O; `refresh` turns it into events.
#[derive(Debug, Default)]
pub struct Hub {
    filter: Option<String>,
    players: HashMap<Key, Player>,
    followed: Option<Followed>,
    /// When the song that is waiting to settle was first seen.
    waiting: Option<(Key, String, Instant)>,
    previous: PollState,
    connections: HashMap<u64, mpsc::Sender<String>>,
    pending: HashMap<u64, Pending>,
    last_event_id: u64,
    sought: bool,
}

impl Hub {
    pub fn new(filter: Option<String>) -> Self {
        Self {
            filter,
            ..Self::default()
        }
    }

    pub fn handle(&mut self, input: Input, now: Instant) {
        match input {
            Input::Message {
                connection,
                message,
            } => self.on_message(connection, message, now),
            Input::Connected {
                connection,
                outgoing,
            } => {
                self.connections.insert(connection, outgoing);
            }
            Input::Disconnected { connection } => {
                self.connections.remove(&connection);
                self.players.retain(|key, _| key.connection != connection);
                // Dropping the reply tells the waiting key press.
                self.pending
                    .retain(|_, pending| pending.key.connection != connection);
            }
            Input::Command {
                player,
                command,
                reply,
            } => match self.send(&player, &command, now) {
                Ok((key, command, event_id)) => {
                    self.pending.retain(|_, pending| !pending.reply.is_closed());
                    self.pending.insert(
                        event_id,
                        Pending {
                            key,
                            command,
                            reply,
                        },
                    );
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
        }
    }

    fn on_message(&mut self, connection: u64, message: Message, now: Instant) {
        match message {
            Message::Player(update) => {
                let key = Key {
                    connection,
                    player: update.id,
                };
                self.players
                    .entry(key)
                    .or_insert_with(|| Player::new(now))
                    .apply(*update, now);
            }
            Message::Removed(player) => {
                self.players.remove(&Key { connection, player });
            }
            Message::CommandResult {
                event_id,
                succeeded,
            } => {
                let Some(pending) = self.pending.remove(&event_id) else {
                    return;
                };
                let result = if succeeded {
                    self.on_success(&pending, now);
                    Ok(())
                } else {
                    let message = "the extension could not run the command";
                    Err(ControlError::Failed(message.to_string()))
                };
                let _ = pending.reply.send(result);
            }
        }
    }

    fn send(
        &mut self,
        player: &PlayerSnapshot,
        command: &PlayerCommand,
        now: Instant,
    ) -> Result<(Key, Command, u64), ControlError> {
        let gone = || ControlError::Failed(format!("{} is no longer connected", player.id));
        let key = self.followed.as_ref().ok_or_else(gone)?.key;
        let current = self
            .players
            .get(&key)
            .filter(|current| current.name.value == player.id)
            .ok_or_else(gone)?;
        let command = current.command(command, now)?;
        self.last_event_id += 1;
        self.connections
            .get(&key.connection)
            .ok_or_else(gone)?
            .try_send(command.encode(key.player, self.last_event_id))
            .map_err(|error| ControlError::Failed(error.to_string()))?;
        Ok((key, command, self.last_event_id))
    }

    /// The next sample can take a second, and the next key press builds on the
    /// result of this one.
    fn on_success(&mut self, pending: &Pending, now: Instant) {
        let Some(player) = self.players.get_mut(&pending.key) else {
            return;
        };
        match pending.command {
            Command::SetPlaying(playing) => {
                player.playing.value = playing;
                player.position.set_playing(playing, now);
            }
            Command::SetPosition { secs } => {
                player.position.sought(secs * 1_000, now);
                self.sought = true;
            }
            Command::Previous | Command::Next => {}
        }
    }

    /// Same order as the extension's own choice, except that a pause never
    /// switches to another paused tab.
    fn select(&self) -> Option<Key> {
        let candidates = self.players.iter().filter(|(_, player)| {
            !player.title.value.trim().is_empty()
                && player_matches(&player.name.value, self.filter.as_deref())
        });
        let rank = |player: &Player| match (player.playing.value, player.volume.value) {
            (true, 1..) => 2,
            (true, 0) => 1,
            (false, _) => 0,
        };
        let (best, player) = candidates.clone().max_by_key(|(key, player)| {
            (rank(player), player.active_at, key.connection, key.player)
        })?;
        let kept = self
            .followed
            .as_ref()
            .map(|followed| followed.key)
            .filter(|key| rank(player) == 0 && candidates.clone().any(|(other, _)| other == key));
        Some(kept.unwrap_or(*best))
    }

    /// Events since the last call, and when to call again if a song is still
    /// settling.
    pub fn refresh(&mut self, now: Instant) -> (Vec<MediaEvent>, Option<Instant>) {
        let Some(key) = self.select() else {
            self.followed = None;
            self.waiting = None;
            let events = diff(&self.previous, &PollState::default());
            self.previous = PollState::default();
            return (events, None);
        };
        if let Some(ready_at) = self.settle(key, now) {
            return (Vec::new(), Some(ready_at));
        }

        let player = &self.players[&key];
        let next = PollState {
            player: Some(PlayerSnapshot {
                id: player.name.value.clone(),
                kind: PlayerKind::Browser,
                backend: BackendKind::WebNowPlaying,
            }),
            track: self
                .followed
                .as_ref()
                .map(|followed| followed.track.clone()),
            playback: player.playback(),
            position_ms: player.position.at(now),
            rate: 1.0,
            sampled_at: now,
        };
        let mut events = diff(&self.previous, &next);
        // A short jump is below the threshold of `diff`.
        let sought = std::mem::take(&mut self.sought);
        if events
            .iter()
            .any(|event| matches!(event, MediaEvent::TrackChanged(_)))
            || (sought
                && !events
                    .iter()
                    .any(|event| matches!(event, MediaEvent::Seeked { .. })))
        {
            events.push(MediaEvent::Seeked {
                pos_ms: next.position_ms,
            });
        } else if next.playback == PlaybackStatus::Playing {
            events.push(MediaEvent::PositionPoll {
                pos_ms: next.position_ms,
                rtt: Duration::ZERO,
                sample_age: None,
            });
        }
        self.previous = next;
        (events, None)
    }

    /// Accepts the player's song, or returns when it will be complete.
    fn settle(&mut self, key: Key, now: Instant) -> Option<Instant> {
        let track = self.players[&key].track();
        if let Some(followed) = &mut self.followed
            && followed.key == key
            && followed.track.is_same_song(&track)
        {
            self.waiting = None;
            let corrected = match (followed.track.duration_ms, track.duration_ms) {
                (None, Some(_)) => true,
                (Some(old), Some(new)) => old.abs_diff(new) > DURATION_TOLERANCE_MS,
                (_, None) => false,
            };
            if corrected && !followed.duration_corrected {
                followed.track = track;
                followed.duration_corrected = true;
            }
            return None;
        }

        let since = match &self.waiting {
            Some((waiting, title, since)) if *waiting == key && *title == track.title => *since,
            _ => now,
        };
        let wait = if track.duration_ms.is_some() {
            TRACK_SETTLE
        } else {
            DURATION_WAIT
        };
        let ready_at = since + wait;
        if now < ready_at {
            self.waiting = Some((key, track.title, since));
            return Some(ready_at);
        }
        self.waiting = None;
        self.followed = Some(Followed {
            key,
            track,
            duration_corrected: false,
        });
        None
    }
}

pub async fn run(
    mut hub: Hub,
    mut inputs: mpsc::Receiver<Input>,
    tx: mpsc::Sender<MediaEvent>,
    cancel: CancellationToken,
) {
    let mut ready_at: Option<Instant> = None;
    loop {
        let settled = async {
            match ready_at {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => return,
            input = inputs.recv() => match input {
                Some(input) => hub.handle(input, Instant::now()),
                None => return,
            },
            () = settled => {}
        }
        let (events, next) = hub.refresh(Instant::now());
        ready_at = next;
        for event in events {
            if tx.send(event).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAB: u64 = 7;

    struct Browser {
        hub: Hub,
        now: Instant,
    }

    impl Browser {
        fn new() -> Self {
            Self {
                hub: Hub::new(None),
                now: Instant::now(),
            }
        }

        fn send(&mut self, connection: u64, update: Update) -> Vec<MediaEvent> {
            let message = Message::Player(Box::new(update));
            self.input(Input::Message {
                connection,
                message,
            })
        }

        fn input(&mut self, input: Input) -> Vec<MediaEvent> {
            self.hub.handle(input, self.now);
            self.hub.refresh(self.now).0
        }

        fn wait(&mut self, ms: u64) -> Vec<MediaEvent> {
            self.now += Duration::from_millis(ms);
            self.hub.refresh(self.now).0
        }
    }

    fn song(id: u64, title: &str, playback: PlaybackStatus, at: u64) -> Update {
        Update {
            id,
            name: Some("YouTube Music".to_string()),
            title: Some(title.to_string()),
            artist: Some("Coldplay".to_string()),
            album: Some(String::new()),
            playback: Some(playback),
            position_secs: Some(30),
            duration_secs: Some(200),
            volume: Some(100),
            can_set_state: Some(true),
            can_skip_previous: Some(true),
            can_skip_next: Some(true),
            can_set_position: Some(true),
            updated_at: Some(at),
            active_at: Some(at),
        }
    }

    fn titles(events: &[MediaEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                MediaEvent::TrackChanged(track) => Some(track.title.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn announces_a_song_with_its_position() {
        for playback in [PlaybackStatus::Playing, PlaybackStatus::Paused] {
            let mut browser = Browser::new();
            assert_eq!(browser.send(1, song(TAB, "Yellow", playback, 1)), []);
            let events = browser.wait(300);
            let position_ms = match playback {
                PlaybackStatus::Playing => 30_300,
                _ => 30_000,
            };
            assert!(
                matches!(
                    &events[..],
                    [
                        MediaEvent::PlayerChanged { id, kind: PlayerKind::Browser, .. },
                        MediaEvent::TrackChanged(track),
                        MediaEvent::Status(status),
                        MediaEvent::Seeked { pos_ms },
                    ] if id == "YouTube Music"
                        && track.duration_ms == Some(200_000)
                        && track.album.is_none()
                        && *status == playback
                        && *pos_ms == position_ms
                ),
                "{events:?}"
            );
        }
    }

    #[test]
    fn an_overtaken_message_does_not_bring_old_values_back() {
        let mut browser = Browser::new();
        browser.send(1, song(TAB, "Yellow", PlaybackStatus::Playing, 10));
        browser.wait(300);

        let position = |secs, at| Update {
            id: TAB,
            position_secs: Some(secs),
            updated_at: Some(at),
            ..Update::default()
        };
        browser.send(1, position(1, 40));
        browser.now += Duration::from_secs(1);
        browser.send(1, position(2, 50));
        browser.send(
            1,
            Update {
                position_secs: Some(0),
                ..song(TAB, "Clocks", PlaybackStatus::Playing, 30)
            },
        );
        browser.send(1, song(TAB, "Fix You", PlaybackStatus::Paused, 20));

        let events = browser.wait(300);
        assert_eq!(titles(&events), ["Clocks"]);
        let Some(MediaEvent::Seeked { pos_ms }) = events.last() else {
            panic!("{events:?}");
        };
        assert!((1_700..=2_300).contains(pos_ms), "{pos_ms}");
    }

    #[test]
    fn waits_for_a_late_duration_and_corrects_it_once() {
        let mut browser = Browser::new();
        let start = Update {
            duration_secs: Some(0),
            ..song(TAB, "Yellow", PlaybackStatus::Playing, 1)
        };
        browser.send(1, start);
        assert_eq!(titles(&browser.wait(500)), Vec::<&str>::new());
        assert_eq!(titles(&browser.wait(500)), ["Yellow"]);

        let duration = |secs, at| Update {
            id: TAB,
            duration_secs: Some(secs),
            updated_at: Some(at),
            ..Update::default()
        };
        assert_eq!(titles(&browser.send(1, duration(267, 2))), ["Yellow"]);
        for (secs, at) in [(268, 3), (300, 4), (0, 5)] {
            assert_eq!(
                titles(&browser.send(1, duration(secs, at))),
                Vec::<&str>::new()
            );
        }
    }

    #[test]
    fn follows_the_tab_that_plays_and_keeps_it_when_paused() {
        let mut browser = Browser::new();
        browser.send(1, song(1, "First", PlaybackStatus::Paused, 5));
        browser.send(2, song(1, "Second", PlaybackStatus::Playing, 3));
        assert_eq!(titles(&browser.wait(300)), ["Second"]);

        let muted = Update {
            volume: Some(0),
            ..song(2, "Muted", PlaybackStatus::Playing, 9)
        };
        browser.send(1, muted);
        assert_eq!(titles(&browser.wait(300)), Vec::<&str>::new());
        browser.input(Input::Message {
            connection: 1,
            message: Message::Removed(2),
        });

        browser.send(2, song(1, "Second", PlaybackStatus::Paused, 10));
        assert_eq!(titles(&browser.wait(300)), Vec::<&str>::new());

        browser.input(Input::Disconnected { connection: 2 });
        assert_eq!(titles(&browser.wait(300)), ["First"]);
        assert_eq!(
            browser.input(Input::Disconnected { connection: 1 }),
            [MediaEvent::NoPlayer]
        );
    }

    #[test]
    fn a_filter_hides_other_sites() {
        let mut browser = Browser::new();
        browser.hub = Hub::new(Some("spotify".to_string()));
        browser.send(1, song(1, "Yellow", PlaybackStatus::Playing, 1));
        assert_eq!(browser.wait(2_000), []);
    }

    struct Remote {
        browser: Browser,
        outgoing: mpsc::Receiver<String>,
    }

    impl Remote {
        fn new(update: Update) -> Self {
            let mut browser = Browser::new();
            let (tx, outgoing) = mpsc::channel(8);
            browser.input(Input::Connected {
                connection: 1,
                outgoing: tx,
            });
            browser.send(1, update);
            browser.wait(300);
            Self { browser, outgoing }
        }

        fn press(&mut self, command: PlayerCommand) -> oneshot::Receiver<Result<(), ControlError>> {
            let (reply, result) = oneshot::channel();
            self.browser.input(Input::Command {
                player: PlayerSnapshot {
                    id: "YouTube Music".to_string(),
                    kind: PlayerKind::Browser,
                    backend: BackendKind::WebNowPlaying,
                },
                command,
                reply,
            });
            result
        }

        fn answer(&mut self, event_id: u64, succeeded: bool) -> Vec<MediaEvent> {
            self.browser.input(Input::Message {
                connection: 1,
                message: Message::CommandResult {
                    event_id,
                    succeeded,
                },
            })
        }

        fn sent(&mut self) -> Option<String> {
            self.outgoing.try_recv().ok()
        }
    }

    fn seek_to(title: &str, position_ms: u64) -> PlayerCommand {
        let track = song(TAB, title, PlaybackStatus::Playing, 1);
        let mut player = Player::new(Instant::now());
        player.apply(track, Instant::now());
        PlayerCommand::SeekTo {
            position_ms,
            track: Box::new(player.track()),
        }
    }

    #[test]
    fn two_quick_presses_of_space_pause_and_resume() {
        let mut remote = Remote::new(song(TAB, "Yellow", PlaybackStatus::Playing, 1));
        let mut result = remote.press(PlayerCommand::PlayPause);
        assert_eq!(remote.sent().as_deref(), Some("7 1 0 1"));
        assert_eq!(
            remote.answer(1, true),
            [MediaEvent::Status(PlaybackStatus::Paused)]
        );
        assert_eq!(result.try_recv(), Ok(Ok(())));

        remote.press(PlayerCommand::PlayPause);
        assert_eq!(remote.sent().as_deref(), Some("7 2 0 0"));
    }

    #[test]
    fn quick_seeks_add_up() {
        let mut remote = Remote::new(song(TAB, "Yellow", PlaybackStatus::Paused, 1));
        for (event_id, secs) in [(1, 35), (2, 40)] {
            remote.press(PlayerCommand::SeekBy { delta_ms: 5_000 });
            assert_eq!(remote.sent(), Some(format!("7 {event_id} 3 {secs}")));
            assert_eq!(
                remote.answer(event_id, true),
                [MediaEvent::Seeked {
                    pos_ms: secs * 1_000
                }]
            );
        }
        for (delta_ms, secs) in [(-90_000, 0), (900_000, 200)] {
            remote.press(PlayerCommand::SeekBy { delta_ms });
            assert!(remote.sent().unwrap().ends_with(&format!(" 3 {secs}")));
        }
    }

    #[test]
    fn a_jump_lands_before_its_line_and_only_in_its_song() {
        let mut remote = Remote::new(song(TAB, "Yellow", PlaybackStatus::Paused, 1));
        remote.press(seek_to("Yellow", 30_900));
        assert_eq!(remote.sent().as_deref(), Some("7 1 3 30"));
        assert_eq!(
            remote.answer(1, true),
            [MediaEvent::Seeked { pos_ms: 30_000 }]
        );

        let mut result = remote.press(seek_to("Clocks", 30_900));
        assert_eq!(result.try_recv(), Ok(Err(ControlError::TrackChanged)));
        assert_eq!(remote.sent(), None);
    }

    #[test]
    fn refuses_what_the_site_cannot_do() {
        let mut remote = Remote::new(Update {
            can_set_state: Some(false),
            can_skip_previous: Some(false),
            can_skip_next: Some(false),
            can_set_position: Some(false),
            ..song(TAB, "Yellow", PlaybackStatus::Playing, 1)
        });
        for (command, action) in [
            (PlayerCommand::PlayPause, "remote control"),
            (PlayerCommand::Previous, "skipping back"),
            (PlayerCommand::Next, "skipping forward"),
            (PlayerCommand::SeekBy { delta_ms: 5_000 }, "seeking"),
            (seek_to("Yellow", 0), "seeking"),
        ] {
            let mut result = remote.press(command);
            assert_eq!(result.try_recv(), Ok(Err(ControlError::NotAllowed(action))));
            assert_eq!(remote.sent(), None);
        }
    }

    #[test]
    fn failures_and_closed_browsers_reach_the_key_press() {
        let mut remote = Remote::new(song(TAB, "Yellow", PlaybackStatus::Playing, 1));
        let mut result = remote.press(PlayerCommand::Next);
        remote.answer(1, false);
        assert!(matches!(
            result.try_recv(),
            Ok(Err(ControlError::Failed(_)))
        ));

        let mut result = remote.press(PlayerCommand::Previous);
        assert_eq!(remote.sent().as_deref(), Some("7 1 2"));
        assert_eq!(remote.sent().as_deref(), Some("7 2 1"));
        remote.browser.input(Input::Disconnected { connection: 1 });
        assert_eq!(result.try_recv(), Err(oneshot::error::TryRecvError::Closed));

        let mut result = remote.press(PlayerCommand::Next);
        assert!(matches!(
            result.try_recv(),
            Ok(Err(ControlError::Failed(_)))
        ));
    }

    #[test]
    fn buffering_does_not_stop_the_lyrics() {
        let mut browser = Browser::new();
        browser.send(1, song(TAB, "Yellow", PlaybackStatus::Playing, 1));
        browser.wait(300);
        let events = browser.send(
            1,
            Update {
                id: TAB,
                playback: Some(PlaybackStatus::Stopped),
                updated_at: Some(2),
                ..Update::default()
            },
        );
        assert_eq!(events, [MediaEvent::Status(PlaybackStatus::Paused)]);
    }
}
