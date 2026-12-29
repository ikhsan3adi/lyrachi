//! SMTC playback commands. WinRT session objects must not cross threads, so
//! every command opens its own short-lived MTA thread, like `probe`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Media::Control::GlobalSystemMediaTransportControlsSession as SmtcSession;

use super::backend::{
    ControlFlags, SharedState, collect_candidates, find_session, read_playback, request_manager,
    wake_monitor,
};
use super::com::spawn_mta;
use super::util::{self, PlayPauseAction};
use crate::media::{ControlError, PlayerCommand, PlayerSnapshot};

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
    let (tx, rx) = tokio::sync::oneshot::channel();
    spawn_mta("lyrachi-smtc-control", move |init| {
        let result = match init {
            Ok(()) => run_command(&player, &command),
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

fn run_command(player: &PlayerSnapshot, command: &PlayerCommand) -> Result<(), ControlError> {
    let manager = request_manager()?;
    let sessions = collect_candidates(&manager);
    let info = find_session(&sessions, &player.id)
        .ok_or_else(|| ControlError::Failed(format!("no SMTC session for {}", player.id)))?;
    let session = &info.session;
    match command {
        PlayerCommand::PlayPause => play_pause(session),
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
        PlayerCommand::SeekBy { .. } | PlayerCommand::SeekTo { .. } => {
            Err(ControlError::Unsupported)
        }
    }
}

fn play_pause(session: &SmtcSession) -> Result<(), ControlError> {
    let (raw, _) = read_playback(session);
    let flags = ControlFlags::read(session);
    let status = util::map_status(raw).unwrap_or(crate::core::clock::PlaybackStatus::Stopped);
    match util::play_pause_action(flags.toggle, flags.play, flags.pause, status) {
        Some(PlayPauseAction::Toggle) => {
            run_bool!(session.TryTogglePlayPauseAsync(), "remote control")
        }
        Some(PlayPauseAction::Play) => run_bool!(session.TryPlayAsync(), "remote control"),
        Some(PlayPauseAction::Pause) => run_bool!(session.TryPauseAsync(), "remote control"),
        None => Err(ControlError::NotAllowed("remote control")),
    }
}
