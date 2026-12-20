//! Background Tokio runtime & state machine coordinating process polling, LCU WS/REST, and Live API.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use crossbeam_channel::{unbounded, Receiver, Sender};
use futures_util::future::join_all;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle as TokioJoinHandle;
use tokio::time::{interval, MissedTickBehavior};
use tracing::{debug, info, warn};

use crate::lcu::{CurrentSummonerIdentity, GameflowSessionSnapshot, LcuClient, LcuWsEvent};
use crate::live::LiveClient;
use crate::models::{
    AppEvent, AppMode, ChampSelectState, EndOfGameStats, GameWindowModeInfo, ItemSetSyncRequest,
    ItemSetSyncStatus, LiveGameState, LoadingPlayerSlot, LoadingScreenSnapshot, LoadingTeamSide,
    RatingTitlesConfig, TeamSlot,
};
use crate::player_rating::{analyze_team_ratings, MatchFetchResult};
use crate::process::{
    detect_local_game_window_mode, window_mode_from_raw, LcuCredentials, ProcessMonitor,
    ProcessSnapshot,
};
use crate::sgp::{get_sgp_match_history_url, get_sgp_server_id, SgpClient};

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const CHAMP_SELECT_REST_POLL_INTERVAL: Duration = Duration::from_millis(1200);
const LIVE_API_POLL_INTERVAL: Duration = Duration::from_millis(600);
const LIVE_API_IDLE_TICK_DIVIDER: u8 = 3;
const MATCH_CACHE_TTL: Duration = Duration::from_secs(600);
const MATCH_CACHE_MAX_ENTRIES: usize = 64;
const AUTO_ACCEPT_MIN_DELAY_MS: u64 = 2_000;
const AUTO_ACCEPT_MAX_DELAY_MS: u64 = 5_000;

static AUTO_ACCEPT_RNG_SEQ: AtomicU64 = AtomicU64::new(1);

fn sample_os_random_u64() -> u64 {
    let seq = AUTO_ACCEPT_RNG_SEQ.fetch_add(1, Ordering::Relaxed);
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    // `RandomState::new()` draws fresh OS CSPRNG entropy (`BCryptGenRandom` on Windows).
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    hasher.write_u64(now_nanos);
    let mut z = hasher.finish().wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

/// Picks a millisecond-precise randomized ready-check delay in `2000..=5000 ms`,
/// guaranteeing a different duration from the immediately preceding trigger.
fn next_auto_accept_delay_ms(last_delay_ms: Option<u64>) -> u64 {
    let span = AUTO_ACCEPT_MAX_DELAY_MS - AUTO_ACCEPT_MIN_DELAY_MS + 1;
    let mut delay = AUTO_ACCEPT_MIN_DELAY_MS + (sample_os_random_u64() % span);
    if Some(delay) == last_delay_ms {
        let step = 1 + (sample_os_random_u64() % (span - 1));
        delay = AUTO_ACCEPT_MIN_DELAY_MS + ((delay - AUTO_ACCEPT_MIN_DELAY_MS + step) % span);
    }
    delay
}

/// Diagnostic snapshot exposed via `CoreHandle::diagnostics()` for UI/tray inspection.
#[derive(Debug, Clone, Default)]
pub struct CoreDiagnostics {
    pub mode: AppMode,
    pub lcu_pid: Option<u32>,
    pub lcu_port: Option<u16>,
    pub lcu_connected_ws: bool,
    pub in_champ_select: bool,
    pub game_pid: Option<u32>,
    pub game_running: bool,
    pub live_api_active: bool,
    pub is_elevated: bool,
    pub lcu_diagnostic: Option<String>,
    pub window_mode: GameWindowModeInfo,
    pub auto_accept_enabled: bool,
    pub auto_accept_count: u32,
}

#[derive(Debug, Default)]
struct CoreSharedState {
    mode: AppMode,
    snapshot: ProcessSnapshot,
    lcu_connected: bool,
    in_champ_select: bool,
    live_api_active: bool,
    last_lcu_error: Option<String>,
    window_mode: GameWindowModeInfo,
    auto_accept_enabled: bool,
    auto_accept_count: u32,
}

enum CoreCommand {
    SyncItemSet(ItemSetSyncRequest),
    RefreshWindowMode,
    SetAutoAccept(bool),
}

/// Control handle for querying core state and cleanly shutting down the background service.
pub struct CoreHandle {
    shutdown_tx: watch::Sender<bool>,
    cmd_tx: mpsc::UnboundedSender<CoreCommand>,
    shared: Arc<RwLock<CoreSharedState>>,
    join_handle: Option<JoinHandle<()>>,
}

impl CoreHandle {
    /// Returns the active overlay operating mode.
    pub fn current_mode(&self) -> AppMode {
        self.shared
            .read()
            .map(|guard| guard.mode)
            .unwrap_or_default()
    }

    /// Returns the latest observed process snapshot (`lcu_pid`, `game_pid`, etc.).
    pub fn process_snapshot(&self) -> ProcessSnapshot {
        self.shared
            .read()
            .map(|guard| guard.snapshot.clone())
            .unwrap_or_default()
    }

    /// Returns the currently observed `LeagueClientUx.exe` PID, if running.
    pub fn lcu_pid(&self) -> Option<u32> {
        self.shared
            .read()
            .ok()
            .and_then(|guard| guard.snapshot.lcu_pid)
    }

    /// Returns the currently observed `League of Legends.exe` PID, if running.
    pub fn game_pid(&self) -> Option<u32> {
        self.shared
            .read()
            .ok()
            .and_then(|guard| guard.snapshot.game_pid)
    }

    /// Returns whether the LCU WebSocket is currently connected.
    pub fn is_lcu_connected(&self) -> bool {
        self.shared
            .read()
            .map(|guard| guard.lcu_connected)
            .unwrap_or(false)
    }

    /// Returns full runtime diagnostics for debugging connection/mode state.
    pub fn diagnostics(&self) -> CoreDiagnostics {
        self.shared
            .read()
            .map(|guard| {
                let lcu_port = guard.snapshot.lcu.as_ref().map(|c| c.port);
                let lcu_diagnostic = guard.snapshot.lcu_diagnostic.clone().or_else(|| {
                    if !guard.in_champ_select && lcu_port.is_some() {
                        guard.last_lcu_error.clone()
                    } else {
                        None
                    }
                });

                CoreDiagnostics {
                    mode: guard.mode,
                    lcu_pid: guard.snapshot.lcu_pid,
                    lcu_port,
                    lcu_connected_ws: guard.lcu_connected,
                    in_champ_select: guard.in_champ_select,
                    game_pid: guard.snapshot.game_pid,
                    game_running: guard.snapshot.game_running,
                    live_api_active: guard.live_api_active,
                    is_elevated: guard.snapshot.is_elevated,
                    lcu_diagnostic,
                    window_mode: guard.window_mode.clone(),
                    auto_accept_enabled: guard.auto_accept_enabled,
                    auto_accept_count: guard.auto_accept_count,
                }
            })
            .unwrap_or_default()
    }

    /// Returns the latest detected League display window mode (`Fullscreen` / `NonFullscreen` / `Unknown`).
    pub fn window_mode(&self) -> GameWindowModeInfo {
        self.shared
            .read()
            .map(|guard| guard.window_mode.clone())
            .unwrap_or_default()
    }

    /// Queues an asynchronous LCU shop item-set sync for the active champion.
    pub fn sync_item_set(&self, req: ItemSetSyncRequest) {
        let _ = self.cmd_tx.send(CoreCommand::SyncItemSet(req));
    }

    /// Queues an immediate re-check of League's display `WindowMode` (`game.cfg` + LCU game-settings).
    pub fn refresh_window_mode(&self) {
        let _ = self.cmd_tx.send(CoreCommand::RefreshWindowMode);
    }

    /// Enables or disables automatic ready-check acceptance in the background coordinator.
    pub fn set_auto_accept(&self, enabled: bool) {
        if let Ok(mut guard) = self.shared.write() {
            guard.auto_accept_enabled = enabled;
        }
        let _ = self.cmd_tx.send(CoreCommand::SetAutoAccept(enabled));
    }

    /// Signals the background Tokio runtime to stop and joins its worker thread.
    pub fn shutdown(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CoreHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Spawns and owns the background `hex-core` coordinator service.
pub struct CoreRuntime;

impl CoreRuntime {
    /// Starts the background `hex-core` runtime on a dedicated OS thread with a 2-thread Tokio pool.
    pub fn spawn() -> Result<(Receiver<AppEvent>, CoreHandle)> {
        let (event_tx, event_rx) = unbounded::<AppEvent>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<CoreCommand>();
        let shared = Arc::new(RwLock::new(CoreSharedState::default()));
        let shared_clone = Arc::clone(&shared);

        let join_handle = thread::Builder::new()
            .name("hex-core-runtime".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        warn!(error = %err, "failed to create hex-core tokio runtime");
                        return;
                    }
                };

                rt.block_on(run_coordinator(event_tx, shutdown_rx, cmd_rx, shared_clone));
            })
            .context("failed to spawn hex-core-runtime thread")?;

        Ok((
            event_rx,
            CoreHandle {
                shutdown_tx,
                cmd_tx,
                shared,
                join_handle: Some(join_handle),
            },
        ))
    }
}

/// Convenience entrypoint starting the `hex-core` service and returning `(Receiver<AppEvent>, CoreHandle)`.
pub fn spawn_core_service() -> Result<(Receiver<AppEvent>, CoreHandle)> {
    CoreRuntime::spawn()
}

struct ChampPollOutcome {
    session: Result<Option<ChampSelectState>>,
    phase: Option<String>,
}

struct CoordinatorChannels {
    ws_event_tx: mpsc::UnboundedSender<LcuWsEvent>,
    gameflow_tx: mpsc::UnboundedSender<Option<(String, Option<i32>)>>,
    subset_tx: mpsc::UnboundedSender<Vec<i32>>,
    ratings_tx: mpsc::UnboundedSender<Vec<(String, MatchFetchResult)>>,
    loading_session_tx: mpsc::UnboundedSender<Option<GameflowSessionSnapshot>>,
    loading_ratings_tx: mpsc::UnboundedSender<Vec<(String, MatchFetchResult)>>,
    local_identity_tx: mpsc::UnboundedSender<Option<CurrentSummonerIdentity>>,
    window_mode_tx: mpsc::UnboundedSender<GameWindowModeInfo>,
    item_set_result_tx: mpsc::UnboundedSender<ItemSetSyncStatus>,
    auto_accept_result_tx: mpsc::UnboundedSender<bool>,
    eog_fallback_tx: mpsc::UnboundedSender<Option<EndOfGameStats>>,
}

struct CoordinatorState {
    event_tx: Sender<AppEvent>,
    shared: Arc<RwLock<CoreSharedState>>,
    mode: AppMode,
    snapshot: ProcessSnapshot,
    active_creds: Option<LcuCredentials>,
    active_lcu: Option<LcuClient>,
    lcu_connected: bool,
    in_champ_select: bool,
    live_api_active: bool,
    last_lcu_error: Option<String>,
    cached_game_mode: Option<String>,
    cached_queue_id: Option<i32>,
    cached_subset_champions: Vec<i32>,
    last_champ_select: Option<ChampSelectState>,
    local_puuid: Option<String>,
    local_identity: Option<CurrentSummonerIdentity>,
    window_mode: GameWindowModeInfo,
    window_mode_probe_in_flight: bool,
    window_mode_force_emit: bool,
    auto_accept_enabled: bool,
    auto_accept_in_flight: bool,
    last_auto_accept_at: Option<Instant>,
    last_auto_accept_delay_ms: Option<u64>,
    auto_accept_count: u32,
    eog_fetch_in_flight: bool,
    last_eog_fingerprint: Option<u64>,
    last_eog_emitted_at: Option<Instant>,
    last_ally_puuids: Vec<String>,
    last_champ_select_allies: Vec<LoadingPlayerSlot>,
    loading_session: Option<GameflowSessionSnapshot>,
    match_roster_session: Option<GameflowSessionSnapshot>,
    midgame_roster_fetched: bool,
    loading_active: bool,
    loading_session_fetch_in_flight: bool,
    loading_ratings_fetch_in_flight: bool,
    loading_incomplete_retries: u8,
    last_loading_rated_key: Vec<String>,
    live_match_started: bool,
    first_live_game_time: Option<f64>,
    gameflow_fetch_in_flight: bool,
    subset_fetch_in_flight: bool,
    match_cache: HashMap<String, (Instant, MatchFetchResult)>,
    last_rated_team_key: Vec<(i32, String)>,
    ratings_fetch_in_flight: bool,
    champ_poll_in_flight: bool,
    live_poll_in_flight: bool,
    ws_shutdown_tx: Option<watch::Sender<bool>>,
    ws_task: Option<TokioJoinHandle<()>>,
}

impl CoordinatorState {
    fn new(event_tx: Sender<AppEvent>, shared: Arc<RwLock<CoreSharedState>>) -> Self {
        Self {
            event_tx,
            shared,
            mode: AppMode::Dormant,
            snapshot: ProcessSnapshot::default(),
            active_creds: None,
            active_lcu: None,
            lcu_connected: false,
            in_champ_select: false,
            live_api_active: false,
            last_lcu_error: None,
            cached_game_mode: None,
            cached_queue_id: None,
            cached_subset_champions: Vec::new(),
            last_champ_select: None,
            local_puuid: None,
            local_identity: None,
            window_mode: GameWindowModeInfo::default(),
            window_mode_probe_in_flight: false,
            window_mode_force_emit: false,
            auto_accept_enabled: true,
            auto_accept_in_flight: false,
            last_auto_accept_at: None,
            last_auto_accept_delay_ms: None,
            auto_accept_count: 0,
            eog_fetch_in_flight: false,
            last_eog_fingerprint: None,
            last_eog_emitted_at: None,
            last_ally_puuids: Vec::new(),
            last_champ_select_allies: Vec::new(),
            loading_session: None,
            match_roster_session: None,
            midgame_roster_fetched: false,
            loading_active: false,
            loading_session_fetch_in_flight: false,
            loading_ratings_fetch_in_flight: false,
            loading_incomplete_retries: 0,
            last_loading_rated_key: Vec::new(),
            live_match_started: false,
            first_live_game_time: None,
            gameflow_fetch_in_flight: false,
            subset_fetch_in_flight: false,
            match_cache: HashMap::new(),
            last_rated_team_key: Vec::new(),
            ratings_fetch_in_flight: false,
            champ_poll_in_flight: false,
            live_poll_in_flight: false,
            ws_shutdown_tx: None,
            ws_task: None,
        }
    }

    fn stop_lcu_ws(&mut self) {
        if let Some(tx) = self.ws_shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.ws_task.take() {
            task.abort();
        }
    }

    fn sync_shared_and_mode(&mut self) {
        let next_mode = compute_mode(
            self.snapshot.game_running || self.live_api_active,
            self.active_lcu.is_some(),
            self.in_champ_select,
        );
        let mode_changed = next_mode != self.mode;
        self.mode = next_mode;

        if let Ok(mut guard) = self.shared.write() {
            guard.mode = self.mode;
            guard.snapshot = self.snapshot.clone();
            guard.lcu_connected = self.lcu_connected;
            guard.in_champ_select = self.in_champ_select;
            guard.live_api_active = self.live_api_active;
            guard.last_lcu_error = self.last_lcu_error.clone();
            guard.window_mode = self.window_mode.clone();
            guard.auto_accept_enabled = self.auto_accept_enabled;
            guard.auto_accept_count = self.auto_accept_count;
        }

        if mode_changed {
            info!(
                ?next_mode,
                game_running = self.snapshot.game_running,
                live_api_active = self.live_api_active,
                in_champ_select = self.in_champ_select,
                "overlay state machine mode transition"
            );
            let _ = self.event_tx.send(AppEvent::ModeChanged(next_mode));
        }
    }

    fn handle_process_snapshot(
        &mut self,
        next: ProcessSnapshot,
        channels: &CoordinatorChannels,
    ) {
        let prev_game_running = self.snapshot.game_running;
        let creds_changed = next.lcu != self.active_creds;
        self.snapshot = next;

        if prev_game_running && !self.snapshot.game_running {
            self.live_match_started = false;
            self.first_live_game_time = None;
            self.clear_loading_screen();
            self.clear_match_roster();
            self.trigger_window_mode_probe(channels);
        }

        if creds_changed {
            self.stop_lcu_ws();
            let was_connected = self.lcu_connected;
            self.lcu_connected = false;
            self.in_champ_select = false;
            self.last_lcu_error = None;
            self.cached_game_mode = None;
            self.cached_queue_id = None;
            self.cached_subset_champions.clear();
            self.last_champ_select = None;
            self.local_puuid = None;
            self.local_identity = None;
            self.last_ally_puuids.clear();
            self.last_champ_select_allies.clear();
            self.clear_loading_screen();
            self.clear_match_roster();
            self.loading_session_fetch_in_flight = false;
            self.loading_ratings_fetch_in_flight = false;
            self.live_match_started = false;
            self.first_live_game_time = None;
            self.gameflow_fetch_in_flight = false;
            self.subset_fetch_in_flight = false;
            self.match_cache.clear();
            self.last_rated_team_key.clear();
            self.ratings_fetch_in_flight = false;
            self.champ_poll_in_flight = false;
            self.active_lcu = None;
            self.active_creds = self.snapshot.lcu.clone();

            if was_connected {
                let _ = self.event_tx.send(AppEvent::LcuConnectionChanged(false));
            }

            if let Some(creds) = self.active_creds.clone() {
                match LcuClient::new(creds.port, &creds.token) {
                    Ok(client) => {
                        let (ws_stop_tx, ws_stop_rx) = watch::channel(false);
                        let ws_client = client.clone();
                        let tx = channels.ws_event_tx.clone();
                        let ws_task = tokio::spawn(async move {
                            ws_client.run_ws_loop(tx, ws_stop_rx).await;
                        });
                        self.ws_shutdown_tx = Some(ws_stop_tx);
                        self.ws_task = Some(ws_task);

                        let fetch_client = client.clone();
                        let tx_init = channels.ws_event_tx.clone();
                        tokio::spawn(async move {
                            emit_initial_champ_select(&fetch_client, &tx_init, true).await;
                        });

                        let id_client = client.clone();
                        let id_tx = channels.local_identity_tx.clone();
                        tokio::spawn(async move {
                            let resolved = id_client
                                .get_current_summoner_identity()
                                .await
                                .ok()
                                .flatten();
                            let _ = id_tx.send(resolved);
                        });

                        self.active_lcu = Some(client);
                        self.trigger_window_mode_probe(channels);
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to initialize LcuClient");
                        self.last_lcu_error = Some(format!("LcuClient 初始化失败: {err:#}"));
                    }
                }
            }
        }

        if self.snapshot.game_running
            && !self.live_match_started
            && self.loading_session.is_none()
            && !self.loading_session_fetch_in_flight
        {
            self.trigger_loading_session_fetch(channels);
        }

        self.sync_shared_and_mode();
    }

    fn normalize_champ_select(&mut self, mut state: ChampSelectState) -> ChampSelectState {
        if state.game_mode.is_empty() {
            if let Some(mode) = &self.cached_game_mode {
                state.game_mode = mode.clone();
            }
        } else {
            self.cached_game_mode = Some(state.game_mode.clone());
        }

        if state.queue_id.is_none() {
            state.queue_id = self.cached_queue_id;
        } else {
            self.cached_queue_id = state.queue_id;
        }

        if state.local_champion_id > 0 {
            state.subset_champions.clear();
        } else if !state.subset_champions.is_empty() {
            self.cached_subset_champions = state.subset_champions.clone();
        } else if !self.cached_subset_champions.is_empty() {
            state.subset_champions = self.cached_subset_champions.clone();
        }

        state
    }

    fn clear_champ_select_state(&mut self) {
        self.in_champ_select = false;
        self.cached_game_mode = None;
        self.cached_queue_id = None;
        self.cached_subset_champions.clear();
        self.last_champ_select = None;
        self.gameflow_fetch_in_flight = false;
        self.subset_fetch_in_flight = false;
        self.last_rated_team_key.clear();
    }

    fn clear_loading_screen(&mut self) {
        let was_active = self.loading_active || self.loading_session.is_some();
        self.loading_session = None;
        self.loading_active = false;
        self.loading_incomplete_retries = 0;
        if was_active {
            let _ = self.event_tx.send(AppEvent::LoadingScreenCleared);
        }
    }

    fn clear_match_roster(&mut self) {
        self.match_roster_session = None;
        self.midgame_roster_fetched = false;
        self.last_loading_rated_key.clear();
    }

    fn trigger_loading_session_fetch(&mut self, channels: &CoordinatorChannels) {
        if (self.live_match_started && self.match_roster_session.is_some())
            || self.loading_session_fetch_in_flight
        {
            return;
        }
        let Some(client) = self.active_lcu.clone() else {
            return;
        };
        self.loading_session_fetch_in_flight = true;
        let tx = channels.loading_session_tx.clone();
        tokio::spawn(async move {
            let sess = client.get_gameflow_session().await.ok().flatten();
            let _ = tx.send(sess);
        });
    }

    fn handle_ws_event(&mut self, event: LcuWsEvent, channels: &CoordinatorChannels) {
        match event {
            LcuWsEvent::Connected => {
                self.last_lcu_error = None;
                if !self.lcu_connected {
                    self.lcu_connected = true;
                    let _ = self.event_tx.send(AppEvent::LcuConnectionChanged(true));
                }
                if let Some(client) = self.active_lcu.clone() {
                    let tx = channels.ws_event_tx.clone();
                    let init_client = client.clone();
                    tokio::spawn(async move {
                        emit_initial_champ_select(&init_client, &tx, true).await;
                    });
                    if self.local_identity.is_none() {
                        let id_tx = channels.local_identity_tx.clone();
                        tokio::spawn(async move {
                            let resolved = client
                                .get_current_summoner_identity()
                                .await
                                .ok()
                                .flatten();
                            let _ = id_tx.send(resolved);
                        });
                    }
                    self.trigger_window_mode_probe(channels);
                }
            }
            LcuWsEvent::Disconnected => {
                if self.lcu_connected {
                    self.lcu_connected = false;
                    let _ = self.event_tx.send(AppEvent::LcuConnectionChanged(false));
                }
            }
            LcuWsEvent::WsError(msg) => {
                self.last_lcu_error = Some(msg);
            }
            LcuWsEvent::GameflowPhase(phase) => {
                debug!(%phase, "LCU gameflow phase changed");
                if phase == "ChampSelect" {
                    let entered = !self.in_champ_select;
                    self.in_champ_select = true;
                    self.live_match_started = false;
                    self.first_live_game_time = None;
                    self.clear_loading_screen();
                    self.clear_match_roster();
                    if entered {
                        self.trigger_window_mode_probe(channels);
                    }
                    if self.last_champ_select.is_none() {
                        if let Some(client) = self.active_lcu.clone() {
                            let tx = channels.ws_event_tx.clone();
                            tokio::spawn(async move {
                                emit_initial_champ_select(&client, &tx, false).await;
                            });
                        }
                    }
                } else if phase == "ReadyCheck" {
                    self.trigger_ready_check_poll_and_accept(channels);
                } else if is_loading_phase(&phase) {
                    self.clear_champ_select_state();
                    if !self.live_match_started {
                        self.trigger_loading_session_fetch(channels);
                    }
                } else if is_post_or_lobby_phase(&phase) {
                    self.clear_champ_select_state();
                    self.live_match_started = false;
                    self.first_live_game_time = None;
                    self.clear_loading_screen();
                    self.clear_match_roster();
                    if is_eog_phase(&phase) {
                        self.trigger_eog_fallback_fetch(channels);
                    }
                }
            }
            LcuWsEvent::GameflowSessionUpdated(session) => {
                debug!(
                    phase = %session.phase,
                    game_id = session.game_id,
                    team_one = session.team_one.len(),
                    team_two = session.team_two.len(),
                    "LCU gameflow session updated"
                );
                if session.phase == "ChampSelect" {
                    self.live_match_started = false;
                    self.first_live_game_time = None;
                    self.clear_loading_screen();
                    self.clear_match_roster();
                } else if is_loading_phase(&session.phase) {
                    self.clear_champ_select_state();
                    if self.live_match_started {
                        if self.match_roster_session.is_none() {
                            self.apply_midgame_roster_session(session, channels);
                        }
                    } else {
                        self.apply_loading_session(session, channels);
                    }
                } else if is_post_or_lobby_phase(&session.phase) {
                    self.clear_champ_select_state();
                    self.live_match_started = false;
                    self.first_live_game_time = None;
                    self.clear_loading_screen();
                    self.clear_match_roster();
                }
            }
            LcuWsEvent::ChampSelectUpdated(raw_state) => {
                let entered = !self.in_champ_select;
                self.in_champ_select = true;
                self.last_lcu_error = None;
                self.live_match_started = false;
                self.first_live_game_time = None;
                self.clear_loading_screen();
                self.clear_match_roster();
                if entered {
                    self.trigger_window_mode_probe(channels);
                }
                let state = self.normalize_champ_select(raw_state);

                if let Some(local_slot) = state
                    .my_team
                    .iter()
                    .find(|s| s.cell_id == state.local_player_cell_id && !s.puuid.is_empty())
                {
                    self.local_puuid = Some(local_slot.puuid.clone());
                }
                let ally_puuids: Vec<String> = state
                    .my_team
                    .iter()
                    .filter(|s| !s.puuid.is_empty())
                    .map(|s| s.puuid.clone())
                    .collect();
                if !ally_puuids.is_empty() {
                    self.last_ally_puuids = ally_puuids;
                }
                if !state.my_team.is_empty() {
                    self.last_champ_select_allies = state
                        .my_team
                        .iter()
                        .enumerate()
                        .map(|(slot_index, s)| LoadingPlayerSlot {
                            slot_index,
                            champion_id: if s.champion_id > 0 {
                                s.champion_id
                            } else {
                                s.pick_intent
                            },
                            puuid: s.puuid.clone(),
                            display_name: String::new(),
                        })
                        .collect();
                }

                if state.game_mode.is_empty() && !self.gameflow_fetch_in_flight {
                    if let Some(client) = self.active_lcu.clone() {
                        self.gameflow_fetch_in_flight = true;
                        let gf_tx = channels.gameflow_tx.clone();
                        tokio::spawn(async move {
                            let resolved = client
                                .get_current_game_mode_and_queue()
                                .await
                                .ok()
                                .flatten();
                            let _ = gf_tx.send(resolved);
                        });
                    }
                }

                if state.local_champion_id == 0
                    && self.cached_subset_champions.is_empty()
                    && !self.subset_fetch_in_flight
                {
                    if let Some(client) = self.active_lcu.clone() {
                        self.subset_fetch_in_flight = true;
                        let stx = channels.subset_tx.clone();
                        tokio::spawn(async move {
                            let ids = client.get_subset_champion_list().await.unwrap_or_default();
                            let _ = stx.send(ids);
                        });
                    }
                }

                self.last_champ_select = Some(state.clone());
                let _ = self.event_tx.send(AppEvent::ChampSelectUpdated(state));
                self.maybe_refresh_team_ratings(channels);
            }
            LcuWsEvent::SubsetChampionsUpdated(ids) => {
                self.apply_subset_champions(ids);
            }
            LcuWsEvent::ChampSelectEnded => {
                self.clear_champ_select_state();
            }
            LcuWsEvent::EndOfGameCaptured(stats) => {
                self.emit_eog_stats_deduped(stats);
            }
            LcuWsEvent::ReadyCheckUpdated {
                state,
                player_response,
            } => {
                self.maybe_trigger_auto_accept(&state, &player_response, channels);
            }
        }

        self.sync_shared_and_mode();
    }

    fn handle_champ_poll_result(
        &mut self,
        outcome: ChampPollOutcome,
        channels: &CoordinatorChannels,
    ) {
        self.champ_poll_in_flight = false;
        match outcome.session {
            Ok(Some(raw_session)) => {
                self.last_lcu_error = None;
                let normalized = self.normalize_champ_select(raw_session);
                if Some(&normalized) != self.last_champ_select.as_ref() {
                    self.handle_ws_event(LcuWsEvent::ChampSelectUpdated(normalized), channels);
                }
            }
            Ok(None) => {
                let cleared_err = self.last_lcu_error.take().is_some();
                let mut synced = false;
                match outcome.phase.as_deref() {
                    Some("ChampSelect") => {
                        if !self.in_champ_select {
                            info!("LCU gameflow-phase=ChampSelect detected via REST fallback");
                            self.in_champ_select = true;
                            self.live_match_started = false;
                            self.first_live_game_time = None;
                            self.clear_loading_screen();
                            self.clear_match_roster();
                            self.sync_shared_and_mode();
                            synced = true;
                        }
                    }
                    Some("ReadyCheck") => {
                        self.trigger_ready_check_poll_and_accept(channels);
                    }
                    Some(phase) if is_loading_phase(phase) => {
                        if self.in_champ_select {
                            self.handle_ws_event(LcuWsEvent::ChampSelectEnded, channels);
                            synced = true;
                        }
                        if !self.live_match_started && self.loading_session.is_none() {
                            self.trigger_loading_session_fetch(channels);
                        }
                    }
                    Some(phase) if is_post_or_lobby_phase(phase) => {
                        self.live_match_started = false;
                        self.first_live_game_time = None;
                        self.clear_loading_screen();
                        self.clear_match_roster();
                        if is_eog_phase(phase) {
                            self.trigger_eog_fallback_fetch(channels);
                        }
                        if self.in_champ_select {
                            self.handle_ws_event(LcuWsEvent::ChampSelectEnded, channels);
                            synced = true;
                        }
                    }
                    _ => {
                        if self.in_champ_select && outcome.phase.is_none() {
                            self.handle_ws_event(LcuWsEvent::ChampSelectEnded, channels);
                            synced = true;
                        }
                    }
                }
                if cleared_err && !synced {
                    self.sync_shared_and_mode();
                }
            }
            Err(err) => {
                warn!(error = %err, "LCU REST champ select poll fallback failed");
                self.last_lcu_error = Some(format!("LCU REST: {err:#}"));
                self.sync_shared_and_mode();
            }
        }
    }

    fn handle_live_poll_result(
        &mut self,
        result: Result<Option<LiveGameState>>,
        channels: &CoordinatorChannels,
    ) {
        self.live_poll_in_flight = false;
        match result {
            Ok(Some(mut live_state)) => {
                if !self.live_api_active {
                    info!(
                        game_mode = %live_state.game_mode,
                        game_time_secs = live_state.game_time_secs,
                        game_started_event = live_state.game_started_event,
                        "Live Client Data API (127.0.0.1:2999) detected active match"
                    );
                    self.live_api_active = true;
                }
                if self.first_live_game_time.is_none() {
                    self.first_live_game_time = Some(live_state.game_time_secs);
                }
                if !self.live_match_started
                    && should_mark_match_started(
                        live_state.game_time_secs,
                        live_state.game_started_event,
                        self.first_live_game_time,
                    )
                {
                    self.live_match_started = true;
                    info!(
                        game_time_secs = live_state.game_time_secs,
                        game_started_event = live_state.game_started_event,
                        first_live_game_time = ?self.first_live_game_time,
                        "match clock advancing; clearing loading screen"
                    );
                    self.clear_loading_screen();
                }
                if self.live_match_started
                    && self.match_roster_session.is_none()
                    && !self.midgame_roster_fetched
                    && !self.loading_session_fetch_in_flight
                    && self.active_lcu.is_some()
                {
                    self.midgame_roster_fetched = true;
                    self.trigger_loading_session_fetch(channels);
                }
                if live_state.active_champion_id.is_none() {
                    live_state.active_champion_id = self.resolve_local_champion_id();
                }
                let _ = self.event_tx.send(AppEvent::LiveGameUpdated(live_state));
                self.sync_shared_and_mode();
            }
            Ok(None) => {
                if !self.snapshot.game_running {
                    self.live_match_started = false;
                    self.first_live_game_time = None;
                    self.clear_loading_screen();
                    self.clear_match_roster();
                }
                if self.live_api_active {
                    self.live_api_active = false;
                    self.sync_shared_and_mode();
                }
            }
            Err(err) => {
                debug!(error = %err, "Live API poll failed");
                if !self.snapshot.game_running {
                    self.live_match_started = false;
                    self.first_live_game_time = None;
                    self.clear_loading_screen();
                    self.clear_match_roster();
                }
                if self.live_api_active {
                    self.live_api_active = false;
                    self.sync_shared_and_mode();
                }
            }
        }
    }

    fn handle_subset_resolved(&mut self, ids: Vec<i32>) {
        self.subset_fetch_in_flight = false;
        self.apply_subset_champions(ids);
    }

    fn apply_subset_champions(&mut self, ids: Vec<i32>) {
        self.cached_subset_champions = ids.clone();
        if self.in_champ_select {
            if let Some(mut session) = self.last_champ_select.clone() {
                if session.local_champion_id == 0 && session.subset_champions != ids {
                    session.subset_champions = ids;
                    debug!(ids = ?session.subset_champions, "resolved champ select subset cards");
                    self.last_champ_select = Some(session.clone());
                    let _ = self.event_tx.send(AppEvent::ChampSelectUpdated(session));
                }
            }
        }
    }

    fn prune_match_cache(&mut self, now: Instant) {
        self.match_cache
            .retain(|_, (ts, _)| now.saturating_duration_since(*ts) < MATCH_CACHE_TTL);
    }

    fn insert_match_cache(&mut self, puuid: String, result: MatchFetchResult, now: Instant) {
        if !matches!(result, MatchFetchResult::Ok(_) | MatchFetchResult::Private) {
            return;
        }
        self.prune_match_cache(now);
        if !self.match_cache.contains_key(&puuid) && self.match_cache.len() >= MATCH_CACHE_MAX_ENTRIES
        {
            if let Some(oldest_key) = self
                .match_cache
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.match_cache.remove(&oldest_key);
            }
        }
        self.match_cache.insert(puuid, (now, result));
    }

    fn maybe_refresh_team_ratings(&mut self, channels: &CoordinatorChannels) {
        if !self.in_champ_select {
            return;
        }
        let Some(session) = self.last_champ_select.clone() else {
            return;
        };
        if session.my_team.is_empty() {
            return;
        }
        let team_key: Vec<(i32, String)> = session
            .my_team
            .iter()
            .map(|s| (s.cell_id, s.puuid.clone()))
            .collect();
        if !team_key.iter().any(|(_, p)| !p.is_empty()) || team_key == self.last_rated_team_key {
            return;
        }

        let now = Instant::now();
        self.prune_match_cache(now);

        let mut cached_map: HashMap<String, MatchFetchResult> = HashMap::new();
        let mut uncached_puuids: Vec<String> = Vec::new();
        for slot in &session.my_team {
            if slot.puuid.is_empty() {
                continue;
            }
            if let Some((_, res)) = self.match_cache.get(&slot.puuid) {
                cached_map.insert(slot.puuid.clone(), res.clone());
            } else if !uncached_puuids.contains(&slot.puuid) {
                uncached_puuids.push(slot.puuid.clone());
            }
        }

        if uncached_puuids.is_empty() {
            self.last_rated_team_key = team_key;
            let snapshot =
                analyze_team_ratings(&session.my_team, &cached_map, &RatingTitlesConfig::default());
            let _ = self.event_tx.send(AppEvent::TeamRatingsUpdated(snapshot));
            return;
        }

        if self.ratings_fetch_in_flight {
            return;
        }

        let Some(client) = self.active_lcu.clone() else {
            return;
        };

        self.last_rated_team_key = team_key;
        self.ratings_fetch_in_flight = true;

        let loading_snap =
            analyze_team_ratings(&session.my_team, &cached_map, &RatingTitlesConfig::default());
        let _ = self.event_tx.send(AppEvent::TeamRatingsUpdated(loading_snap));

        let creds_region = self.active_creds.as_ref().and_then(|c| c.region.clone());
        let creds_rso = self
            .active_creds
            .as_ref()
            .and_then(|c| c.rso_platform_id.clone());
        spawn_sgp_match_fetch(
            client,
            creds_region,
            creds_rso,
            uncached_puuids,
            5,
            channels.ratings_tx.clone(),
        );
    }

    fn handle_ratings_resolved(
        &mut self,
        results: Vec<(String, MatchFetchResult)>,
        channels: &CoordinatorChannels,
    ) {
        self.ratings_fetch_in_flight = false;
        let now = Instant::now();
        let mut fresh_results: HashMap<String, MatchFetchResult> = HashMap::new();
        for (puuid, res) in results {
            fresh_results.insert(puuid.clone(), res.clone());
            self.insert_match_cache(puuid, res, now);
        }

        if self.in_champ_select {
            if let Some(session) = self.last_champ_select.clone() {
                let mut match_map: HashMap<String, MatchFetchResult> = HashMap::new();
                for slot in &session.my_team {
                    if slot.puuid.is_empty() {
                        continue;
                    }
                    if let Some(res) = fresh_results.get(&slot.puuid) {
                        match_map.insert(slot.puuid.clone(), res.clone());
                    } else if let Some((_, res)) = self.match_cache.get(&slot.puuid) {
                        match_map.insert(slot.puuid.clone(), res.clone());
                    }
                }
                let snapshot = analyze_team_ratings(
                    &session.my_team,
                    &match_map,
                    &RatingTitlesConfig::default(),
                );
                let _ = self.event_tx.send(AppEvent::TeamRatingsUpdated(snapshot));
            }
            self.maybe_refresh_team_ratings(channels);
        }
    }

    fn resolve_local_champion_id(&self) -> Option<i32> {
        self.loading_session
            .as_ref()
            .and_then(|sess| find_champion_id_for_puuid(self.local_puuid.as_deref(), sess))
            .or_else(|| {
                self.match_roster_session
                    .as_ref()
                    .and_then(|sess| find_champion_id_for_puuid(self.local_puuid.as_deref(), sess))
            })
            .or_else(|| {
                self.last_champ_select
                    .as_ref()
                    .map(|cs| cs.local_champion_id)
                    .filter(|&id| id > 0)
            })
    }

    fn build_loading_screen_snapshot(
        &mut self,
        session: &GameflowSessionSnapshot,
        fresh_results: Option<&HashMap<String, MatchFetchResult>>,
    ) -> LoadingScreenSnapshot {
        let now = Instant::now();
        self.prune_match_cache(now);

        let mut match_map: HashMap<String, MatchFetchResult> = HashMap::new();
        for slot in session.team_one.iter().chain(session.team_two.iter()) {
            if slot.puuid.is_empty() {
                continue;
            }
            if let Some(fresh) = fresh_results.and_then(|m| m.get(&slot.puuid)) {
                match_map.insert(slot.puuid.clone(), fresh.clone());
            } else if let Some((_, cached)) = self.match_cache.get(&slot.puuid) {
                match_map.insert(slot.puuid.clone(), cached.clone());
            }
        }

        let local_side = determine_local_side(
            self.local_puuid.as_deref(),
            &self.last_ally_puuids,
            &session.team_one,
            &session.team_two,
        );
        let local_champion_id = find_champion_id_for_puuid(self.local_puuid.as_deref(), session);
        let team_one_slots = loading_slots_to_team_slots(&session.team_one);
        let team_two_slots = loading_slots_to_team_slots(&session.team_two);
        let cfg = RatingTitlesConfig::default();
        let team_one_ratings = analyze_team_ratings(&team_one_slots, &match_map, &cfg);
        let team_two_ratings = analyze_team_ratings(&team_two_slots, &match_map, &cfg);

        LoadingScreenSnapshot {
            game_id: session.game_id,
            game_mode: session.game_mode.clone(),
            queue_id: session.queue_id,
            local_side,
            local_champion_id,
            team_one: session.team_one.clone(),
            team_two: session.team_two.clone(),
            team_one_ratings,
            team_two_ratings,
        }
    }

    fn apply_loading_session(
        &mut self,
        mut session: GameflowSessionSnapshot,
        channels: &CoordinatorChannels,
    ) {
        if self.live_match_started || (session.team_one.is_empty() && session.team_two.is_empty()) {
            return;
        }

        let raw_team_one = session.team_one.len();
        let raw_team_two = session.team_two.len();
        let local_side = determine_local_side(
            self.local_puuid.as_deref(),
            &self.last_ally_puuids,
            &session.team_one,
            &session.team_two,
        );
        match local_side {
            LoadingTeamSide::Blue => {
                session.team_one =
                    backfill_missing_allies(session.team_one, &self.last_champ_select_allies);
            }
            LoadingTeamSide::Red => {
                session.team_two =
                    backfill_missing_allies(session.team_two, &self.last_champ_select_allies);
            }
        }

        info!(
            raw_team_one,
            raw_team_two,
            team_one = session.team_one.len(),
            team_two = session.team_two.len(),
            ?local_side,
            "updated loading screen session"
        );

        let unchanged = self.loading_active && self.loading_session.as_ref() == Some(&session);
        self.loading_session = Some(session.clone());
        self.match_roster_session = Some(session.clone());
        self.midgame_roster_fetched = true;
        self.loading_active = true;

        if !unchanged {
            // 0ms instant emit: cached allies resolve immediately while uncached enemies show Loading.
            let snapshot = self.build_loading_screen_snapshot(&session, None);
            let _ = self.event_tx.send(AppEvent::LoadingScreenUpdated(snapshot));
        }

        self.maybe_refresh_loading_ratings(channels);
    }

    fn apply_midgame_roster_session(
        &mut self,
        mut session: GameflowSessionSnapshot,
        channels: &CoordinatorChannels,
    ) {
        if !self.live_match_started
            || (session.team_one.is_empty() && session.team_two.is_empty())
        {
            return;
        }

        let raw_team_one = session.team_one.len();
        let raw_team_two = session.team_two.len();
        let local_side = determine_local_side(
            self.local_puuid.as_deref(),
            &self.last_ally_puuids,
            &session.team_one,
            &session.team_two,
        );
        match local_side {
            LoadingTeamSide::Blue => {
                session.team_one =
                    backfill_missing_allies(session.team_one, &self.last_champ_select_allies);
            }
            LoadingTeamSide::Red => {
                session.team_two =
                    backfill_missing_allies(session.team_two, &self.last_champ_select_allies);
            }
        }

        info!(
            game_id = session.game_id,
            raw_team_one,
            raw_team_two,
            team_one = session.team_one.len(),
            team_two = session.team_two.len(),
            ?local_side,
            "updated midgame match roster session"
        );

        self.match_roster_session = Some(session.clone());
        self.midgame_roster_fetched = true;

        let snapshot = self.build_loading_screen_snapshot(&session, None);
        let _ = self.event_tx.send(AppEvent::MatchRosterUpdated(snapshot));
        self.maybe_refresh_loading_ratings(channels);
    }

    fn maybe_refresh_loading_ratings(&mut self, channels: &CoordinatorChannels) {
        let session = if self.loading_active && !self.live_match_started {
            self.loading_session.clone()
        } else if self.live_match_started {
            self.match_roster_session.clone()
        } else {
            None
        };
        let Some(session) = session else {
            return;
        };

        let now = Instant::now();
        self.prune_match_cache(now);

        let mut all_puuids: Vec<String> = Vec::new();
        let mut uncached_puuids: Vec<String> = Vec::new();
        for slot in session.team_one.iter().chain(session.team_two.iter()) {
            if slot.puuid.is_empty() {
                continue;
            }
            if !all_puuids.contains(&slot.puuid) {
                all_puuids.push(slot.puuid.clone());
            }
            if !self.match_cache.contains_key(&slot.puuid)
                && !uncached_puuids.contains(&slot.puuid)
            {
                uncached_puuids.push(slot.puuid.clone());
            }
        }

        if uncached_puuids.is_empty() {
            self.last_loading_rated_key = all_puuids;
            return;
        }
        if self.loading_ratings_fetch_in_flight || all_puuids == self.last_loading_rated_key {
            return;
        }

        let Some(client) = self.active_lcu.clone() else {
            return;
        };

        self.last_loading_rated_key = all_puuids;
        self.loading_ratings_fetch_in_flight = true;

        let creds_region = self.active_creds.as_ref().and_then(|c| c.region.clone());
        let creds_rso = self
            .active_creds
            .as_ref()
            .and_then(|c| c.rso_platform_id.clone());
        spawn_sgp_match_fetch(
            client,
            creds_region,
            creds_rso,
            uncached_puuids,
            10,
            channels.loading_ratings_tx.clone(),
        );
    }

    fn handle_loading_session_resolved(
        &mut self,
        session: Option<GameflowSessionSnapshot>,
        channels: &CoordinatorChannels,
    ) {
        self.loading_session_fetch_in_flight = false;
        if let Some(sess) = session {
            let has_teams = !sess.team_one.is_empty() || !sess.team_two.is_empty();
            if !self.live_match_started
                && (is_loading_phase(&sess.phase)
                    || (self.snapshot.game_running && has_teams))
            {
                self.apply_loading_session(sess, channels);
            } else if self.live_match_started
                && (self.snapshot.game_running || self.live_api_active)
                && self.match_roster_session.is_none()
                && has_teams
            {
                self.apply_midgame_roster_session(sess, channels);
            }
        }
    }

    fn handle_loading_ratings_resolved(
        &mut self,
        results: Vec<(String, MatchFetchResult)>,
        channels: &CoordinatorChannels,
    ) {
        self.loading_ratings_fetch_in_flight = false;
        let now = Instant::now();
        let mut fresh_results: HashMap<String, MatchFetchResult> = HashMap::new();
        for (puuid, res) in results {
            fresh_results.insert(puuid.clone(), res.clone());
            self.insert_match_cache(puuid, res, now);
        }

        if self.loading_active && !self.live_match_started {
            if let Some(session) = self.loading_session.clone() {
                let snapshot = self.build_loading_screen_snapshot(&session, Some(&fresh_results));
                let _ = self.event_tx.send(AppEvent::LoadingScreenUpdated(snapshot));
            }
            self.maybe_refresh_loading_ratings(channels);
        } else if let Some(session) = self.match_roster_session.clone() {
            let snapshot = self.build_loading_screen_snapshot(&session, Some(&fresh_results));
            let _ = self.event_tx.send(AppEvent::MatchRosterUpdated(snapshot));
            self.maybe_refresh_loading_ratings(channels);
        }
    }

    fn handle_local_identity_resolved(&mut self, identity: Option<CurrentSummonerIdentity>) {
        if let Some(id) = identity {
            let puuid = (!id.puuid.is_empty()).then(|| id.puuid.clone());
            self.local_identity = Some(id);
            if let Some(p) = puuid {
                let changed = self.local_puuid.as_deref() != Some(p.as_str());
                self.local_puuid = Some(p);
                if changed {
                    if self.loading_active && !self.live_match_started {
                        if let Some(session) = self.loading_session.clone() {
                            let snapshot = self.build_loading_screen_snapshot(&session, None);
                            let _ = self.event_tx.send(AppEvent::LoadingScreenUpdated(snapshot));
                        }
                    } else if let Some(session) = self.match_roster_session.clone() {
                        let snapshot = self.build_loading_screen_snapshot(&session, None);
                        let _ = self.event_tx.send(AppEvent::MatchRosterUpdated(snapshot));
                    }
                }
            }
        }
    }

    fn trigger_window_mode_probe(&mut self, channels: &CoordinatorChannels) {
        if self.window_mode_probe_in_flight {
            return;
        }
        self.window_mode_probe_in_flight = true;
        let lcu_client = self.active_lcu.clone();
        let lcu_pids = self.snapshot.lcu_pids.clone();
        let client_pids = self.snapshot.client_pids.clone();
        let game_pid = self.snapshot.game_pid;
        let tx = channels.window_mode_tx.clone();

        tokio::spawn(async move {
            let local_info = tokio::task::spawn_blocking(move || {
                detect_local_game_window_mode(&lcu_pids, &client_pids, game_pid)
            })
            .await
            .unwrap_or_default();

            let lcu_raw = if let Some(client) = lcu_client {
                client.get_game_settings_window_mode().await.ok().flatten()
            } else {
                None
            };

            let resolved = if let Some(raw) = lcu_raw {
                GameWindowModeInfo {
                    mode: window_mode_from_raw(raw),
                    source: "lcu_game_settings".to_owned(),
                    config_path: local_info.config_path,
                }
            } else {
                local_info
            };

            let _ = tx.send(resolved);
        });
    }

    fn handle_window_mode_resolved(&mut self, next: GameWindowModeInfo) {
        self.window_mode_probe_in_flight = false;
        let force_emit = std::mem::take(&mut self.window_mode_force_emit);
        let changed = self.window_mode != next;
        self.window_mode = next.clone();
        if let Ok(mut guard) = self.shared.write() {
            guard.window_mode = next.clone();
        }
        if changed || force_emit {
            info!(
                mode = ?next.mode,
                source = %next.source,
                has_config_path = next.config_path.is_some(),
                "detected League game WindowMode"
            );
            let _ = self.event_tx.send(AppEvent::GameWindowModeUpdated(next));
        }
    }

    fn maybe_trigger_auto_accept(
        &mut self,
        ready_state: &str,
        player_response: &str,
        channels: &CoordinatorChannels,
    ) {
        if !self.auto_accept_enabled
            || !ready_state.eq_ignore_ascii_case("InProgress")
            || !player_response.eq_ignore_ascii_case("None")
            || self.auto_accept_in_flight
        {
            return;
        }
        if self
            .last_auto_accept_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
        {
            return;
        }
        let Some(client) = self.active_lcu.clone() else {
            return;
        };
        let delay_ms = next_auto_accept_delay_ms(self.last_auto_accept_delay_ms);
        self.last_auto_accept_delay_ms = Some(delay_ms);
        self.auto_accept_in_flight = true;
        info!(
            delay_ms,
            "scheduled randomized auto-accept delay for matchmaking ready-check"
        );
        let shared = Arc::clone(&self.shared);
        let tx = channels.auto_accept_result_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let still_enabled = shared
                .read()
                .map(|guard| guard.auto_accept_enabled)
                .unwrap_or(false);
            if !still_enabled {
                debug!(delay_ms, "auto-accept disabled during delay; skipping");
                let _ = tx.send(false);
                return;
            }
            let ok = match client.get_ready_check().await {
                Ok(Some((state, response)))
                    if state.eq_ignore_ascii_case("InProgress")
                        && response.eq_ignore_ascii_case("None") =>
                {
                    match client.accept_ready_check().await {
                        Ok(()) => true,
                        Err(err) => {
                            debug!(error = %err, delay_ms, "auto-accept ready-check request failed");
                            false
                        }
                    }
                }
                _ => {
                    debug!(delay_ms, "ready-check no longer pending after randomized delay; skipping");
                    false
                }
            };
            let _ = tx.send(ok);
        });
    }

    fn trigger_ready_check_poll_and_accept(&mut self, channels: &CoordinatorChannels) {
        if !self.auto_accept_enabled || self.auto_accept_in_flight {
            return;
        }
        if self
            .last_auto_accept_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
        {
            return;
        }
        let Some(client) = self.active_lcu.clone() else {
            return;
        };
        let delay_ms = next_auto_accept_delay_ms(self.last_auto_accept_delay_ms);
        self.last_auto_accept_delay_ms = Some(delay_ms);
        self.auto_accept_in_flight = true;
        let shared = Arc::clone(&self.shared);
        let tx = channels.auto_accept_result_tx.clone();
        tokio::spawn(async move {
            let pending = matches!(
                client.get_ready_check().await,
                Ok(Some((ref state, ref response)))
                    if state.eq_ignore_ascii_case("InProgress")
                        && response.eq_ignore_ascii_case("None")
            );
            if !pending {
                let _ = tx.send(false);
                return;
            }
            info!(
                delay_ms,
                "scheduled randomized auto-accept delay for polled ready-check"
            );
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let still_enabled = shared
                .read()
                .map(|guard| guard.auto_accept_enabled)
                .unwrap_or(false);
            if !still_enabled {
                debug!(delay_ms, "auto-accept disabled during polled delay; skipping");
                let _ = tx.send(false);
                return;
            }
            let ok = match client.get_ready_check().await {
                Ok(Some((state, response)))
                    if state.eq_ignore_ascii_case("InProgress")
                        && response.eq_ignore_ascii_case("None") =>
                {
                    client.accept_ready_check().await.is_ok()
                }
                _ => false,
            };
            let _ = tx.send(ok);
        });
    }

    fn handle_auto_accept_finished(&mut self, accepted: bool) {
        self.auto_accept_in_flight = false;
        if accepted {
            self.last_auto_accept_at = Some(Instant::now());
            self.auto_accept_count = self.auto_accept_count.saturating_add(1);
            info!(
                auto_accept_count = self.auto_accept_count,
                delay_ms = ?self.last_auto_accept_delay_ms,
                "auto-accepted League matchmaking ready-check"
            );
            if let Ok(mut guard) = self.shared.write() {
                guard.auto_accept_count = self.auto_accept_count;
            }
            let _ = self
                .event_tx
                .send(AppEvent::AutoAcceptCountUpdated(self.auto_accept_count));
        } else {
            self.last_auto_accept_at = None;
        }
    }

    fn emit_eog_stats_deduped(&mut self, stats: EndOfGameStats) {
        if stats.participants.is_empty() && stats.local_player.is_none() {
            return;
        }
        if stats.match_fingerprint > 0
            && self.last_eog_fingerprint == Some(stats.match_fingerprint)
        {
            debug!("ignoring duplicate EOG stats block for same match");
            return;
        }
        if stats.match_fingerprint == 0
            && self
                .last_eog_emitted_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(20))
        {
            debug!("ignoring duplicate zero-fingerprint EOG stats block within 20s");
            return;
        }
        if stats.match_fingerprint > 0 {
            self.last_eog_fingerprint = Some(stats.match_fingerprint);
        }
        self.last_eog_emitted_at = Some(Instant::now());
        let _ = self.event_tx.send(AppEvent::EndOfGameCaptured(stats));
    }

    fn trigger_eog_fallback_fetch(&mut self, channels: &CoordinatorChannels) {
        if self.eog_fetch_in_flight {
            return;
        }
        if self
            .last_eog_emitted_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        let Some(client) = self.active_lcu.clone() else {
            return;
        };
        self.eog_fetch_in_flight = true;
        let tx = channels.eog_fallback_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let stats = client.get_eog_stats_block().await.ok().flatten();
            let _ = tx.send(stats);
        });
    }

    fn handle_eog_fallback_resolved(&mut self, stats: Option<EndOfGameStats>) {
        self.eog_fetch_in_flight = false;
        if let Some(s) = stats {
            self.emit_eog_stats_deduped(s);
        }
    }

    fn handle_core_command(&mut self, cmd: CoreCommand, channels: &CoordinatorChannels) {
        match cmd {
            CoreCommand::RefreshWindowMode => {
                self.window_mode_force_emit = true;
                self.trigger_window_mode_probe(channels);
            }
            CoreCommand::SetAutoAccept(enabled) => {
                self.auto_accept_enabled = enabled;
                if let Ok(mut guard) = self.shared.write() {
                    guard.auto_accept_enabled = enabled;
                }
                info!(enabled, "auto-accept ready-check setting updated");
            }
            CoreCommand::SyncItemSet(req) => {
                let Some(client) = self.active_lcu.clone() else {
                    let _ = self.event_tx.send(AppEvent::ItemSetSyncCompleted(
                        ItemSetSyncStatus {
                            champion_id: req.champion_id,
                            hero_name_zh: req.hero_name_zh,
                            success: false,
                            message: "未连接到 LOL 客户端 (LCU)".to_owned(),
                        },
                    ));
                    return;
                };

                let cached_identity = self
                    .local_identity
                    .clone()
                    .filter(|id| id.summoner_id > 0);
                let result_tx = channels.item_set_result_tx.clone();
                let id_tx = channels.local_identity_tx.clone();
                tokio::spawn(async move {
                    let identity = match cached_identity {
                        Some(id) => id,
                        None => match client.get_current_summoner_identity().await {
                            Ok(Some(id)) => {
                                let _ = id_tx.send(Some(id.clone()));
                                id
                            }
                            Ok(None) => {
                                let _ = result_tx.send(ItemSetSyncStatus {
                                    champion_id: req.champion_id,
                                    hero_name_zh: req.hero_name_zh,
                                    success: false,
                                    message: "未获取到当前召唤师信息".to_owned(),
                                });
                                return;
                            }
                            Err(err) => {
                                warn!(error = %err, "failed to resolve current summoner identity for item set sync");
                                let _ = result_tx.send(ItemSetSyncStatus {
                                    champion_id: req.champion_id,
                                    hero_name_zh: req.hero_name_zh,
                                    success: false,
                                    message: "读取召唤师信息失败".to_owned(),
                                });
                                return;
                            }
                        },
                    };

                    let status = match client.sync_hexrs_item_set(&identity, &req).await {
                        Ok(()) => {
                            info!(
                                champion_id = req.champion_id,
                                block_count = req.blocks.len(),
                                "synchronized Hexrs item set to League client shop"
                            );
                            ItemSetSyncStatus {
                                champion_id: req.champion_id,
                                hero_name_zh: req.hero_name_zh,
                                success: true,
                                message: "已同步至游戏内商店".to_owned(),
                            }
                        }
                        Err(err) => {
                            warn!(
                                error = %err,
                                champion_id = req.champion_id,
                                "failed to sync Hexrs item set to League client shop"
                            );
                            ItemSetSyncStatus {
                                champion_id: req.champion_id,
                                hero_name_zh: req.hero_name_zh,
                                success: false,
                                message: format!("同步失败: {err}"),
                            }
                        }
                    };
                    let _ = result_tx.send(status);
                });
            }
        }
    }

    fn handle_gameflow_resolved(&mut self, resolved: Option<(String, Option<i32>)>) {
        self.gameflow_fetch_in_flight = false;
        if let Some((mode, queue_id)) = resolved {
            self.cached_game_mode = Some(mode.clone());
            if queue_id.is_some() {
                self.cached_queue_id = queue_id;
            }
            if self.in_champ_select {
                if let Some(mut session) = self.last_champ_select.clone() {
                    let mut changed = false;
                    if session.game_mode.is_empty() {
                        session.game_mode = mode;
                        changed = true;
                    }
                    if session.queue_id.is_none() && queue_id.is_some() {
                        session.queue_id = queue_id;
                        changed = true;
                    }
                    if changed {
                        self.last_champ_select = Some(session.clone());
                        let _ = self.event_tx.send(AppEvent::ChampSelectUpdated(session));
                    }
                }
            }
        }
    }
}

fn is_loading_phase(phase: &str) -> bool {
    matches!(phase, "GameStart" | "InProgress" | "Reconnect")
}

fn is_eog_phase(phase: &str) -> bool {
    matches!(phase, "EndOfGame" | "PreEndOfGame" | "WaitingForStats")
}

fn is_post_or_lobby_phase(phase: &str) -> bool {
    matches!(
        phase,
        "None" | "Lobby" | "Matchmaking" | "EndOfGame" | "PreEndOfGame" | "WaitingForStats"
    )
}

fn should_mark_match_started(
    game_time_secs: f64,
    game_started_event: bool,
    first_seen_time: Option<f64>,
) -> bool {
    let advanced = first_seen_time
        .map(|t0| game_time_secs - t0 >= 1.5)
        .unwrap_or(false);
    (game_started_event && game_time_secs >= 1.5 && advanced)
        || (game_time_secs >= 5.0 && advanced)
}

fn backfill_missing_allies(
    mut team: Vec<LoadingPlayerSlot>,
    champ_select_allies: &[LoadingPlayerSlot],
) -> Vec<LoadingPlayerSlot> {
    if team.len() >= champ_select_allies.len() || champ_select_allies.is_empty() {
        for (idx, slot) in team.iter_mut().enumerate() {
            slot.slot_index = idx;
        }
        return team;
    }

    let mut used = vec![false; team.len()];
    let mut result = Vec::with_capacity(5);

    for ally in champ_select_allies {
        let matched_idx = if !ally.puuid.is_empty() {
            team.iter()
                .enumerate()
                .find(|(i, t)| !used[*i] && !t.puuid.is_empty() && t.puuid == ally.puuid)
                .map(|(i, _)| i)
        } else {
            None
        }
        .or_else(|| {
            if ally.champion_id > 0 {
                team.iter()
                    .enumerate()
                    .find(|(i, t)| !used[*i] && t.champion_id == ally.champion_id)
                    .map(|(i, _)| i)
            } else {
                None
            }
        });

        if let Some(i) = matched_idx {
            used[i] = true;
            let t = &team[i];
            let champion_id = if t.champion_id > 0 {
                t.champion_id
            } else {
                ally.champion_id
            };
            let puuid = if !t.puuid.is_empty() {
                t.puuid.clone()
            } else {
                ally.puuid.clone()
            };
            let display_name = if !t.display_name.is_empty() {
                t.display_name.clone()
            } else {
                ally.display_name.clone()
            };
            result.push(LoadingPlayerSlot {
                slot_index: result.len(),
                champion_id,
                puuid,
                display_name,
            });
        } else {
            result.push(LoadingPlayerSlot {
                slot_index: result.len(),
                champion_id: ally.champion_id,
                puuid: ally.puuid.clone(),
                display_name: ally.display_name.clone(),
            });
        }

        if result.len() >= 5 {
            break;
        }
    }

    for (i, t) in team.into_iter().enumerate() {
        if !used[i] && result.len() < 5 {
            result.push(LoadingPlayerSlot {
                slot_index: result.len(),
                champion_id: t.champion_id,
                puuid: t.puuid,
                display_name: t.display_name,
            });
        }
    }

    for (idx, slot) in result.iter_mut().enumerate() {
        slot.slot_index = idx;
    }
    result
}

fn find_champion_id_for_puuid(
    local_puuid: Option<&str>,
    session: &GameflowSessionSnapshot,
) -> Option<i32> {
    let lp = local_puuid.filter(|s| !s.is_empty())?;
    session
        .team_one
        .iter()
        .chain(session.team_two.iter())
        .find(|slot| slot.puuid == lp && slot.champion_id > 0)
        .map(|slot| slot.champion_id)
}

fn determine_local_side(
    local_puuid: Option<&str>,
    last_ally_puuids: &[String],
    team_one: &[LoadingPlayerSlot],
    team_two: &[LoadingPlayerSlot],
) -> LoadingTeamSide {
    if let Some(lp) = local_puuid.filter(|s| !s.is_empty()) {
        if team_one.iter().any(|s| s.puuid == lp) {
            return LoadingTeamSide::Blue;
        }
        if team_two.iter().any(|s| s.puuid == lp) {
            return LoadingTeamSide::Red;
        }
    }
    if !last_ally_puuids.is_empty() {
        let one_hits = team_one
            .iter()
            .filter(|s| !s.puuid.is_empty() && last_ally_puuids.iter().any(|a| a == &s.puuid))
            .count();
        let two_hits = team_two
            .iter()
            .filter(|s| !s.puuid.is_empty() && last_ally_puuids.iter().any(|a| a == &s.puuid))
            .count();
        if two_hits > one_hits {
            return LoadingTeamSide::Red;
        }
        if one_hits > 0 {
            return LoadingTeamSide::Blue;
        }
    }
    LoadingTeamSide::Blue
}

fn loading_slots_to_team_slots(slots: &[LoadingPlayerSlot]) -> Vec<TeamSlot> {
    slots
        .iter()
        .map(|s| TeamSlot {
            cell_id: s.slot_index as i32,
            champion_id: s.champion_id,
            pick_intent: 0,
            assigned_position: String::new(),
            puuid: s.puuid.clone(),
        })
        .collect()
}

fn spawn_sgp_match_fetch(
    client: LcuClient,
    creds_region: Option<String>,
    creds_rso: Option<String>,
    puuids: Vec<String>,
    max_players: usize,
    tx: mpsc::UnboundedSender<Vec<(String, MatchFetchResult)>>,
) {
    let to_fetch: Vec<String> = puuids.into_iter().take(max_players).collect();
    tokio::spawn(async move {
        let mut region = creds_region;
        let mut rso = creds_rso;
        let need_locale = region.is_none()
            || (region
                .as_deref()
                .map(|r| r.eq_ignore_ascii_case("TENCENT"))
                .unwrap_or(false)
                && rso.is_none());
        if need_locale {
            if let Ok(Some((loc_region, loc_rso))) = client.get_region_locale().await {
                if region.is_none() {
                    region = Some(loc_region);
                }
                if rso.is_none() {
                    rso = loc_rso;
                }
            }
        }

        let sgp_base = region
            .as_deref()
            .and_then(|r| get_sgp_server_id(r, rso.as_deref()))
            .and_then(|sid| get_sgp_match_history_url(&sid));
        let token = if sgp_base.is_some() {
            client.get_entitlements_token().await.ok().flatten()
        } else {
            None
        };
        let sgp_client = if sgp_base.is_some() && token.is_some() {
            SgpClient::new().ok()
        } else {
            None
        };

        let futs = to_fetch.into_iter().map(|puuid| {
            let lcu = client.clone();
            let sgp = sgp_client.clone();
            let tok = token.clone();
            async move {
                let res = if let (Some(base), Some(sgp_c), Some(access_tok)) =
                    (sgp_base, sgp.as_ref(), tok.as_deref())
                {
                    match sgp_c.fetch_kiwi_matches(base, access_tok, &puuid, 20).await {
                        MatchFetchResult::Unavailable(reason) => {
                            debug!(%puuid, %reason, "SGP unavailable; falling back to LCU match history");
                            lcu.get_kiwi_matches_fallback(&puuid).await
                        }
                        other => other,
                    }
                } else {
                    lcu.get_kiwi_matches_fallback(&puuid).await
                };
                (puuid, res)
            }
        });

        let results = join_all(futs).await;
        let _ = tx.send(results);
    });
}

async fn emit_initial_champ_select(
    client: &LcuClient,
    ws_event_tx: &mpsc::UnboundedSender<LcuWsEvent>,
    allow_phase_fallback: bool,
) {
    let mode_and_queue = match client.get_current_game_mode_and_queue().await {
        Ok(info) => info,
        Err(err) => {
            debug!(error = %err, "failed to fetch initial LCU game mode");
            None
        }
    };

    match client.get_champ_select_session().await {
        Ok(Some(mut session)) => {
            if let Some((mode, queue_id)) = mode_and_queue {
                if session.game_mode.is_empty() {
                    session.game_mode = mode;
                }
                if session.queue_id.is_none() {
                    session.queue_id = queue_id;
                }
            }
            if session.local_champion_id == 0 {
                let ids = client.get_subset_champion_list().await.unwrap_or_default();
                if !ids.is_empty() {
                    session.subset_champions = ids;
                }
            }
            let _ = ws_event_tx.send(LcuWsEvent::ChampSelectUpdated(session));
        }
        Ok(None) => {
            if allow_phase_fallback {
                if let Ok(Some(phase)) = client.get_gameflow_phase().await {
                    if phase == "ChampSelect" {
                        let _ = ws_event_tx.send(LcuWsEvent::GameflowPhase(phase));
                    } else if is_loading_phase(&phase) {
                        if let Ok(Some(sess)) = client.get_gameflow_session().await {
                            let _ = ws_event_tx.send(LcuWsEvent::GameflowSessionUpdated(sess));
                        } else {
                            let _ = ws_event_tx.send(LcuWsEvent::GameflowPhase(phase));
                        }
                    }
                }
            }
        }
        Err(err) => {
            warn!(error = %err, "failed to fetch initial LCU champ select session");
            let _ = ws_event_tx.send(LcuWsEvent::WsError(format!("LCU REST: {err:#}")));
        }
    }
}

fn compute_mode(in_game: bool, lcu_active: bool, in_champ_select: bool) -> AppMode {
    if in_game {
        AppMode::InGameOverlay
    } else if lcu_active && in_champ_select {
        AppMode::LobbyDocked
    } else {
        AppMode::Dormant
    }
}

async fn run_coordinator(
    event_tx: Sender<AppEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut cmd_rx: mpsc::UnboundedReceiver<CoreCommand>,
    shared: Arc<RwLock<CoreSharedState>>,
) {
    let mut monitor = ProcessMonitor::new();
    let live_client = match LiveClient::new() {
        Ok(client) => Some(client),
        Err(err) => {
            warn!(error = %err, "failed to create LiveClient; in-game telemetry disabled");
            None
        }
    };

    let (ws_event_tx, mut ws_event_rx) = mpsc::unbounded_channel::<LcuWsEvent>();
    let (gameflow_tx, mut gameflow_rx) = mpsc::unbounded_channel::<Option<(String, Option<i32>)>>();
    let (subset_tx, mut subset_rx) = mpsc::unbounded_channel::<Vec<i32>>();
    let (ratings_tx, mut ratings_rx) = mpsc::unbounded_channel::<Vec<(String, MatchFetchResult)>>();
    let (loading_session_tx, mut loading_session_rx) =
        mpsc::unbounded_channel::<Option<GameflowSessionSnapshot>>();
    let (loading_ratings_tx, mut loading_ratings_rx) =
        mpsc::unbounded_channel::<Vec<(String, MatchFetchResult)>>();
    let (local_identity_tx, mut local_identity_rx) =
        mpsc::unbounded_channel::<Option<CurrentSummonerIdentity>>();
    let (window_mode_tx, mut window_mode_rx) = mpsc::unbounded_channel::<GameWindowModeInfo>();
    let (item_set_result_tx, mut item_set_result_rx) =
        mpsc::unbounded_channel::<ItemSetSyncStatus>();
    let (auto_accept_result_tx, mut auto_accept_result_rx) = mpsc::unbounded_channel::<bool>();
    let (eog_fallback_tx, mut eog_fallback_rx) =
        mpsc::unbounded_channel::<Option<EndOfGameStats>>();
    let (champ_poll_tx, mut champ_poll_rx) = mpsc::unbounded_channel::<ChampPollOutcome>();
    let (live_poll_tx, mut live_poll_rx) =
        mpsc::unbounded_channel::<Result<Option<LiveGameState>>>();

    let channels = CoordinatorChannels {
        ws_event_tx,
        gameflow_tx,
        subset_tx,
        ratings_tx,
        loading_session_tx,
        loading_ratings_tx,
        local_identity_tx,
        window_mode_tx,
        item_set_result_tx,
        auto_accept_result_tx,
        eog_fallback_tx,
    };

    let mut state = CoordinatorState::new(event_tx.clone(), shared);

    // Perform an immediate initial process poll + WindowMode check so startup doesn't wait 1.5s.
    let initial_snapshot = monitor.poll();
    state.handle_process_snapshot(initial_snapshot, &channels);
    state.trigger_window_mode_probe(&channels);

    let mut process_tick = interval(PROCESS_POLL_INTERVAL);
    process_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    process_tick.tick().await;

    let mut champ_poll_tick = interval(CHAMP_SELECT_REST_POLL_INTERVAL);
    champ_poll_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    champ_poll_tick.tick().await;

    let mut live_tick = interval(LIVE_API_POLL_INTERVAL);
    live_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    live_tick.tick().await;
    let mut live_tick_counter: u8 = 0;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = process_tick.tick() => {
                let snapshot = monitor.poll();
                state.handle_process_snapshot(snapshot, &channels);
            }
            _ = champ_poll_tick.tick() => {
                let loading_incomplete = state.loading_active
                    && !state.live_match_started
                    && state.loading_incomplete_retries < 8
                    && state
                        .loading_session
                        .as_ref()
                        .map(|s| s.team_one.len() < 5 || s.team_two.len() < 5)
                        .unwrap_or(false);
                if state.snapshot.game_running
                    && !state.live_match_started
                    && state.loading_session.is_none()
                    && !state.loading_session_fetch_in_flight
                {
                    state.trigger_loading_session_fetch(&channels);
                } else if loading_incomplete && !state.loading_session_fetch_in_flight {
                    state.loading_incomplete_retries =
                        state.loading_incomplete_retries.saturating_add(1);
                    state.trigger_loading_session_fetch(&channels);
                } else if !state.snapshot.game_running
                    && !state.live_api_active
                    && !state.champ_poll_in_flight
                {
                    if let Some(client) = state.active_lcu.clone() {
                        state.champ_poll_in_flight = true;
                        let tx = champ_poll_tx.clone();
                        tokio::spawn(async move {
                            let mut session = client.get_champ_select_session().await;
                            if let Ok(Some(ref mut s)) = session {
                                if s.local_champion_id == 0 {
                                    let ids = client
                                        .get_subset_champion_list()
                                        .await
                                        .unwrap_or_default();
                                    if !ids.is_empty() {
                                        s.subset_champions = ids;
                                    }
                                }
                            }
                            let phase = if matches!(session, Ok(None)) {
                                client.get_gameflow_phase().await.ok().flatten()
                            } else {
                                None
                            };
                            let _ = tx.send(ChampPollOutcome { session, phase });
                        });
                    }
                }
            }
            _ = live_tick.tick() => {
                live_tick_counter = live_tick_counter.wrapping_add(1);
                let fast_poll = state.loading_active
                    || (state.snapshot.game_running && !state.live_match_started);
                if (fast_poll || live_tick_counter % LIVE_API_IDLE_TICK_DIVIDER == 0)
                    && !state.live_poll_in_flight
                {
                    if let Some(client) = live_client.clone() {
                        state.live_poll_in_flight = true;
                        let tx = live_poll_tx.clone();
                        tokio::spawn(async move {
                            let res = client.fetch_all_game_data().await;
                            let _ = tx.send(res);
                        });
                    }
                }
            }
            Some(ws_event) = ws_event_rx.recv() => {
                state.handle_ws_event(ws_event, &channels);
            }
            Some(champ_res) = champ_poll_rx.recv() => {
                state.handle_champ_poll_result(champ_res, &channels);
            }
            Some(live_res) = live_poll_rx.recv() => {
                state.handle_live_poll_result(live_res, &channels);
            }
            Some(resolved) = gameflow_rx.recv() => {
                state.handle_gameflow_resolved(resolved);
            }
            Some(ids) = subset_rx.recv() => {
                state.handle_subset_resolved(ids);
            }
            Some(ratings_res) = ratings_rx.recv() => {
                state.handle_ratings_resolved(ratings_res, &channels);
            }
            Some(loading_sess) = loading_session_rx.recv() => {
                state.handle_loading_session_resolved(loading_sess, &channels);
            }
            Some(loading_ratings) = loading_ratings_rx.recv() => {
                state.handle_loading_ratings_resolved(loading_ratings, &channels);
            }
            Some(local_identity) = local_identity_rx.recv() => {
                state.handle_local_identity_resolved(local_identity);
            }
            Some(window_mode) = window_mode_rx.recv() => {
                state.handle_window_mode_resolved(window_mode);
            }
            Some(item_set_status) = item_set_result_rx.recv() => {
                let _ = state
                    .event_tx
                    .send(AppEvent::ItemSetSyncCompleted(item_set_status));
            }
            Some(accepted) = auto_accept_result_rx.recv() => {
                state.handle_auto_accept_finished(accepted);
            }
            Some(eog_stats) = eog_fallback_rx.recv() => {
                state.handle_eog_fallback_resolved(eog_stats);
            }
            Some(cmd) = cmd_rx.recv() => {
                state.handle_core_command(cmd, &channels);
            }
        }
    }

    state.stop_lcu_ws();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_loading_slot(slot_index: usize, champion_id: i32, puuid: &str) -> LoadingPlayerSlot {
        LoadingPlayerSlot {
            slot_index,
            champion_id,
            puuid: puuid.to_owned(),
            display_name: String::new(),
        }
    }

    #[test]
    fn determines_local_side_from_puuid_and_ally_fallback() {
        let team_one = vec![
            make_loading_slot(0, 157, "p1"),
            make_loading_slot(1, 32, "p2"),
        ];
        let team_two = vec![
            make_loading_slot(0, 89, "p6"),
            make_loading_slot(1, 145, "p7"),
        ];

        assert_eq!(
            determine_local_side(Some("p1"), &[], &team_one, &team_two),
            LoadingTeamSide::Blue
        );
        assert_eq!(
            determine_local_side(Some("p7"), &[], &team_one, &team_two),
            LoadingTeamSide::Red
        );
        assert_eq!(
            determine_local_side(
                None,
                &["p6".to_owned(), "p7".to_owned()],
                &team_one,
                &team_two
            ),
            LoadingTeamSide::Red
        );
        assert_eq!(
            determine_local_side(None, &[], &team_one, &team_two),
            LoadingTeamSide::Blue
        );
    }

    fn make_test_channels() -> CoordinatorChannels {
        let (ws_event_tx, _ws_event_rx) = mpsc::unbounded_channel();
        let (gameflow_tx, _gameflow_rx) = mpsc::unbounded_channel();
        let (subset_tx, _subset_rx) = mpsc::unbounded_channel();
        let (ratings_tx, _ratings_rx) = mpsc::unbounded_channel();
        let (loading_session_tx, _loading_session_rx) = mpsc::unbounded_channel();
        let (loading_ratings_tx, _loading_ratings_rx) = mpsc::unbounded_channel();
        let (local_identity_tx, _local_identity_rx) = mpsc::unbounded_channel();
        let (window_mode_tx, _window_mode_rx) = mpsc::unbounded_channel();
        let (item_set_result_tx, _item_set_result_rx) = mpsc::unbounded_channel();
        let (auto_accept_result_tx, _auto_accept_result_rx) = mpsc::unbounded_channel();
        let (eog_fallback_tx, _eog_fallback_rx) = mpsc::unbounded_channel();
        CoordinatorChannels {
            ws_event_tx,
            gameflow_tx,
            subset_tx,
            ratings_tx,
            loading_session_tx,
            loading_ratings_tx,
            local_identity_tx,
            window_mode_tx,
            item_set_result_tx,
            auto_accept_result_tx,
            eog_fallback_tx,
        }
    }

    #[test]
    fn positive_live_game_time_clears_loading_screen() {
        let (event_tx, event_rx) = unbounded::<AppEvent>();
        let shared = Arc::new(RwLock::new(CoreSharedState::default()));
        let channels = make_test_channels();
        let mut state = CoordinatorState::new(event_tx, shared);
        let session = GameflowSessionSnapshot {
            phase: "GameStart".to_owned(),
            game_id: 42,
            game_mode: "KIWI".to_owned(),
            queue_id: Some(2400),
            team_one: vec![make_loading_slot(0, 157, "p1")],
            team_two: vec![make_loading_slot(0, 32, "p6")],
        };
        state.loading_active = true;
        state.loading_session = Some(session.clone());
        state.match_roster_session = Some(session);

        // Initial static 0.03s at 82% loading must NOT clear loading_active
        state.handle_live_poll_result(
            Ok(Some(LiveGameState {
                game_mode: "KIWI".to_owned(),
                game_time_secs: 0.03,
                game_started_event: false,
                ..Default::default()
            })),
            &channels,
        );
        assert!(state.loading_active);
        assert!(!state.live_match_started);

        // Stalled 0.03s still must NOT clear loading_active
        state.handle_live_poll_result(
            Ok(Some(LiveGameState {
                game_mode: "KIWI".to_owned(),
                game_time_secs: 0.03,
                game_started_event: true,
                ..Default::default()
            })),
            &channels,
        );
        assert!(state.loading_active);
        assert!(!state.live_match_started);

        // Once GameStart event is present and clock advances to 2.0s, loading screen clears
        // while preserving match_roster_session for the in-game Tab panel.
        state.handle_live_poll_result(
            Ok(Some(LiveGameState {
                game_mode: "KIWI".to_owned(),
                game_time_secs: 2.0,
                game_started_event: true,
                ..Default::default()
            })),
            &channels,
        );
        assert!(!state.loading_active);
        assert!(state.loading_session.is_none());
        assert!(state.match_roster_session.is_some());
        assert!(state.live_match_started);

        let emitted: Vec<AppEvent> = event_rx.try_iter().collect();
        assert!(emitted
            .iter()
            .any(|ev| matches!(ev, AppEvent::LoadingScreenCleared)));
    }

    #[test]
    fn late_ratings_after_match_start_emit_match_roster_updated_only() {
        let (event_tx, event_rx) = unbounded::<AppEvent>();
        let shared = Arc::new(RwLock::new(CoreSharedState::default()));
        let channels = make_test_channels();
        let mut state = CoordinatorState::new(event_tx, shared);
        let session = GameflowSessionSnapshot {
            phase: "GameStart".to_owned(),
            game_id: 777,
            game_mode: "KIWI".to_owned(),
            queue_id: Some(2400),
            team_one: vec![make_loading_slot(0, 157, "p1")],
            team_two: vec![make_loading_slot(0, 32, "p6")],
        };

        state.apply_loading_session(session, &channels);
        assert!(state.match_roster_session.is_some());
        assert!(state.midgame_roster_fetched);

        // Transition into live match so loading screen closes.
        state.handle_live_poll_result(
            Ok(Some(LiveGameState {
                game_mode: "KIWI".to_owned(),
                game_time_secs: 0.03,
                game_started_event: true,
                ..Default::default()
            })),
            &channels,
        );
        state.handle_live_poll_result(
            Ok(Some(LiveGameState {
                game_mode: "KIWI".to_owned(),
                game_time_secs: 2.5,
                game_started_event: true,
                ..Default::default()
            })),
            &channels,
        );
        assert!(!state.loading_active);
        assert!(state.live_match_started);
        assert!(state.match_roster_session.is_some());

        // Drain pre-arrival events.
        let _ = event_rx.try_iter().count();

        // Late enemy SGP rating arrives in-game: must emit MatchRosterUpdated and NEVER LoadingScreenUpdated.
        state.handle_loading_ratings_resolved(
            vec![("p6".to_owned(), MatchFetchResult::Private)],
            &channels,
        );

        let emitted: Vec<AppEvent> = event_rx.try_iter().collect();
        assert!(emitted.iter().any(|ev| matches!(
            ev,
            AppEvent::MatchRosterUpdated(snap)
                if snap.game_id == 777
                    && snap.team_two_ratings.slots.first().map(|s| s.status)
                        == Some(crate::models::SummonerRatingStatus::Private)
        )));
        assert!(!emitted
            .iter()
            .any(|ev| matches!(ev, AppEvent::LoadingScreenUpdated(_))));
    }

    #[test]
    fn clears_match_roster_on_champ_select_post_lobby_and_game_exit() {
        let (event_tx, _event_rx) = unbounded::<AppEvent>();
        let shared = Arc::new(RwLock::new(CoreSharedState::default()));
        let channels = make_test_channels();
        let mut state = CoordinatorState::new(event_tx, shared);
        let sample_session = || GameflowSessionSnapshot {
            phase: "InProgress".to_owned(),
            game_id: 888,
            game_mode: "KIWI".to_owned(),
            queue_id: Some(2400),
            team_one: vec![make_loading_slot(0, 157, "p1")],
            team_two: vec![make_loading_slot(0, 32, "p6")],
        };

        // 1. Entering ChampSelect clears match_roster_session and midgame_roster_fetched.
        state.match_roster_session = Some(sample_session());
        state.midgame_roster_fetched = true;
        state.handle_ws_event(
            LcuWsEvent::GameflowPhase("ChampSelect".to_owned()),
            &channels,
        );
        assert!(state.match_roster_session.is_none());
        assert!(!state.midgame_roster_fetched);

        // 2. Entering post-game / lobby phase clears match_roster_session and midgame_roster_fetched.
        state.match_roster_session = Some(sample_session());
        state.midgame_roster_fetched = true;
        state.handle_ws_event(LcuWsEvent::GameflowPhase("EndOfGame".to_owned()), &channels);
        assert!(state.match_roster_session.is_none());
        assert!(!state.midgame_roster_fetched);

        // 3. Game process exiting clears match_roster_session and midgame_roster_fetched.
        state.snapshot.game_running = true;
        state.live_match_started = true;
        state.match_roster_session = Some(sample_session());
        state.midgame_roster_fetched = true;
        state.handle_process_snapshot(
            ProcessSnapshot {
                game_running: false,
                ..Default::default()
            },
            &channels,
        );
        assert!(state.match_roster_session.is_none());
        assert!(!state.midgame_roster_fetched);
        assert!(!state.live_match_started);
    }

    #[test]
    fn build_loading_screen_snapshot_and_live_poll_inject_local_champion_id() {
        let (event_tx, event_rx) = unbounded::<AppEvent>();
        let shared = Arc::new(RwLock::new(CoreSharedState::default()));
        let channels = make_test_channels();
        let mut state = CoordinatorState::new(event_tx, shared);
        let session = GameflowSessionSnapshot {
            phase: "InProgress".to_owned(),
            game_id: 999,
            game_mode: "KIWI".to_owned(),
            queue_id: Some(2400),
            team_one: vec![make_loading_slot(0, 157, "p1")],
            team_two: vec![make_loading_slot(0, 134, "p6")],
        };
        state.local_puuid = Some("p6".to_owned());
        state.match_roster_session = Some(session.clone());

        let snapshot = state.build_loading_screen_snapshot(&session, None);
        assert_eq!(snapshot.local_side, LoadingTeamSide::Red);
        assert_eq!(snapshot.local_champion_id, Some(134));

        state.handle_live_poll_result(
            Ok(Some(LiveGameState {
                game_mode: "KIWI".to_owned(),
                game_time_secs: 120.0,
                active_champion_id: None,
                ..Default::default()
            })),
            &channels,
        );
        let emitted: Vec<AppEvent> = event_rx.try_iter().collect();
        assert!(emitted.iter().any(|ev| matches!(
            ev,
            AppEvent::LiveGameUpdated(live) if live.active_champion_id == Some(134)
        )));

        // When no loading/roster session is present, fall back to last_champ_select.local_champion_id.
        state.loading_session = None;
        state.match_roster_session = None;
        state.last_champ_select = Some(ChampSelectState {
            local_champion_id: 236,
            ..Default::default()
        });
        assert_eq!(state.resolve_local_champion_id(), Some(236));
    }

    #[test]
    fn backfill_missing_allies_restores_five_player_roster() {
        let champ_select_allies = vec![
            make_loading_slot(0, 157, "p1"),
            make_loading_slot(1, 32, "p2"),
            make_loading_slot(2, 89, "p3"),
            make_loading_slot(3, 145, "p4"),
            make_loading_slot(4, 54, "p5"),
        ];
        // Partial 3/5 LCU teamOne payload (with p3 having swapped to champion 432)
        let partial_team = vec![
            make_loading_slot(0, 157, "p1"),
            make_loading_slot(1, 432, "p3"),
            make_loading_slot(2, 54, "p5"),
        ];

        let restored = backfill_missing_allies(partial_team, &champ_select_allies);
        assert_eq!(restored.len(), 5);
        assert_eq!(restored[0].slot_index, 0);
        assert_eq!(restored[0].puuid, "p1");
        assert_eq!(restored[1].slot_index, 1);
        assert_eq!(restored[1].puuid, "p2");
        assert_eq!(restored[1].champion_id, 32);
        assert_eq!(restored[2].slot_index, 2);
        assert_eq!(restored[2].puuid, "p3");
        assert_eq!(restored[2].champion_id, 432);
        assert_eq!(restored[3].slot_index, 3);
        assert_eq!(restored[3].puuid, "p4");
        assert_eq!(restored[4].slot_index, 4);
        assert_eq!(restored[4].puuid, "p5");
    }

    #[test]
    fn auto_accept_delay_is_millisecond_random_in_2_to_5_seconds_and_non_repeating() {
        let mut prev: Option<u64> = None;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let delay = next_auto_accept_delay_ms(prev);
            assert!(
                (AUTO_ACCEPT_MIN_DELAY_MS..=AUTO_ACCEPT_MAX_DELAY_MS).contains(&delay),
                "delay {delay} out of 2000..=5000ms"
            );
            if let Some(p) = prev {
                assert_ne!(delay, p, "consecutive delays should not repeat");
            }
            seen.insert(delay);
            prev = Some(delay);
        }
        assert!(
            seen.len() >= 100,
            "expected high millisecond entropy across 200 draws, got only {} distinct values",
            seen.len()
        );
    }
}
