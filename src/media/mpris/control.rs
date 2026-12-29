use std::future::Future;
use std::time::Duration;

use zbus::proxy::CacheProperties;
use zbus::{Connection, OwnedObjectPath};

use super::metadata::{extract_track_meta, raw_track_id};
use super::proxy::{PlayerProxy, micros_to_ms};
use crate::media::{ControlError, PlayerCommand, PlayerSnapshot};

const CALL_TIMEOUT: Duration = Duration::from_millis(500);
const NO_TRACK_PATH: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

pub async fn control(player: &PlayerSnapshot, command: &PlayerCommand) -> Result<(), ControlError> {
    let connection = connect().await?;
    let proxy = player_proxy(&connection, player).await?;

    match command {
        PlayerCommand::PlayPause => {
            require(proxy.can_control(), "remote control").await?;
            call(proxy.play_pause()).await
        }
        PlayerCommand::Next => {
            require(proxy.can_go_next(), "skipping forward").await?;
            call(proxy.next()).await
        }
        PlayerCommand::Previous => {
            require(proxy.can_go_previous(), "skipping back").await?;
            call(proxy.previous()).await
        }
        PlayerCommand::SeekBy { delta_ms } => {
            require(proxy.can_seek(), "seeking").await?;
            call(proxy.seek(delta_ms.saturating_mul(1_000))).await
        }
        PlayerCommand::SeekTo { position_ms, track } => {
            require(proxy.can_seek(), "seeking").await?;
            let metadata = call(proxy.metadata()).await?;
            let current = extract_track_meta(&metadata, player.kind);
            if !current.is_some_and(|current| current.is_same_song(track)) {
                return Err(ControlError::TrackChanged);
            }
            let target = i64::try_from(*position_ms)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000);
            match raw_track_id(&metadata).and_then(|id| seekable_path(&id)) {
                Some(path) => call(proxy.set_position(&path, target)).await,
                // SetPosition needs a valid track path; Seek does not.
                None => {
                    let position = call(proxy.position()).await?;
                    call(proxy.seek(target.saturating_sub(position))).await
                }
            }
        }
    }
}

pub async fn position(player: &PlayerSnapshot) -> Result<u64, ControlError> {
    let connection = connect().await?;
    let proxy = player_proxy(&connection, player).await?;
    call(proxy.position()).await.map(micros_to_ms)
}

async fn connect() -> Result<Connection, ControlError> {
    call(Connection::session()).await
}

async fn player_proxy<'a>(
    connection: &'a Connection,
    player: &'a PlayerSnapshot,
) -> Result<PlayerProxy<'a>, ControlError> {
    let builder = PlayerProxy::builder(connection)
        .destination(player.id.as_str())
        .cache_properties(CacheProperties::No);
    call(builder.build()).await
}

async fn call<T>(future: impl Future<Output = zbus::Result<T>>) -> Result<T, ControlError> {
    match tokio::time::timeout(CALL_TIMEOUT, future).await {
        Ok(result) => result.map_err(|error| ControlError::Failed(error.to_string())),
        Err(_) => Err(ControlError::Failed("D-Bus call timed out".to_string())),
    }
}

/// Players silently ignore calls they do not allow, so the capability is
/// checked first. One that cannot be read counts as allowed.
async fn require(
    capability: impl Future<Output = zbus::Result<bool>>,
    action: &'static str,
) -> Result<(), ControlError> {
    match call(capability).await {
        Ok(false) => Err(ControlError::NotAllowed(action)),
        _ => Ok(()),
    }
}

fn seekable_path(track_id: &str) -> Option<OwnedObjectPath> {
    if track_id == NO_TRACK_PATH {
        return None;
    }
    OwnedObjectPath::try_from(track_id.to_string()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_object_paths_are_used_for_set_position() {
        assert!(seekable_path("/org/mpris/MediaPlayer2/CurrentTrack").is_some());
        assert!(seekable_path("/com/spotify/track/abc").is_some());
        assert!(seekable_path("spotify:track:abc").is_none());
        assert!(seekable_path("").is_none());
        assert!(seekable_path(NO_TRACK_PATH).is_none());
    }
}
