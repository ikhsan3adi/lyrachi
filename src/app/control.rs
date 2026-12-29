use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{debug, warn};

use super::event::AppEvent;
use crate::media::{MediaBackend, PlayerCommand, PlayerSnapshot};

/// Commands waiting behind a slow player; a held key drops the rest.
pub const QUEUE_CAPACITY: usize = 8;

/// How long a player gets to apply a seek before its position is read back.
const SEEK_SETTLE: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRequest {
    pub player: PlayerSnapshot,
    pub epoch: u64,
    pub command: PlayerCommand,
}

/// Runs commands one at a time, in key press order.
pub async fn run(
    backend: Arc<dyn MediaBackend>,
    mut requests: mpsc::Receiver<ControlRequest>,
    app_tx: mpsc::Sender<AppEvent>,
) {
    let mut sought: Option<ControlRequest> = None;
    loop {
        let next = match &sought {
            Some(request) => match tokio::time::timeout(SEEK_SETTLE, requests.recv()).await {
                Ok(next) => next,
                Err(_) => {
                    read_back(backend.as_ref(), request, &app_tx).await;
                    sought = None;
                    continue;
                }
            },
            None => requests.recv().await,
        };
        let Some(request) = next else {
            return;
        };

        match backend.control(&request.player, &request.command).await {
            Ok(()) => sought = request.command.is_seek().then_some(request),
            Err(error) => {
                warn!(?error, player = %request.player.id, "player command failed");
                sought = None;
                // Key presses queued behind a hung player are stale by now.
                while requests.try_recv().is_ok() {}
                let _ = app_tx.send(AppEvent::ControlFailed(error)).await;
            }
        }
    }
}

async fn read_back(
    backend: &dyn MediaBackend,
    request: &ControlRequest,
    app_tx: &mpsc::Sender<AppEvent>,
) {
    match backend.position_after_seek(&request.player).await {
        Ok(Some(pos_ms)) => {
            let _ = app_tx
                .send(AppEvent::PlayerPosition {
                    epoch: request.epoch,
                    pos_ms,
                })
                .await;
        }
        Ok(None) => {}
        Err(error) => debug!(?error, "failed to read the position after a seek"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::fake::FakeBackend;
    use crate::media::{BackendKind, PlayerKind};

    fn request(backend: BackendKind, command: PlayerCommand) -> ControlRequest {
        ControlRequest {
            player: PlayerSnapshot {
                id: "player".to_string(),
                kind: PlayerKind::Native,
                backend,
            },
            epoch: 7,
            command,
        }
    }

    #[tokio::test]
    async fn runs_commands_in_order_and_reads_the_position_back_once() {
        let mut backend = FakeBackend::new(BackendKind::Mpris, Vec::new());
        backend.position_after_seek = Some(42_000);
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let (app_tx, mut app_rx) = mpsc::channel(8);
        let commands = [
            PlayerCommand::PlayPause,
            PlayerCommand::SeekBy { delta_ms: 5_000 },
            PlayerCommand::SeekBy { delta_ms: 5_000 },
        ];
        for command in &commands {
            tx.send(request(BackendKind::Mpris, command.clone()))
                .await
                .unwrap();
        }
        let worker = tokio::spawn(run(Arc::new(backend.clone()), rx, app_tx));

        let event = app_rx.recv().await.unwrap();
        assert!(matches!(
            event,
            AppEvent::PlayerPosition {
                epoch: 7,
                pos_ms: 42_000
            }
        ));
        assert_eq!(backend.commands(), commands);

        drop(tx);
        worker.await.unwrap();
        assert!(app_rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn a_failure_is_reported_once_and_drops_the_queued_commands() {
        let backend = crate::media::backend::UnsupportedBackend;
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let (app_tx, mut app_rx) = mpsc::channel(8);
        for _ in 0..3 {
            tx.send(request(BackendKind::WebNowPlaying, PlayerCommand::Next))
                .await
                .unwrap();
        }
        drop(tx);
        run(Arc::new(backend), rx, app_tx).await;

        assert!(matches!(
            app_rx.recv().await,
            Some(AppEvent::ControlFailed(
                crate::media::ControlError::Unsupported
            ))
        ));
        assert!(app_rx.recv().await.is_none());
    }
}
