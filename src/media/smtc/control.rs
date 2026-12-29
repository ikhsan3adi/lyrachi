//! SMTC playback commands. WinRT session objects must not cross threads, so
//! every command opens its own short-lived MTA thread, like `probe`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Media::Control::GlobalSystemMediaTransportControlsSession as SmtcSession;

use super::backend::{
    ControlFlags, SharedState, TimelineSample, TrackRead, collect_candidates, find_session,
    lock_shared, read_playback, read_timeline, read_track, request_manager, seek_range,
    wake_monitor,
};
use super::com::spawn_mta;
use super::util::{self, PendingSeek, PlayPauseAction, RawPlaybackStatus};
use crate::core::clock::PlaybackStatus;
use crate::media::{ControlError, PlayerCommand, PlayerSnapshot, TrackMeta};

/// How long a single player command may take before it counts as failed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(1);

/// Wait for the boolean result of an SMTC command, mapping `false` to
/// `NotAllowed`, errors and timeouts to `Failed`.
macro_rules! run_bool {
    ($op:expr, $action:expr) => {{
        let op = $op.map_err(|error| ControlError::Failed(error.to_string()))?;
        let (tx, rx) = std::sync::mpsc::channel();
        op.when(move |result| {
            let _ = tx.send(result);
        })
        .map_err(|error| ControlError::Failed(format!("SMTC command callback failed: {error}")))?;
        match rx.recv_timeout(COMMAND_TIMEOUT) {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err(ControlError::NotAllowed($action)),
            Ok(Err(error)) => Err(ControlError::Failed(error.to_string())),
            Err(_) => Err(ControlError::Failed(format!("SMTC {} timed out", $action))),
        }
    }};
}

pub(super) async fn control(
    player: &PlayerSnapshot,
    command: &PlayerCommand,
    shared: Arc<Mutex<SharedState>>,
) -> Result<(), ControlError> {
    let player = player.clone();
    let command = command.clone();
    let job_shared = Arc::clone(&shared);
    let (tx, rx) = tokio::sync::oneshot::channel();
    spawn_mta("lyrachi-smtc-control", move |init| {
        let result = match init {
            Ok(()) => run_command(&player, &command, &job_shared),
            Err(error) => Err(error.into()),
        };
        let _ = tx.send(result);
    })
    .map_err(ControlError::from)?;
    let result = match rx.await {
        Ok(result) => result,
        Err(_) => Err(ControlError::Failed(
            "SMTC control thread failed".to_string(),
        )),
    };
    if result.is_ok() {
        wake_monitor(&shared);
    }
    result
}

fn run_command(
    player: &PlayerSnapshot,
    command: &PlayerCommand,
    shared: &Arc<Mutex<SharedState>>,
) -> Result<(), ControlError> {
    let manager = request_manager()?;
    let sessions = collect_candidates(&manager);
    let info = find_session(&sessions, &player.id)
        .ok_or_else(|| ControlError::Failed(format!("no SMTC session for {}", player.id)))?;
    let session = &info.session;
    match command {
        PlayerCommand::PlayPause => play_pause(session, player, shared),
        PlayerCommand::Next => {
            let flags = ControlFlags::read(session);
            if flags.next == Some(false) {
                return Err(ControlError::NotAllowed("skipping forward"));
            }
            run_bool!(session.TrySkipNextAsync(), "skipping forward")
        }
        PlayerCommand::Previous => {
            let flags = ControlFlags::read(session);
            if flags.previous == Some(false) {
                return Err(ControlError::NotAllowed("skipping back"));
            }
            run_bool!(session.TrySkipPreviousAsync(), "skipping back")
        }
        PlayerCommand::SeekBy { delta_ms } => seek_by(session, player, shared, *delta_ms),
        PlayerCommand::SeekTo { position_ms, track } => {
            seek_to(session, player, shared, *position_ms, track)
        }
    }
}

fn play_pause(
    session: &SmtcSession,
    player: &PlayerSnapshot,
    shared: &Arc<Mutex<SharedState>>,
) -> Result<(), ControlError> {
    let (raw, _) = read_playback(session);
    let flags = ControlFlags::read(session);
    let status = effective_status(raw, player, shared);
    match util::play_pause_action(flags.toggle, flags.play, flags.pause, status) {
        Some(PlayPauseAction::Toggle) => {
            run_bool!(session.TryTogglePlayPauseAsync(), "remote control")
        }
        Some(PlayPauseAction::Play) => run_bool!(session.TryPlayAsync(), "remote control"),
        Some(PlayPauseAction::Pause) => run_bool!(session.TryPauseAsync(), "remote control"),
        None => Err(ControlError::NotAllowed("remote control")),
    }
}

/// While the player reports `Changing`, fall back to the status the monitor
/// last displayed instead of guessing a direction.
fn effective_status(
    raw: RawPlaybackStatus,
    player: &PlayerSnapshot,
    shared: &Arc<Mutex<SharedState>>,
) -> PlaybackStatus {
    util::map_status(raw).unwrap_or_else(|| {
        lock_shared(shared)
            .live_for(&player.id)
            .map_or(PlaybackStatus::Stopped, |live| live.playback)
    })
}

/// Check the capability flag and timeline before any seek. A player that
/// advertises no position support, or never reports a timeline, cannot be
/// sought reliably.
fn seekable_timeline(
    session: &SmtcSession,
) -> Result<(TimelineSample, RawPlaybackStatus, f64), ControlError> {
    let flags = ControlFlags::read(session);
    if flags.position == Some(false) {
        return Err(ControlError::NotAllowed("seeking"));
    }
    let (raw, rate) = read_playback(session);
    let timeline = read_timeline(session).ok_or(ControlError::NotAllowed("seeking"))?;
    if util::timeline_is_unreported(raw, timeline.position_ms, timeline.duration_ms) {
        return Err(ControlError::NotAllowed("seeking"));
    }
    Ok((timeline, raw, rate))
}

fn seek_by(
    session: &SmtcSession,
    player: &PlayerSnapshot,
    shared: &Arc<Mutex<SharedState>>,
    delta_ms: i64,
) -> Result<(), ControlError> {
    let (timeline, raw, rate) = seekable_timeline(session)?;
    let now = Instant::now();
    let current_ms = current_position(player, shared, &timeline, raw, rate, now);
    let target_ms = util::relative_seek_target(current_ms, delta_ms)
        .ok_or(ControlError::NotAllowed("seeking"))?;
    let (min_ms, max_ms) = seek_range(session);
    let target_ms = util::clamp_seek_target(target_ms, min_ms, max_ms, timeline.duration_ms);
    let status = effective_status(raw, player, shared);
    issue_seek(
        session,
        player,
        shared,
        target_ms,
        timeline.position_ms,
        status,
        rate,
    )
}

fn seek_to(
    session: &SmtcSession,
    player: &PlayerSnapshot,
    shared: &Arc<Mutex<SharedState>>,
    position_ms: u64,
    track: &TrackMeta,
) -> Result<(), ControlError> {
    let (timeline, raw, rate) = seekable_timeline(session)?;
    let current = match read_track(session, timeline.duration_ms) {
        TrackRead::Track(current) => current,
        TrackRead::Empty | TrackRead::Unavailable => {
            return Err(ControlError::Failed(
                "could not read the current track".to_string(),
            ));
        }
    };
    if !current.is_same_song(track) {
        return Err(ControlError::TrackChanged);
    }
    let (min_ms, max_ms) = seek_range(session);
    let target_ms = util::clamp_seek_target(position_ms, min_ms, max_ms, timeline.duration_ms);
    let status = effective_status(raw, player, shared);
    issue_seek(
        session,
        player,
        shared,
        target_ms,
        timeline.position_ms,
        status,
        rate,
    )
}

/// Current position as the user sees it: an unconfirmed seek's expected
/// position first, then the monitor's extrapolated position (which knows how
/// stale each sample is), then the raw timeline sample with its age.
fn current_position(
    player: &PlayerSnapshot,
    shared: &Arc<Mutex<SharedState>>,
    timeline: &TimelineSample,
    raw: RawPlaybackStatus,
    rate: f64,
    now: Instant,
) -> u64 {
    let shared = lock_shared(shared);
    if let Some(pending) = shared.active_pending_for(&player.id, now) {
        return pending.expected_position(now);
    }
    if let Some(live) = shared.live_for(&player.id) {
        return util::extrapolate_position(
            live.position_ms,
            now.saturating_duration_since(live.sampled_at),
            live.playback,
            live.rate,
        );
    }
    let status = util::map_status(raw).unwrap_or(PlaybackStatus::Stopped);
    util::extrapolate_position(
        timeline.position_ms,
        timeline.sample_age.unwrap_or(Duration::ZERO),
        status,
        rate,
    )
}

fn issue_seek(
    session: &SmtcSession,
    player: &PlayerSnapshot,
    shared: &Arc<Mutex<SharedState>>,
    target_ms: u64,
    baseline_ms: u64,
    status: PlaybackStatus,
    rate: f64,
) -> Result<(), ControlError> {
    let ticks = i64::try_from(target_ms)
        .unwrap_or(i64::MAX)
        .saturating_mul(10_000);
    let requested_at = Instant::now();
    run_bool!(session.TryChangePlaybackPositionAsync(ticks), "seeking")?;
    lock_shared(shared).pending_seek = Some(PendingSeek {
        player_id: player.id.clone(),
        target_ms,
        baseline_ms,
        requested_at,
        playing: status == PlaybackStatus::Playing,
        rate: util::safe_rate(rate),
    });
    Ok(())
}

/// Expected position while a seek is pending, otherwise the live one.
pub(super) async fn position_after_seek(
    player: &PlayerSnapshot,
    shared: Arc<Mutex<SharedState>>,
) -> Result<Option<u64>, ControlError> {
    let now = Instant::now();
    {
        let state = lock_shared(&shared);
        if let Some(pending) = state.active_pending_for(&player.id, now) {
            return Ok(Some(pending.expected_position(now)));
        }
        if let Some(live) = state.live_for(&player.id) {
            return Ok(Some(util::extrapolate_position(
                live.position_ms,
                now.saturating_duration_since(live.sampled_at),
                live.playback,
                live.rate,
            )));
        }
    }
    read_live_position(player.id.clone()).await
}

async fn read_live_position(player_id: String) -> Result<Option<u64>, ControlError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    spawn_mta("lyrachi-smtc-position", move |init| {
        let result = match init {
            Ok(()) => read_position_now(&player_id),
            Err(error) => Err(error.into()),
        };
        let _ = tx.send(result);
    })
    .map_err(ControlError::from)?;
    match rx.await {
        Ok(result) => result,
        Err(_) => Err(ControlError::Failed(
            "SMTC position thread failed".to_string(),
        )),
    }
}

fn read_position_now(player_id: &str) -> Result<Option<u64>, ControlError> {
    let manager = request_manager()?;
    let sessions = collect_candidates(&manager);
    let info = find_session(&sessions, player_id)
        .ok_or_else(|| ControlError::Failed(format!("no SMTC session for {player_id}")))?;
    let Some(timeline) = read_timeline(&info.session) else {
        return Ok(None);
    };
    let (raw, rate) = read_playback(&info.session);
    let status = util::map_status(raw).unwrap_or(PlaybackStatus::Stopped);
    Ok(Some(util::extrapolate_position(
        timeline.position_ms,
        timeline.sample_age.unwrap_or(Duration::ZERO),
        status,
        rate,
    )))
}
