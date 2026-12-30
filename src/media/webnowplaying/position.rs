//! Playback position between the whole seconds the extension reports.
//!
//! It samples every 250 ms and sends the rounded position only when that
//! changes, so a value one higher than the last means the song passed the half
//! second since the previous sample.

use std::time::{Duration, Instant};

const HALF_SECOND_MS: f64 = 500.0;
/// One sample interval plus delivery time.
const SAMPLE_MS: f64 = 300.0;
/// A single late message must not pull the estimate back.
const LATE_LIMIT_MS: f64 = 500.0;
const LATE_IN_A_ROW: u8 = 3;
/// Samples taken before a seek can still arrive shortly after it.
const SEEK_GUARD: Duration = Duration::from_secs(1);
const SEEK_GUARD_MS: f64 = 1_500.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    low_ms: f64,
    high_ms: f64,
    at: Instant,
    playing: bool,
    last_secs: Option<u64>,
    late: u8,
    known: bool,
    sought_at: Option<Instant>,
}

impl Position {
    pub fn new(now: Instant) -> Self {
        Self {
            low_ms: 0.0,
            high_ms: 0.0,
            at: now,
            playing: false,
            last_secs: None,
            late: 0,
            known: false,
            sought_at: None,
        }
    }

    pub fn at(&self, now: Instant) -> u64 {
        let middle = (self.low_ms + self.high_ms) / 2.0 + self.advance(now);
        middle.round() as u64
    }

    pub fn observe(&mut self, secs: u64, now: Instant) {
        self.move_to(now);
        let reported_ms = secs as f64 * 1_000.0;
        let guarded = self
            .sought_at
            .is_some_and(|at| now.saturating_duration_since(at) < SEEK_GUARD);
        if guarded && (reported_ms - self.low_ms).abs() > SEEK_GUARD_MS {
            return;
        }

        let passed_half = self.playing && self.last_secs.is_some_and(|last| last + 1 == secs);
        self.last_secs = Some(secs);
        let low_ms = (reported_ms - HALF_SECOND_MS).max(0.0);
        let high_ms = if passed_half {
            low_ms + SAMPLE_MS
        } else {
            reported_ms + HALF_SECOND_MS
        };

        if self.known && self.low_ms <= high_ms && self.high_ms >= low_ms {
            self.low_ms = self.low_ms.max(low_ms);
            self.high_ms = self.high_ms.min(high_ms);
            self.late = 0;
            return;
        }
        if self.known && self.low_ms > high_ms && self.low_ms - high_ms <= LATE_LIMIT_MS {
            self.late += 1;
            if self.late < LATE_IN_A_ROW {
                return;
            }
        }
        self.low_ms = low_ms;
        self.high_ms = high_ms;
        self.late = 0;
        self.known = true;
    }

    /// The player confirmed a seek to `target_ms`.
    pub fn sought(&mut self, target_ms: u64, now: Instant) {
        self.low_ms = target_ms as f64;
        self.high_ms = self.low_ms;
        self.at = now;
        self.last_secs = None;
        self.late = 0;
        self.known = true;
        self.sought_at = Some(now);
    }

    pub fn set_playing(&mut self, playing: bool, now: Instant) {
        if self.playing == playing {
            return;
        }
        self.move_to(now);
        self.playing = playing;
        self.last_secs = None;
        // The change happened at some point since the previous sample.
        self.low_ms = (self.low_ms - SAMPLE_MS / 2.0).max(0.0);
        self.high_ms += SAMPLE_MS / 2.0;
    }

    fn move_to(&mut self, now: Instant) {
        let advance = self.advance(now);
        self.low_ms += advance;
        self.high_ms += advance;
        self.at = now;
    }

    fn advance(&self, now: Instant) -> f64 {
        if self.playing {
            now.saturating_duration_since(self.at).as_secs_f64() * 1_000.0
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays like the extension: a sample every 250 ms, sent when it changed.
    struct Player {
        base: Instant,
        clock_ms: u64,
        song_ms: u64,
        sent: Option<u64>,
        position: Position,
    }

    impl Player {
        fn new(song_ms: u64) -> Self {
            let base = Instant::now();
            let mut position = Position::new(base);
            position.set_playing(true, base);
            Self {
                base,
                clock_ms: 0,
                song_ms,
                sent: None,
                position,
            }
        }

        fn now(&self) -> Instant {
            self.base + Duration::from_millis(self.clock_ms)
        }

        fn sample(&mut self) {
            let secs = (self.song_ms as f64 / 1_000.0).round() as u64;
            if self.sent != Some(secs) {
                self.sent = Some(secs);
                self.position.observe(secs, self.now());
            }
        }

        fn play(&mut self, ms: u64) {
            for _ in 0..ms / 250 {
                self.clock_ms += 250;
                self.song_ms += 250;
                self.sample();
            }
        }

        fn error_ms(&self) -> u64 {
            self.position.at(self.now()).abs_diff(self.song_ms)
        }
    }

    #[test]
    fn settles_close_to_the_real_position() {
        for start_ms in [0, 130, 499, 700, 61_240] {
            let mut player = Player::new(start_ms);
            player.sample();
            assert!(player.error_ms() <= 500, "{start_ms}");
            player.play(2_000);
            for _ in 0..40 {
                player.play(250);
                assert!(
                    player.error_ms() <= 150,
                    "{start_ms}: {player:?}",
                    player = player.position
                );
            }
        }
    }

    #[test]
    fn follows_seeks_in_both_directions() {
        let mut player = Player::new(30_000);
        player.play(3_000);
        for target_ms in [90_300, 12_600] {
            player.song_ms = target_ms;
            player.play(250);
            assert!(player.error_ms() <= 500, "{target_ms}");
            player.play(2_000);
            assert!(player.error_ms() <= 150, "{target_ms}");
        }
    }

    #[test]
    fn a_sample_from_before_a_seek_is_ignored() {
        let mut player = Player::new(30_000);
        player.play(3_000);
        player.position.sought(61_000, player.now());
        player.position.observe(34, player.now());
        assert_eq!(player.position.at(player.now()), 61_000);

        player.song_ms = 61_000;
        player.play(3_000);
        assert!(player.error_ms() <= 150);
    }

    #[test]
    fn a_seek_the_site_undoes_is_followed_again() {
        let mut player = Player::new(30_000);
        player.play(3_000);
        player.position.sought(61_000, player.now());
        player.play(4_000);
        assert!(player.error_ms() <= 150);
    }

    #[test]
    fn a_pause_holds_the_position() {
        let mut player = Player::new(30_100);
        player.play(5_000);
        player.position.set_playing(false, player.now());
        player.clock_ms += 60_000;
        assert!(player.error_ms() <= 150);

        player.position.set_playing(true, player.now());
        player.play(3_000);
        assert!(player.error_ms() <= 150);
    }

    #[test]
    fn a_late_message_is_ignored_but_a_stall_is_followed() {
        let mut player = Player::new(30_000);
        player.play(10_000);
        let before = player.position.at(player.now());

        let late = player.now() + Duration::from_millis(1_200);
        player.position.observe(41, late);
        assert_eq!(player.position.at(late), before + 1_200);

        let mut stalled = Player::new(30_000);
        stalled.play(10_000);
        stalled.clock_ms += 600;
        stalled.play(5_000);
        assert!(stalled.error_ms() <= 200, "{}", stalled.error_ms());
    }
}
