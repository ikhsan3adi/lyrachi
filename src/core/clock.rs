use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Stopped,
    Paused,
    Playing,
}

impl PlaybackStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Paused => "paused",
            Self::Playing => "playing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EffectiveOffsets {
    pub intrinsic_ms: i64,
    pub global_ms: i64,
    pub player_ms: i64,
    pub user_ms: i64,
    pub lookahead_ms: i64,
}

impl EffectiveOffsets {
    pub fn apply(&self, raw_ms: u64) -> u64 {
        let raw_ms = i64::try_from(raw_ms).unwrap_or(i64::MAX);
        raw_ms
            .saturating_add(self.intrinsic_ms)
            .saturating_sub(self.global_ms)
            .saturating_sub(self.player_ms)
            .saturating_sub(self.user_ms)
            .saturating_add(self.lookahead_ms)
            .max(0) as u64
    }
}

/// Track offset that lands `line_start_ms` on the current lyric clock.
///
/// This is [`EffectiveOffsets::apply`] solved for the user component:
/// `raw + intrinsic - global - player - user == line_start`. Player position
/// corrections are subtracted too because a tap is taken against the position
/// the player reports, before any offset has been applied to it.
pub fn offset_for_line(raw_ms: u64, offsets: EffectiveOffsets, line_start_ms: u64) -> i64 {
    let raw_ms = i64::try_from(raw_ms).unwrap_or(i64::MAX);
    let line_start_ms = i64::try_from(line_start_ms).unwrap_or(i64::MAX);
    raw_ms
        .saturating_add(offsets.intrinsic_ms)
        .saturating_sub(offsets.global_ms)
        .saturating_sub(offsets.player_ms)
        .saturating_sub(line_start_ms)
        .clamp(crate::offsets::MIN_OFFSET_MS, crate::offsets::MAX_OFFSET_MS)
}

/// Player position at which the line starting at `line_start_ms` is sung:
/// [`EffectiveOffsets::apply`] solved for the raw position, lookahead excluded.
pub fn position_for_line(offsets: EffectiveOffsets, line_start_ms: u64) -> u64 {
    i64::try_from(line_start_ms)
        .unwrap_or(i64::MAX)
        .saturating_sub(offsets.intrinsic_ms)
        .saturating_add(offsets.global_ms)
        .saturating_add(offsets.player_ms)
        .saturating_add(offsets.user_ms)
        .max(0) as u64
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClockState {
    Stopped,
    Paused {
        position_ms: u64,
    },
    Playing {
        anchor_pos_ms: u64,
        anchor_instant: Instant,
        rate: f64,
        last_polled_ms: Option<u64>,
        stale_poll_count: u8,
    },
}

impl ClockState {
    pub const fn status(&self) -> PlaybackStatus {
        match self {
            Self::Stopped => PlaybackStatus::Stopped,
            Self::Paused { .. } => PlaybackStatus::Paused,
            Self::Playing { .. } => PlaybackStatus::Playing,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlaybackClock {
    state: ClockState,
    rate: f64,
}

/// Poll drift inside this band is measurement noise; the anchor is left alone.
const DRIFT_DEADBAND_MS: i64 = 45;

/// Backward drift beyond this band re-anchors instantly: a lagging sample that
/// far behind prediction is treated as a real seek back.
const BACKWARD_SLEW_MS: u64 = 300;

/// Forward drift up to this band is spread across the next samples instead of
/// snapping the anchor. Players whose timeline push phase beats against the
/// poll interval accumulate sample staleness over many cycles and then catch
/// up in one fresh sample; a full re-anchor there shows up as a visible lyric
/// jump of nearly half a second every few tens of seconds.
const FORWARD_SLEW_MS: u64 = 600;

impl Default for PlaybackClock {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackClock {
    pub fn new() -> Self {
        Self {
            state: ClockState::Stopped,
            rate: 1.0,
        }
    }

    pub fn state(&self) -> &ClockState {
        &self.state
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn raw_position_at(&self, now: Instant) -> u64 {
        match &self.state {
            ClockState::Stopped => 0,
            ClockState::Paused { position_ms } => *position_ms,
            ClockState::Playing {
                anchor_pos_ms,
                anchor_instant,
                rate,
                ..
            } => {
                let elapsed_ms =
                    (now.saturating_duration_since(*anchor_instant).as_secs_f64() * *rate * 1000.0)
                        .round() as u64;
                anchor_pos_ms.saturating_add(elapsed_ms)
            }
        }
    }

    pub fn effective_lyric_ms(&self, now: Instant, offsets: EffectiveOffsets) -> u64 {
        offsets.apply(self.raw_position_at(now))
    }

    pub fn on_status_changed(&mut self, new_status: PlaybackStatus, now: Instant) {
        let next = match new_status {
            PlaybackStatus::Stopped => ClockState::Stopped,
            PlaybackStatus::Paused => match &self.state {
                ClockState::Playing { .. } => ClockState::Paused {
                    position_ms: self.raw_position_at(now),
                },
                ClockState::Paused { position_ms } => ClockState::Paused {
                    position_ms: *position_ms,
                },
                ClockState::Stopped => ClockState::Paused { position_ms: 0 },
            },
            PlaybackStatus::Playing => match &self.state {
                ClockState::Playing { .. } => self.state.clone(),
                ClockState::Paused { position_ms } => ClockState::Playing {
                    anchor_pos_ms: *position_ms,
                    anchor_instant: now,
                    rate: self.rate,
                    last_polled_ms: None,
                    stale_poll_count: 0,
                },
                ClockState::Stopped => ClockState::Playing {
                    anchor_pos_ms: 0,
                    anchor_instant: now,
                    rate: self.rate,
                    last_polled_ms: None,
                    stale_poll_count: 0,
                },
            },
        };

        self.state = next;
    }

    pub fn on_rate_changed(&mut self, new_rate: f64, now: Instant) {
        let safe_rate = if new_rate > 0.05 && new_rate <= 8.0 {
            new_rate
        } else {
            1.0
        };

        let current_pos = self.raw_position_at(now);
        if let ClockState::Playing {
            anchor_pos_ms,
            anchor_instant,
            rate,
            ..
        } = &mut self.state
        {
            *anchor_pos_ms = current_pos;
            *anchor_instant = now;
            *rate = safe_rate;
        }

        self.rate = safe_rate;
    }

    pub fn on_seeked(&mut self, new_pos_ms: u64, now: Instant) {
        match &mut self.state {
            ClockState::Playing {
                anchor_pos_ms,
                anchor_instant,
                last_polled_ms,
                stale_poll_count,
                ..
            } => {
                *anchor_pos_ms = new_pos_ms;
                *anchor_instant = now;
                // A seek invalidates the stale-poll baseline: the next poll
                // must be trusted even if it repeats the pre-seek value, or a
                // player with a frozen timeline could never re-anchor us.
                *last_polled_ms = None;
                *stale_poll_count = 0;
            }
            ClockState::Paused { position_ms } => *position_ms = new_pos_ms,
            ClockState::Stopped => {}
        }
    }

    pub fn on_position_poll(&mut self, polled_ms: u64, ipc_rtt: Duration, now: Instant) {
        self.on_position_poll_with_sample_age(polled_ms, ipc_rtt, None, now);
    }

    pub fn on_position_poll_with_sample_age(
        &mut self,
        polled_ms: u64,
        ipc_rtt: Duration,
        sample_age: Option<Duration>,
        now: Instant,
    ) {
        let predicted_ms = self.raw_position_at(now);
        let ClockState::Playing {
            anchor_pos_ms,
            anchor_instant,
            last_polled_ms,
            stale_poll_count,
            ..
        } = &mut self.state
        else {
            return;
        };

        if Some(polled_ms) == *last_polled_ms {
            *stale_poll_count = stale_poll_count.saturating_add(1);
            if *stale_poll_count >= 1 {
                return;
            }
        } else {
            *last_polled_ms = Some(polled_ms);
            *stale_poll_count = 0;
        }

        let compensated_ms = match sample_age {
            Some(age) => {
                let age_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
                polled_ms.saturating_add(age_ms)
            }
            None => {
                let rtt_ms = u64::try_from(ipc_rtt.as_millis()).unwrap_or(u64::MAX);
                polled_ms.saturating_add(rtt_ms / 2)
            }
        };

        let drift_ms = to_i64(compensated_ms).saturating_sub(to_i64(predicted_ms));
        let drift_abs = drift_ms.unsigned_abs();

        if drift_abs <= DRIFT_DEADBAND_MS as u64 {
            return;
        }

        let slew_limit = if drift_ms > 0 {
            FORWARD_SLEW_MS
        } else {
            BACKWARD_SLEW_MS
        };
        if drift_abs <= slew_limit {
            let adjusted_ms = to_i64(predicted_ms).saturating_add(drift_ms / 2).max(0) as u64;
            *anchor_pos_ms = adjusted_ms;
            *anchor_instant = now;
        } else {
            *anchor_pos_ms = compensated_ms;
            *anchor_instant = now;
        }
    }
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn playing_clock(base: Instant, position_ms: u64) -> PlaybackClock {
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, base);
        if position_ms > 0 {
            clock.on_seeked(position_ms, base);
        }
        clock
    }

    fn anchor_state(clock: &PlaybackClock) -> (u64, Instant) {
        match clock.state() {
            ClockState::Playing {
                anchor_pos_ms,
                anchor_instant,
                ..
            } => (*anchor_pos_ms, *anchor_instant),
            _ => panic!("clock is not playing"),
        }
    }

    #[test]
    fn a_poll_repeating_the_pre_seek_value_still_reanchors() {
        let base = Instant::now();
        let mut clock = playing_clock(base, 90_000);

        // Confirm the extrapolated position once, arming the stale baseline.
        clock.on_position_poll_with_sample_age(92_242, Duration::ZERO, None, at(base, 2_242));
        assert_eq!(clock.raw_position_at(at(base, 2_242)), 92_242);

        // A spurious reset (e.g. a track metadata glitch) throws the clock
        // back to the start of the track.
        clock.on_seeked(0, at(base, 3_000));

        // The player's timeline is frozen at the pre-seek value. The poll
        // must be trusted after the seek instead of being swallowed as stale.
        clock.on_position_poll_with_sample_age(92_242, Duration::ZERO, None, at(base, 3_500));
        assert_eq!(clock.raw_position_at(at(base, 3_500)), 92_242);
        assert_eq!(clock.raw_position_at(at(base, 4_000)), 92_742);
    }

    #[test]
    fn stopped_and_paused_positions_are_static() {
        let base = Instant::now();
        let mut clock = PlaybackClock::new();

        assert_eq!(clock.raw_position_at(at(base, 5_000)), 0);

        clock.on_status_changed(PlaybackStatus::Paused, base);
        assert_eq!(clock.raw_position_at(at(base, 5_000)), 0);
        clock.on_seeked(4_000, at(base, 5_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 4_000);

        clock.on_status_changed(PlaybackStatus::Stopped, at(base, 9_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 0);
    }

    #[test]
    fn playing_paused_and_resumed_table() {
        let base = Instant::now();
        let mut clock = PlaybackClock::new();

        clock.on_status_changed(PlaybackStatus::Playing, base);
        assert_eq!(clock.raw_position_at(at(base, 1_500)), 1_500);

        clock.on_status_changed(PlaybackStatus::Paused, at(base, 2_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 2_000);

        clock.on_status_changed(PlaybackStatus::Playing, at(base, 9_000));
        assert_eq!(clock.raw_position_at(at(base, 10_000)), 3_000);

        clock.on_status_changed(PlaybackStatus::Playing, at(base, 10_500));
        assert_eq!(clock.raw_position_at(at(base, 11_000)), 4_000);
    }

    #[test]
    fn all_status_transition_edges_are_deterministic() {
        let base = Instant::now();
        let mut clock = PlaybackClock::new();

        clock.on_status_changed(PlaybackStatus::Paused, base);
        assert_eq!(clock.raw_position_at(at(base, 2_000)), 0);

        clock.on_status_changed(PlaybackStatus::Playing, at(base, 1_000));
        assert_eq!(clock.raw_position_at(at(base, 2_000)), 1_000);

        clock.on_status_changed(PlaybackStatus::Paused, at(base, 2_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 1_000);

        clock.on_status_changed(PlaybackStatus::Stopped, at(base, 3_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 0);

        clock.on_status_changed(PlaybackStatus::Playing, at(base, 4_000));
        assert_eq!(clock.raw_position_at(at(base, 5_000)), 1_000);

        clock.on_status_changed(PlaybackStatus::Stopped, at(base, 5_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 0);

        clock.on_status_changed(PlaybackStatus::Paused, at(base, 6_000));
        assert_eq!(clock.raw_position_at(at(base, 9_000)), 0);
    }

    #[test]
    fn rate_change_reanchors_without_double_counting() {
        let base = Instant::now();
        let mut clock = playing_clock(base, 0);

        assert_eq!(clock.raw_position_at(at(base, 1_000)), 1_000);
        clock.on_rate_changed(2.0, at(base, 1_000));
        assert_eq!(clock.raw_position_at(at(base, 2_000)), 3_000);

        clock.on_rate_changed(0.0, at(base, 2_000));
        assert_eq!(clock.rate(), 1.0);
        assert_eq!(clock.raw_position_at(at(base, 3_000)), 4_000);

        clock.on_rate_changed(8.0, at(base, 3_000));
        assert_eq!(clock.rate(), 8.0);
        clock.on_rate_changed(8.01, at(base, 3_000));
        assert_eq!(clock.rate(), 1.0);

        clock.on_rate_changed(0.05, at(base, 3_000));
        assert_eq!(clock.rate(), 1.0);
        clock.on_rate_changed(f64::NAN, at(base, 3_000));
        assert_eq!(clock.rate(), 1.0);
        clock.on_rate_changed(f64::INFINITY, at(base, 3_000));
        assert_eq!(clock.rate(), 1.0);

        clock.on_status_changed(PlaybackStatus::Paused, at(base, 4_000));
        clock.on_rate_changed(1.5, at(base, 4_500));
        assert_eq!(clock.rate(), 1.5);
        assert_eq!(clock.raw_position_at(at(base, 5_000)), 5_000);
        clock.on_status_changed(PlaybackStatus::Playing, at(base, 5_000));
        assert_eq!(clock.raw_position_at(at(base, 7_000)), 8_000);
    }

    #[test]
    fn seek_updates_playing_and_paused_states() {
        let base = Instant::now();
        let mut clock = playing_clock(base, 0);

        clock.on_seeked(5_000, at(base, 1_000));
        assert_eq!(clock.raw_position_at(at(base, 1_500)), 5_500);
        assert_eq!(anchor_state(&clock).0, 5_000);

        clock.on_status_changed(PlaybackStatus::Paused, at(base, 2_000));
        clock.on_seeked(9_000, at(base, 3_000));
        assert_eq!(clock.raw_position_at(at(base, 4_000)), 9_000);
    }

    #[test]
    fn position_poll_drift_zones_table() {
        let cases = [
            (1_044, 1_000, 1_000),
            (1_045, 1_000, 1_000),
            (1_046, 1_000, 1_023),
            (1_299, 1_000, 1_149),
            (1_300, 1_000, 1_150),
            (1_600, 1_000, 1_300),
            (1_601, 1_000, 1_601),
            (956, 1_000, 1_000),
            (955, 1_000, 1_000),
            (954, 1_000, 977),
            (701, 1_000, 851),
            (700, 1_000, 850),
            (699, 1_000, 699),
        ];

        for (polled_ms, predicted_ms, expected_anchor_ms) in cases {
            let base = Instant::now();
            let mut clock = playing_clock(base, 0);
            clock.on_position_poll(polled_ms, Duration::ZERO, at(base, predicted_ms));

            assert_eq!(
                clock.raw_position_at(at(base, predicted_ms)),
                expected_anchor_ms,
                "polled={polled_ms}"
            );
        }
    }

    #[test]
    fn push_phase_wrap_slews_forward_instead_of_snapping() {
        let base = Instant::now();
        let mut clock = playing_clock(base, 10_000);

        // Live-measured pattern from a player pushing its timeline every
        // ~3.05 s against a 500 ms poll: sample staleness grows ~50 ms per
        // cycle, then a push lands almost fresh and the drift snaps positive
        // by nearly half a second. Each correction applies half the drift, so
        // the wrap converges over a few cycles instead of jumping.
        clock.on_position_poll(14_500, Duration::ZERO, at(base, 4_050));
        assert_eq!(clock.raw_position_at(at(base, 4_050)), 14_275);

        clock.on_position_poll(17_500, Duration::ZERO, at(base, 7_050));
        assert_eq!(clock.raw_position_at(at(base, 7_050)), 17_387);

        clock.on_position_poll(20_500, Duration::ZERO, at(base, 10_100));
        assert_eq!(clock.raw_position_at(at(base, 10_100)), 20_468);

        // Converged: the next cycle sits inside the deadband.
        clock.on_position_poll(23_500, Duration::ZERO, at(base, 13_100));
        assert_eq!(clock.raw_position_at(at(base, 13_100)), 23_468);
    }

    #[test]
    fn position_poll_compensates_half_rtt() {
        let base = Instant::now();
        let mut clock = playing_clock(base, 0);

        // Drift past the slew zone so the compensated sample is trusted fully.
        clock.on_position_poll(1_500, Duration::from_millis(400), at(base, 1_000));
        assert_eq!(clock.raw_position_at(at(base, 1_000)), 1_700);
    }

    #[test]
    fn stale_polls_are_ignored_from_the_first_repeat() {
        let base = Instant::now();
        let mut clock = playing_clock(base, 0);

        clock.on_position_poll(1_046, Duration::ZERO, at(base, 1_000));
        assert_eq!(clock.raw_position_at(at(base, 1_000)), 1_023);

        clock.on_position_poll(1_046, Duration::ZERO, at(base, 1_100));
        assert_eq!(clock.raw_position_at(at(base, 1_100)), 1_123);

        clock.on_position_poll(1_046, Duration::ZERO, at(base, 1_200));
        assert_eq!(clock.raw_position_at(at(base, 1_200)), 1_223);

        clock.on_position_poll(2_000, Duration::ZERO, at(base, 1_300));
        assert_eq!(clock.raw_position_at(at(base, 1_300)), 2_000);
        assert!(matches!(
            clock.state(),
            ClockState::Playing {
                last_polled_ms: Some(2_000),
                stale_poll_count: 0,
                ..
            }
        ));

        clock.on_position_poll(2_000, Duration::ZERO, at(base, 1_400));
        assert_eq!(clock.raw_position_at(at(base, 1_400)), 2_100);

        let mut stepped = playing_clock(base, 178_025);
        stepped.on_position_poll(178_025, Duration::ZERO, at(base, 0));
        stepped.on_position_poll(178_025, Duration::ZERO, at(base, 1_000));
        assert_eq!(stepped.raw_position_at(at(base, 1_000)), 179_025);
        stepped.on_position_poll(178_025, Duration::ZERO, at(base, 2_000));
        assert_eq!(stepped.raw_position_at(at(base, 2_000)), 180_025);
        stepped.on_position_poll(181_055, Duration::ZERO, at(base, 3_000));
        assert_eq!(stepped.raw_position_at(at(base, 3_000)), 181_025);
    }

    #[test]
    fn effective_offsets_follow_standard_lrc_and_delay_signs() {
        let base = Instant::now();
        let clock = playing_clock(base, 0);

        let offsets = EffectiveOffsets {
            intrinsic_ms: 300,
            global_ms: 50,
            player_ms: 20,
            user_ms: 100,
            lookahead_ms: 80,
        };

        assert_eq!(clock.effective_lyric_ms(at(base, 1_000), offsets), 1_210);
        assert_eq!(
            clock.effective_lyric_ms(
                at(base, 1_000),
                EffectiveOffsets {
                    user_ms: -100,
                    ..EffectiveOffsets::default()
                }
            ),
            1_100
        );
        assert_eq!(
            clock.effective_lyric_ms(
                at(base, 1_000),
                EffectiveOffsets {
                    intrinsic_ms: -2_000,
                    ..EffectiveOffsets::default()
                }
            ),
            0
        );
    }

    #[test]
    fn tapped_offset_lands_the_line_start_on_the_lyric_clock() {
        let base = Instant::now();
        let clock = playing_clock(base, 0);

        let offsets = EffectiveOffsets {
            intrinsic_ms: 300,
            global_ms: 50,
            player_ms: 20,
            user_ms: 900,
            lookahead_ms: 80,
        };
        let line_start_ms = 12_000;
        let raw_ms = 11_654;

        let tapped = offset_for_line(raw_ms, offsets, line_start_ms);
        assert_eq!(tapped, 11_654 + 300 - 50 - 20 - 12_000);

        let applied = EffectiveOffsets {
            user_ms: tapped,
            ..offsets
        };
        assert_eq!(
            clock.effective_lyric_ms(at(base, raw_ms), applied),
            line_start_ms + 80
        );
    }

    #[test]
    fn jump_target_lands_on_the_line_with_every_offset_applied() {
        let offsets = EffectiveOffsets {
            intrinsic_ms: 300,
            global_ms: 50,
            player_ms: 20,
            user_ms: -700,
            lookahead_ms: 80,
        };
        let target = position_for_line(offsets, 12_000);
        assert_eq!(target, 12_000 - 300 + 50 + 20 - 700);
        assert_eq!(offsets.apply(target), 12_000 + 80);

        assert_eq!(position_for_line(offsets, 100), 0);
    }

    #[test]
    fn tapped_offset_stays_inside_the_offset_limits() {
        let offsets = EffectiveOffsets::default();
        assert_eq!(
            offset_for_line(200_000, offsets, 0),
            crate::offsets::MAX_OFFSET_MS
        );
        assert_eq!(
            offset_for_line(0, offsets, 200_000),
            crate::offsets::MIN_OFFSET_MS
        );
    }

    #[test]
    fn sample_age_compensates_without_double_rtt() {
        let base = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, base);

        let now = base + Duration::from_millis(1_000);
        clock.on_position_poll_with_sample_age(
            1_000,
            Duration::from_millis(50),
            Some(Duration::from_millis(200)),
            now,
        );

        assert_eq!(clock.raw_position_at(now), 1_100);

        let now2 = now + Duration::from_millis(1_000);
        clock.on_position_poll_with_sample_age(
            2_600,
            Duration::from_millis(100),
            Some(Duration::from_millis(400)),
            now2,
        );
        assert_eq!(clock.raw_position_at(now2), 3_000);
    }
}
