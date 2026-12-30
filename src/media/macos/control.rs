//! Playback commands for Music.app and Spotify through `osascript`.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::media::macos::backend::{
    FailureKind, OSASCRIPT, ProcessRunner, READY_TIMEOUT, ScriptFailure, pgrep_running,
};
use crate::media::macos::parse::{
    FailureClass, ParsedRow, PlayerId, RowState, classify_code, classify_failure, parse_output,
};
use crate::media::macos::script::{command_script, position_script, script_for, seek_script};
use crate::media::{ControlError, PlayerCommand, PlayerSnapshot};

/// How long the monitor polls quickly after a command.
const FAST_POLL_WINDOW: Duration = Duration::from_secs(2);
pub(super) const FAST_POLL: Duration = Duration::from_millis(500);

/// When the last command finished, shared with the monitor.
#[derive(Debug, Default)]
pub(super) struct CommandClock(Mutex<Option<Instant>>);

impl CommandClock {
    fn last(&self) -> MutexGuard<'_, Option<Instant>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn mark(&self, now: Instant) {
        *self.last() = Some(now);
    }

    /// Whether a command finished after `started`, which makes a poll begun
    /// at that moment outdated.
    pub(super) fn ran_since(&self, started: Instant) -> bool {
        self.last().is_some_and(|last| last >= started)
    }

    pub(super) fn is_fast(&self, now: Instant) -> bool {
        self.last()
            .is_some_and(|last| now.saturating_duration_since(last) < FAST_POLL_WINDOW)
    }
}

pub(super) fn run_command(
    runner: &dyn ProcessRunner,
    player: &PlayerSnapshot,
    command: &PlayerCommand,
) -> Result<(), ControlError> {
    let player = running_player(runner, player)?;
    let script = match command {
        PlayerCommand::SeekBy { delta_ms } => seek_script(player, *delta_ms, true),
        PlayerCommand::SeekTo { position_ms, track } => {
            let row = read_row(runner, player)?;
            if !row
                .track()
                .is_some_and(|current| current.is_same_song(track))
            {
                return Err(ControlError::TrackChanged);
            }
            let position_ms = i64::try_from(*position_ms).unwrap_or(i64::MAX);
            seek_script(player, position_ms, false)
        }
        PlayerCommand::PlayPause => command_script(player, "playpause"),
        PlayerCommand::Next => command_script(player, "next track"),
        PlayerCommand::Previous => match player {
            // Restarts the song first, like the media key does.
            PlayerId::Music => command_script(player, "back track"),
            PlayerId::Spotify => command_script(player, "previous track"),
        },
    };
    run_script(runner, &script).map(drop)
}

pub(super) fn read_position(
    runner: &dyn ProcessRunner,
    player: &PlayerSnapshot,
) -> Result<u64, ControlError> {
    let player = running_player(runner, player)?;
    let output = run_script(runner, &position_script(player))?;
    output
        .trim()
        .parse()
        .map_err(|_| ControlError::Failed(format!("unreadable player position: {output:?}")))
}

/// `tell application` opens a closed player, so only running ones get a script.
fn running_player(
    runner: &dyn ProcessRunner,
    player: &PlayerSnapshot,
) -> Result<PlayerId, ControlError> {
    let id = PlayerId::from_name(&player.id).ok_or(ControlError::Unsupported)?;
    if pgrep_running(runner, id.process_name(), &CancellationToken::new()).map_err(failed)? {
        Ok(id)
    } else {
        Err(ControlError::Failed(format!(
            "{} is not running",
            player.id
        )))
    }
}

fn read_row(runner: &dyn ProcessRunner, player: PlayerId) -> Result<ParsedRow, ControlError> {
    let output = run_script(runner, &script_for(&[player]))?;
    let row = parse_output(output.trim_end_matches('\n'))
        .into_iter()
        .next()
        .ok_or_else(|| ControlError::Failed("unreadable player state".to_string()))?;
    match row.state {
        RowState::Error(code) => Err(refused(classify_code(code))),
        _ => Ok(row),
    }
}

fn run_script(runner: &dyn ProcessRunner, script: &str) -> Result<String, ControlError> {
    runner
        .run(
            OSASCRIPT,
            &["-e", script],
            READY_TIMEOUT,
            &CancellationToken::new(),
        )
        .map(|output| output.stdout)
        .map_err(failed)
}

fn failed(failure: ScriptFailure) -> ControlError {
    match failure.kind {
        FailureKind::Exit(_) => match refused(classify_failure(&failure.stderr)) {
            ControlError::Failed(_) => ControlError::Failed(failure.stderr.trim().to_string()),
            error => error,
        },
        kind => ControlError::Failed(format!("{kind:?}")),
    }
}

fn refused(class: FailureClass) -> ControlError {
    match class {
        FailureClass::NotPermitted | FailureClass::ConsentRequired => {
            ControlError::NotAllowed("remote control")
        }
        class => ControlError::Failed(format!("{class:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::macos::backend::tests::{FixtureRunner, error_row, music_row, pgrep};
    use crate::media::{BackendKind, TrackMeta};

    fn seek_to(title: &str) -> PlayerCommand {
        PlayerCommand::SeekTo {
            position_ms: 61_400,
            track: Box::new(TrackMeta {
                title: title.to_string(),
                artist: "Artist".to_string(),
                album: None,
                duration_ms: None,
                track_id: None,
                url: None,
            }),
        }
    }

    fn run(
        player: PlayerId,
        command: &PlayerCommand,
        responses: Vec<Result<String, (i32, String)>>,
    ) -> (Result<(), ControlError>, Vec<String>) {
        let runner = FixtureRunner::new(responses);
        let result = run_command(&runner, &player.snapshot(BackendKind::AppleScript), command);
        let scripts = runner
            .recorded_args()
            .into_iter()
            .filter(|args| args[0] == "-e")
            .map(|args| args[1].clone())
            .collect();
        (result, scripts)
    }

    #[test]
    fn transport_commands_reach_the_player_on_screen() {
        for (player, command, app, verb) in [
            (
                PlayerId::Music,
                PlayerCommand::PlayPause,
                "Music",
                "playpause",
            ),
            (
                PlayerId::Music,
                PlayerCommand::Previous,
                "Music",
                "back track",
            ),
            (
                PlayerId::Spotify,
                PlayerCommand::Next,
                "Spotify",
                "next track",
            ),
            (
                PlayerId::Spotify,
                PlayerCommand::Previous,
                "Spotify",
                "previous track",
            ),
        ] {
            let (result, scripts) = run(player, &command, vec![pgrep(true), Ok(String::new())]);
            assert_eq!(result, Ok(()));
            assert!(scripts[0].contains(&format!("tell application \"{app}\" to {verb}")));
        }
    }

    #[test]
    fn a_closed_player_is_never_opened() {
        let (result, scripts) = run(
            PlayerId::Spotify,
            &PlayerCommand::PlayPause,
            vec![pgrep(false)],
        );
        assert!(matches!(result, Err(ControlError::Failed(_))));
        assert!(scripts.is_empty());
    }

    #[test]
    fn a_jump_checks_the_track_first() {
        let playing = |title| Ok(music_row("playing", "10", "200", title) + "\n");
        let (result, scripts) = run(
            PlayerId::Music,
            &seek_to("Song"),
            vec![pgrep(true), playing("Song"), Ok(String::new())],
        );
        assert_eq!(result, Ok(()));
        assert!(scripts[1].contains("61400 / 1000"));

        let (result, scripts) = run(
            PlayerId::Music,
            &seek_to("Song"),
            vec![pgrep(true), playing("Next")],
        );
        assert_eq!(result, Err(ControlError::TrackChanged));
        assert_eq!(scripts.len(), 1, "no seek was sent");
    }

    #[test]
    fn a_missing_permission_is_reported_as_not_allowed() {
        let denied = "execution error: Not authorized to send Apple events to Music. (-1743)";
        let (result, _) = run(
            PlayerId::Music,
            &PlayerCommand::PlayPause,
            vec![pgrep(true), Err((1, denied.to_string()))],
        );
        assert_eq!(result, Err(ControlError::NotAllowed("remote control")));

        let (result, _) = run(
            PlayerId::Music,
            &seek_to("Song"),
            vec![pgrep(true), Ok(error_row("music", -1743))],
        );
        assert_eq!(result, Err(ControlError::NotAllowed("remote control")));
    }

    #[test]
    fn the_position_is_read_in_milliseconds() {
        let runner = FixtureRunner::new(vec![pgrep(true), Ok("61400\n".to_string())]);
        let player = PlayerId::Music.snapshot(BackendKind::AppleScript);
        assert_eq!(read_position(&runner, &player), Ok(61_400));
    }
}
