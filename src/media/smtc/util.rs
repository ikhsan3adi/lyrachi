//! Pure mapping helpers for the SMTC backend. Kept free of the `windows`
//! crate so their tests run on every platform.

use std::time::{Duration, Instant, SystemTime};

use crate::core::clock::PlaybackStatus;

/// Ticks between the WinRT epoch (1601-01-01) and the Unix epoch.
const TICKS_BETWEEN_1601_AND_EPOCH: i64 = 11_644_473_600_000_000;

const TICKS_PER_MS: i64 = 10_000;

/// Durations beyond this are treated as bogus metadata, mirroring the MPRIS backend.
const MAX_DURATION_MS: u64 = 3 * 60 * 60 * 1_000;

/// Raw SMTC playback status, mirroring
/// `GlobalSystemMediaTransportControlsSessionPlaybackStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawPlaybackStatus {
    Closed,
    Opened,
    Changing,
    Stopped,
    Playing,
    Paused,
}

impl RawPlaybackStatus {
    // Read by the `debug smtc` dump, which only exists on Windows; off Windows
    // the module still compiles for the unit tests.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Opened => "opened",
            Self::Changing => "changing",
            Self::Stopped => "stopped",
            Self::Playing => "playing",
            Self::Paused => "paused",
        }
    }
}

/// Map a raw SMTC status onto the app-level status. `Changing` yields `None`
/// so callers can hold their previous status instead of flickering.
pub fn map_status(status: RawPlaybackStatus) -> Option<PlaybackStatus> {
    match status {
        RawPlaybackStatus::Playing => Some(PlaybackStatus::Playing),
        RawPlaybackStatus::Paused => Some(PlaybackStatus::Paused),
        RawPlaybackStatus::Changing => None,
        RawPlaybackStatus::Stopped | RawPlaybackStatus::Opened | RawPlaybackStatus::Closed => {
            Some(PlaybackStatus::Stopped)
        }
    }
}

/// Selection rank among concurrent SMTC sessions; lower wins.
pub fn session_rank(status: RawPlaybackStatus) -> u8 {
    match status {
        RawPlaybackStatus::Playing => 0,
        RawPlaybackStatus::Paused => 1,
        RawPlaybackStatus::Closed
        | RawPlaybackStatus::Opened
        | RawPlaybackStatus::Changing
        | RawPlaybackStatus::Stopped => 2,
    }
}

/// Convert 100 ns ticks (the WinRT `TimeSpan`/`DateTime` unit) to whole
/// milliseconds, flooring; negative spans clamp to zero.
pub fn ticks_to_ms(ticks: i64) -> u64 {
    ticks.div_euclid(TICKS_PER_MS).max(0) as u64
}

/// Convert a WinRT `DateTime` (`UniversalTime`, 100 ns ticks since 1601) to a
/// Unix instant. `None` for zero, negative, or overflowing values.
pub fn universal_time_to_system_time(universal_time: i64) -> Option<SystemTime> {
    if universal_time <= 0 {
        return None;
    }
    let unix_ticks = universal_time.checked_sub(TICKS_BETWEEN_1601_AND_EPOCH)?;
    if unix_ticks < 0 {
        return None;
    }
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ticks_to_ms(unix_ticks)))
}

/// Age of a media position sample given its `LastUpdatedTime` (100 ns ticks
/// since 1601). `None` when the timestamp is missing or invalid; future
/// timestamps (clock skew) report an age of zero.
pub fn sample_age(last_updated_time: i64, now: SystemTime) -> Option<Duration> {
    let updated = universal_time_to_system_time(last_updated_time)?;
    Some(now.duration_since(updated).unwrap_or(Duration::ZERO))
}

/// Track duration from the timeline span, capped like the MPRIS backend;
/// `None` when the span is empty or bogus.
pub fn timeline_duration_ms(start_ticks: i64, end_ticks: i64) -> Option<u64> {
    let span = end_ticks.checked_sub(start_ticks)?;
    (span > 0)
        .then(|| ticks_to_ms(span))
        .filter(|duration_ms| *duration_ms <= MAX_DURATION_MS)
}

/// Sanitize a playback rate reported by a player: non-finite or non-positive
/// values fall back to 1.0.
pub fn safe_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}

/// Whether a session looks like the player never reports a timeline: active
/// playback with a zero position and no duration. Browsers only carry a
/// position when the website pushes `mediaSession.setPositionState`, so such
/// sessions offer no usable position at all.
pub fn timeline_is_unreported(
    status: RawPlaybackStatus,
    position_ms: u64,
    duration_ms: Option<u64>,
) -> bool {
    duration_ms.is_none()
        && position_ms == 0
        && matches!(
            status,
            RawPlaybackStatus::Playing | RawPlaybackStatus::Paused
        )
}

/// A SMTC session reduced to what session selection needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCandidate {
    /// Raw AUMID, e.g. `SpotifyAB.SpotifyMusic_zpdnkdrmxy60w!SpotifyMusic`.
    pub id: String,
    pub status: RawPlaybackStatus,
    /// Whether this is the session `GetCurrentSession()` reports.
    pub current: bool,
}

/// Case-insensitive match against the raw AUMID or its short name, so
/// `--player spotify` matches both `Spotify.exe` and the packaged AUMID.
pub fn player_matches(aumid: &str, filter: &str) -> bool {
    aumid.eq_ignore_ascii_case(filter)
        || crate::media::player_short_name(aumid).eq_ignore_ascii_case(filter)
}

fn compare_candidates(left: &SessionCandidate, right: &SessionCandidate) -> std::cmp::Ordering {
    session_rank(left.status)
        .cmp(&session_rank(right.status))
        .then_with(|| usize::from(right.current).cmp(&usize::from(left.current)))
        .then_with(|| left.id.cmp(&right.id))
}

/// Pick the session to follow: Playing over Paused over everything else,
/// preferring the system's current session on ties, then the AUMID. A followed
/// session keeps its place while paused or changing; a playing one takes over.
pub fn select_session<'a>(
    candidates: impl IntoIterator<Item = &'a SessionCandidate>,
    player_filter: Option<&str>,
    followed: Option<&str>,
) -> Option<&'a SessionCandidate> {
    let candidates: Vec<&SessionCandidate> = candidates
        .into_iter()
        .filter(|candidate| {
            player_filter.is_none_or(|filter| player_matches(&candidate.id, filter))
        })
        .collect();
    let best = candidates
        .iter()
        .copied()
        .min_by(|left, right| compare_candidates(left, right))?;
    if best.status == RawPlaybackStatus::Playing {
        return Some(best);
    }
    followed
        .and_then(|id| {
            candidates
                .iter()
                .copied()
                .find(|candidate| candidate.id == id)
        })
        .filter(|candidate| {
            matches!(
                candidate.status,
                RawPlaybackStatus::Paused | RawPlaybackStatus::Changing
            )
        })
        .or(Some(best))
}

/// Pick the session whose AUMID equals `aumid` exactly, ranking duplicates
/// the same way the monitor ranks concurrent sessions.
pub fn select_exact<'a>(
    candidates: impl IntoIterator<Item = &'a SessionCandidate>,
    aumid: &str,
) -> Option<&'a SessionCandidate> {
    candidates
        .into_iter()
        .filter(|candidate| candidate.id == aumid)
        .min_by(|left, right| compare_candidates(left, right))
}

/// A published position accepted as confirmation of a seek may be off by
/// this much.
pub const SEEK_CONFIRM_TOLERANCE_MS: u64 = 1_500;

/// How long a seek waits for the player to publish its new position. Native
/// players push their timeline only every ~3 seconds.
pub const SEEK_PENDING_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Latest position the monitor believes for the followed player.
#[derive(Debug, Clone, PartialEq)]
pub struct LivePosition {
    pub player_id: String,
    pub position_ms: u64,
    pub sampled_at: Instant,
    pub playback: PlaybackStatus,
    pub rate: f64,
}

impl LivePosition {
    pub fn position_at(&self, now: Instant) -> u64 {
        extrapolate_position(
            self.position_ms,
            now.saturating_duration_since(self.sampled_at),
            self.playback,
            self.rate,
        )
    }

    /// Carry the position into the next poll. A repeated sample is an old
    /// publish whose age may include a pause, so it is not used again.
    pub fn next(previous: Option<&Self>, repeated: bool, sample: Self, age: Duration) -> Self {
        let position_ms = match previous {
            Some(previous) if repeated => previous.position_at(sample.sampled_at),
            _ => extrapolate_position(sample.position_ms, age, sample.playback, sample.rate),
        };
        Self {
            position_ms,
            ..sample
        }
    }
}

/// Target for a relative seek, stopping at the song start.
pub fn relative_seek_target(current_ms: u64, delta_ms: i64) -> u64 {
    current_ms.saturating_add_signed(delta_ms)
}

/// Clamp a seek target into the player's advertised range. Zero or absent
/// bounds count as unreported and are ignored; the duration is the fallback
/// upper bound when the player does not report a max seek time.
pub fn clamp_seek_target(
    target_ms: u64,
    min_ms: Option<u64>,
    max_ms: Option<u64>,
    duration_ms: Option<u64>,
) -> u64 {
    let mut target = target_ms;
    if let Some(min) = min_ms.filter(|min| *min > 0) {
        target = target.max(min);
    }
    if let Some(max) = max_ms.filter(|max| *max > 0).or(duration_ms) {
        target = target.min(max);
    }
    target
}

/// A seek sent to the player that is waiting for the published timeline to
/// confirm it.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingSeek {
    pub player_id: String,
    pub target_ms: u64,
    /// The published timeline position when the command was issued. A sample
    /// still showing this value is the old pre-seek publish.
    pub baseline_ms: u64,
    pub requested_at: Instant,
    /// When playback was at `target_ms`; moves when the status changes.
    pub anchored_at: Instant,
    pub playing: bool,
    pub rate: f64,
}

impl PendingSeek {
    /// Follow a pause or resume that happens before the seek is confirmed.
    pub fn set_playing(&mut self, playing: bool, now: Instant) {
        if self.playing != playing {
            self.target_ms = self.expected_position(now);
            self.anchored_at = now;
            self.playing = playing;
        }
    }

    /// Where the player should be at `now` if it accepted the seek.
    pub fn expected_position(&self, now: Instant) -> u64 {
        let status = if self.playing {
            PlaybackStatus::Playing
        } else {
            PlaybackStatus::Paused
        };
        extrapolate_position(
            self.target_ms,
            now.saturating_duration_since(self.anchored_at),
            status,
            self.rate,
        )
    }

    /// Whether the seek has waited past [`SEEK_PENDING_TIMEOUT`] without
    /// confirmation.
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.requested_at) >= SEEK_PENDING_TIMEOUT
    }
}

/// What a published position says about a pending seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekDecision {
    /// Keep showing the expected position; the timeline has not moved yet.
    Wait,
    /// The player published the expected position: clear the pending seek.
    Confirmed,
    /// The player never confirmed in time: drop the pending seek and trust it.
    Expired,
}

/// A repeated pre-seek baseline never confirms a seek; after the timeout the
/// player is trusted again.
pub fn check_pending_seek(pending: &PendingSeek, now: Instant, sample_ms: u64) -> SeekDecision {
    let expected = pending.expected_position(now);
    if sample_ms != pending.baseline_ms && sample_ms.abs_diff(expected) <= SEEK_CONFIRM_TOLERANCE_MS
    {
        return SeekDecision::Confirmed;
    }
    if pending.is_expired(now) {
        return SeekDecision::Expired;
    }
    SeekDecision::Wait
}

/// How to carry out `Space` against a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayPauseAction {
    Toggle,
    Play,
    Pause,
}

/// Choose the play/pause call from the player's advertised flags and its
/// current status. A flag that cannot be read (`None`) counts as allowed.
/// `None` means the player allows none of the usable calls.
pub fn play_pause_action(
    toggle: Option<bool>,
    play: Option<bool>,
    pause: Option<bool>,
    status: PlaybackStatus,
) -> Option<PlayPauseAction> {
    if toggle != Some(false) {
        return Some(PlayPauseAction::Toggle);
    }
    if status == PlaybackStatus::Playing {
        (pause != Some(false)).then_some(PlayPauseAction::Pause)
    } else {
        (play != Some(false)).then_some(PlayPauseAction::Play)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn candidate(id: &str, status: RawPlaybackStatus) -> SessionCandidate {
        SessionCandidate {
            id: id.to_string(),
            status,
            current: false,
        }
    }

    #[test]
    fn maps_statuses_onto_app_levels() {
        assert_eq!(
            map_status(RawPlaybackStatus::Playing),
            Some(PlaybackStatus::Playing)
        );
        assert_eq!(
            map_status(RawPlaybackStatus::Paused),
            Some(PlaybackStatus::Paused)
        );
        assert_eq!(
            map_status(RawPlaybackStatus::Stopped),
            Some(PlaybackStatus::Stopped)
        );
        assert_eq!(
            map_status(RawPlaybackStatus::Opened),
            Some(PlaybackStatus::Stopped)
        );
        assert_eq!(
            map_status(RawPlaybackStatus::Closed),
            Some(PlaybackStatus::Stopped)
        );
        assert_eq!(map_status(RawPlaybackStatus::Changing), None);
    }

    #[test]
    fn ranks_playing_over_paused_over_the_rest() {
        assert!(session_rank(RawPlaybackStatus::Playing) < session_rank(RawPlaybackStatus::Paused));
        assert!(session_rank(RawPlaybackStatus::Paused) < session_rank(RawPlaybackStatus::Stopped));
        assert_eq!(
            session_rank(RawPlaybackStatus::Changing),
            session_rank(RawPlaybackStatus::Closed)
        );
    }

    #[test]
    fn converts_ticks_to_whole_milliseconds() {
        assert_eq!(ticks_to_ms(10_000), 1);
        assert_eq!(ticks_to_ms(9_999), 0);
        assert_eq!(ticks_to_ms(25_000_000), 2_500);
        assert_eq!(ticks_to_ms(-1), 0);
        assert_eq!(ticks_to_ms(-25_000_000), 0);
    }

    #[test]
    fn converts_universal_time_across_the_1601_epoch() {
        let offset_ticks = TICKS_BETWEEN_1601_AND_EPOCH;
        assert_eq!(universal_time_to_system_time(0), None);
        assert_eq!(universal_time_to_system_time(-1), None);
        assert_eq!(universal_time_to_system_time(offset_ticks - 1), None);
        assert_eq!(
            universal_time_to_system_time(offset_ticks),
            Some(SystemTime::UNIX_EPOCH)
        );
        let five_seconds = offset_ticks + 5 * TICKS_PER_MS * 1_000;
        assert_eq!(
            universal_time_to_system_time(five_seconds),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(5))
        );
    }

    #[test]
    fn measures_sample_age_from_last_updated_time() {
        let now = SystemTime::now();
        let unix_ms = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let universal =
            |age_ms: i64| (unix_ms + age_ms) * TICKS_PER_MS + TICKS_BETWEEN_1601_AND_EPOCH;

        assert_eq!(sample_age(0, now), None);
        // `now` carries sub-millisecond precision the fixture loses, so the
        // zero-age case is only exact within a millisecond.
        let fresh = sample_age(universal(0), now).unwrap();
        assert!(fresh < Duration::from_millis(2), "{fresh:?}");

        let age = sample_age(universal(-5_000), now).unwrap();
        assert!(
            age >= Duration::from_secs(5) && age <= Duration::from_secs(6),
            "{age:?}"
        );

        // Future timestamp (clock skew) clamps to zero.
        assert_eq!(sample_age(universal(60_000), now), Some(Duration::ZERO));
    }

    #[test]
    fn derives_duration_from_the_timeline_span() {
        assert_eq!(timeline_duration_ms(0, 2_250_000_000), Some(225_000));
        assert_eq!(timeline_duration_ms(1_000, 1_000), None);
        assert_eq!(timeline_duration_ms(2_000, 1_000), None);
        // Longer than three hours is treated as bogus metadata.
        assert_eq!(
            timeline_duration_ms(0, (4 * 60 * 60 * 1_000) as i64 * TICKS_PER_MS),
            None
        );
    }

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
    fn flags_sessions_whose_timeline_is_never_reported() {
        assert!(timeline_is_unreported(RawPlaybackStatus::Playing, 0, None));
        assert!(timeline_is_unreported(RawPlaybackStatus::Paused, 0, None));
        // A real position or duration means the timeline works.
        assert!(!timeline_is_unreported(
            RawPlaybackStatus::Playing,
            40_000,
            None
        ));
        assert!(!timeline_is_unreported(
            RawPlaybackStatus::Playing,
            0,
            Some(200_000)
        ));
        // Idle sessions legitimately have an empty timeline.
        assert!(!timeline_is_unreported(RawPlaybackStatus::Stopped, 0, None));
    }

    #[test]
    fn selects_the_playing_session() {
        let candidates = [
            candidate("AppA_p1!App", RawPlaybackStatus::Paused),
            candidate("AppB_p2!App", RawPlaybackStatus::Playing),
        ];
        assert_eq!(
            select_session(&candidates, None, None).unwrap().id,
            "AppB_p2!App"
        );
    }

    #[test]
    fn prefers_the_current_session_on_status_ties() {
        let mut paused_a = candidate("AppA_p1!App", RawPlaybackStatus::Paused);
        let mut paused_b = candidate("AppB_p2!App", RawPlaybackStatus::Paused);
        paused_b.current = true;
        let candidates = [paused_a.clone(), paused_b.clone()];
        assert_eq!(
            select_session(&candidates, None, None).unwrap().id,
            paused_b.id
        );

        // An explicit playing session still beats the current paused one.
        paused_a.status = RawPlaybackStatus::Playing;
        let candidates = [paused_a, paused_b];
        assert_eq!(
            select_session(&candidates, None, None).unwrap().id,
            "AppA_p1!App"
        );
    }

    #[test]
    fn breaks_remaining_ties_by_aumid() {
        let candidates = [
            candidate("AppB_p2!App", RawPlaybackStatus::Playing),
            candidate("AppA_p1!App", RawPlaybackStatus::Playing),
        ];
        assert_eq!(
            select_session(&candidates, None, None).unwrap().id,
            "AppA_p1!App"
        );
    }

    #[test]
    fn filters_by_aumid_and_short_name() {
        let candidates = [
            candidate("Spotify.exe", RawPlaybackStatus::Playing),
            candidate(
                "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic",
                RawPlaybackStatus::Paused,
            ),
        ];

        assert_eq!(
            select_session(&candidates, Some("spotify"), None)
                .unwrap()
                .id,
            "Spotify.exe"
        );
        assert_eq!(
            select_session(&candidates, Some("media-player"), None)
                .unwrap()
                .id,
            "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"
        );
        assert_eq!(
            select_session(
                &candidates,
                Some("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
                None,
            )
            .unwrap()
            .id,
            "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"
        );
        assert_eq!(select_session(&candidates, Some("vlc"), None), None);
    }

    #[test]
    fn keeps_the_followed_paused_session_over_another_one() {
        let mut paused_a = candidate("AppA_p1!App", RawPlaybackStatus::Paused);
        let mut paused_b = candidate("AppB_p2!App", RawPlaybackStatus::Paused);
        paused_b.current = true;
        let candidates = [paused_a.clone(), paused_b];
        // Without a followed player the system's current session wins.
        assert_eq!(
            select_session(&candidates, None, None).unwrap().id,
            "AppB_p2!App"
        );
        // Following a paused player keeps it even when another paused one is
        // the system's current session.
        assert_eq!(
            select_session(&candidates, None, Some(&paused_a.id))
                .unwrap()
                .id,
            paused_a.id
        );

        // A session that is actually playing still takes over.
        paused_a.status = RawPlaybackStatus::Changing;
        let candidates = [
            paused_a,
            candidate("AppC_p3!App", RawPlaybackStatus::Playing),
        ];
        assert_eq!(
            select_session(&candidates, None, Some("AppA_p1!App"))
                .unwrap()
                .id,
            "AppC_p3!App"
        );
    }

    #[test]
    fn a_followed_changing_session_keeps_its_place_over_paused_ones() {
        let changing_a = candidate("AppA_p1!App", RawPlaybackStatus::Changing);
        let paused_b = candidate("AppB_p2!App", RawPlaybackStatus::Paused);
        let candidates = [changing_a.clone(), paused_b];
        assert_eq!(
            select_session(&candidates, None, Some(&changing_a.id))
                .unwrap()
                .id,
            changing_a.id
        );
        // Without being followed, a changing session ranks like a stopped one.
        assert_eq!(
            select_session(&candidates, None, None).unwrap().id,
            "AppB_p2!App"
        );
    }

    #[test]
    fn a_followed_stopped_session_yields_to_a_paused_one() {
        let stopped_a = candidate("AppA_p1!App", RawPlaybackStatus::Stopped);
        let paused_b = candidate("AppB_p2!App", RawPlaybackStatus::Paused);
        let candidates = [stopped_a.clone(), paused_b];
        assert_eq!(
            select_session(&candidates, None, Some(&stopped_a.id))
                .unwrap()
                .id,
            "AppB_p2!App"
        );
    }

    #[test]
    fn selects_only_the_exact_aumid_and_ranks_duplicates() {
        let playing = candidate("AppA_p1!App", RawPlaybackStatus::Playing);
        let paused = candidate("AppA_p1!App", RawPlaybackStatus::Paused);
        let other = candidate("AppB_p2!App", RawPlaybackStatus::Playing);
        let candidates = [paused, playing.clone(), other.clone()];
        assert_eq!(select_exact(&candidates, "AppA_p1!App").unwrap(), &playing);
        assert_eq!(select_exact(&candidates, "AppB_p2!App").unwrap(), &other);
        assert_eq!(select_exact(&candidates, "AppA_p1!app"), None);
        assert_eq!(select_exact(&candidates, "spotify"), None);
    }

    #[test]
    fn play_pause_prefers_toggle_and_falls_back_to_the_status() {
        let playing = PlaybackStatus::Playing;
        let paused = PlaybackStatus::Paused;
        assert_eq!(
            play_pause_action(Some(true), Some(false), Some(false), playing),
            Some(PlayPauseAction::Toggle)
        );
        // An unreadable toggle flag counts as allowed.
        assert_eq!(
            play_pause_action(None, Some(false), Some(false), paused),
            Some(PlayPauseAction::Toggle)
        );
        // A disabled toggle falls back to Play or Pause from the status.
        assert_eq!(
            play_pause_action(Some(false), Some(true), Some(true), playing),
            Some(PlayPauseAction::Pause)
        );
        assert_eq!(
            play_pause_action(Some(false), Some(true), Some(true), paused),
            Some(PlayPauseAction::Play)
        );
        assert_eq!(
            play_pause_action(Some(false), Some(true), Some(true), PlaybackStatus::Stopped),
            Some(PlayPauseAction::Play)
        );
        // The matching fallback flag is disabled too: nothing is allowed.
        assert_eq!(
            play_pause_action(Some(false), Some(true), Some(false), playing),
            None
        );
        assert_eq!(
            play_pause_action(Some(false), Some(false), Some(true), paused),
            None
        );
        assert_eq!(
            play_pause_action(Some(false), None, None, paused),
            Some(PlayPauseAction::Play)
        );
        assert_eq!(
            play_pause_action(Some(false), None, None, playing),
            Some(PlayPauseAction::Pause)
        );
    }

    fn pending(target_ms: u64, baseline_ms: u64, at: Instant, playing: bool) -> PendingSeek {
        PendingSeek {
            player_id: "player".to_string(),
            target_ms,
            baseline_ms,
            requested_at: at,
            anchored_at: at,
            playing,
            rate: 1.0,
        }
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

    fn live(position_ms: u64, at: Instant, playback: PlaybackStatus) -> LivePosition {
        LivePosition {
            player_id: "player".to_string(),
            position_ms,
            sampled_at: at,
            playback,
            rate: 1.0,
        }
    }

    #[test]
    fn a_pause_does_not_count_as_playing_time() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let step = |previous: Option<&LivePosition>, ms, playback| {
            let repeated = previous.is_some();
            LivePosition::next(
                previous,
                repeated,
                live(45_000, at(ms), playback),
                Duration::from_millis(ms),
            )
        };

        let playing = step(None, 0, PlaybackStatus::Playing);
        let paused = step(Some(&playing), 1_000, PlaybackStatus::Paused);
        let still_paused = step(Some(&paused), 300_000, PlaybackStatus::Paused);
        let resumed = step(Some(&still_paused), 301_000, PlaybackStatus::Playing);

        assert_eq!(resumed.position_at(at(303_000)), 48_000);
    }

    #[test]
    fn a_first_sample_counts_its_own_age() {
        let base = Instant::now();
        let age = Duration::from_secs(90);

        let playing = live(1_000, base, PlaybackStatus::Playing);
        assert_eq!(
            LivePosition::next(None, true, playing, age).position_ms,
            91_000
        );
        let paused = live(1_000, base, PlaybackStatus::Paused);
        assert_eq!(
            LivePosition::next(None, true, paused, age).position_ms,
            1_000
        );
    }

    #[test]
    fn a_pending_seek_follows_a_pause_and_a_resume() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);

        let mut seek = pending(60_000, 10_000, base, false);
        seek.set_playing(true, at(2_000));
        assert_eq!(seek.expected_position(at(5_000)), 63_000);
        seek.set_playing(false, at(4_000));
        assert_eq!(seek.expected_position(at(4_500)), 62_000);
        assert!(seek.is_expired(at(5_000)), "the timeout keeps its start");
    }

    #[test]
    fn a_relative_seek_stops_at_the_song_start() {
        assert_eq!(relative_seek_target(10_000, 5_000), 15_000);
        assert_eq!(relative_seek_target(10_000, -5_000), 5_000);
        assert_eq!(relative_seek_target(3_000, -5_000), 0);
        assert_eq!(relative_seek_target(u64::MAX, 5_000), u64::MAX);
    }

    #[test]
    fn clamps_the_target_to_the_advertised_seek_range() {
        assert_eq!(
            clamp_seek_target(250_000, Some(0), Some(200_000), Some(210_000)),
            200_000
        );
        assert_eq!(
            clamp_seek_target(1_000, Some(5_000), Some(200_000), Some(210_000)),
            5_000
        );
        // Unreported (zero) max seeks fall back to the track duration.
        assert_eq!(
            clamp_seek_target(250_000, Some(0), Some(0), Some(180_000)),
            180_000
        );
        // No upper bound at all leaves the target alone.
        assert_eq!(clamp_seek_target(250_000, None, None, None), 250_000);
        assert_eq!(clamp_seek_target(15_000, Some(0), Some(0), None), 15_000);
    }

    #[test]
    fn a_pending_seek_confirms_only_on_a_fresh_sample_near_the_target() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let seek = pending(15_000, 10_000, base, true);

        // The old frozen sample repeats: skip it until the push arrives.
        assert_eq!(
            check_pending_seek(&seek, at(500), 10_000),
            SeekDecision::Wait
        );
        // A fresh push near where playback should be confirms the seek.
        assert_eq!(
            check_pending_seek(&seek, at(500), 15_600),
            SeekDecision::Confirmed
        );
        // A fresh push far from the expected position is not confirmation.
        assert_eq!(
            check_pending_seek(&seek, at(500), 30_000),
            SeekDecision::Wait
        );
        // After the timeout the player is trusted again.
        assert_eq!(
            check_pending_seek(&seek, at(5_000), 10_000),
            SeekDecision::Expired
        );

        // A repeated baseline never confirms, even when the target is close
        // enough for the old sample to fall inside the tolerance.
        let nearby = pending(11_000, 10_000, base, true);
        assert_eq!(
            check_pending_seek(&nearby, at(100), 10_000),
            SeekDecision::Wait
        );

        // A paused seek expects the target frozen.
        let paused = pending(15_000, 10_000, base, false);
        assert_eq!(
            check_pending_seek(&paused, at(4_000), 15_200),
            SeekDecision::Confirmed
        );
        assert_eq!(paused.expected_position(at(4_000)), 15_000);
    }
}
