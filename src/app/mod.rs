use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, EventStream};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, debug_span, warn};

use crate::{
    cache::CacheHandle,
    config::RuntimeConfig,
    core::clock::{
        ClockState, EffectiveOffsets, PlaybackClock, PlaybackStatus, offset_for_line,
        position_for_line,
    },
    core::model::CanonicalTrackKey,
    media::{
        MediaAvailability, MediaEvent, PlayerCommand, PlayerSnapshot, TrackMeta, backend,
        player_short_name,
    },
    offsets::{DebouncedOffsetWriter, OffsetStore},
    prefs::{self, UiPrefs},
    providers::engine::EngineUpdate,
    providers::{
        CandidateSummary, ProviderAnswer, ProviderError, ProviderResolver, Tier, TrackQuery,
    },
    style::{
        DEFAULT_STYLE_NAME, HighlightMode,
        color::{ColorCapability, detect_process_color_capability},
        loader::load_style_name_or_default,
    },
    ui::{
        BannerSeverity, CandidateMenuItem, ContextMenuAction, ContextMenuView, DisplayMode,
        UiModal, UiState,
        effects::UiEffects,
        render::{self, RenderCache},
    },
};

pub mod control;
pub mod event;
pub mod keys;
pub mod pipe;
pub mod resolve;
pub mod status;

use control::ControlRequest;
use event::AppEvent;
use keys::{KeyAction, KeyScope, resolve_key, search_input_char};
use resolve::{ResolveCoordinator, TrackPlan, resolve_with_updates};

const SEEK_STEP_MS: i64 = 5_000;
const DEFAULT_PINNED_STYLE: &str = "builtin:default";

#[derive(Clone, Copy)]
pub struct Resolution<'a> {
    pub resolver: Option<&'a Arc<ProviderResolver>>,
    pub cache: Option<&'a CacheHandle>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnimationStatus {
    pub effects_active: bool,
    pub wipe_active: bool,
    pub countdown_active: bool,
    pub cylinder_active: bool,
    pub canvas3d_active: bool,
}

impl AnimationStatus {
    pub fn needs_frame_tick(self) -> bool {
        self.effects_active
            || self.wipe_active
            || self.countdown_active
            || self.cylinder_active
            || self.canvas3d_active
    }
}

pub struct AppRuntime {
    pub animation: AnimationStatus,
    pub render_cache: RenderCache,
    pub effects: UiEffects,
    pub base_style_name: String,
    pub styles_dir: Option<PathBuf>,
    pub color_capability: ColorCapability,
    pub bg_blend_hint: Option<(u8, u8, u8)>,
    pub watcher: Option<notify::RecommendedWatcher>,
    menu_cancel: Option<CancellationToken>,
    menu_request_id: u64,
    preference_revision: u64,
    candidates: Vec<CandidateSummary>,
    candidate_track_key: Option<CanonicalTrackKey>,
}

impl std::fmt::Debug for AppRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppRuntime")
            .field("animation", &self.animation)
            .field("base_style_name", &self.base_style_name)
            .field("styles_dir", &self.styles_dir)
            .field("color_capability", &self.color_capability)
            .field("bg_blend_hint", &self.bg_blend_hint)
            .finish()
    }
}

impl Default for AppRuntime {
    fn default() -> Self {
        Self {
            animation: AnimationStatus::default(),
            render_cache: RenderCache::default(),
            effects: UiEffects::default(),
            base_style_name: DEFAULT_STYLE_NAME.to_string(),
            styles_dir: None,
            color_capability: ColorCapability::TrueColor,
            bg_blend_hint: None,
            watcher: None,
            menu_cancel: None,
            menu_request_id: 0,
            preference_revision: 0,
            candidates: Vec::new(),
            candidate_track_key: None,
        }
    }
}

impl AppRuntime {
    pub fn cancel_menu_requests(&mut self) {
        if let Some(token) = self.menu_cancel.take() {
            token.cancel();
        }
        self.menu_request_id = self.menu_request_id.wrapping_add(1);
        self.candidates.clear();
        self.candidate_track_key = None;
    }

    pub fn bump_preference_revision(&mut self) -> u64 {
        self.preference_revision = self.preference_revision.wrapping_add(1);
        self.preference_revision
    }

    fn next_menu_token(&mut self) -> (u64, CancellationToken) {
        if let Some(token) = self.menu_cancel.take() {
            token.cancel();
        }
        self.menu_request_id = self.menu_request_id.wrapping_add(1);
        let token = CancellationToken::new();
        self.menu_cancel = Some(token.clone());
        (self.menu_request_id, token)
    }
}

#[derive(Debug)]
enum MenuCommand {
    StartSearch {
        track_key: CanonicalTrackKey,
        query: TrackQuery,
    },
    HydrateCandidate {
        key: CanonicalTrackKey,
        summary: Box<CandidateSummary>,
    },
    ClearPinAndRefetch(TrackPlan),
    SetPinnedStyle {
        key: CanonicalTrackKey,
        style: Option<String>,
    },
    CancelMenu,
}

#[derive(Debug, Default)]
struct InputOutcome {
    quit: bool,
    refetch: Option<TrackPlan>,
    menu: Option<MenuCommand>,
    offset_ms: Option<i64>,
    control: Option<PlayerCommand>,
}

impl InputOutcome {
    fn quit() -> Self {
        Self {
            quit: true,
            ..Self::default()
        }
    }

    fn refetch(plan: TrackPlan) -> Self {
        Self {
            refetch: Some(plan),
            ..Self::default()
        }
    }

    fn menu(command: MenuCommand) -> Self {
        Self {
            menu: Some(command),
            ..Self::default()
        }
    }

    fn control(command: PlayerCommand) -> Self {
        Self {
            control: Some(command),
            ..Self::default()
        }
    }

    fn offset(offset_ms: i64) -> Self {
        Self {
            offset_ms: Some(offset_ms),
            ..Self::default()
        }
    }
}

pub async fn run(
    terminal: &mut DefaultTerminal,
    config: RuntimeConfig,
    warnings: Vec<String>,
    offsets_file: PathBuf,
    config_file: PathBuf,
    cache: Option<CacheHandle>,
) -> color_eyre::Result<()> {
    let resolver = match ProviderResolver::with_config(
        config.local_dirs.clone(),
        config.provider_order.clone(),
        config.network,
    ) {
        Ok(resolver) => Some(Arc::new(resolver)),
        Err(error) => {
            warn!(%error, "lyrics providers unavailable");
            None
        }
    };
    let mut state = UiState::new();
    state.global_offset_ms = config.global_offset_ms;
    state.lookahead_ms = config.lookahead_ms;
    state.offline = !config.network;
    state.config_warning = warnings.first().cloned();
    state.configure_layout(config.fullscreen, config.show_header, config.status_bar);
    state.set_header_override(config.show_header_override);
    state.set_ambiguous_width(config.ambiguous_width);
    state.set_terminal_unicode(config.unicode.is_full());
    state.display_mode = config.display_mode;
    state.set_cylinder_annotations(config.cylinder_annotations);
    state.set_cylinder_speed_mode(config.cylinder_speed_mode);
    state.set_cylinder_entry_lead_ms(config.cylinder_entry_lead_ms);
    state.set_canvas3d_flip(config.canvas3d_flip);
    state.set_canvas3d_speed_pct(config.canvas3d_speed_pct);
    state.set_canvas3d_tilt_deg(config.canvas3d_tilt_deg);
    state.set_canvas3d_spawn_y_pct(config.canvas3d_spawn_y_pct);
    state.set_canvas3d_zoom_pct(config.canvas3d_zoom_pct);
    state.cylinder_speed_pct = config.cylinder_speed_pct;
    state.word_highlight = config.word_highlight;
    state.annotation_filter = config.annotation_filter;
    state.fps_active = config.fps_active;
    refresh_hidden_status_banner(&mut state, Instant::now());
    let mut clock = PlaybackClock::new();
    let mut runtime = AppRuntime {
        base_style_name: config.style.clone(),
        styles_dir: config_file.parent().map(|dir| dir.join("styles")),
        color_capability: detect_process_color_capability(config.color_mode),
        bg_blend_hint: config.bg_blend_hint,
        ..AppRuntime::default()
    };
    if let Ok(size) = terminal.size() {
        state.resize(size.width, size.height);
    }
    apply_active_style(&mut state, &runtime);
    let mut coordinator = ResolveCoordinator::with_cache_capacity(config.l1_entries);
    let mut events = EventStream::new();
    let (media_tx, mut media_rx) = mpsc::channel(256);
    let (app_tx, mut app_rx) = mpsc::channel(64);
    let (watcher, watcher_task) =
        match spawn_style_watcher(runtime.styles_dir.as_deref(), app_tx.clone()) {
            Ok(pair) => pair,
            Err(message) => {
                state.show_banner_as(message, BannerSeverity::Error, Instant::now());
                (None, None)
            }
        };
    runtime.watcher = watcher;
    let cancel = CancellationToken::new();
    let player_filter = config.player_filter.clone();
    let monitor_cancel = cancel.clone();
    let monitor_tx = media_tx.clone();
    let media_backend = backend::default_backend(&config.media);
    let (control_tx, control_rx) = mpsc::channel(control::QUEUE_CAPACITY);
    let control_task = tokio::spawn(control::run(
        media_backend.clone(),
        control_rx,
        app_tx.clone(),
    ));
    let monitor = match media_backend
        .start_monitor(player_filter, monitor_tx, monitor_cancel)
        .await
    {
        Ok(handle) => Some(handle),
        Err(error) => {
            warn!(%error, "media backend unavailable");
            state.media_availability = error.availability();
            None
        }
    };
    drop(media_tx);
    let mut offsets = DebouncedOffsetWriter::new(OffsetStore::load(&offsets_file));

    let loop_result: color_eyre::Result<()> = async {
        loop {
            let now = Instant::now();
            if let Err(error) = offsets.poll(now) {
                warn!(%error, "failed to persist lyric offset");
            }

            draw_frame_with_effects(
                terminal,
                &mut state,
                &mut runtime.render_cache,
                &mut runtime.effects,
                &clock,
            )?;

            runtime.animation.effects_active = runtime.effects.is_running();
            runtime.animation.wipe_active = is_wipe_active(&state, &clock, now);
            runtime.animation.countdown_active = is_countdown_active(&state, &clock, now);
            runtime.animation.cylinder_active = is_cylinder_active(&state, &clock);
            runtime.animation.canvas3d_active = is_canvas3d_active(&state, &clock);
            let wait = next_wait(&state, &clock, now, runtime.animation);
            let wait = offsets
                .time_until_flush(now)
                .map_or(wait, |flush_wait| wait.min(flush_wait));
            let wait = state
                .time_until_banner_expiry(now)
                .map_or(wait, |banner_wait| wait.min(banner_wait));

            tokio::select! {
                event = events.next() => {
                    let Some(event) = event else {
                        break;
                    };
                    let event = event?;
                    if let Event::Resize(width, height) = event {
                        let width_changed = width != state.viewport_width;
                        state.resize(width, height);
                        if width_changed {
                            apply_active_style(&mut state, &runtime);
                        }
                    }
                    let input_now = Instant::now();
                    let outcome = handle_input_with_runtime(
                        &mut state,
                        Some(&mut runtime),
                        &mut coordinator,
                        &mut offsets,
                        InputContext {
                            config_file: Some(&config_file),
                            clock: Some(&clock),
                        },
                        input_now,
                        event,
                    );

                    if outcome.quit {
                        break;
                    }
                    let resolution = Resolution {
                        resolver: resolver.as_ref(),
                        cache: cache.as_ref(),
                    };
                    if let Some(plan) = outcome.refetch {
                        apply_plan_with_pin(
                            plan,
                            &mut state,
                            &app_tx,
                            resolution,
                            false,
                            runtime.preference_revision,
                        );
                    }
                    if let Some(command) = outcome.menu {
                        apply_menu_command(
                            command,
                            &mut state,
                            &mut runtime,
                            &app_tx,
                            resolution,
                        );
                    }
                    if let Some(offset_ms) = outcome.offset_ms {
                        state.user_offset_ms = offset_ms;
                        record_offset(&state, &mut coordinator, &mut offsets);
                    }
                    if let Some(command) = outcome.control
                        && let Some(player) = state.active_player.clone()
                    {
                        let _ = control_tx.try_send(ControlRequest {
                            player,
                            epoch: coordinator.epoch(),
                            command,
                        });
                    }
                }
                Some(event) = media_rx.recv() => {
                    if let MediaEvent::TrackChanged(meta) = &event {
                        let key = TrackQuery::from_meta(meta, 0).canonical;
                        let stored_offset = offsets.offset_for(&key);
                        coordinator.seed_user_offset(key, stored_offset);
                    }
                    handle_media_with_runtime(
                        event,
                        &mut state,
                        &mut runtime,
                        &mut clock,
                        &mut coordinator,
                        &app_tx,
                        Resolution {
                            resolver: resolver.as_ref(),
                            cache: cache.as_ref(),
                        },
                        Instant::now(),
                    );
                }
                Some(event) = app_rx.recv() => {
                    handle_app_event(
                        event,
                        &mut state,
                        &mut runtime,
                        &mut coordinator,
                        &mut clock,
                        cache.as_ref(),
                    );
                }
                _ = tokio::time::sleep(wait) => {}
            }
        }

        Ok(())
    }
    .await;

    runtime.cancel_menu_requests();
    coordinator.cancel_active();
    cancel.cancel();
    control_task.abort();
    if let Some(task) = watcher_task {
        task.abort();
    }
    if let Some(monitor) = monitor {
        monitor.abort();
        let _ = monitor.await;
    }
    if let Some(cache) = cache
        && let Err(error) = cache.shutdown().await
    {
        warn!(%error, "failed to shut down lyric cache");
    }

    let flush_result = offsets.flush();
    loop_result?;
    if let Err(error) = flush_result {
        warn!(%error, "failed to persist lyric offset on exit");
    }

    Ok(())
}

pub async fn run_dump_events(
    media: &crate::media::MediaConfig,
    player_filter: Option<String>,
) -> color_eyre::Result<()> {
    let (tx, mut rx) = mpsc::channel(256);
    let cancel = CancellationToken::new();
    let monitor_cancel = cancel.clone();
    let mut monitor = backend::start_monitor(media, player_filter, tx, monitor_cancel).await?;
    // Monotonic per-line stamps let a capture be analyzed for poll drift:
    // position delta versus elapsed time between fresh timeline pushes.
    let started = Instant::now();
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = &mut ctrl_c => {
                cancel.cancel();
                break;
            }
            event = rx.recv() => {
                match event {
                    Some(event) => {
                        println!("[{:>8.3}] {event:?}", started.elapsed().as_secs_f64());
                        let _ = std::io::stdout().flush();
                    }
                    None => break,
                }
            }
            result = &mut monitor => {
                match result {
                    Ok(()) => {}
                    Err(error) => eprintln!("lyrachi: media monitor task failed: {error}"),
                }
                break;
            }
        }
    }

    cancel.cancel();
    monitor.abort();
    Ok(())
}

/// `lyrachi debug smtc`: dump every live SMTC session for debugging and for
/// collecting verified AUMIDs.
#[cfg(target_os = "windows")]
pub async fn run_debug_smtc() -> color_eyre::Result<()> {
    let sessions = crate::media::smtc::dump_sessions().await?;
    if sessions.is_empty() {
        println!("no SMTC session");
        return Ok(());
    }
    for session in sessions {
        println!("{}", session.aumid);
        println!("  status:       {}", session.status);
        match &session.title {
            Some(title) => println!("  title:        {title}"),
            None => println!("  title:        -"),
        }
        match session.position_ms {
            Some(position_ms) => println!("  position:     {position_ms} ms"),
            None => println!("  position:     -"),
        }
        match session.end_ms {
            Some(end_ms) => println!("  end:          {end_ms} ms"),
            None => println!("  end:          -"),
        }
        match session.last_updated_age {
            Some(age) => println!("  last update:  {:.1}s ago", age.as_secs_f64()),
            None => println!("  last update:  -"),
        }
        if !session.timeline_reported {
            println!("  timeline:     not reported by this player");
        }
        let controls = &session.controls;
        println!(
            "  controls:     play={} pause={} toggle={} next={} previous={} position={}",
            flag_label(controls.play),
            flag_label(controls.pause),
            flag_label(controls.toggle),
            flag_label(controls.next),
            flag_label(controls.previous),
            flag_label(controls.position),
        );
        println!(
            "  seek range:   {} .. {}",
            opt_ms(session.min_seek_ms),
            opt_ms(session.max_seek_ms),
        );
        println!();
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn flag_label(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

#[cfg(target_os = "windows")]
fn opt_ms(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_string(), |ms| format!("{ms} ms"))
}

/// `lyrachi debug smtc` on platforms without SMTC.
#[cfg(not(target_os = "windows"))]
pub async fn run_debug_smtc() -> color_eyre::Result<()> {
    Err(color_eyre::eyre::eyre!("smtc is only available on Windows"))
}

/// `lyrachi debug applescript`: dump what pgrep saw, the exact script, the
/// raw rows, and the parsed result with the unit heuristic applied.
#[cfg(target_os = "macos")]
pub async fn run_debug_applescript() -> color_eyre::Result<()> {
    use crate::media::macos::parse::{self, RowState};

    let dump = tokio::task::spawn_blocking(crate::media::macos::backend::debug_dump).await?;
    println!(
        "detected players: {}",
        if dump.detected.is_empty() {
            "none".to_string()
        } else {
            dump.detected
                .iter()
                .map(|player| player.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    if let Some(failure) = &dump.failure {
        println!("failure: {failure}");
    }
    println!("poll elapsed: {:.1?}", dump.elapsed);
    if let Some(script) = &dump.script {
        println!("\nscript:\n{script}");
    }
    if let Some(raw) = &dump.raw_stdout {
        println!("raw rows (field separator shown as |):");
        for line in raw.split(parse::ROW_SEP) {
            if !line.is_empty() {
                println!("  {}", line.replace(parse::FIELD_SEP, "|"));
            }
        }
    }
    if let Some(stderr) = &dump.stderr {
        if !stderr.is_empty() {
            println!("\nstderr:\n{stderr}");
        }
    }
    if !dump.rows.is_empty() {
        println!("\nparsed (unit heuristic applied):");
        for row in &dump.rows {
            let (position_ms, duration_ms) = row.normalized();
            let state = match row.state {
                RowState::Playing => "playing".to_string(),
                RowState::Paused => "paused".to_string(),
                RowState::Stopped => "stopped".to_string(),
                RowState::Error(code) => format!("error ({code})"),
            };
            println!(
                "  {}: state={state} position_raw={:?} duration_raw={:?} duration_time={:?} -> position={position_ms} ms duration={duration_ms:?} ms",
                row.player.as_str(),
                row.position_raw,
                row.duration_raw,
                row.duration_time,
            );
        }
    }
    println!(
        "\nunit assumptions: Music reads seconds (duration also via the time string); \
         Spotify uses a heuristic (raw duration over 3600, or position beyond the \
         duration-as-seconds, means milliseconds). Verify against this dump on real hardware."
    );
    Ok(())
}

/// `lyrachi debug applescript` on platforms without AppleScript.
#[cfg(not(target_os = "macos"))]
pub async fn run_debug_applescript() -> color_eyre::Result<()> {
    Err(color_eyre::eyre::eyre!(
        "applescript is only available on macOS"
    ))
}

/// `lyrachi debug mediaremote`: dump the `get` payload and a few raw stream
/// frames so fixtures and unit assumptions can be checked on real hardware.
#[cfg(target_os = "macos")]
pub async fn run_debug_mediaremote() -> color_eyre::Result<()> {
    use crate::media::mediaremote::parse;

    let dump = tokio::task::spawn_blocking(crate::media::mediaremote::backend::debug_dump).await?;
    match &dump.binary {
        Some(binary) => println!("binary: {}", binary.display()),
        None => println!("binary: media-control not found in PATH"),
    }
    if let Some(error) = &dump.get_error {
        println!("get error: {error}");
    }
    if let Some(get) = &dump.get {
        println!("get: {get}");
        match serde_json::from_str::<Option<parse::Payload>>(get) {
            Ok(Some(payload)) => match parse::poll_from_payload(&payload) {
                Some(poll) => println!(
                    "parsed: {} {:?} position={} ms duration={:?} ms sample_age={:?}",
                    poll.player.id,
                    poll.playback,
                    poll.position_ms,
                    poll.track.duration_ms,
                    poll.sample_age
                ),
                None => println!("parsed: no player (payload has no bundle id or title)"),
            },
            Ok(None) => println!("parsed: no player (null payload)"),
            Err(error) => println!("parsed: invalid JSON ({error})"),
        }
    }
    if dump.frames.is_empty() {
        println!("stream: no frames captured");
    } else {
        println!("stream frames:");
        for frame in &dump.frames {
            println!("  {frame}");
        }
    }
    Ok(())
}

/// `lyrachi debug mediaremote` on platforms without MediaRemote.
#[cfg(not(target_os = "macos"))]
pub async fn run_debug_mediaremote() -> color_eyre::Result<()> {
    Err(color_eyre::eyre::eyre!(
        "mediaremote is only available on macOS"
    ))
}

pub fn draw_frame<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut UiState,
    clock: &PlaybackClock,
) -> Result<(), B::Error> {
    let mut cache = RenderCache::default();
    draw_frame_with_cache(terminal, state, &mut cache, clock)
}

pub fn draw_frame_with_cache<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut UiState,
    render_cache: &mut RenderCache,
    clock: &PlaybackClock,
) -> Result<(), B::Error> {
    draw_frame_internal(terminal, state, render_cache, None, clock)
}

pub fn draw_frame_with_effects<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut UiState,
    render_cache: &mut RenderCache,
    effects: &mut UiEffects,
    clock: &PlaybackClock,
) -> Result<(), B::Error> {
    draw_frame_internal(terminal, state, render_cache, Some(effects), clock)
}

fn draw_frame_internal<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut UiState,
    render_cache: &mut RenderCache,
    effects: Option<&mut UiEffects>,
    clock: &PlaybackClock,
) -> Result<(), B::Error> {
    let draw_started = Instant::now();
    let span = debug_span!(
        "terminal_draw",
        width = state.viewport_width,
        height = state.viewport_height,
        elapsed_us = tracing::field::Empty,
    );
    let _enter = span.enter();

    terminal.draw(|frame| {
        let area = frame.area();
        let now = Instant::now();
        state.expire_banner(now);
        if !state.is_modal_open() {
            state.expire_status_bar(now);
        }
        state.resize(area.width, area.height);
        let effective_ms = clock.effective_lyric_ms(now, effective_offsets(state));
        state.last_effective_ms = effective_ms;
        state.last_raw_ms = clock.raw_position_at(now);
        match effects {
            Some(effects) => {
                render::render_with_cache_and_effects(
                    frame,
                    state,
                    render_cache,
                    effects,
                    effective_ms,
                );
            }
            None => render::render_with_cache(frame, state, render_cache, effective_ms),
        }
    })?;

    let elapsed_us = u64::try_from(draw_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    span.record("elapsed_us", elapsed_us);
    debug!(
        elapsed_us,
        width = state.viewport_width,
        height = state.viewport_height,
        "terminal frame drawn"
    );

    Ok(())
}

fn apply_plan(
    plan: TrackPlan,
    state: &mut UiState,
    app_tx: &mpsc::Sender<AppEvent>,
    resolution: Resolution<'_>,
) {
    apply_plan_with_pin(plan, state, app_tx, resolution, false, 0);
}

fn apply_plan_with_pin(
    plan: TrackPlan,
    state: &mut UiState,
    app_tx: &mpsc::Sender<AppEvent>,
    resolution: Resolution<'_>,
    clear_pinned: bool,
    preference_revision: u64,
) {
    match plan {
        TrackPlan::Unusable { user_offset_ms, .. } => {
            state.user_offset_ms = user_offset_ms;
            state.refetching = false;
            state.set_not_found();
        }
        TrackPlan::Cached {
            epoch,
            user_offset_ms,
            answer,
        } => {
            state.user_offset_ms = user_offset_ms;
            state.refetching = false;
            if let Some(meta) = state.track.as_ref()
                && let Some(cache) = resolution.cache
            {
                let key = TrackQuery::from_meta(meta, user_offset_ms).canonical;
                spawn_load_track_preference(cache, app_tx, epoch, preference_revision, key);
            }
            state.set_lyrics(answer.track);
        }
        TrackPlan::Fetch {
            epoch: request_epoch,
            user_offset_ms,
            query,
            cancel: request_cancel,
            bypass_cache,
        } => {
            state.user_offset_ms = user_offset_ms;
            if !clear_pinned && let Some(cache) = resolution.cache {
                spawn_load_track_preference(
                    cache,
                    app_tx,
                    request_epoch,
                    preference_revision,
                    query.canonical.clone(),
                );
            }
            start_fetch(
                state,
                app_tx,
                resolution,
                request_epoch,
                query,
                request_cancel,
                bypass_cache,
                clear_pinned,
            );
        }
    }
}

fn spawn_load_track_preference(
    cache: &CacheHandle,
    app_tx: &mpsc::Sender<AppEvent>,
    epoch: u64,
    preference_revision: u64,
    key: CanonicalTrackKey,
) {
    let cache = cache.clone();
    let app_tx = app_tx.clone();
    tokio::spawn(async move {
        let Ok(Some(pref)) = cache.get_track_preference(&key).await else {
            return;
        };
        let pinned_source_label = if pref.pinned_payload_json.is_some() {
            pref.preferred_provider
                .as_ref()
                .map(|provider| provider.display_name().to_string())
        } else {
            None
        };
        let _ = app_tx
            .send(AppEvent::TrackPreferenceLoaded {
                epoch,
                preference_revision,
                key,
                pinned_source_label,
                pinned_style: pref.preferred_style,
            })
            .await;
    });
}

#[allow(clippy::too_many_arguments)]
fn start_fetch(
    state: &mut UiState,
    app_tx: &mpsc::Sender<AppEvent>,
    resolution: Resolution<'_>,
    request_epoch: u64,
    query: TrackQuery,
    request_cancel: CancellationToken,
    bypass_cache: bool,
    clear_pinned: bool,
) {
    let Some(resolver) = resolution.resolver else {
        if clear_pinned && let Some(cache) = resolution.cache.cloned() {
            let key = query.canonical.clone();
            tokio::spawn(async move {
                if let Err(error) = cache.clear_pinned_lyrics(&key).await {
                    warn!(%error, "failed to clear pinned lyrics before refetch");
                }
            });
        }
        state.refetching = false;
        state.set_error("Lyrics providers unavailable.".to_string());
        return;
    };
    let resolver = Arc::clone(resolver);
    let cache = resolution.cache.cloned();
    let app_tx = app_tx.clone();
    tokio::spawn(async move {
        if clear_pinned
            && let Some(cache) = cache.as_ref()
            && let Err(error) = cache.clear_pinned_lyrics(&query.canonical).await
        {
            warn!(%error, "failed to clear pinned lyrics before refetch");
        }
        if bypass_cache {
            resolver.invalidate_local_index();
            if let Some(cache) = cache.as_ref()
                && let Err(error) = cache.invalidate_track(&query.canonical).await
            {
                warn!(%error, "failed to invalidate cached lyrics for refetch");
            }
        }

        let (updates_tx, mut updates_rx) = mpsc::unbounded_channel::<EngineUpdate>();
        let forward_tx = app_tx.clone();
        let forward = tokio::spawn(async move {
            while let Some(update) = updates_rx.recv().await {
                if forward_tx
                    .send(AppEvent::Lyrics {
                        epoch: request_epoch,
                        result: update.result,
                        is_final: update.is_final,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let _ = resolve_with_updates(
            &resolver,
            cache.as_ref(),
            &query,
            &request_cancel,
            &updates_tx,
            bypass_cache,
        )
        .await;
        drop(updates_tx);
        let _ = forward.await;
    });
}

#[allow(clippy::too_many_arguments)]
fn handle_media_with_runtime(
    event: MediaEvent,
    state: &mut UiState,
    runtime: &mut AppRuntime,
    clock: &mut PlaybackClock,
    coordinator: &mut ResolveCoordinator,
    app_tx: &mpsc::Sender<AppEvent>,
    resolution: Resolution<'_>,
    now: Instant,
) {
    if matches!(
        event,
        MediaEvent::NoPlayer | MediaEvent::TrackChanged(_) | MediaEvent::NoTrack
    ) {
        runtime.cancel_menu_requests();
        runtime.bump_preference_revision();
        runtime.effects.reset();
    }
    match event {
        MediaEvent::TrackChanged(meta) => {
            clock.on_seeked(0, now);
            state.set_track(meta.clone());
            let plan = coordinator.prepare_track(&meta);
            apply_plan_with_pin(
                plan,
                state,
                app_tx,
                resolution,
                false,
                runtime.preference_revision,
            );
        }
        other => handle_media(other, state, clock, coordinator, app_tx, resolution, now),
    }
}

pub fn handle_media(
    event: MediaEvent,
    state: &mut UiState,
    clock: &mut PlaybackClock,
    coordinator: &mut ResolveCoordinator,
    app_tx: &mpsc::Sender<AppEvent>,
    resolution: Resolution<'_>,
    now: Instant,
) {
    state.media_availability = MediaAvailability::Available;
    match event {
        MediaEvent::PlayerChanged { id, kind, backend } => {
            state.backend = backend;
            state.set_player(Some(player_short_name(&id).to_string()));
            state.active_player = Some(PlayerSnapshot { id, kind, backend });
        }
        MediaEvent::NoPlayer => {
            coordinator.cancel_active();
            clock.on_status_changed(PlaybackStatus::Stopped, now);
            state.set_no_player();
        }
        MediaEvent::TrackChanged(meta) => {
            clock.on_seeked(0, now);
            state.set_track(meta.clone());
            let plan = coordinator.prepare_track(&meta);
            apply_plan(plan, state, app_tx, resolution);
        }
        MediaEvent::NoTrack => {
            coordinator.cancel_active();
            clock.on_status_changed(PlaybackStatus::Stopped, now);
            state.set_no_track();
        }
        MediaEvent::Status(status) => {
            clock.on_status_changed(status, now);
            state.playback = status;
        }
        MediaEvent::Rate(rate) => clock.on_rate_changed(rate, now),
        MediaEvent::Seeked { pos_ms } => clock.on_seeked(pos_ms, now),
        MediaEvent::PositionPoll {
            pos_ms,
            rtt,
            sample_age,
        } => {
            clock.on_position_poll_with_sample_age(pos_ms, rtt, sample_age, now);
            let raw_ms = clock.raw_position_at(now);
            let effective_ms = clock.effective_lyric_ms(now, effective_offsets(state));
            let rtt_ms = u64::try_from(rtt.as_millis()).unwrap_or(u64::MAX);
            let sample_age_ms = sample_age.and_then(|age| u64::try_from(age.as_millis()).ok());
            debug!(
                polled_pos_ms = pos_ms,
                rtt_ms,
                sample_age_ms,
                clock_raw_ms = raw_ms,
                effective_lyric_ms = effective_ms,
                "position poll synchronized"
            );
        }
    }
}

pub fn handle_resolved(
    state: &mut UiState,
    coordinator: &mut ResolveCoordinator,
    resolved_epoch: u64,
    result: Result<Option<ProviderAnswer>, ProviderError>,
    is_final: bool,
) {
    match result {
        Ok(answer) => {
            let Some(outcome) = coordinator.complete_epoch(resolved_epoch, answer, is_final) else {
                return;
            };
            if is_final {
                state.refetching = false;
            }
            match outcome {
                Some(answer) => {
                    let next_tier = answer.tier;
                    let current = state.lyrics_track();
                    let current_tier = current.map(Tier::from_track);
                    let unchanged = current == Some(&answer.track);
                    let replace = !unchanged
                        && current_tier
                            .is_none_or(|tier| next_tier > tier || (is_final && next_tier == tier));
                    if replace {
                        state.user_offset_ms = answer.track.user_offset_ms;
                        state.set_lyrics(answer.track);
                    }
                }
                None => {
                    if is_final {
                        state.set_not_found();
                    }
                }
            }
        }
        Err(ProviderError::Cancelled) => {}
        Err(error) => {
            if coordinator
                .complete_epoch(resolved_epoch, None, true)
                .is_some()
            {
                state.refetching = false;
                state.set_error(error.to_string());
            }
        }
    }
}

fn handle_app_event(
    event: AppEvent,
    state: &mut UiState,
    runtime: &mut AppRuntime,
    coordinator: &mut ResolveCoordinator,
    clock: &mut PlaybackClock,
    cache: Option<&CacheHandle>,
) {
    match event {
        AppEvent::Lyrics {
            epoch: resolved_epoch,
            result,
            is_final,
        } => {
            handle_resolved(state, coordinator, resolved_epoch, result, is_final);
        }
        AppEvent::TrackPreferenceLoaded {
            epoch,
            preference_revision,
            key,
            pinned_source_label,
            pinned_style,
        } => {
            handle_track_preference_loaded(
                state,
                runtime,
                coordinator,
                epoch,
                preference_revision,
                &key,
                pinned_source_label,
                pinned_style,
            );
        }
        AppEvent::SearchCandidates {
            request_id,
            key,
            result,
        } => {
            handle_search_candidates(state, runtime, coordinator, request_id, key, result);
        }
        AppEvent::CandidateHydrated {
            request_id,
            key,
            summary,
            result,
        } => {
            handle_candidate_hydrated(
                state,
                runtime,
                coordinator,
                request_id,
                key,
                &summary,
                result,
                cache,
            );
        }
        AppEvent::StyleReloadRequested => {
            reload_active_style(state, runtime, Instant::now());
        }
        AppEvent::ControlFailed(error) => {
            state.show_banner_as(error.to_string(), BannerSeverity::Warning, Instant::now());
        }
        AppEvent::PlayerPosition { epoch, pos_ms } => {
            if epoch == coordinator.epoch() {
                clock.on_seeked(pos_ms, Instant::now());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn handle_track_preference_loaded(
    state: &mut UiState,
    runtime: &AppRuntime,
    coordinator: &ResolveCoordinator,
    epoch: u64,
    preference_revision: u64,
    key: &CanonicalTrackKey,
    pinned_source_label: Option<String>,
    pinned_style: Option<String>,
) {
    if epoch != coordinator.epoch()
        || preference_revision != runtime.preference_revision
        || coordinator.active_key() != Some(key)
    {
        return;
    }
    state.pinned_source_label = pinned_source_label;
    state.pinned_style = pinned_style;
    state.sync_menu_preferences();
    apply_active_style(state, runtime);
}

fn apply_active_style(state: &mut UiState, runtime: &AppRuntime) {
    let (desired, outcome) = if let Some(pinned) = state.pinned_style.as_deref() {
        match crate::style::loader::load_style(
            pinned,
            runtime.styles_dir.as_deref(),
            state.viewport_width,
        ) {
            Ok(outcome) => (pinned, outcome),
            Err(error) => {
                let base = runtime.base_style_name.as_str();
                let mut fallback = load_style_name_or_default(
                    base,
                    runtime.styles_dir.as_deref(),
                    state.viewport_width,
                );
                fallback.warnings.insert(
                    0,
                    format!(
                        "pinned style `{pinned}` unavailable; falling back to `{base}`: {error}"
                    ),
                );
                (base, fallback)
            }
        }
    } else {
        let base = runtime.base_style_name.as_str();
        (
            base,
            load_style_name_or_default(base, runtime.styles_dir.as_deref(), state.viewport_width),
        )
    };

    for warning in &outcome.warnings {
        warn!("{warning}");
    }
    if state.config_warning.is_none()
        && let Some(first) = outcome.warnings.first()
    {
        state.config_warning = Some(first.clone());
    }
    let resolved =
        outcome
            .profile
            .resolve(desired, runtime.color_capability, runtime.bg_blend_hint);
    state.set_resolved_style(resolved);
}

pub fn reload_active_style(state: &mut UiState, runtime: &mut AppRuntime, now: Instant) {
    let desired = state
        .pinned_style
        .as_deref()
        .unwrap_or(runtime.base_style_name.as_str());

    match crate::style::loader::load_style(
        desired,
        runtime.styles_dir.as_deref(),
        state.viewport_width,
    ) {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                warn!("{warning}");
            }
            if state.config_warning.is_none()
                && let Some(first) = outcome.warnings.first()
            {
                state.config_warning = Some(first.clone());
            }
            let resolved =
                outcome
                    .profile
                    .resolve(desired, runtime.color_capability, runtime.bg_blend_hint);
            state.set_resolved_style(resolved);
            runtime.render_cache.clear();
            runtime.effects.reset();
        }
        Err(error) => {
            warn!(%error, "hot-reload style failed for `{desired}`; retaining previous valid profile");
            state.show_banner_as(
                format!("style reload failed: {error}"),
                BannerSeverity::Error,
                now,
            );
        }
    }
}

type StyleWatcherPair = (
    Option<notify::RecommendedWatcher>,
    Option<tokio::task::JoinHandle<()>>,
);

fn spawn_style_watcher(
    styles_dir: Option<&Path>,
    app_tx: mpsc::Sender<AppEvent>,
) -> Result<StyleWatcherPair, String> {
    let Some(dir) = styles_dir else {
        return Ok((None, None));
    };

    let (style_notify_tx, mut style_notify_rx) = mpsc::channel::<()>(16);
    let mut watcher =
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(_) => {
                let _ = style_notify_tx.try_send(());
            }
            Err(error) => {
                warn!(%error, "styles file watcher error");
            }
        })
        .map_err(|error| {
            warn!(%error, "failed to initialize styles file watcher");
            format!("styles watcher unavailable: {error}")
        })?;

    if let Err(error) = std::fs::create_dir_all(dir) {
        warn!(%error, "failed to create styles directory");
        return Err(format!("styles watcher unavailable: {error}"));
    }

    use notify::Watcher;
    watcher
        .watch(dir, notify::RecursiveMode::NonRecursive)
        .map_err(|error| {
            warn!(%error, "styles file watcher failed to watch directory");
            format!("styles watcher unavailable: {error}")
        })?;

    let task = tokio::spawn(async move {
        while style_notify_rx.recv().await.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            while style_notify_rx.try_recv().is_ok() {}
            let _ = app_tx.send(AppEvent::StyleReloadRequested).await;
        }
    });

    Ok((Some(watcher), Some(task)))
}

pub fn handle_search_candidates(
    state: &mut UiState,
    runtime: &mut AppRuntime,
    coordinator: &ResolveCoordinator,
    request_id: u64,
    key: CanonicalTrackKey,
    result: Result<Vec<CandidateSummary>, ProviderError>,
) {
    if request_id != runtime.menu_request_id || coordinator.active_key() != Some(&key) {
        return;
    }
    runtime.menu_cancel = None;
    match result {
        Ok(candidates) => {
            let active_provider = state.source_provider().map(str::to_owned);
            let active_track_id = state
                .lyrics_track()
                .and_then(|track| track.source_track_id.as_deref());
            let items = candidates
                .iter()
                .map(|cand| CandidateMenuItem {
                    provider_label: cand.provider.display_name().to_string(),
                    title: cand.title.clone(),
                    artist: cand.artist.clone(),
                    album: cand.album.clone(),
                    duration_ms: cand.duration_ms,
                    tier_label: cand.tier.as_str(),
                    score_pct: confidence_percent(cand.confidence),
                    is_active: active_provider.as_deref() == Some(cand.provider.as_str())
                        && match (active_track_id, cand.source_track_id.as_deref()) {
                            (Some(a), Some(b)) => a == b,
                            (None, None) => true,
                            _ => false,
                        },
                })
                .collect();
            runtime.candidates = candidates;
            runtime.candidate_track_key = Some(key);
            state.set_candidate_results(items, None);
        }
        Err(ProviderError::Cancelled) => {}
        Err(error) => {
            runtime.candidates.clear();
            state.set_candidate_results(Vec::new(), Some(format!("Search failed: {error}")));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn handle_candidate_hydrated(
    state: &mut UiState,
    runtime: &mut AppRuntime,
    coordinator: &mut ResolveCoordinator,
    request_id: u64,
    key: CanonicalTrackKey,
    summary: &CandidateSummary,
    result: Result<Option<ProviderAnswer>, ProviderError>,
    cache: Option<&CacheHandle>,
) -> Option<(u64, ProviderAnswer)> {
    if request_id != runtime.menu_request_id || coordinator.active_key() != Some(&key) {
        return None;
    }
    runtime.menu_cancel = None;
    match result {
        Ok(Some(answer)) => {
            let Some((new_epoch, applied)) = coordinator.apply_manual_candidate(&key, answer)
            else {
                state.close_context_menu();
                runtime.cancel_menu_requests();
                return None;
            };
            state.user_offset_ms = applied.track.user_offset_ms;
            state.refetching = false;
            state.pinned_source_label = Some(applied.provider.display_name().to_string());
            state.set_lyrics(applied.track.clone());
            state.close_context_menu();
            runtime.cancel_menu_requests();
            runtime.bump_preference_revision();

            if let Some(cache) = cache {
                let cache = cache.clone();
                let key = key.clone();
                let label = state
                    .track
                    .as_ref()
                    .map_or_else(|| summary.title.clone(), track_label);
                let answer_to_store = applied.clone();
                let source_track_id = summary.source_track_id.clone();
                tokio::spawn(async move {
                    if let Err(error) = cache
                        .set_pinned_lyrics(
                            &key,
                            answer_to_store.provider.clone(),
                            source_track_id,
                            &answer_to_store.track,
                        )
                        .await
                    {
                        warn!(%error, "failed to persist pinned track preference");
                    }
                    if let Err(error) = cache.store(&key, &label, &answer_to_store).await {
                        warn!(%error, "failed to persist manual candidate to L2 cache");
                    }
                });
            }

            Some((new_epoch, applied))
        }
        Ok(None) => {
            state.set_candidate_hydrating(false, Some("Candidate has no lyrics.".to_string()));
            None
        }
        Err(ProviderError::Cancelled) => None,
        Err(error) => {
            state.set_candidate_hydrating(false, Some(format!("Failed to load: {error}")));
            None
        }
    }
}

fn confidence_percent(confidence: f32) -> u8 {
    if !confidence.is_finite() {
        return 0;
    }
    (confidence.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[cfg(test)]
fn handle_input(
    state: &mut UiState,
    coordinator: &mut ResolveCoordinator,
    offsets: &mut DebouncedOffsetWriter,
    config_file: Option<&Path>,
    now: Instant,
    event: Event,
) -> InputOutcome {
    handle_input_with_runtime(
        state,
        None,
        coordinator,
        offsets,
        InputContext {
            config_file,
            clock: None,
        },
        now,
        event,
    )
}

struct InputContext<'a> {
    config_file: Option<&'a Path>,
    clock: Option<&'a PlaybackClock>,
}

fn handle_input_with_runtime(
    state: &mut UiState,
    mut runtime: Option<&mut AppRuntime>,
    coordinator: &mut ResolveCoordinator,
    offsets: &mut DebouncedOffsetWriter,
    context: InputContext<'_>,
    now: Instant,
    event: Event,
) -> InputOutcome {
    let InputContext { config_file, clock } = context;
    let Event::Key(key) = event else {
        return InputOutcome::default();
    };
    if state.is_modal_open() && !state.modal_fits_viewport() {
        state.close_modal_at(now);
        if let Some(rt) = runtime.as_deref_mut() {
            rt.cancel_menu_requests();
        }
    }
    let active_scope = match &state.modal {
        Some(UiModal::Help) => KeyScope::Help,
        Some(UiModal::ContextMenu(menu)) => match menu.view {
            ContextMenuView::SearchInput(_) => KeyScope::SearchInput,
            ContextMenuView::Actions { .. } | ContextMenuView::Candidates { .. } => {
                KeyScope::ContextMenu
            }
        },
        Some(UiModal::Sync(_)) => KeyScope::SyncPicker,
        None => KeyScope::Global,
    };

    if active_scope == KeyScope::SearchInput {
        return handle_search_input_key(state, coordinator, now, key);
    }

    let Some(action) = resolve_key(active_scope, key) else {
        return InputOutcome::default();
    };

    match action {
        KeyAction::Quit => InputOutcome::quit(),
        KeyAction::PlayPause => player_command(state, PlayerCommand::PlayPause, now),
        KeyAction::NextTrack => player_command(state, PlayerCommand::Next, now),
        KeyAction::PreviousTrack => player_command(state, PlayerCommand::Previous, now),
        KeyAction::SeekBackward => player_command(state, seek_by(-SEEK_STEP_MS), now),
        KeyAction::SeekForward => player_command(state, seek_by(SEEK_STEP_MS), now),
        KeyAction::Refetch => {
            if let Some(plan) = coordinator.force_refetch_current_track() {
                state.refetching = true;
                InputOutcome::refetch(plan)
            } else {
                state.show_banner_as("No track to refetch", BannerSeverity::Warning, now);
                InputOutcome::default()
            }
        }
        KeyAction::ToggleFullscreen => {
            state.toggle_fullscreen();
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::ToggleHeader => {
            state.toggle_header();
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::ToggleStatus => {
            state.toggle_status_bar();
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::ToggleDisplayMode => {
            state.toggle_display_mode();
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::ToggleWordHighlight => {
            state.toggle_word_highlight();
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::CycleAnnotations => {
            let filter = state.cycle_annotation_filter();
            persist_preferences(state, config_file, now);
            if annotations_hidden_by_style(state) {
                state.show_banner_as(
                    format!("annotations: {} (hidden by style)", filter.label()),
                    BannerSeverity::Warning,
                    now,
                );
            } else {
                state.show_banner(format!("annotations: {}", filter.label()), now);
            }
            InputOutcome::default()
        }
        KeyAction::PeekStatusBar => {
            state.peek_status_bar(now);
            InputOutcome::default()
        }
        KeyAction::CycleStyle => {
            if let Some(runtime) = runtime {
                let next = crate::style::cycle_next_style(
                    &runtime.base_style_name,
                    runtime.styles_dir.as_deref(),
                );
                runtime.base_style_name = next.clone();
                if let Some(config_file) = config_file
                    && let Err(error) = crate::prefs::save_style_pref(config_file, &next)
                {
                    warn!(%error, "failed to persist style preference");
                }
                apply_active_style(state, runtime);
                runtime.render_cache.clear();
                runtime.effects.reset();
                if let Some(pinned) = state.pinned_style.as_deref() {
                    state.show_banner(
                        format!(
                            "base style set to `{next}` (pinned track style `{pinned}` active)"
                        ),
                        now,
                    );
                } else {
                    state.show_banner(format!("style: {next}"), now);
                }
            }
            InputOutcome::default()
        }
        KeyAction::OffsetBack => {
            state.adjust_offset(-100);
            record_offset(state, coordinator, offsets);
            InputOutcome::default()
        }
        KeyAction::OffsetForward => {
            state.adjust_offset(100);
            record_offset(state, coordinator, offsets);
            InputOutcome::default()
        }
        KeyAction::OffsetReset => {
            state.reset_offset();
            record_offset(state, coordinator, offsets);
            InputOutcome::default()
        }
        KeyAction::StageSpeedDown => {
            adjust_stage_speed(state, -10);
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::StageSpeedUp => {
            adjust_stage_speed(state, 10);
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::StageSpeedReset => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.reset_canvas3d_speed();
            } else {
                state.reset_cylinder_speed();
            }
            persist_preferences(state, config_file, now);
            InputOutcome::default()
        }
        KeyAction::StageTiltDown => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.adjust_canvas3d_tilt_deg(-crate::ui::canvas3d::CANVAS3D_TILT_STEP_DEG);
                persist_preferences(state, config_file, now);
            }
            InputOutcome::default()
        }
        KeyAction::StageTiltUp => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.adjust_canvas3d_tilt_deg(crate::ui::canvas3d::CANVAS3D_TILT_STEP_DEG);
                persist_preferences(state, config_file, now);
            }
            InputOutcome::default()
        }
        KeyAction::StageSpawnHigher => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.adjust_canvas3d_spawn_y_pct(-crate::ui::canvas3d::CANVAS3D_SPAWN_STEP_PCT);
                persist_preferences(state, config_file, now);
            }
            InputOutcome::default()
        }
        KeyAction::StageSpawnLower => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.adjust_canvas3d_spawn_y_pct(crate::ui::canvas3d::CANVAS3D_SPAWN_STEP_PCT);
                persist_preferences(state, config_file, now);
            }
            InputOutcome::default()
        }
        KeyAction::StageZoomOut => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.adjust_canvas3d_zoom_pct(-crate::ui::canvas3d::CANVAS3D_ZOOM_STEP_PCT);
                persist_preferences(state, config_file, now);
            }
            InputOutcome::default()
        }
        KeyAction::StageZoomIn => {
            if state.effective_display_mode() == DisplayMode::Canvas3D {
                state.adjust_canvas3d_zoom_pct(crate::ui::canvas3d::CANVAS3D_ZOOM_STEP_PCT);
                persist_preferences(state, config_file, now);
            }
            InputOutcome::default()
        }
        KeyAction::ScrollUp => {
            if matches!(state.modal, Some(UiModal::Help)) {
                state.help_scroll_up();
            } else {
                state.scroll_up();
            }
            InputOutcome::default()
        }
        KeyAction::ScrollDown => {
            if matches!(state.modal, Some(UiModal::Help)) {
                state.help_scroll_down();
            } else {
                state.scroll_down();
            }
            InputOutcome::default()
        }
        KeyAction::ToggleHelp => {
            if state.modal != Some(UiModal::Help) && !state.help_fits_viewport() {
                state.close_context_menu_at(now);
                state.show_banner_as(
                    "Terminal too small for help overlay",
                    BannerSeverity::Warning,
                    now,
                );
            } else {
                state.toggle_help_at(now);
            }
            InputOutcome::menu(MenuCommand::CancelMenu)
        }
        KeyAction::CloseModal => {
            state.close_modal_at(now);
            InputOutcome::menu(MenuCommand::CancelMenu)
        }
        KeyAction::OpenContextMenu => {
            if !state.context_menu_fits_viewport() {
                state.show_banner_as(
                    "Terminal too small for context menu",
                    BannerSeverity::Warning,
                    now,
                );
            } else if !state.open_context_menu_at(now) {
                state.show_banner_as("No active track", BannerSeverity::Warning, now);
            }
            InputOutcome::default()
        }
        KeyAction::MenuUp => {
            if let Some(menu) = state.context_menu_mut() {
                menu.move_up();
            }
            InputOutcome::default()
        }
        KeyAction::MenuDown => {
            if let Some(menu) = state.context_menu_mut() {
                menu.move_down();
            }
            InputOutcome::default()
        }
        KeyAction::MenuSelect => handle_menu_select(state, runtime, coordinator, now),
        KeyAction::OpenSyncPicker => match state.open_sync_picker(state.last_effective_ms) {
            Ok(()) => InputOutcome::default(),
            Err(reason) => {
                state.show_banner_as(reason, BannerSeverity::Warning, now);
                InputOutcome::default()
            }
        },
        KeyAction::SyncPickerUp => {
            if let Some(picker) = state.sync_picker_mut() {
                picker.select_previous();
            }
            InputOutcome::default()
        }
        KeyAction::SyncPickerDown => {
            if let Some(picker) = state.sync_picker_mut() {
                picker.select_next();
            }
            InputOutcome::default()
        }
        KeyAction::SyncPickerConfirm => handle_sync_picker_confirm(state, clock, now),
        KeyAction::SyncPickerJump => handle_sync_picker_jump(state, now),
        KeyAction::SearchSwitchField | KeyAction::SearchBackspace | KeyAction::SearchSubmit => {
            InputOutcome::default()
        }
    }
}

fn handle_search_input_key(
    state: &mut UiState,
    coordinator: &ResolveCoordinator,
    now: Instant,
    key: crossterm::event::KeyEvent,
) -> InputOutcome {
    match resolve_key(KeyScope::SearchInput, key) {
        Some(KeyAction::Quit) => InputOutcome::quit(),
        Some(KeyAction::CloseModal) => {
            state.close_modal_at(now);
            InputOutcome::menu(MenuCommand::CancelMenu)
        }
        Some(KeyAction::SearchSwitchField) => {
            if let Some(menu) = state.context_menu_mut()
                && let ContextMenuView::SearchInput(search) = &mut menu.view
            {
                search.switch_field();
            }
            InputOutcome::default()
        }
        Some(KeyAction::SearchBackspace) => {
            if let Some(menu) = state.context_menu_mut()
                && let ContextMenuView::SearchInput(search) = &mut menu.view
            {
                search.pop_char();
            }
            InputOutcome::default()
        }
        Some(KeyAction::SearchSubmit) => {
            let Some(menu) = state.context_menu() else {
                return InputOutcome::default();
            };
            let ContextMenuView::SearchInput(search) = &menu.view else {
                return InputOutcome::default();
            };
            let query = build_manual_search_query(
                &search.artist,
                &search.title,
                state.track.as_ref(),
                state.user_offset_ms,
            );
            if !query.is_usable() {
                state.show_banner_as("Enter a song title to search", BannerSeverity::Warning, now);
                return InputOutcome::default();
            }
            let Some(track_key) = coordinator.active_key().cloned() else {
                state.close_modal();
                state.show_banner_as("No active track", BannerSeverity::Warning, now);
                return InputOutcome::menu(MenuCommand::CancelMenu);
            };
            let query_label = format_query_label(&query);
            state.open_candidate_loading(query_label);
            InputOutcome::menu(MenuCommand::StartSearch { track_key, query })
        }
        _ => {
            if let Some(ch) = search_input_char(key)
                && let Some(menu) = state.context_menu_mut()
                && let ContextMenuView::SearchInput(search) = &mut menu.view
            {
                search.push_char(ch);
            }
            InputOutcome::default()
        }
    }
}

fn handle_menu_select(
    state: &mut UiState,
    mut runtime: Option<&mut AppRuntime>,
    coordinator: &mut ResolveCoordinator,
    now: Instant,
) -> InputOutcome {
    enum Selection {
        Action(ContextMenuAction),
        Candidate(usize),
    }

    let selection = match state.context_menu() {
        Some(menu) => match menu.view {
            ContextMenuView::Actions { .. } => menu.selected_action().map(Selection::Action),
            ContextMenuView::Candidates { .. } => {
                menu.selected_candidate_index().map(Selection::Candidate)
            }
            ContextMenuView::SearchInput(_) => None,
        },
        None => None,
    };

    let Some(selection) = selection else {
        return InputOutcome::default();
    };

    match selection {
        Selection::Action(ContextMenuAction::SelectCandidate) => {
            let Some(track_key) = coordinator.active_key().cloned() else {
                state.close_modal();
                state.show_banner_as("No active track", BannerSeverity::Warning, now);
                return InputOutcome::menu(MenuCommand::CancelMenu);
            };
            let Some(query) = coordinator.active_query().cloned().or_else(|| {
                state
                    .track
                    .as_ref()
                    .map(|meta| TrackQuery::from_meta(meta, state.user_offset_ms))
            }) else {
                state.close_modal();
                state.show_banner_as("No active track", BannerSeverity::Warning, now);
                return InputOutcome::menu(MenuCommand::CancelMenu);
            };
            let label = format_query_label(&query);
            state.open_candidate_loading(label);
            InputOutcome::menu(MenuCommand::StartSearch { track_key, query })
        }
        Selection::Action(ContextMenuAction::EditSearchQuery) => {
            let (artist, title) = match state.track.as_ref() {
                Some(track) => (track.artist.clone(), track.title.clone()),
                None => match coordinator.active_query() {
                    Some(query) => (query.artist.clone(), query.title.clone()),
                    None => (String::new(), String::new()),
                },
            };
            state.open_search_input(artist, title);
            InputOutcome::default()
        }
        Selection::Action(ContextMenuAction::ResetPreferredSource) => {
            state.pinned_source_label = None;
            state.close_modal_at(now);
            if let Some(plan) = coordinator.force_refetch_current_track() {
                state.refetching = true;
                state.show_banner("Preferred source reset", now);
                InputOutcome::menu(MenuCommand::ClearPinAndRefetch(plan))
            } else {
                state.show_banner_as("No track to reset", BannerSeverity::Warning, now);
                InputOutcome::menu(MenuCommand::CancelMenu)
            }
        }
        Selection::Action(ContextMenuAction::TogglePinStyle) => {
            let next_style = if state.pinned_style.is_some() {
                None
            } else {
                Some(DEFAULT_PINNED_STYLE.to_string())
            };
            state.pinned_style = next_style.clone();
            state.sync_menu_preferences();
            if let Some(rt) = runtime.as_deref_mut() {
                apply_active_style(state, rt);
                rt.effects.reset();
            }
            if next_style.is_some() {
                state.show_banner("Pinned style: builtin:default", now);
            } else {
                state.show_banner("Unpinned track style", now);
            }
            state.close_modal_at(now);
            match coordinator.active_key().cloned() {
                Some(key) => InputOutcome::menu(MenuCommand::SetPinnedStyle {
                    key,
                    style: next_style,
                }),
                None => InputOutcome::menu(MenuCommand::CancelMenu),
            }
        }
        Selection::Candidate(index) => {
            let Some(rt) = runtime else {
                return InputOutcome::default();
            };
            let Some(summary) = rt.candidates.get(index).cloned() else {
                return InputOutcome::default();
            };
            let Some(key) = rt
                .candidate_track_key
                .clone()
                .or_else(|| coordinator.active_key().cloned())
            else {
                state.close_modal();
                state.show_banner_as("No active track", BannerSeverity::Warning, now);
                return InputOutcome::menu(MenuCommand::CancelMenu);
            };
            state.set_candidate_hydrating(true, None);
            InputOutcome::menu(MenuCommand::HydrateCandidate {
                key,
                summary: Box::new(summary),
            })
        }
    }
}

/// True when the style hides annotation rows and nothing overrides it.
fn annotations_hidden_by_style(state: &UiState) -> bool {
    let cylinder_override = state.effective_display_mode() == DisplayMode::Cylinder
        && state.cylinder_annotations == crate::ui::CylinderAnnotationMode::Show;
    !state.style.annotations_show && !cylinder_override
}

fn seek_by(delta_ms: i64) -> PlayerCommand {
    PlayerCommand::SeekBy { delta_ms }
}

fn player_command(state: &mut UiState, command: PlayerCommand, now: Instant) -> InputOutcome {
    if state.active_player.is_none() {
        state.show_banner_as("No active player", BannerSeverity::Warning, now);
        return InputOutcome::default();
    }
    InputOutcome::control(command)
}

fn handle_sync_picker_confirm(
    state: &mut UiState,
    clock: Option<&PlaybackClock>,
    now: Instant,
) -> InputOutcome {
    if state.playback != PlaybackStatus::Playing {
        state.show_banner_as(
            "Tap-to-sync needs playback running",
            BannerSeverity::Warning,
            now,
        );
        return InputOutcome::default();
    }
    let Some(start_ms) = state
        .sync_picker()
        .and_then(|picker| picker.selected_line().map(|line| line.start_ms))
    else {
        state.close_sync_picker();
        return InputOutcome::default();
    };

    // Read the clock now, not at the last draw: an open modal redraws at
    // most once per second, which would make the tap up to a second late.
    let raw_ms = clock.map_or(state.last_raw_ms, |clock| clock.raw_position_at(now));
    let offset_ms = offset_for_line(raw_ms, effective_offsets(state), start_ms);
    state.close_sync_picker_at(now);
    state.show_banner(format!("offset {offset_ms:+} ms"), now);
    InputOutcome::offset(offset_ms)
}

fn handle_sync_picker_jump(state: &mut UiState, now: Instant) -> InputOutcome {
    let target = state
        .sync_picker()
        .and_then(|picker| picker.selected_line())
        .map(|line| position_for_line(effective_offsets(state), line.start_ms))
        .zip(state.track.clone());
    state.close_sync_picker_at(now);
    let Some((position_ms, track)) = target else {
        return InputOutcome::default();
    };
    let command = PlayerCommand::SeekTo {
        position_ms,
        track: Box::new(track),
    };
    player_command(state, command, now)
}

fn apply_menu_command(
    command: MenuCommand,
    state: &mut UiState,
    runtime: &mut AppRuntime,
    app_tx: &mpsc::Sender<AppEvent>,
    resolution: Resolution<'_>,
) {
    match command {
        MenuCommand::CancelMenu => {
            runtime.cancel_menu_requests();
        }
        MenuCommand::StartSearch { track_key, query } => {
            let Some(resolver) = resolution.resolver else {
                runtime.cancel_menu_requests();
                state.set_candidate_results(
                    Vec::new(),
                    Some("Lyrics providers unavailable.".to_string()),
                );
                return;
            };
            let (request_id, cancel) = runtime.next_menu_token();
            let resolver = Arc::clone(resolver);
            let app_tx = app_tx.clone();
            tokio::spawn(async move {
                let result = resolver.search_candidates(&query, &cancel).await;
                let _ = app_tx
                    .send(AppEvent::SearchCandidates {
                        request_id,
                        key: track_key,
                        result,
                    })
                    .await;
            });
        }
        MenuCommand::HydrateCandidate { key, summary } => {
            let Some(resolver) = resolution.resolver else {
                runtime.cancel_menu_requests();
                state.set_candidate_hydrating(
                    false,
                    Some("Lyrics providers unavailable.".to_string()),
                );
                return;
            };
            let (request_id, cancel) = runtime.next_menu_token();
            let resolver = Arc::clone(resolver);
            let app_tx = app_tx.clone();
            tokio::spawn(async move {
                let result = resolver.hydrate_candidate(&summary, &cancel).await;
                let _ = app_tx
                    .send(AppEvent::CandidateHydrated {
                        request_id,
                        key,
                        summary,
                        result,
                    })
                    .await;
            });
        }
        MenuCommand::ClearPinAndRefetch(plan) => {
            runtime.cancel_menu_requests();
            let pref_rev = runtime.bump_preference_revision();
            apply_plan_with_pin(plan, state, app_tx, resolution, true, pref_rev);
        }
        MenuCommand::SetPinnedStyle { key, style } => {
            runtime.cancel_menu_requests();
            runtime.bump_preference_revision();
            let Some(cache) = resolution.cache.cloned() else {
                return;
            };
            tokio::spawn(async move {
                if let Err(error) = cache.set_pinned_style(&key, style).await {
                    warn!(%error, "failed to update pinned style preference");
                }
            });
        }
    }
}

fn build_manual_search_query(
    artist: &str,
    title: &str,
    active_track: Option<&TrackMeta>,
    user_offset_ms: i64,
) -> TrackQuery {
    let meta = TrackMeta {
        title: title.trim().to_string(),
        artist: artist.trim().to_string(),
        album: None,
        duration_ms: active_track.and_then(|track| track.duration_ms),
        track_id: active_track.and_then(|track| track.track_id.clone()),
        url: None,
    };
    TrackQuery::from_meta(&meta, user_offset_ms)
}

fn format_query_label(query: &TrackQuery) -> String {
    if query.artist.is_empty() {
        query.title.clone()
    } else {
        format!("{} - {}", query.artist, query.title)
    }
}

fn persist_preferences(state: &mut UiState, config_file: Option<&Path>, now: Instant) {
    refresh_hidden_status_banner(state, now);

    let Some(config_file) = config_file else {
        return;
    };
    let (fullscreen, show_header, status_bar) = state.persisted_layout();
    let prefs = UiPrefs {
        fullscreen,
        show_header,
        status_bar,
        display_mode: state.display_mode,
        word_highlight: state.word_highlight,
        annotation_filter: state.annotation_filter,
        cylinder_speed_pct: state.cylinder_speed_pct,
        canvas3d_speed_pct: state.canvas3d_speed_pct,
        canvas3d_tilt_deg: state.canvas3d_tilt_deg,
        canvas3d_spawn_y_pct: state.canvas3d_spawn_y_pct,
        canvas3d_zoom_pct: state.canvas3d_zoom_pct,
    };
    if let Err(error) = prefs::save_ui_prefs(config_file, prefs) {
        let message = format!("Could not save preferences: {error}");
        state.config_warning = Some(message.clone());
        state.show_banner_as(message, BannerSeverity::Error, now);
    }
}

fn refresh_hidden_status_banner(state: &mut UiState, now: Instant) {
    if state.status_bar_visible() {
        state.clear_banner();
        return;
    }

    let message = state
        .config_warning
        .clone()
        .or_else(|| state.offline.then(|| "Offline mode".to_string()));
    if let Some(message) = message {
        state.show_banner_as(message, BannerSeverity::Warning, now);
    } else {
        state.clear_banner();
    }
}

fn record_offset(
    state: &UiState,
    coordinator: &mut ResolveCoordinator,
    offsets: &mut DebouncedOffsetWriter,
) {
    coordinator.record_user_offset(state.user_offset_ms);
    let (Some(track), Some(key)) = (state.track.as_ref(), coordinator.active_key()) else {
        return;
    };
    offsets.set(key, &track_label(track), state.user_offset_ms);
}

fn track_label(track: &TrackMeta) -> String {
    if track.artist.is_empty() {
        track.title.clone()
    } else {
        format!("{} - {}", track.artist, track.title)
    }
}

fn is_wipe_active(state: &UiState, clock: &PlaybackClock, now: Instant) -> bool {
    if state.is_modal_open()
        || state.style.reduced_motion
        || !state.word_highlight
        || state.style.highlight_mode != HighlightMode::Wipe
        || !matches!(clock.state(), ClockState::Playing { .. })
    {
        return false;
    }
    let Some(timeline) = state.timeline() else {
        return false;
    };
    let effective_ms = clock.effective_lyric_ms(now, effective_offsets(state));
    timeline
        .evaluate_for_status(effective_ms, state.playback)
        .active_word_idx
        .is_some()
}

fn is_countdown_active(state: &UiState, clock: &PlaybackClock, now: Instant) -> bool {
    if state.is_modal_open()
        || state.style.reduced_motion
        || !matches!(clock.state(), ClockState::Playing { .. })
    {
        return false;
    }
    if state.effective_display_mode() == DisplayMode::Cylinder {
        return false;
    }
    if state.is_unsynced() || state.is_instrumental() || !state.instrumental_countdown_enabled() {
        return false;
    }
    let Some(timeline) = state.timeline() else {
        return false;
    };
    let effective_ms = clock.effective_lyric_ms(now, effective_offsets(state));
    timeline
        .evaluate_for_status(effective_ms, state.playback)
        .waiting
        .is_some()
}

fn adjust_stage_speed(state: &mut UiState, delta_pct: i32) {
    if state.effective_display_mode() == DisplayMode::Canvas3D {
        state.adjust_canvas3d_speed(delta_pct);
    } else {
        state.adjust_cylinder_speed(delta_pct);
    }
}

fn is_stage_mode_active(state: &UiState, clock: &PlaybackClock, mode: DisplayMode) -> bool {
    if state.is_modal_open()
        || state.effective_display_mode() != mode
        || !matches!(clock.state(), ClockState::Playing { .. })
    {
        return false;
    }
    if state.is_unsynced() || state.is_instrumental() {
        return false;
    }
    state
        .timeline()
        .is_some_and(|timeline| !timeline.lines.is_empty())
}

fn is_cylinder_active(state: &UiState, clock: &PlaybackClock) -> bool {
    is_stage_mode_active(state, clock, DisplayMode::Cylinder)
}

fn is_canvas3d_active(state: &UiState, clock: &PlaybackClock) -> bool {
    is_stage_mode_active(state, clock, DisplayMode::Canvas3D)
}

fn next_wait(
    state: &UiState,
    clock: &PlaybackClock,
    now: Instant,
    animation: AnimationStatus,
) -> Duration {
    if state.is_modal_open() {
        return Duration::from_secs(1);
    }
    let wait = base_next_wait(state, clock, now, animation);
    state
        .time_until_status_bar_expiry(now)
        .map_or(wait, |status_wait| wait.min(status_wait))
}

fn base_next_wait(
    state: &UiState,
    clock: &PlaybackClock,
    now: Instant,
    animation: AnimationStatus,
) -> Duration {
    if state.is_modal_open() {
        return Duration::from_secs(1);
    }
    if !matches!(clock.state(), ClockState::Playing { .. }) {
        return Duration::from_secs(1);
    }
    if animation.needs_frame_tick() && !state.style.reduced_motion {
        return state.frame_interval();
    }
    let Some(timeline) = state.timeline() else {
        return Duration::from_secs(1);
    };
    if state.is_unsynced() {
        return Duration::from_secs(1);
    }

    let effective_ms = clock.effective_lyric_ms(now, effective_offsets(state));
    let cursor = timeline.evaluate_for_status(effective_ms, state.playback);
    let next = timeline
        .next_boundary_ms(effective_ms)
        .unwrap_or_else(|| effective_ms.saturating_add(1_000));
    let media_delta_ms = next.saturating_sub(effective_ms).clamp(1, 1_000);
    let rate = clock.rate().max(0.01);
    let wall_ms = ((media_delta_ms as f64) / rate).round().clamp(1.0, 1_000.0) as u64;
    let boundary_wait = Duration::from_millis(wall_ms);

    if !state.style.reduced_motion && (cursor.active_word_idx.is_some() || cursor.waiting.is_some())
    {
        boundary_wait.min(Duration::from_millis(16))
    } else {
        boundary_wait
    }
}

fn effective_offsets(state: &UiState) -> EffectiveOffsets {
    EffectiveOffsets {
        intrinsic_ms: state
            .lyrics_track()
            .map(|track| track.intrinsic_offset_ms)
            .unwrap_or_default(),
        global_ms: state.global_offset_ms,
        player_ms: 0,
        user_ms: state.user_offset_ms,
        lookahead_ms: i64::try_from(state.lookahead_ms).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
fn handle_input_test(
    state: &mut UiState,
    runtime: Option<&mut AppRuntime>,
    coordinator: &mut ResolveCoordinator,
    offsets: &mut DebouncedOffsetWriter,
    config_file: Option<&Path>,
    now: Instant,
    event: Event,
) -> InputOutcome {
    handle_input_with_runtime(
        state,
        runtime,
        coordinator,
        offsets,
        InputContext {
            config_file,
            clock: None,
        },
        now,
        event,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{LineRole, LyricLine, SyncGranularity, SyncedTrack};
    use crate::providers::Provider;

    fn track() -> SyncedTrack {
        SyncedTrack {
            source_provider: "test".to_string(),
            source_track_id: None,
            parser_version: 1,
            is_instrumental: false,
            granularity: SyncGranularity::Word,
            intrinsic_offset_ms: 0,
            user_offset_ms: 0,
            match_confidence: 1.0,
            lines: vec![LyricLine {
                start_ms: 1_000,
                end_ms: 2_000,
                role: LineRole::Primary,
                text: "word".to_string(),
                words: vec![crate::core::model::WordToken {
                    byte_range: (0, 4),
                    start_ms: 1_000,
                    end_ms: 2_000,
                    display_width: 4,
                }],
                annotations: Vec::new(),
            }],
        }
    }

    #[test]
    fn adaptive_wait_uses_word_and_line_boundaries() {
        let now = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, now);
        let mut state = UiState::new();
        state.global_offset_ms = 0;
        state.set_lyrics(track());

        assert_eq!(
            next_wait(&state, &clock, now, AnimationStatus::default()),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_wait(
                &state,
                &clock,
                now + Duration::from_millis(1_100),
                AnimationStatus::default()
            ),
            Duration::from_millis(16)
        );
        assert_eq!(
            next_wait(
                &state,
                &clock,
                now + Duration::from_millis(1_995),
                AnimationStatus::default()
            ),
            Duration::from_millis(6)
        );

        clock.on_rate_changed(2.0, now);
        assert_eq!(
            next_wait(&state, &clock, now, AnimationStatus::default()),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn animation_status_requests_frame_ticks() {
        let now = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, now);
        let state = UiState::new();
        let animation = AnimationStatus {
            effects_active: true,
            ..AnimationStatus::default()
        };

        assert_eq!(
            next_wait(&state, &clock, now, animation),
            Duration::from_millis(16)
        );
        assert!(
            AnimationStatus {
                countdown_active: true,
                ..AnimationStatus::default()
            }
            .needs_frame_tick()
        );
        assert!(
            AnimationStatus {
                cylinder_active: true,
                ..AnimationStatus::default()
            }
            .needs_frame_tick()
        );
        assert!(!AnimationStatus::default().needs_frame_tick());
    }

    #[test]
    fn cylinder_animation_requires_playing_visible_cylinder_mode() {
        let now = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, now);
        let mut state = UiState::new();
        state.set_lyrics(track());
        state.resize(80, 24);
        state.display_mode = DisplayMode::Cylinder;

        assert!(is_cylinder_active(&state, &clock));
        assert!(!is_countdown_active(
            &state,
            &clock,
            now + Duration::from_millis(1_500)
        ));

        clock.on_status_changed(PlaybackStatus::Paused, now);
        assert!(!is_cylinder_active(&state, &clock));

        clock.on_status_changed(PlaybackStatus::Playing, now);
        state.style.reduced_motion = true;
        assert!(!is_cylinder_active(&state, &clock));

        state.style.reduced_motion = false;
        state.resize(59, 24);
        assert!(!is_cylinder_active(&state, &clock));

        state.resize(80, 24);
        state.display_mode = DisplayMode::Block;
        assert!(!is_cylinder_active(&state, &clock));
    }

    #[test]
    fn animation_wait_follows_fps_active_and_reduced_motion() {
        let now = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, now);
        let mut state = UiState::new();
        state.global_offset_ms = 0;
        state.fps_active = 30;
        let animation = AnimationStatus {
            effects_active: true,
            ..AnimationStatus::default()
        };

        assert_eq!(
            next_wait(&state, &clock, now, animation),
            Duration::from_millis(33)
        );

        state.fps_active = 120;
        assert_eq!(
            next_wait(&state, &clock, now, animation),
            Duration::from_millis(8)
        );

        state.style.reduced_motion = true;
        assert_eq!(
            next_wait(&state, &clock, now, animation),
            Duration::from_secs(1)
        );

        // With lyrics loaded, reduced_motion returns to adaptive boundary sleep even during an active word.
        state.set_lyrics(track());
        assert_eq!(
            next_wait(
                &state,
                &clock,
                now + Duration::from_millis(1_500),
                animation
            ),
            Duration::from_millis(501)
        );
    }

    #[test]
    fn wipe_animation_is_active_only_for_playing_wipe_highlight() {
        let now = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, now);
        let mut state = UiState::new();
        state.set_lyrics(track());
        state.style.highlight_mode = HighlightMode::Wipe;

        let during_word = now + Duration::from_millis(1_500);
        assert!(is_wipe_active(&state, &clock, during_word));

        state.style.reduced_motion = true;
        assert!(!is_wipe_active(&state, &clock, during_word));

        state.style.reduced_motion = false;
        state.word_highlight = false;
        assert!(!is_wipe_active(&state, &clock, during_word));
        assert!(!is_wipe_active(&state, &clock, now));
    }

    #[test]
    fn paused_state_waits_up_to_one_second() {
        let now = Instant::now();
        let clock = PlaybackClock::new();
        let state = UiState::new();

        assert_eq!(
            next_wait(&state, &clock, now, AnimationStatus::default()),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_wait(
                &state,
                &clock,
                now,
                AnimationStatus {
                    effects_active: true,
                    wipe_active: true,
                    ..AnimationStatus::default()
                }
            ),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn handle_media_resets_clock_and_user_offset_on_track_and_player_loss() {
        let base = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, base);
        let mut state = UiState::new();
        state.adjust_offset(300);
        let mut coordinator = ResolveCoordinator::new();
        let (app_tx, _app_rx) = mpsc::channel(4);

        let later = base + Duration::from_secs(12);
        assert_eq!(clock.raw_position_at(later), 12_000);

        handle_media(
            MediaEvent::TrackChanged(crate::media::TrackMeta {
                title: "Next".to_string(),
                artist: "Artist".to_string(),
                album: None,
                duration_ms: None,
                track_id: None,
                url: None,
            }),
            &mut state,
            &mut clock,
            &mut coordinator,
            &app_tx,
            Resolution {
                resolver: None,
                cache: None,
            },
            later,
        );
        assert_eq!(coordinator.epoch(), 1);
        assert_eq!(state.user_offset_ms, 0);
        assert_eq!(clock.raw_position_at(later), 0);

        handle_media(
            MediaEvent::NoTrack,
            &mut state,
            &mut clock,
            &mut coordinator,
            &app_tx,
            Resolution {
                resolver: None,
                cache: None,
            },
            later,
        );
        assert_eq!(coordinator.epoch(), 2);
        assert_eq!(clock.state(), &ClockState::Stopped);

        clock.on_status_changed(PlaybackStatus::Playing, later);
        state.adjust_offset(100);
        handle_media(
            MediaEvent::NoPlayer,
            &mut state,
            &mut clock,
            &mut coordinator,
            &app_tx,
            Resolution {
                resolver: None,
                cache: None,
            },
            later,
        );
        assert_eq!(coordinator.epoch(), 3);
        assert_eq!(state.user_offset_ms, 0);
        assert_eq!(clock.state(), &ClockState::Stopped);
    }

    #[tokio::test]
    async fn rapid_track_skipping_cancels_in_flight_requests_and_discards_stale_epochs() {
        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let (app_tx, mut app_rx) = mpsc::channel(16);
        let mut tokens = Vec::new();
        let mut handles = Vec::new();

        for index in 1..=5_u64 {
            let meta = crate::media::TrackMeta {
                title: format!("Song {index}"),
                artist: "Coldplay".to_string(),
                album: Some("Parachutes".to_string()),
                duration_ms: Some(240_000),
                track_id: Some(format!("/track/{index}")),
                url: None,
            };
            state.set_track(meta.clone());

            match coordinator.prepare_track(&meta) {
                TrackPlan::Fetch {
                    epoch,
                    query,
                    cancel,
                    ..
                } => {
                    tokens.push(cancel.clone());
                    let tx = app_tx.clone();
                    let latency = Duration::from_millis((6 - index) * 15);
                    handles.push(tokio::spawn(async move {
                        let mut lrc = track();
                        lrc.source_track_id = Some(query.title.clone());
                        lrc.lines[0].text = format!("Lyrics for {}", query.title);

                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                let _ = tx
                                    .send(AppEvent::Lyrics {
                                        epoch,
                                        result: Err(ProviderError::Cancelled),
                                        is_final: true,
                                    })
                                    .await;
                            }
                            _ = tokio::time::sleep(latency) => {
                                let _ = tx
                                    .send(AppEvent::Lyrics {
                                        epoch,
                                        result: Ok(Some(ProviderAnswer::new(Provider::Local, lrc))),
                                        is_final: true,
                                    })
                                    .await;
                            }
                        }
                    }));
                }
                other => panic!("expected fetch plan for track {index}, got {other:?}"),
            }
        }
        drop(app_tx);

        for token in &tokens[..4] {
            assert!(
                token.is_cancelled(),
                "earlier track token must be cancelled on next track"
            );
        }
        assert!(
            !tokens[4].is_cancelled(),
            "final track token must remain active"
        );

        for handle in handles {
            handle.await.unwrap();
        }

        while let Some(AppEvent::Lyrics {
            epoch: resolved_epoch,
            result,
            is_final,
        }) = app_rx.recv().await
        {
            handle_resolved(
                &mut state,
                &mut coordinator,
                resolved_epoch,
                result,
                is_final,
            );
        }

        // Even if a delayed response for epoch 1 arrives after epoch 5 resolved, it is ignored.
        let mut stale_track = track();
        stale_track.source_track_id = Some("Song 1".to_string());
        handle_resolved(
            &mut state,
            &mut coordinator,
            1,
            Ok(Some(ProviderAnswer::new(Provider::Local, stale_track))),
            true,
        );

        let loaded = state
            .lyrics_track()
            .expect("final track lyrics must be loaded");
        assert_eq!(loaded.source_track_id.as_deref(), Some("Song 5"));
        assert_eq!(loaded.lines[0].text, "Lyrics for Song 5");
    }

    #[test]
    fn draw_frame_p99_stays_under_two_milliseconds_at_120x40() {
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let mut state = UiState::new();
        state.set_player(Some("mpv".to_string()));
        state.playback = PlaybackStatus::Playing;
        state.set_lyrics(track());
        state.resize(120, 40);
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, Instant::now());
        for _ in 0..50 {
            draw_frame(&mut terminal, &mut state, &clock).unwrap();
        }

        let mut samples_us = Vec::with_capacity(200);
        for _ in 0..200 {
            let started = Instant::now();
            draw_frame(&mut terminal, &mut state, &clock).unwrap();
            samples_us.push(started.elapsed().as_micros());
        }
        samples_us.sort_unstable();
        let p99_us = samples_us[197];
        let budget_us = if cfg!(debug_assertions) {
            10_000
        } else {
            2_000
        };
        assert!(
            p99_us < budget_us,
            "expected Terminal::draw p99 < {budget_us} us on 120x40, got {p99_us} us"
        );
    }

    #[test]
    fn player_labels_strip_bus_and_instance_suffix() {
        assert_eq!(
            player_short_name("org.mpris.MediaPlayer2.firefox.instance1"),
            "firefox"
        );
        assert_eq!(player_short_name("limusic"), "limusic");
    }

    #[test]
    fn tier_upgrade_preserves_clock_and_user_offset() {
        let base = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, base);
        let mut state = UiState::new();
        let meta = crate::media::TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: Some("Parachutes".to_string()),
            duration_ms: Some(268_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let mut coordinator = ResolveCoordinator::new();
        let (epoch, cancel) = match coordinator.prepare_track(&meta) {
            TrackPlan::Fetch { epoch, cancel, .. } => (epoch, cancel),
            other => panic!("expected fetch plan, got {other:?}"),
        };
        coordinator.record_user_offset(-250);

        let mut line = track();
        line.granularity = SyncGranularity::Line;
        line.lines[0].words.clear();
        line.source_track_id = Some("line".to_string());
        handle_resolved(
            &mut state,
            &mut coordinator,
            epoch,
            Ok(Some(ProviderAnswer::new(Provider::Lrclib, line))),
            false,
        );

        assert_eq!(state.lyrics_track().map(Tier::from_track), Some(Tier::Line));
        assert_eq!(state.user_offset_ms, -250);
        assert_eq!(
            clock.raw_position_at(base + Duration::from_millis(500)),
            500
        );
        assert!(coordinator.cache().is_empty());

        let mut syllable = track();
        syllable.granularity = SyncGranularity::Syllable;
        syllable.source_track_id = Some("syllable".to_string());
        handle_resolved(
            &mut state,
            &mut coordinator,
            epoch,
            Ok(Some(ProviderAnswer::new(Provider::Lrclib, syllable))),
            true,
        );

        assert_eq!(
            state.lyrics_track().map(Tier::from_track),
            Some(Tier::Syllable)
        );
        assert_eq!(state.user_offset_ms, -250);
        assert_eq!(
            clock.raw_position_at(base + Duration::from_millis(500)),
            500
        );
        assert_eq!(coordinator.cache().len(), 1);
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn sync_picker_key_confirms_the_selected_line_as_the_track_offset() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        state.resize(120, 40);
        state.playback = PlaybackStatus::Playing;
        state.last_raw_ms = 1_250;
        state.last_effective_ms = 2_500;
        state.global_offset_ms = 100;
        state.lookahead_ms = 80;
        state.set_lyrics(SyncedTrack {
            lines: vec![
                LyricLine {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    role: LineRole::Primary,
                    text: "first".to_string(),
                    words: Vec::new(),
                    annotations: Vec::new(),
                },
                LyricLine {
                    start_ms: 2_000,
                    end_ms: 3_000,
                    role: LineRole::Primary,
                    text: "second".to_string(),
                    words: Vec::new(),
                    annotations: Vec::new(),
                },
            ],
            ..track()
        });
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            })
        };
        // Redundant on purpose: the stale fields must not be what Enter uses.
        state.last_raw_ms = 500;

        let opened = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            Instant::now(),
            press(KeyCode::Char('o')),
        );
        assert!(opened.offset_ms.is_none());
        assert!(state.sync_picker().is_some());

        let base = Instant::now();
        let key_time = base + Duration::from_millis(300);
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, base);
        clock.on_seeked(1_250, base);

        let mut with_clock = |state: &mut UiState, event| {
            handle_input_with_runtime(
                state,
                None,
                &mut coordinator,
                &mut offsets,
                InputContext {
                    config_file: None,
                    clock: Some(&clock),
                },
                key_time,
                event,
            )
        };
        let confirmed = with_clock(&mut state, press(KeyCode::Enter));
        // The clock reads 1,550 ms at the key press, not the 1,250 that the
        // last redraw left behind.
        assert_eq!(confirmed.offset_ms, Some(1_550 - 100 - 2_000));
        assert!(state.sync_picker().is_none());
    }

    #[test]
    fn player_keys_send_commands_only_with_an_active_player() {
        use crossterm::event::KeyCode;

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let mut press = |state: &mut UiState, code: KeyCode| {
            handle_input(
                state,
                &mut coordinator,
                &mut offsets,
                None,
                Instant::now(),
                Event::Key(code.into()),
            )
            .control
        };

        assert_eq!(press(&mut state, KeyCode::Char(' ')), None);
        assert_eq!(state.banner().unwrap().0, "No active player");

        state.active_player = Some(PlayerSnapshot {
            id: "org.mpris.MediaPlayer2.mpv".to_string(),
            kind: crate::media::PlayerKind::Native,
            backend: crate::media::BackendKind::Mpris,
        });
        for (code, command) in [
            (KeyCode::Char(' '), PlayerCommand::PlayPause),
            (KeyCode::Char('n'), PlayerCommand::Next),
            (KeyCode::Char('p'), PlayerCommand::Previous),
            (KeyCode::Left, PlayerCommand::SeekBy { delta_ms: -5_000 }),
            (KeyCode::Right, PlayerCommand::SeekBy { delta_ms: 5_000 }),
        ] {
            assert_eq!(press(&mut state, code), Some(command));
        }

        state.set_no_player();
        assert_eq!(press(&mut state, KeyCode::Char('n')), None);
    }

    #[test]
    fn jump_key_seeks_to_the_selected_line_even_while_paused() {
        use crossterm::event::KeyCode;

        let mut state = UiState::new();
        state.resize(120, 40);
        state.active_player = Some(PlayerSnapshot {
            id: "mpd".to_string(),
            kind: crate::media::PlayerKind::Native,
            backend: crate::media::BackendKind::Mpd,
        });
        let meta = TrackMeta {
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album: None,
            duration_ms: Some(200_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        state.set_lyrics(track());
        state.playback = PlaybackStatus::Paused;
        state.global_offset_ms = 100;
        state.user_offset_ms = 250;
        state.lookahead_ms = 80;
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let mut press = |state: &mut UiState, code: KeyCode| {
            handle_input(
                state,
                &mut coordinator,
                &mut offsets,
                None,
                Instant::now(),
                Event::Key(code.into()),
            )
        };

        press(&mut state, KeyCode::Char('o'));
        assert!(state.sync_picker().is_some());
        let outcome = press(&mut state, KeyCode::Char('g'));

        assert_eq!(
            outcome.control,
            Some(PlayerCommand::SeekTo {
                position_ms: 1_350,
                track: Box::new(meta),
            })
        );
        assert_eq!(outcome.offset_ms, None);
        assert_eq!(state.user_offset_ms, 250);
        assert!(state.sync_picker().is_none());
    }

    #[test]
    fn position_after_a_seek_moves_a_paused_clock_only_for_the_same_track() {
        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut clock = PlaybackClock::new();
        let now = Instant::now();
        clock.on_status_changed(PlaybackStatus::Paused, now);
        let mut deliver = |clock: &mut PlaybackClock, epoch, pos_ms| {
            handle_app_event(
                AppEvent::PlayerPosition { epoch, pos_ms },
                &mut state,
                &mut runtime,
                &mut coordinator,
                clock,
                None,
            );
        };

        deliver(&mut clock, 0, 61_000);
        assert_eq!(clock.raw_position_at(now), 61_000);
        deliver(&mut clock, 1, 5_000);
        assert_eq!(clock.raw_position_at(now), 61_000);
    }

    #[test]
    fn sync_picker_banner_does_not_claim_hidden_annotations_in_cylinder_show() {
        let mut state = UiState::new();
        state.display_mode = DisplayMode::Cylinder;
        state.cylinder_annotations = crate::ui::CylinderAnnotationMode::Show;
        state.style.annotations_show = false;
        assert!(!annotations_hidden_by_style(&state));

        state.cylinder_annotations = crate::ui::CylinderAnnotationMode::Auto;
        assert!(annotations_hidden_by_style(&state));

        state.style.annotations_show = true;
        assert!(!annotations_hidden_by_style(&state));
    }

    #[test]
    fn sync_picker_enter_while_paused_changes_nothing() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        state.resize(120, 40);
        state.playback = PlaybackStatus::Paused;
        state.set_lyrics(SyncedTrack {
            lines: vec![LyricLine {
                start_ms: 0,
                end_ms: 1_000,
                role: LineRole::Primary,
                text: "first".to_string(),
                words: Vec::new(),
                annotations: Vec::new(),
            }],
            ..track()
        });
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            })
        };

        handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            Instant::now(),
            press(KeyCode::Char('o')),
        );
        let confirmed = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            Instant::now(),
            press(KeyCode::Enter),
        );
        assert!(confirmed.offset_ms.is_none());
        assert_eq!(state.user_offset_ms, 0);
        assert!(state.sync_picker().is_some());
    }

    #[test]
    fn sync_picker_scope_blocks_global_hotkeys() {
        assert_eq!(
            resolve_key(
                crate::app::keys::KeyScope::SyncPicker,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Char('m'),
                    crossterm::event::KeyModifiers::NONE,
                )
            ),
            None
        );
        assert_eq!(
            resolve_key(
                crate::app::keys::KeyScope::SyncPicker,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                )
            ),
            Some(KeyAction::SyncPickerConfirm)
        );
    }

    #[test]
    fn handle_input_records_offset_in_coordinator_and_preserves_across_resolution() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let meta = crate::media::TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: Some("Parachutes".to_string()),
            duration_ms: Some(268_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let plan = coordinator.prepare_track(&meta);
        let epoch = match plan {
            TrackPlan::Fetch { epoch, .. } => epoch,
            other => panic!("expected fetch plan, got {other:?}"),
        };

        let key_event = Event::Key(KeyEvent {
            code: KeyCode::Char('['),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                None,
                Instant::now(),
                key_event
            )
            .quit
        );
        assert_eq!(state.user_offset_ms, -100);

        let canonical = coordinator.active_key().unwrap().clone();
        assert_eq!(offsets.offset_for(&canonical), -100);

        let mut lrc = track();
        lrc.user_offset_ms = 0;
        let answer = ProviderAnswer::new(Provider::Local, lrc);
        handle_resolved(&mut state, &mut coordinator, epoch, Ok(Some(answer)), true);

        assert_eq!(state.user_offset_ms, -100);
        let loaded = state.lyrics_track().expect("lyrics loaded");
        assert_eq!(loaded.user_offset_ms, -100);

        let reset_event = Event::Key(KeyEvent {
            code: KeyCode::Char('\\'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                None,
                Instant::now(),
                reset_event
            )
            .quit
        );
        assert_eq!(state.user_offset_ms, 0);
        assert_eq!(offsets.offset_for(&canonical), 0);
    }

    #[test]
    fn cylinder_speed_keys_adjust_and_reset_multiplier() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lyrachi-cylinder-speed-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('='))
            )
            .quit
        );
        assert_eq!(state.cylinder_speed_pct, 110);
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("speed_pct = 110"), "{saved}");

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('+'))
            )
            .quit
        );
        assert_eq!(state.cylinder_speed_pct, 120);

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('-'))
            )
            .quit
        );
        assert_eq!(state.cylinder_speed_pct, 110);

        for _ in 0..40 {
            assert!(
                !handle_input(
                    &mut state,
                    &mut coordinator,
                    &mut offsets,
                    Some(&config_file),
                    Instant::now(),
                    press(KeyCode::Char('-'))
                )
                .quit
            );
        }
        assert_eq!(state.cylinder_speed_pct, 50);

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('0'))
            )
            .quit
        );
        assert_eq!(state.cylinder_speed_pct, 100);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canvas3d_speed_keys_share_cylinder_bindings() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lyrachi-canvas3d-speed-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");

        let mut state = UiState::new();
        state.display_mode = DisplayMode::Canvas3D;
        state.set_terminal_unicode(true);
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('='))
            )
            .quit
        );
        assert_eq!(state.canvas3d_speed_pct, 110);
        assert_eq!(
            state.cylinder_speed_pct, 100,
            "cylinder must stay untouched"
        );
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("speed_pct = 110"), "{saved}");
        assert!(saved.contains("[ui.canvas3d]"), "{saved}");

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('0'))
            )
            .quit
        );
        assert_eq!(state.canvas3d_speed_pct, 100);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canvas3d_tilt_keys_adjust_and_persist() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lyrachi-canvas3d-tilt-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");

        let mut state = UiState::new();
        state.display_mode = DisplayMode::Canvas3D;
        state.set_terminal_unicode(true);
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('{'))
            )
            .quit
        );
        assert_eq!(state.canvas3d_tilt_deg, 55);
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("tilt_deg = 55"), "{saved}");
        assert!(saved.contains("[ui.canvas3d]"), "{saved}");

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('}'))
            )
            .quit
        );
        assert_eq!(state.canvas3d_tilt_deg, 60);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canvas3d_spawn_keys_adjust_and_persist() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lyrachi-canvas3d-spawn-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");

        let mut state = UiState::new();
        state.display_mode = DisplayMode::Canvas3D;
        state.set_terminal_unicode(true);
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('.'))
            )
            .quit
        );
        assert_eq!(state.canvas3d_spawn_y_pct, 84);
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("spawn_y_pct = 84"), "{saved}");
        assert!(saved.contains("[ui.canvas3d]"), "{saved}");

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char(','))
            )
            .quit
        );
        assert_eq!(state.canvas3d_spawn_y_pct, 82);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canvas3d_zoom_keys_adjust_and_persist() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lyrachi-canvas3d-zoom-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");

        let mut state = UiState::new();
        state.display_mode = DisplayMode::Canvas3D;
        state.set_terminal_unicode(true);
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('<'))
            )
            .quit
        );
        assert_eq!(state.canvas3d_zoom_pct, 90);
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("zoom_pct = 90"), "{saved}");
        assert!(saved.contains("[ui.canvas3d]"), "{saved}");

        assert!(
            !handle_input(
                &mut state,
                &mut coordinator,
                &mut offsets,
                Some(&config_file),
                Instant::now(),
                press(KeyCode::Char('>'))
            )
            .quit
        );
        assert_eq!(state.canvas3d_zoom_pct, 100);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refetch_key_clears_l1_and_preserves_user_offset() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let meta = crate::media::TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: Some("Parachutes".to_string()),
            duration_ms: Some(268_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let epoch = match coordinator.prepare_track(&meta) {
            TrackPlan::Fetch { epoch, .. } => epoch,
            other => panic!("expected fetch plan, got {other:?}"),
        };
        coordinator.record_user_offset(-200);
        handle_resolved(
            &mut state,
            &mut coordinator,
            epoch,
            Ok(Some(ProviderAnswer::new(Provider::Local, track()))),
            true,
        );
        assert_eq!(coordinator.cache().len(), 1);
        assert_eq!(state.user_offset_ms, -200);

        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('r'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
        let outcome = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            Instant::now(),
            event,
        );

        assert!(!outcome.quit);
        assert!(state.refetching);
        assert!(coordinator.cache().is_empty());
        let refetch_epoch = match outcome.refetch.expect("r should produce a refetch plan") {
            TrackPlan::Fetch {
                epoch: refetch_epoch,
                user_offset_ms,
                query,
                cancel,
                bypass_cache,
            } => {
                assert_eq!(refetch_epoch, epoch + 1);
                assert_eq!(user_offset_ms, -200);
                assert_eq!(query.canonical, coordinator.active_key().unwrap().clone());
                assert!(!cancel.is_cancelled());
                assert!(bypass_cache);
                refetch_epoch
            }
            other => panic!("expected refetch plan, got {other:?}"),
        };

        handle_resolved(
            &mut state,
            &mut coordinator,
            refetch_epoch,
            Ok(Some(ProviderAnswer::new(Provider::Local, track()))),
            true,
        );
        assert!(!state.refetching);
        assert_eq!(coordinator.cache().len(), 1);
    }

    #[test]
    fn refetch_key_without_active_track_shows_banner_and_does_not_refetch() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let now = Instant::now();

        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('r'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });

        let outcome = handle_input(&mut state, &mut coordinator, &mut offsets, None, now, event);

        assert!(!outcome.quit);
        assert!(!state.refetching);
        assert!(outcome.refetch.is_none());
        assert_eq!(state.banner_message(), Some("No track to refetch"));
    }

    #[test]
    fn rapid_refetch_cancels_previous_refetch_epoch() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let meta = crate::media::TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: Some("Parachutes".to_string()),
            duration_ms: Some(268_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let _ = coordinator.prepare_track(&meta);
        coordinator.record_user_offset(150);

        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('r'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });

        let outcome_1 = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            Instant::now(),
            event.clone(),
        );
        let (epoch_1, token_1) = match outcome_1.refetch.unwrap() {
            TrackPlan::Fetch { epoch, cancel, .. } => (epoch, cancel),
            other => panic!("expected fetch plan, got {other:?}"),
        };
        assert!(!token_1.is_cancelled());
        assert!(state.refetching);

        let outcome_2 = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            Instant::now(),
            event,
        );
        let (epoch_2, token_2) = match outcome_2.refetch.unwrap() {
            TrackPlan::Fetch { epoch, cancel, .. } => (epoch, cancel),
            other => panic!("expected fetch plan, got {other:?}"),
        };
        assert!(token_1.is_cancelled());
        assert!(!token_2.is_cancelled());
        assert_eq!(epoch_2, epoch_1 + 1);
        assert!(state.refetching);

        handle_resolved(
            &mut state,
            &mut coordinator,
            epoch_1,
            Ok(Some(ProviderAnswer::new(Provider::Local, track()))),
            true,
        );
        assert!(state.refetching);
        assert!(coordinator.cache().is_empty());

        handle_resolved(
            &mut state,
            &mut coordinator,
            epoch_2,
            Ok(Some(ProviderAnswer::new(Provider::Local, track()))),
            true,
        );
        assert!(!state.refetching);
        assert_eq!(coordinator.cache().len(), 1);
        assert_eq!(state.user_offset_ms, 150);
    }

    #[test]
    fn layout_keys_toggle_and_persist_preferences() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lyrachi-layout-keys-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");

        let mut state = UiState::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let press = |state: &mut UiState,
                     coordinator: &mut ResolveCoordinator,
                     offsets: &mut DebouncedOffsetWriter,
                     code: char| {
            let event = Event::Key(KeyEvent {
                code: KeyCode::Char(code),
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            });
            assert!(
                !handle_input(
                    state,
                    coordinator,
                    offsets,
                    Some(&config_file),
                    Instant::now(),
                    event
                )
                .quit
            );
        };

        press(&mut state, &mut coordinator, &mut offsets, 'f');
        assert!(state.is_fullscreen());
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("fullscreen = true"));
        assert!(saved.contains("show_header = true"));
        assert!(saved.contains("status_bar = \"bottom\""));

        press(&mut state, &mut coordinator, &mut offsets, 't');
        assert!(!state.is_fullscreen());
        assert!(state.show_header);
        press(&mut state, &mut coordinator, &mut offsets, 's');
        assert_eq!(state.status_bar, crate::config::StatusBarMode::Off);
        press(&mut state, &mut coordinator, &mut offsets, 's');
        assert_eq!(state.status_bar, crate::config::StatusBarMode::Bottom);

        press(&mut state, &mut coordinator, &mut offsets, 'm');
        assert_eq!(state.display_mode, crate::ui::DisplayMode::Block);
        press(&mut state, &mut coordinator, &mut offsets, 'w');
        assert!(!state.word_highlight);
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("display_mode = \"block\""));
        assert!(saved.contains("word_highlight = false"));

        state.config_warning = Some("invalid config: unknown key".to_string());
        press(&mut state, &mut coordinator, &mut offsets, 's');
        assert_eq!(state.status_bar, crate::config::StatusBarMode::Off);
        assert_eq!(state.banner_message(), Some("invalid config: unknown key"));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn help_modal_routes_keys_and_freezes_background_ticks() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut gap_track = track();
        gap_track.lines[0].start_ms = 6_000;
        gap_track.lines[0].end_ms = 8_000;
        gap_track.lines[0].words[0].start_ms = 6_000;
        gap_track.lines[0].words[0].end_ms = 8_000;
        state.set_lyrics(gap_track);
        state.playback = PlaybackStatus::Playing;

        let now = Instant::now();
        let mut clock = PlaybackClock::new();
        clock.on_status_changed(PlaybackStatus::Playing, now);

        assert!(is_countdown_active(&state, &clock, now));
        assert_eq!(
            next_wait(&state, &clock, now, AnimationStatus::default()),
            Duration::from_millis(16)
        );

        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let key_event = |code: KeyCode, modifiers: KeyModifiers| {
            Event::Key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            })
        };

        // '?' opens Help modal
        let outcome = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Char('?'), KeyModifiers::SHIFT),
        );
        assert!(!outcome.quit);
        assert_eq!(state.modal, Some(UiModal::Help));
        assert!(!is_countdown_active(&state, &clock, now));
        assert_eq!(
            next_wait(
                &state,
                &clock,
                now,
                AnimationStatus {
                    effects_active: true,
                    wipe_active: true,
                    countdown_active: true,
                    cylinder_active: false,
                    canvas3d_active: false,
                }
            ),
            Duration::from_secs(1)
        );

        // 'q' is blocked while Help modal is open
        let blocked_quit = handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Char('q'), KeyModifiers::NONE),
        );
        assert!(!blocked_quit.quit);
        assert_eq!(state.modal, Some(UiModal::Help));

        // Esc closes Help modal
        handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Esc, KeyModifiers::NONE),
        );
        assert_eq!(state.modal, None);
        assert!(is_countdown_active(&state, &clock, now));

        // Re-open with '?' and close again with '?'
        handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Char('?'), KeyModifiers::NONE),
        );
        assert_eq!(state.modal, Some(UiModal::Help));
        handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Char('?'), KeyModifiers::NONE),
        );
        assert_eq!(state.modal, None);
    }

    #[test]
    fn tab_peeks_status_bar_and_next_wait_tracks_expiry_when_paused_or_idle() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut clock = PlaybackClock::new();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let t0 = Instant::now();
        let key_event = |code: KeyCode, modifiers: KeyModifiers| {
            Event::Key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            })
        };

        state.configure_status_bar(crate::config::StatusBarMode::Off);
        assert_eq!(state.status_bar_placement(), None);

        // Tab peeks at the hidden status bar for 3 seconds while Idle (Stopped)
        handle_input(
            &mut state,
            &mut coordinator,
            &mut offsets,
            None,
            t0,
            key_event(KeyCode::Tab, KeyModifiers::NONE),
        );
        assert_eq!(
            state.status_bar_placement(),
            Some(crate::ui::StatusBarPlacement::Bottom)
        );
        assert_eq!(state.status_bar, crate::config::StatusBarMode::Off);

        let wait_near_expiry = next_wait(
            &state,
            &clock,
            t0 + Duration::from_millis(2_750),
            AnimationStatus::default(),
        );
        assert_eq!(wait_near_expiry, Duration::from_millis(250));

        // Same while Paused
        clock.on_status_changed(PlaybackStatus::Paused, t0 + Duration::from_millis(2_800));
        let wait_paused = next_wait(
            &state,
            &clock,
            t0 + Duration::from_millis(2_800),
            AnimationStatus::default(),
        );
        assert_eq!(wait_paused, Duration::from_millis(200));

        state.expire_status_bar(t0 + Duration::from_secs(3));
        assert_eq!(state.status_bar_placement(), None);
    }

    #[test]
    fn search_input_isolates_global_hotkeys_and_edits_buffer() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let now = Instant::now();
        let meta = TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: None,
            duration_ms: Some(267_000),
            track_id: Some("track-1".to_string()),
            url: None,
        };
        let _ = coordinator.prepare_track(&meta);
        state.set_track(meta);
        state.open_search_input(String::new(), "Initial".to_string());

        let key_event = |code: KeyCode, modifiers: KeyModifiers| {
            Event::Key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            })
        };

        let text = "qrs mw?cS[]\\";
        for ch in text.chars() {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            let outcome = handle_input_test(
                &mut state,
                Some(&mut runtime),
                &mut coordinator,
                &mut offsets,
                None,
                now,
                key_event(KeyCode::Char(ch), mods),
            );
            assert!(!outcome.quit);
            assert!(outcome.refetch.is_none());
            assert!(outcome.menu.is_none());
        }

        assert_eq!(state.user_offset_ms, 0);
        assert!(state.show_header);
        assert_eq!(state.status_bar, crate::config::StatusBarMode::Bottom);
        assert!(!state.is_fullscreen());
        assert!(!state.refetching);

        let search = match &state.context_menu().unwrap().view {
            ContextMenuView::SearchInput(search) => search,
            other => panic!("expected SearchInput, got {other:?}"),
        };
        assert_eq!(search.artist, text);

        // Up switches back to Artist, Down switches to Title, Tab switches
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Down, KeyModifiers::NONE),
        );
        let search = match &state.context_menu().unwrap().view {
            ContextMenuView::SearchInput(search) => search,
            other => panic!("expected SearchInput, got {other:?}"),
        };
        assert_eq!(search.active_field, crate::ui::SearchField::Title);

        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Up, KeyModifiers::NONE),
        );
        let search = match &state.context_menu().unwrap().view {
            ContextMenuView::SearchInput(search) => search,
            other => panic!("expected SearchInput, got {other:?}"),
        };
        assert_eq!(search.active_field, crate::ui::SearchField::Artist);

        // Tab switches to Title field, Backspace edits Title, Enter submits StartSearch
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Tab, KeyModifiers::NONE),
        );
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Backspace, KeyModifiers::NONE),
        );
        let submit = handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            key_event(KeyCode::Enter, KeyModifiers::NONE),
        );
        match submit.menu {
            Some(MenuCommand::StartSearch { query, .. }) => {
                assert_eq!(query.title, "Initia");
            }
            other => panic!("expected StartSearch, got {other:?}"),
        }
    }

    #[test]
    fn manual_candidate_selection_bumps_epoch_and_rejects_stale_lyrics() {
        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let meta = TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: None,
            duration_ms: Some(267_000),
            track_id: Some("track-1".to_string()),
            url: None,
        };
        state.set_track(meta.clone());
        let (stale_epoch, key) = match coordinator.prepare_track(&meta) {
            TrackPlan::Fetch { epoch, query, .. } => (epoch, query.canonical),
            other => panic!("expected Fetch plan, got {other:?}"),
        };

        let mut manual_track = track();
        manual_track.source_provider = "lyricsplus".to_string();
        manual_track.source_track_id = Some("lp-99".to_string());
        let manual_answer =
            ProviderAnswer::new(crate::providers::Provider::LyricsPlus, manual_track);
        let summary = CandidateSummary {
            provider: crate::providers::Provider::LyricsPlus,
            source_track_id: Some("lp-99".to_string()),
            title: "Yellow".to_string(),
            artist: Some("Coldplay".to_string()),
            album: None,
            duration_ms: Some(267_000),
            tier: Tier::Word,
            confidence: 0.99,
            local_path: None,
            browse_hint: None,
            query_duration_ms: Some(267_000),
            query_user_offset_ms: 0,
            hydrated: Some(manual_answer.clone()),
        };

        state.open_candidate_loading("Coldplay - Yellow".to_string());
        let (req_id, _token) = runtime.next_menu_token();
        handle_search_candidates(
            &mut state,
            &mut runtime,
            &coordinator,
            req_id,
            key.clone(),
            Ok(vec![summary.clone()]),
        );
        assert_eq!(runtime.candidates.len(), 1);

        let (hydrate_req_id, _hydrate_token) = runtime.next_menu_token();
        let (new_epoch, _applied) = handle_candidate_hydrated(
            &mut state,
            &mut runtime,
            &mut coordinator,
            hydrate_req_id,
            key,
            &summary,
            Ok(Some(manual_answer)),
            None,
        )
        .expect("manual candidate should apply");
        assert!(new_epoch > stale_epoch);
        assert_eq!(state.modal, None);
        assert_eq!(state.source_provider(), Some("lyricsplus"));
        assert_eq!(state.pinned_source_label.as_deref(), Some("lyricsplus"));

        // Delayed response from previous resolve epoch must be discarded
        let mut stale_track = track();
        stale_track.source_provider = "lrclib".to_string();
        stale_track.source_track_id = Some("stale-1".to_string());
        let stale_answer = ProviderAnswer::new(crate::providers::Provider::Lrclib, stale_track);
        handle_resolved(
            &mut state,
            &mut coordinator,
            stale_epoch,
            Ok(Some(stale_answer)),
            true,
        );
        assert_eq!(state.source_provider(), Some("lyricsplus"));
    }

    #[test]
    fn menu_requests_cancel_on_esc_and_track_change() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut clock = PlaybackClock::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let (app_tx, _app_rx) = mpsc::channel(8);
        let now = Instant::now();

        let meta_a = TrackMeta {
            title: "Track A".to_string(),
            artist: "Artist A".to_string(),
            album: None,
            duration_ms: Some(180_000),
            track_id: None,
            url: None,
        };
        let meta_b = TrackMeta {
            title: "Track B".to_string(),
            artist: "Artist B".to_string(),
            album: None,
            duration_ms: Some(200_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta_a.clone());
        let _ = coordinator.prepare_track(&meta_a);
        state.open_candidate_loading("Artist A - Track A".to_string());
        let (_req_1, token_1) = runtime.next_menu_token();

        let esc = Event::Key(KeyEvent {
            code: KeyCode::Esc,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
        let esc_outcome = handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            esc,
        );
        assert!(matches!(esc_outcome.menu, Some(MenuCommand::CancelMenu)));
        runtime.cancel_menu_requests();
        assert!(token_1.is_cancelled());
        assert_eq!(state.modal, None);

        // Now start a search on Track A and switch to Track B
        state.open_candidate_loading("Artist A - Track A".to_string());
        let (req_2, token_2) = runtime.next_menu_token();
        let key_a = coordinator.active_key().cloned().unwrap();
        handle_media_with_runtime(
            MediaEvent::TrackChanged(meta_b),
            &mut state,
            &mut runtime,
            &mut clock,
            &mut coordinator,
            &app_tx,
            Resolution {
                resolver: None,
                cache: None,
            },
            now,
        );
        assert!(token_2.is_cancelled());
        assert_eq!(state.modal, None);

        // Late candidate list for Track A with req_2 must be ignored
        handle_search_candidates(
            &mut state,
            &mut runtime,
            &coordinator,
            req_2,
            key_a,
            Ok(Vec::new()),
        );
        assert_eq!(state.modal, None);
    }

    #[test]
    fn context_menu_reset_source_and_toggle_style_pin() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let now = Instant::now();
        let meta = TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: None,
            duration_ms: Some(267_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let _ = coordinator.prepare_track(&meta);
        state.pinned_source_label = Some("lrclib".to_string());

        let press = |code: KeyCode| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            })
        };

        // Open ContextMenu with 'c', move down 3x to TogglePinStyle, Enter
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(KeyCode::Char('c')),
        );
        for _ in 0..3 {
            handle_input_test(
                &mut state,
                Some(&mut runtime),
                &mut coordinator,
                &mut offsets,
                None,
                now,
                press(KeyCode::Down),
            );
        }
        let pin_out = handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(KeyCode::Enter),
        );
        assert_eq!(state.pinned_style.as_deref(), Some(DEFAULT_PINNED_STYLE));
        assert!(matches!(
            pin_out.menu,
            Some(MenuCommand::SetPinnedStyle { style: Some(_), .. })
        ));

        // Re-open with Enter, move down 2x to ResetPreferredSource, Enter
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(KeyCode::Enter),
        );
        for _ in 0..2 {
            handle_input_test(
                &mut state,
                Some(&mut runtime),
                &mut coordinator,
                &mut offsets,
                None,
                now,
                press(KeyCode::Down),
            );
        }
        let reset_out = handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(KeyCode::Enter),
        );
        assert_eq!(state.pinned_source_label, None);
        assert!(state.refetching);
        assert!(matches!(
            reset_out.menu,
            Some(MenuCommand::ClearPinAndRefetch(_))
        ));
    }

    #[test]
    fn lyricsplus_candidate_marked_active_when_source_track_id_is_none() {
        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let meta = TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: None,
            duration_ms: Some(267_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let key = match coordinator.prepare_track(&meta) {
            TrackPlan::Fetch { query, .. } => query.canonical,
            other => panic!("expected Fetch plan, got {other:?}"),
        };

        let mut lp_track = track();
        lp_track.source_provider = "lyricsplus".to_string();
        lp_track.source_track_id = None;
        state.set_lyrics(lp_track);

        let summary = CandidateSummary {
            provider: crate::providers::Provider::LyricsPlus,
            source_track_id: None,
            title: "Yellow".to_string(),
            artist: Some("Coldplay".to_string()),
            album: None,
            duration_ms: Some(267_000),
            tier: Tier::Word,
            confidence: 0.99,
            local_path: None,
            browse_hint: None,
            query_duration_ms: Some(267_000),
            query_user_offset_ms: 0,
            hydrated: None,
        };

        state.open_candidate_loading("Coldplay - Yellow".to_string());
        let (req_id, _token) = runtime.next_menu_token();
        handle_search_candidates(
            &mut state,
            &mut runtime,
            &coordinator,
            req_id,
            key,
            Ok(vec![summary]),
        );

        let menu = state.context_menu().expect("context menu open");
        match &menu.view {
            ContextMenuView::Candidates { items, .. } => {
                assert_eq!(items.len(), 1);
                assert!(
                    items[0].is_active,
                    "LyricsPlus candidate with None track ID should be marked is_active: true"
                );
            }
            other => panic!("expected Candidates view, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn reset_preferred_source_clears_pinned_preference_in_l2_cache() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "lyrachi-m32-reset-{}-{stamp}.db",
            std::process::id()
        ));
        let cache = CacheHandle::open(&db_path).unwrap();

        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let (app_tx, mut app_rx) = mpsc::channel(16);
        let now = Instant::now();
        let meta = TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: None,
            duration_ms: Some(267_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let key = match coordinator.prepare_track(&meta) {
            TrackPlan::Fetch { query, .. } => query.canonical,
            other => panic!("expected Fetch plan, got {other:?}"),
        };

        let answer = ProviderAnswer::new(crate::providers::Provider::Lrclib, track());
        let pref = crate::cache::TrackPreference::with_pinned_track(
            crate::providers::Provider::Lrclib,
            Some("123".to_string()),
            &answer.track,
            Some("builtin:dark".to_string()),
        )
        .unwrap();
        cache.set_track_preference(&key, pref).await.unwrap();
        state.pinned_source_label = Some("lrclib".to_string());
        state.pinned_style = Some("builtin:dark".to_string());

        let press = |code: crossterm::event::KeyCode| {
            Event::Key(crossterm::event::KeyEvent {
                code,
                modifiers: crossterm::event::KeyModifiers::NONE,
                kind: crossterm::event::KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };

        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(crossterm::event::KeyCode::Char('c')),
        );
        for _ in 0..2 {
            handle_input_test(
                &mut state,
                Some(&mut runtime),
                &mut coordinator,
                &mut offsets,
                None,
                now,
                press(crossterm::event::KeyCode::Down),
            );
        }
        let outcome = handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(crossterm::event::KeyCode::Enter),
        );
        assert_eq!(state.pinned_source_label, None);
        assert_eq!(state.pinned_style.as_deref(), Some("builtin:dark"));

        let command = outcome.menu.expect("expected menu command");
        apply_menu_command(
            command,
            &mut state,
            &mut runtime,
            &app_tx,
            Resolution {
                resolver: None,
                cache: Some(&cache),
            },
        );

        tokio::time::sleep(Duration::from_millis(100)).await;

        let stored = cache.get_track_preference(&key).await.unwrap();
        let stored_pref = stored.expect("preference row with preserved style must exist");
        assert_eq!(stored_pref.pinned_payload_json, None);
        assert_eq!(stored_pref.preferred_provider, None);
        assert_eq!(stored_pref.preferred_style.as_deref(), Some("builtin:dark"));

        while let Ok(event) = app_rx.try_recv() {
            handle_app_event(
                event,
                &mut state,
                &mut runtime,
                &mut coordinator,
                &mut PlaybackClock::new(),
                Some(&cache),
            );
        }
        assert_eq!(state.pinned_source_label, None);

        cache.shutdown().await.unwrap();
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
    }

    #[test]
    fn toggle_pin_style_ignores_stale_track_preference_loaded() {
        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let now = Instant::now();
        let meta = TrackMeta {
            title: "Yellow".to_string(),
            artist: "Coldplay".to_string(),
            album: None,
            duration_ms: Some(267_000),
            track_id: None,
            url: None,
        };
        state.set_track(meta.clone());
        let _ = coordinator.prepare_track(&meta);
        let epoch = coordinator.epoch();
        let key = coordinator.active_key().cloned().unwrap();
        let stale_rev = runtime.preference_revision;

        // Open menu, toggle pin style ON (simulated like apply_menu_command bumping revision)
        let press = |code: crossterm::event::KeyCode| {
            Event::Key(crossterm::event::KeyEvent {
                code,
                modifiers: crossterm::event::KeyModifiers::NONE,
                kind: crossterm::event::KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            })
        };
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(crossterm::event::KeyCode::Char('c')),
        );
        for _ in 0..3 {
            handle_input_test(
                &mut state,
                Some(&mut runtime),
                &mut coordinator,
                &mut offsets,
                None,
                now,
                press(crossterm::event::KeyCode::Down),
            );
        }
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            press(crossterm::event::KeyCode::Enter),
        );
        runtime.bump_preference_revision();
        assert_eq!(state.pinned_style.as_deref(), Some(DEFAULT_PINNED_STYLE));

        // Late TrackPreferenceLoaded with old preference_revision must not overwrite pinned_style
        handle_track_preference_loaded(
            &mut state,
            &runtime,
            &coordinator,
            epoch,
            stale_rev,
            &key,
            None,
            None,
        );
        assert_eq!(state.pinned_style.as_deref(), Some(DEFAULT_PINNED_STYLE));
    }

    #[test]
    fn hidden_overlay_on_tiny_viewport_does_not_swallow_global_keys() {
        let mut state = UiState::new();
        let mut runtime = AppRuntime::default();
        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let now = Instant::now();

        state.open_help();
        assert_eq!(state.modal, Some(UiModal::Help));
        state.resize(15, 5);

        let quit_outcome = handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            Event::Key(crossterm::event::KeyEvent {
                code: crossterm::event::KeyCode::Char('q'),
                modifiers: crossterm::event::KeyModifiers::NONE,
                kind: crossterm::event::KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            }),
        );
        assert_eq!(state.modal, None);
        assert!(quit_outcome.quit);

        // Opening help on tiny viewport should show banner rather than invisible trap
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            None,
            now,
            Event::Key(crossterm::event::KeyEvent {
                code: crossterm::event::KeyCode::Char('?'),
                modifiers: crossterm::event::KeyModifiers::NONE,
                kind: crossterm::event::KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            }),
        );
        assert_eq!(state.modal, None);
        assert!(state.transient_banner.is_some());
    }

    #[test]
    fn hot_reload_applies_new_theme_and_retains_last_valid_profile_on_corruption_or_deletion() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("lyrachi-reload-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let style_file = dir.join("custom.toml");

        std::fs::write(
            &style_file,
            r#"
schema_version = 1
[palette]
accent = "cyan"
[lines.active]
fg = "$accent"
prefix = "> "
"#,
        )
        .unwrap();

        let mut state = UiState::new();
        let mut runtime = AppRuntime {
            base_style_name: "custom".to_string(),
            styles_dir: Some(dir.clone()),
            ..AppRuntime::default()
        };
        apply_active_style(&mut state, &runtime);
        assert_eq!(state.style.active_prefix, "> ");

        // 1. Atomic save / rename with new theme
        let temp_file = dir.join(".custom.toml.tmp");
        std::fs::write(
            &temp_file,
            r#"
schema_version = 1
[palette]
accent = "magenta"
[lines.active]
fg = "$accent"
prefix = ">> "
"#,
        )
        .unwrap();
        std::fs::rename(&temp_file, &style_file).unwrap();

        let now = Instant::now();
        reload_active_style(&mut state, &mut runtime, now);
        assert_eq!(state.style.active_prefix, ">> ");
        assert_eq!(state.style.accent, Some(ratatui::style::Color::Magenta));

        // 2. Corrupted file: retains previous valid profile and shows warning banner
        std::fs::write(&style_file, "invalid [[[ toml").unwrap();
        reload_active_style(&mut state, &mut runtime, now);
        assert_eq!(
            state.style.active_prefix, ">> ",
            "retains previous valid profile"
        );
        assert!(state.transient_banner.is_some());

        // 3. Deleted file: retains previous valid profile and shows warning banner
        let _ = std::fs::remove_file(&style_file);
        reload_active_style(&mut state, &mut runtime, now);
        assert_eq!(
            state.style.active_prefix, ">> ",
            "retains previous valid profile"
        );
        assert!(state.transient_banner.is_some());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shift_s_cycles_style_preset_and_persists() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("lyrachi-cycle-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");
        std::fs::write(&config_file, "[ui]\nstyle = \"builtin:default\"\n").unwrap();

        let mut state = UiState::new();
        let mut runtime = AppRuntime {
            base_style_name: "builtin:default".to_string(),
            styles_dir: Some(dir.join("styles")),
            ..AppRuntime::default()
        };
        apply_active_style(&mut state, &runtime);
        assert_eq!(runtime.base_style_name, "builtin:default");

        let mut coordinator = ResolveCoordinator::new();
        let mut offsets = DebouncedOffsetWriter::new(OffsetStore::in_memory());
        let now = Instant::now();

        // Press Shift+S
        handle_input_test(
            &mut state,
            Some(&mut runtime),
            &mut coordinator,
            &mut offsets,
            Some(&config_file),
            now,
            Event::Key(crossterm::event::KeyEvent {
                code: crossterm::event::KeyCode::Char('S'),
                modifiers: crossterm::event::KeyModifiers::NONE,
                kind: crossterm::event::KeyEventKind::Press,
                state: crossterm::event::KeyEventState::NONE,
            }),
        );

        assert_eq!(runtime.base_style_name, "builtin:dark");
        let saved = std::fs::read_to_string(&config_file).unwrap();
        assert!(saved.contains("style = \"builtin:dark\""), "{saved}");
        assert!(state.transient_banner.is_some());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn notify_watcher_debounces_atomic_rename_and_triggers_style_reload() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("lyrachi-notify-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let style_file = dir.join("live.toml");
        std::fs::write(
            &style_file,
            r#"
schema_version = 1
[lines.active]
prefix = "> "
"#,
        )
        .unwrap();

        let (app_tx, mut app_rx) = mpsc::channel(16);
        let (watcher, watcher_task) = spawn_style_watcher(Some(&dir), app_tx).unwrap();
        assert!(watcher.is_some());

        let mut state = UiState::new();
        let mut runtime = AppRuntime {
            base_style_name: "live".to_string(),
            styles_dir: Some(dir.clone()),
            watcher,
            ..AppRuntime::default()
        };
        apply_active_style(&mut state, &runtime);
        assert_eq!(state.style.active_prefix, "> ");

        // Perform an atomic rename in the watched directory.
        let temp_file = dir.join(".live.toml.tmp");
        std::fs::write(
            &temp_file,
            r#"
schema_version = 1
[lines.active]
prefix = "=> "
"#,
        )
        .unwrap();
        std::fs::rename(&temp_file, &style_file).unwrap();

        let event = tokio::time::timeout(Duration::from_secs(3), app_rx.recv())
            .await
            .expect("timed out waiting for notify event")
            .expect("watcher channel closed");
        assert!(matches!(event, AppEvent::StyleReloadRequested));

        let mut coordinator = ResolveCoordinator::new();
        handle_app_event(
            event,
            &mut state,
            &mut runtime,
            &mut coordinator,
            &mut PlaybackClock::new(),
            None,
        );
        assert_eq!(state.style.active_prefix, "=> ");

        if let Some(task) = watcher_task {
            task.abort();
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
