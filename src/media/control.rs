use super::{MediaError, TrackMeta};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerCommand {
    PlayPause,
    Next,
    Previous,
    SeekBy {
        delta_ms: i64,
    },
    /// Carries the track the position was computed for, so a jump that arrives
    /// after a track change is rejected instead of seeking the wrong song.
    SeekTo {
        position_ms: u64,
        track: Box<TrackMeta>,
    },
}

impl PlayerCommand {
    pub const fn is_seek(&self) -> bool {
        matches!(self, Self::SeekBy { .. } | Self::SeekTo { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    #[error("Playback controls are not supported for this player")]
    Unsupported,
    #[error("The player does not allow {0}")]
    NotAllowed(&'static str),
    #[error("Jump canceled: the track changed")]
    TrackChanged,
    #[error("The player did not respond")]
    Failed(String),
}

impl From<MediaError> for ControlError {
    fn from(error: MediaError) -> Self {
        match error {
            MediaError::Unsupported => Self::Unsupported,
            MediaError::SessionUnavailable(reason) => Self::Failed(reason),
        }
    }
}
