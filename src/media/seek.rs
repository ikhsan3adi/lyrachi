//! Position arithmetic for players that have no relative seek.

use std::time::Duration;

use crate::core::clock::PlaybackStatus;

/// Sanitize a playback rate reported by a player: non-finite or non-positive
/// values fall back to 1.0.
pub fn safe_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}

/// Extrapolate a published position across `age` of playback. Paused and
/// stopped positions stay where they were published.
pub fn extrapolate_position(
    position_ms: u64,
    age: Duration,
    status: PlaybackStatus,
    rate: f64,
) -> u64 {
    if status != PlaybackStatus::Playing {
        return position_ms;
    }
    let advance_ms = age.as_secs_f64() * safe_rate(rate) * 1_000.0;
    position_ms.saturating_add(advance_ms.round() as u64)
}

/// Target for a relative seek, stopping at the song start.
pub fn relative_seek_target(current_ms: u64, delta_ms: i64) -> u64 {
    current_ms.saturating_add_signed(delta_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_unit_rate_for_bogus_values() {
        assert_eq!(safe_rate(1.0), 1.0);
        assert_eq!(safe_rate(0.5), 0.5);
        assert_eq!(safe_rate(2.0), 2.0);
        assert_eq!(safe_rate(0.0), 1.0);
        assert_eq!(safe_rate(-1.0), 1.0);
        assert_eq!(safe_rate(f64::NAN), 1.0);
        assert_eq!(safe_rate(f64::INFINITY), 1.0);
    }

    #[test]
    fn extrapolates_only_while_playing() {
        let age = Duration::from_millis(500);
        assert_eq!(
            extrapolate_position(10_000, age, PlaybackStatus::Playing, 1.0),
            10_500
        );
        assert_eq!(
            extrapolate_position(10_000, age, PlaybackStatus::Playing, 2.0),
            11_000
        );
        assert_eq!(
            extrapolate_position(10_000, age, PlaybackStatus::Paused, 2.0),
            10_000
        );
        assert_eq!(
            extrapolate_position(10_000, age, PlaybackStatus::Stopped, 2.0),
            10_000
        );
        // A bogus rate falls back to 1.0.
        assert_eq!(
            extrapolate_position(10_000, age, PlaybackStatus::Playing, 0.0),
            10_500
        );
    }

    #[test]
    fn a_relative_seek_stops_at_the_song_start() {
        assert_eq!(relative_seek_target(10_000, 5_000), 15_000);
        assert_eq!(relative_seek_target(10_000, -5_000), 5_000);
        assert_eq!(relative_seek_target(3_000, -5_000), 0);
        assert_eq!(relative_seek_target(u64::MAX, 5_000), u64::MAX);
    }
}
