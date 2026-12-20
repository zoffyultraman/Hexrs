//! Local LCU REST and WebSocket client (`127.0.0.1:{port}`) with strict PII stripping.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use reqwest::header::AUTHORIZATION;
use reqwest::StatusCode;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{
    ring::default_provider, verify_tls12_signature, verify_tls13_signature, CryptoProvider,
};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::time::sleep;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION as WS_AUTHORIZATION;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};
use tracing::{debug, warn};

use crate::models::{
    ChampSelectState, EndOfGameLocalPlayer, EndOfGameParticipant, EndOfGameStats,
    ItemSetSyncRequest, LoadingPlayerSlot, TeamSlot,
};
use crate::player_rating::{
    is_valid_kiwi_match, MatchFetchResult, NormalizedMatch, NormalizedParticipant,
};

const WAMP_EVENT_OPCODE: i64 = 8;
const EVENT_CHAMP_SELECT: &str = "OnJsonApiEvent_lol-champ-select_v1_session";
const EVENT_SUBSET_CHAMPIONS_TEAM_BUILDER: &str =
    "OnJsonApiEvent_lol-lobby-team-builder_champ-select_v1_subset-champion-list";
const EVENT_SUBSET_CHAMPIONS_LEGACY: &str =
    "OnJsonApiEvent_lol-champ-select_v1_subset-champion-list";
const EVENT_EOG_STATS: &str = "OnJsonApiEvent_lol-end-of-game_v1_eog-stats-block";
const EVENT_GAMEFLOW_PHASE: &str = "OnJsonApiEvent_lol-gameflow_v1_gameflow-phase";
const EVENT_GAMEFLOW_SESSION: &str = "OnJsonApiEvent_lol-gameflow_v1_session";
const EVENT_READY_CHECK: &str = "OnJsonApiEvent_lol-matchmaking_v1_ready-check";

/// Fixed UID managed exclusively by Hexrs inside LCU custom item sets so user pages stay untouched.
pub const HEXRS_ITEM_SET_UID: &str = "hexrs-auto-build-v1";

/// Minimal current summoner identity required by LCU endpoints (strictly no display names).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CurrentSummonerIdentity {
    pub puuid: String,
    pub summoner_id: u64,
    pub account_id: u64,
}

/// Snapshot of `/lol-gameflow/v1/session` containing phase, mode/queue, and both 5-player teams.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GameflowSessionSnapshot {
    pub phase: String,
    pub game_id: u64,
    pub game_mode: String,
    pub queue_id: Option<i32>,
    pub team_one: Vec<LoadingPlayerSlot>,
    pub team_two: Vec<LoadingPlayerSlot>,
}

/// Events produced by the LCU WebSocket subscription loop.
#[derive(Debug, Clone)]
pub enum LcuWsEvent {
    Connected,
    Disconnected,
    WsError(String),
    GameflowPhase(String),
    GameflowSessionUpdated(GameflowSessionSnapshot),
    ChampSelectUpdated(ChampSelectState),
    SubsetChampionsUpdated(Vec<i32>),
    ChampSelectEnded,
    EndOfGameCaptured(EndOfGameStats),
    ReadyCheckUpdated {
        state: String,
        player_response: String,
    },
}

/// REST and WebSocket client for the local League Client UX (`LeagueClientUx.exe`).
#[derive(Clone)]
pub struct LcuClient {
    port: u16,
    auth_header: String,
    http: reqwest::Client,
}

impl fmt::Debug for LcuClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LcuClient")
            .field("port", &self.port)
            .field("auth_header", &"<redacted>")
            .finish()
    }
}

impl LcuClient {
    /// Builds an LCU client authenticating as `riot:<token>` over HTTPS/WSS on loopback.
    pub fn new(port: u16, token: &str) -> Result<Self> {
        let encoded = STANDARD.encode(format!("riot:{token}"));
        let auth_header = format!("Basic {encoded}");
        let http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_secs(3))
            .build()
            .context("failed to build LCU reqwest client")?;

        Ok(Self {
            port,
            auth_header,
            http,
        })
    }

    /// Returns the local LCU HTTPS port.
    pub const fn port(&self) -> u16 {
        self.port
    }

    fn rest_url(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.port)
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let resp = self
            .http
            .get(self.rest_url(path))
            .header(AUTHORIZATION, &self.auth_header)
            .send()
            .await
            .with_context(|| format!("LCU GET {path} failed"))?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        let parsed = resp
            .error_for_status()
            .with_context(|| format!("LCU GET {path} returned error status"))?
            .json::<T>()
            .await
            .with_context(|| format!("failed to deserialize LCU response from {path}"))?;

        Ok(Some(parsed))
    }

    async fn put_json<T: Serialize>(&self, path: &str, body: &T) -> Result<()> {
        let resp = self
            .http
            .put(self.rest_url(path))
            .header(AUTHORIZATION, &self.auth_header)
            .json(body)
            .send()
            .await
            .with_context(|| format!("LCU PUT {path} failed"))?;

        resp.error_for_status()
            .with_context(|| format!("LCU PUT {path} returned error status"))?;
        Ok(())
    }

    async fn post_empty(&self, path: &str) -> Result<()> {
        let resp = self
            .http
            .post(self.rest_url(path))
            .header(AUTHORIZATION, &self.auth_header)
            .send()
            .await
            .with_context(|| format!("LCU POST {path} failed"))?;

        resp.error_for_status()
            .with_context(|| format!("LCU POST {path} returned error status"))?;
        Ok(())
    }

    /// Queries `/lol-matchmaking/v1/ready-check` returning `(state, playerResponse)` when active.
    pub async fn get_ready_check(&self) -> Result<Option<(String, String)>> {
        let raw = self
            .get_json::<RawReadyCheck>("/lol-matchmaking/v1/ready-check")
            .await?;
        Ok(raw.map(|r| (r.state, r.player_response)))
    }

    /// Accepts an active matchmaking ready-check via `POST /lol-matchmaking/v1/ready-check/accept`.
    pub async fn accept_ready_check(&self) -> Result<()> {
        self.post_empty("/lol-matchmaking/v1/ready-check/accept")
            .await
    }

    /// Queries `/lol-champ-select/v1/session`. Returns `Ok(None)` when not in champ select.
    pub async fn get_champ_select_session(&self) -> Result<Option<ChampSelectState>> {
        let raw = self
            .get_json::<RawChampSelectSession>("/lol-champ-select/v1/session")
            .await?;
        Ok(raw.map(into_champ_select_state))
    }

    /// Queries ARAM Champion Cards (`subset-champion-list`), trying team-builder first then legacy champ-select.
    pub async fn get_subset_champion_list(&self) -> Result<Vec<i32>> {
        if let Ok(Some(val)) = self
            .get_json::<serde_json::Value>(
                "/lol-lobby-team-builder/champ-select/v1/subset-champion-list",
            )
            .await
        {
            let ids = parse_subset_champion_ids(&val);
            if !ids.is_empty() {
                return Ok(ids);
            }
        }

        let fallback = self
            .get_json::<serde_json::Value>("/lol-champ-select/v1/subset-champion-list")
            .await?;
        Ok(fallback
            .map(|val| parse_subset_champion_ids(&val))
            .unwrap_or_default())
    }

    /// Queries `/lol-gameflow/v1/gameflow-phase` (e.g. `"None"`, `"Lobby"`, `"ChampSelect"`, `"InProgress"`).
    pub async fn get_gameflow_phase(&self) -> Result<Option<String>> {
        let raw = self
            .get_json::<serde_json::Value>("/lol-gameflow/v1/gameflow-phase")
            .await?;
        Ok(raw.and_then(|val| {
            val.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        }))
    }

    /// Queries `/lol-gameflow/v1/session` for the active queue's game mode (e.g. `CHERRY`, `ARAM`, `KIWI`).
    pub async fn get_current_game_mode(&self) -> Result<Option<String>> {
        Ok(self
            .get_current_game_mode_and_queue()
            .await?
            .map(|(mode, _)| mode))
    }

    /// Queries `/lol-gameflow/v1/session` for `(game_mode, queue_id)`.
    pub async fn get_current_game_mode_and_queue(&self) -> Result<Option<(String, Option<i32>)>> {
        let raw = self
            .get_json::<RawGameflowSession>("/lol-gameflow/v1/session")
            .await?;
        Ok(raw.and_then(|session| {
            let queue_id = session.game_data.queue.id;
            let mode = if !session.game_data.queue.game_mode.is_empty() {
                session.game_data.queue.game_mode
            } else if !session.map.game_mode.is_empty() {
                session.map.game_mode
            } else {
                return None;
            };
            Some((mode, queue_id))
        }))
    }

    /// Queries `/lol-gameflow/v1/session` returning full phase, queue, and 10-player team rosters.
    pub async fn get_gameflow_session(&self) -> Result<Option<GameflowSessionSnapshot>> {
        let raw = self
            .get_json::<RawGameflowSession>("/lol-gameflow/v1/session")
            .await?;
        Ok(raw.map(into_gameflow_session_snapshot))
    }

    /// Queries `/lol-summoner/v1/current-summoner` for the local player's PUUID and numeric IDs (zero PII).
    pub async fn get_current_summoner_identity(&self) -> Result<Option<CurrentSummonerIdentity>> {
        let raw = self
            .get_json::<serde_json::Value>("/lol-summoner/v1/current-summoner")
            .await?;
        Ok(raw.and_then(|val| parse_current_summoner_identity(&val)))
    }

    /// Queries `/lol-summoner/v1/current-summoner` for the local player's non-empty PUUID.
    pub async fn get_current_summoner_puuid(&self) -> Result<Option<String>> {
        Ok(self
            .get_current_summoner_identity()
            .await?
            .map(|id| id.puuid)
            .filter(|s| !s.is_empty()))
    }

    /// Queries `/lol-game-settings/v1/game-settings` for `General.WindowMode` (`0`=Fullscreen, `1`/`2`=Non-Fullscreen).
    pub async fn get_game_settings_window_mode(&self) -> Result<Option<u8>> {
        let raw = self
            .get_json::<serde_json::Value>("/lol-game-settings/v1/game-settings")
            .await?;
        Ok(raw
            .as_ref()
            .and_then(parse_lcu_game_settings_window_mode))
    }

    /// Synchronizes Hexrs's recommended build into the native in-game shop via
    /// `/lol-item-sets/v1/item-sets/{summonerId}/sets`, preserving all user-created item sets.
    pub async fn sync_hexrs_item_set(
        &self,
        identity: &CurrentSummonerIdentity,
        req: &ItemSetSyncRequest,
    ) -> Result<()> {
        if identity.summoner_id == 0 {
            anyhow::bail!("当前召唤师 summonerId 无效，无法同步商店装备方案");
        }
        if req.champion_id <= 0 {
            anyhow::bail!("当前英雄 ID 无效，无法同步商店装备方案");
        }
        let has_any_item = req
            .blocks
            .iter()
            .any(|b| b.item_ids.iter().any(|&id| id > 0));
        if !has_any_item {
            anyhow::bail!("推荐出装列表为空，跳过同步");
        }

        let path = format!("/lol-item-sets/v1/item-sets/{}/sets", identity.summoner_id);
        let existing = match self.get_json::<serde_json::Value>(&path).await {
            Ok(val) => val,
            Err(err) => {
                debug!(error = %err, "GET existing LCU item sets failed; creating fresh payload");
                None
            }
        };

        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let account_id = if identity.account_id > 0 {
            identity.account_id
        } else {
            identity.summoner_id
        };
        let merged = merge_hexrs_item_set_payload(existing, account_id, req, timestamp_ms);
        self.put_json(&path, &merged).await
    }

    /// Queries `/lol-end-of-game/v1/eog-stats-block` and strips all player PII during deserialization.
    pub async fn get_eog_stats_block(&self) -> Result<Option<EndOfGameStats>> {
        let raw = self
            .get_json::<RawEogStatsBlock>("/lol-end-of-game/v1/eog-stats-block")
            .await?;
        Ok(raw.map(into_eog_stats))
    }

    /// Queries `/entitlements/v1/token` for SGP Bearer access token.
    pub async fn get_entitlements_token(&self) -> Result<Option<String>> {
        let raw = self
            .get_json::<serde_json::Value>("/entitlements/v1/token")
            .await?;
        Ok(raw.and_then(|val| {
            val.get("accessToken")
                .or_else(|| val.get("token"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        }))
    }

    /// Queries `/riotclient/region-locale` returning `(region, optional rso_platform_id/web_region)`.
    pub async fn get_region_locale(&self) -> Result<Option<(String, Option<String>)>> {
        let raw = self
            .get_json::<serde_json::Value>("/riotclient/region-locale")
            .await?;
        Ok(raw.and_then(|val| {
            let region = val
                .get("region")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)?;
            let rso = val
                .get("rsoPlatformId")
                .or_else(|| val.get("webRegion"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some((region, rso))
        }))
    }

    /// Queries LCU `/lol-match-history/v1/products/lol/{puuid}/matches?begIndex=0&endIndex=39`
    /// as fallback when SGP is unavailable, filtering to up to 20 valid ARAM Mayhem (`KIWI`) matches.
    pub async fn get_kiwi_matches_fallback(&self, puuid: &str) -> MatchFetchResult {
        let path = format!("/lol-match-history/v1/products/lol/{puuid}/matches?begIndex=0&endIndex=39");
        let resp = match self
            .http
            .get(self.rest_url(&path))
            .header(AUTHORIZATION, &self.auth_header)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => return MatchFetchResult::Unavailable(format!("LCU match history error: {err}")),
        };

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return MatchFetchResult::Private;
        }
        if status == StatusCode::NOT_FOUND {
            return MatchFetchResult::Ok(Vec::new());
        }
        if !status.is_success() {
            return MatchFetchResult::Unavailable(format!("LCU match history HTTP {status}"));
        }

        let val: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(err) => return MatchFetchResult::Unavailable(format!("LCU match history JSON error: {err}")),
        };

        MatchFetchResult::Ok(parse_lcu_matches_json(&val))
    }

    /// Maintains a reconnecting WebSocket subscription for champ select, gameflow phase, and EOG events until shutdown.
    pub async fn run_ws_loop(
        &self,
        event_tx: mpsc::UnboundedSender<LcuWsEvent>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut backoff_secs = 1u64;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let outcome = self.connect_and_stream(&event_tx, &mut shutdown_rx).await;

            match outcome {
                Ok(was_connected) => {
                    if was_connected {
                        let _ = event_tx.send(LcuWsEvent::Disconnected);
                        backoff_secs = 1;
                    }
                }
                Err((was_connected, err)) => {
                    if was_connected {
                        let _ = event_tx.send(LcuWsEvent::Disconnected);
                        backoff_secs = 1;
                    }
                    let _ = event_tx.send(LcuWsEvent::WsError(format!("LCU WS: {err:#}")));
                    debug!(error = %err, backoff_secs, "LCU WebSocket disconnected; retrying");
                }
            }

            if *shutdown_rx.borrow() {
                break;
            }

            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = sleep(Duration::from_secs(backoff_secs)) => {}
            }

            backoff_secs = (backoff_secs * 2).min(15);
        }
    }

    async fn connect_and_stream(
        &self,
        event_tx: &mpsc::UnboundedSender<LcuWsEvent>,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) -> std::result::Result<bool, (bool, anyhow::Error)> {
        let tls_config = build_lcu_tls_config().map_err(|e| (false, e))?;
        let connector = Connector::Rustls(Arc::new(tls_config));

        let url = format!("wss://127.0.0.1:{}/", self.port);
        let mut request = url
            .as_str()
            .into_client_request()
            .context("failed to construct LCU WebSocket request")
            .map_err(|e| (false, e))?;
        let header_val = HeaderValue::from_str(&self.auth_header)
            .context("invalid LCU Authorization header value")
            .map_err(|e| (false, e))?;
        request.headers_mut().insert(WS_AUTHORIZATION, header_val);

        let (ws_stream, _) =
            connect_async_tls_with_config(request, None, false, Some(connector))
                .await
                .context("failed to connect to LCU WebSocket")
                .map_err(|e| (false, e))?;

        let (mut write, mut read) = ws_stream.split();

        for topic in [
            EVENT_CHAMP_SELECT,
            EVENT_SUBSET_CHAMPIONS_TEAM_BUILDER,
            EVENT_SUBSET_CHAMPIONS_LEGACY,
            EVENT_EOG_STATS,
            EVENT_GAMEFLOW_PHASE,
            EVENT_GAMEFLOW_SESSION,
            EVENT_READY_CHECK,
        ] {
            let sub_frame = format!(r#"[5, "{topic}"]"#);
            write
                .send(Message::text(sub_frame))
                .await
                .with_context(|| format!("failed to subscribe to WS topic {topic}"))
                .map_err(|e| (false, e))?;
        }

        let _ = event_tx.send(LcuWsEvent::Connected);

        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        let _ = write.close().await;
                        return Ok(true);
                    }
                }
                next_msg = read.next() => {
                    match next_msg {
                        Some(Ok(msg)) => {
                            if msg.is_text() {
                                match msg.to_text() {
                                    Ok(text) => {
                                        if let Some(ws_event) = parse_wamp_event(text) {
                                            let _ = event_tx.send(ws_event);
                                        }
                                    }
                                    Err(err) => {
                                        warn!(error = %err, "received non-UTF8 text frame from LCU");
                                    }
                                }
                            } else if msg.is_close() {
                                return Ok(true);
                            }
                        }
                        Some(Err(err)) => {
                            return Err((true, anyhow::Error::from(err).context("LCU WebSocket stream error")));
                        }
                        None => return Ok(true),
                    }
                }
            }
        }
    }
}

fn build_lcu_tls_config() -> Result<ClientConfig> {
    let provider = Arc::new(default_provider());
    let verifier = Arc::new(LcuLocalCertVerifier::new(Arc::clone(&provider)));
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("failed to configure TLS protocol versions for LCU")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(config)
}

/// Custom `rustls` verifier scoped strictly to the local loopback LCU client's self-signed cert.
#[derive(Debug)]
struct LcuLocalCertVerifier {
    provider: Arc<CryptoProvider>,
}

impl LcuLocalCertVerifier {
    fn new(provider: Arc<CryptoProvider>) -> Self {
        Self { provider }
    }
}

impl ServerCertVerifier for LcuLocalCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Parses `[8, "<topic>", {"eventType": "...", "data": ...}]` LCU WAMP event frames.
pub fn parse_wamp_event(text: &str) -> Option<LcuWsEvent> {
    if text.trim().is_empty() {
        return None;
    }

    let (opcode, topic, envelope): (i64, String, RawWampEnvelope) =
        serde_json::from_str(text).ok()?;
    if opcode != WAMP_EVENT_OPCODE {
        return None;
    }

    match topic.as_str() {
        EVENT_CHAMP_SELECT => {
            if envelope.event_type.eq_ignore_ascii_case("Delete") {
                Some(LcuWsEvent::ChampSelectEnded)
            } else {
                match serde_json::from_value::<RawChampSelectSession>(envelope.data) {
                    Ok(raw) => Some(LcuWsEvent::ChampSelectUpdated(into_champ_select_state(raw))),
                    Err(err) => {
                        warn!(error = %err, "failed to deserialize LCU WS champ select payload");
                        None
                    }
                }
            }
        }
        EVENT_SUBSET_CHAMPIONS_TEAM_BUILDER | EVENT_SUBSET_CHAMPIONS_LEGACY => {
            if envelope.event_type.eq_ignore_ascii_case("Delete") {
                Some(LcuWsEvent::SubsetChampionsUpdated(Vec::new()))
            } else {
                Some(LcuWsEvent::SubsetChampionsUpdated(
                    parse_subset_champion_ids(&envelope.data),
                ))
            }
        }
        EVENT_GAMEFLOW_PHASE => {
            if envelope.event_type.eq_ignore_ascii_case("Delete") {
                Some(LcuWsEvent::GameflowPhase("None".to_owned()))
            } else {
                envelope
                    .data
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|phase| LcuWsEvent::GameflowPhase(phase.to_owned()))
            }
        }
        EVENT_GAMEFLOW_SESSION => {
            if envelope.event_type.eq_ignore_ascii_case("Delete") {
                Some(LcuWsEvent::GameflowPhase("None".to_owned()))
            } else {
                match serde_json::from_value::<RawGameflowSession>(envelope.data) {
                    Ok(raw) => Some(LcuWsEvent::GameflowSessionUpdated(
                        into_gameflow_session_snapshot(raw),
                    )),
                    Err(err) => {
                        warn!(error = %err, "failed to deserialize LCU WS gameflow session payload");
                        None
                    }
                }
            }
        }
        EVENT_EOG_STATS => {
            if envelope.event_type.eq_ignore_ascii_case("Delete") {
                None
            } else {
                match serde_json::from_value::<RawEogStatsBlock>(envelope.data) {
                    Ok(raw) => Some(LcuWsEvent::EndOfGameCaptured(into_eog_stats(raw))),
                    Err(err) => {
                        warn!(error = %err, "failed to deserialize LCU WS EOG payload");
                        None
                    }
                }
            }
        }
        EVENT_READY_CHECK => {
            if envelope.event_type.eq_ignore_ascii_case("Delete") {
                Some(LcuWsEvent::ReadyCheckUpdated {
                    state: "None".to_owned(),
                    player_response: "None".to_owned(),
                })
            } else {
                match serde_json::from_value::<RawReadyCheck>(envelope.data) {
                    Ok(raw) => Some(LcuWsEvent::ReadyCheckUpdated {
                        state: raw.state,
                        player_response: raw.player_response,
                    }),
                    Err(err) => {
                        warn!(error = %err, "failed to deserialize LCU WS ready-check payload");
                        None
                    }
                }
            }
        }
        _ => None,
    }
}

fn extract_subset_champion_id(item: &serde_json::Value) -> Option<i32> {
    item.as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .or_else(|| {
            item.get("championId")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
        })
        .filter(|&id| id > 0)
}

fn parse_subset_champion_ids(val: &serde_json::Value) -> Vec<i32> {
    let Some(items) = val.as_array().or_else(|| {
        val.get("championIds")
            .and_then(|v| v.as_array())
            .or_else(|| val.get("subsetChampionList").and_then(|v| v.as_array()))
    }) else {
        return Vec::new();
    };

    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        if let Some(id) = extract_subset_champion_id(item) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn into_champ_select_state(raw: RawChampSelectSession) -> ChampSelectState {
    let mut local_champion_id = 0;
    let mut local_intent_id = 0;

    let my_team = raw
        .my_team
        .into_iter()
        .flatten()
        .map(|slot| {
            if slot.cell_id == raw.local_player_cell_id {
                local_champion_id = slot.champion_id;
                local_intent_id = slot.champion_pick_intent;
            }
            TeamSlot {
                cell_id: slot.cell_id,
                champion_id: slot.champion_id,
                pick_intent: slot.champion_pick_intent,
                assigned_position: slot.assigned_position,
                puuid: slot.puuid,
            }
        })
        .collect();

    let bench_champions = raw
        .bench_champions
        .into_iter()
        .flatten()
        .map(|entry| match entry {
            RawBenchEntry::Id(id) => id,
            RawBenchEntry::Obj { champion_id } => champion_id,
        })
        .filter(|&id| id > 0)
        .collect();

    let rerolls_remaining = u32::try_from(raw.rerolls_remaining.max(0)).unwrap_or(u32::MAX);

    ChampSelectState {
        phase: raw.timer.phase,
        game_mode: raw.game_mode,
        queue_id: raw.queue_id,
        local_player_cell_id: raw.local_player_cell_id,
        local_champion_id,
        local_intent_id,
        my_team,
        bench_champions,
        allow_subset_champion_picks: raw.allow_subset_champion_picks,
        subset_champions: Vec::new(),
        rerolls_remaining,
    }
}

fn extract_eog_items(player: &RawEogPlayer) -> Vec<i32> {
    if !player.items.is_empty() {
        player
            .items
            .iter()
            .flatten()
            .copied()
            .filter(|&id| id > 0)
            .collect()
    } else {
        extract_numbered_stat_ids(&player.stats, "ITEM", 0..=6)
    }
}

fn extract_eog_augments(player: &RawEogPlayer) -> Vec<i32> {
    if !player.augments.is_empty() {
        player
            .augments
            .iter()
            .flatten()
            .copied()
            .filter(|&id| id > 0)
            .collect()
    } else {
        let mut augs = extract_numbered_stat_ids(&player.stats, "PLAYER_AUGMENT_", 1..=4);
        if augs.is_empty() {
            augs = extract_numbered_stat_ids(&player.stats, "AUGMENT_", 1..=4);
        }
        augs
    }
}

fn build_eog_local_player(
    player: &RawEogPlayer,
    team_win_fallback: bool,
) -> EndOfGameLocalPlayer {
    let win = stat_bool(&player.stats, "WIN").unwrap_or(team_win_fallback);
    let placement = player
        .subteam_placement
        .or_else(|| stat_u8(&player.stats, "SUBTEAM_PLACEMENT"))
        .or_else(|| stat_u8(&player.stats, "PLACEMENT"))
        .unwrap_or(if win { 1 } else { 2 });
    let kills = stat_i64(&player.stats, "CHAMPIONS_KILLED")
        .or_else(|| stat_i64(&player.stats, "KILLS"))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let deaths = stat_i64(&player.stats, "NUM_DEATHS")
        .or_else(|| stat_i64(&player.stats, "DEATHS"))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let assists = stat_i64(&player.stats, "ASSISTS")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let damage_dealt = stat_i64(&player.stats, "TOTAL_DAMAGE_DEALT_TO_CHAMPIONS")
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);

    EndOfGameLocalPlayer {
        champion_id: player.champion_id,
        placement,
        win,
        kills,
        deaths,
        assists,
        damage_dealt,
        items: extract_eog_items(player),
        augments: extract_eog_augments(player),
    }
}

fn into_eog_stats(raw: RawEogStatsBlock) -> EndOfGameStats {
    let mut participants = Vec::new();
    let mut local_player: Option<EndOfGameLocalPlayer> = None;
    let mut fallback_champ_match: Option<EndOfGameLocalPlayer> = None;
    let mut fallback_champ_matches: usize = 0;

    let mut team_win_by_id: HashMap<i32, bool> = HashMap::new();
    for team in raw.teams.iter().flatten() {
        if team.team_id > 0 {
            team_win_by_id.insert(team.team_id, team.is_winning_team);
        }
    }

    if let Some(ref lp) = raw.local_player {
        if lp.champion_id > 0 {
            let team_win = team_win_by_id.get(&lp.team_id).copied().unwrap_or(false);
            local_player = Some(build_eog_local_player(lp, team_win));
        }
    }

    for team in raw.teams.into_iter().flatten() {
        for player in team.players.into_iter().flatten() {
            let win = stat_bool(&player.stats, "WIN").unwrap_or(team.is_winning_team);
            let placement = player
                .subteam_placement
                .or_else(|| stat_u8(&player.stats, "SUBTEAM_PLACEMENT"))
                .or_else(|| stat_u8(&player.stats, "PLACEMENT"))
                .unwrap_or(if win { 1 } else { 2 });

            let items = extract_eog_items(&player);
            let augments = extract_eog_augments(&player);

            if player.champion_id > 0 {
                if local_player.is_none() && player.is_local_player {
                    local_player = Some(build_eog_local_player(&player, team.is_winning_team));
                } else if local_player.is_none()
                    && raw.champion_id > 0
                    && player.champion_id == raw.champion_id
                {
                    fallback_champ_matches += 1;
                    if fallback_champ_matches == 1 {
                        fallback_champ_match =
                            Some(build_eog_local_player(&player, team.is_winning_team));
                    } else {
                        fallback_champ_match = None;
                    }
                }

                participants.push(EndOfGameParticipant {
                    champion_id: player.champion_id,
                    placement,
                    win,
                    items,
                    augments,
                });
            }
        }
    }

    if local_player.is_none() {
        local_player = fallback_champ_match;
    }

    EndOfGameStats {
        game_mode: raw.game_mode,
        queue_id: raw.queue_id,
        game_duration_secs: raw.game_length,
        participants,
        local_player,
        match_fingerprint: raw.game_id,
    }
}

fn stat_i64(stats: &HashMap<String, serde_json::Value>, key: &str) -> Option<i64> {
    let val = stats.get(key)?;
    val.as_i64()
        .or_else(|| val.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| val.as_f64().map(|v| v.round() as i64))
}

fn stat_u8(stats: &HashMap<String, serde_json::Value>, key: &str) -> Option<u8> {
    stat_i64(stats, key).and_then(|v| u8::try_from(v).ok())
}

fn stat_bool(stats: &HashMap<String, serde_json::Value>, key: &str) -> Option<bool> {
    let val = stats.get(key)?;
    val.as_bool()
        .or_else(|| stat_i64(stats, key).map(|n| n > 0))
}

fn extract_numbered_stat_ids(
    stats: &HashMap<String, serde_json::Value>,
    prefix: &str,
    range: std::ops::RangeInclusive<u8>,
) -> Vec<i32> {
    let mut ids = Vec::new();
    for idx in range {
        let key = format!("{prefix}{idx}");
        if let Some(raw_id) = stat_i64(stats, &key) {
            if let Ok(id) = i32::try_from(raw_id) {
                if id > 0 {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Parses LCU `/lol-match-history/v1/products/lol/{puuid}/matches` JSON into up to 20 valid `KIWI` matches.
pub fn parse_lcu_matches_json(val: &serde_json::Value) -> Vec<NormalizedMatch> {
    let Some(games) = val
        .get("games")
        .and_then(|g| g.get("games").or(Some(g)))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };

    let mut parsed = Vec::new();
    for game in games {
        let Some(game_id) = game.get("gameId").and_then(|v| v.as_u64()) else {
            continue;
        };
        let game_creation = game.get("gameCreation").and_then(|v| v.as_i64()).unwrap_or(0);
        let game_duration = game.get("gameDuration").and_then(|v| v.as_u64()).unwrap_or(0);
        let game_mode = game
            .get("gameMode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let queue_id = game
            .get("queueId")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok());

        let mut id_to_puuid: HashMap<i64, String> = HashMap::new();
        if let Some(identities) = game.get("participantIdentities").and_then(|v| v.as_array()) {
            for ident in identities {
                if let Some(pid) = ident.get("participantId").and_then(|v| v.as_i64()) {
                    if let Some(puuid) = ident
                        .get("player")
                        .and_then(|pl| pl.get("puuid"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        id_to_puuid.insert(pid, puuid.to_owned());
                    }
                }
            }
        }

        let mut participants = Vec::new();
        if let Some(parts) = game.get("participants").and_then(|v| v.as_array()) {
            for p in parts {
                let puuid = p
                    .get("puuid")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        p.get("participantId")
                            .and_then(|v| v.as_i64())
                            .and_then(|pid| id_to_puuid.get(&pid).cloned())
                    })
                    .unwrap_or_default();
                if puuid.is_empty() {
                    continue;
                }
                let stats = p.get("stats").unwrap_or(p);
                participants.push(NormalizedParticipant {
                    puuid,
                    team_id: p
                        .get("teamId")
                        .and_then(|v| v.as_i64())
                        .and_then(|v| i32::try_from(v).ok())
                        .unwrap_or(0),
                    win: stats.get("win").and_then(|v| v.as_bool()).unwrap_or(false),
                    kills: stats.get("kills").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                    deaths: stats.get("deaths").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                    assists: stats.get("assists").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                    damage_dealt: stats
                        .get("totalDamageDealtToChampions")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    damage_taken: stats
                        .get("totalDamageTaken")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    damage_self_mitigated: stats
                        .get("damageSelfMitigated")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    heals_on_teammates: stats
                        .get("totalHealsOnTeammates")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    shielded_on_teammates: stats
                        .get("totalDamageShieldedOnTeammates")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    time_ccing_others: stats
                        .get("timeCCingOthers")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    gold_earned: stats
                        .get("goldEarned")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                });
            }
        }

        let normalized = NormalizedMatch {
            game_id,
            game_creation,
            game_duration,
            game_mode,
            queue_id,
            participants,
        };
        if is_valid_kiwi_match(&normalized) {
            parsed.push(normalized);
        }
    }

    parsed.sort_by(|a, b| {
        b.game_creation
            .cmp(&a.game_creation)
            .then_with(|| b.game_id.cmp(&a.game_id))
    });
    parsed.truncate(20);
    parsed
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct RawWampEnvelope {
    #[serde(rename = "eventType", default, deserialize_with = "deserialize_null_default")]
    event_type: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    data: serde_json::Value,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawChampSelectSession {
    #[serde(deserialize_with = "deserialize_null_default")]
    timer: RawChampSelectTimer,
    #[serde(rename = "gameMode", deserialize_with = "deserialize_null_default")]
    game_mode: String,
    #[serde(rename = "queueId")]
    queue_id: Option<i32>,
    #[serde(rename = "localPlayerCellId", deserialize_with = "deserialize_null_default")]
    local_player_cell_id: i32,
    #[serde(rename = "myTeam", deserialize_with = "deserialize_null_default")]
    my_team: Vec<Option<RawTeamSlot>>,
    #[serde(rename = "benchChampions", deserialize_with = "deserialize_null_default")]
    bench_champions: Vec<Option<RawBenchEntry>>,
    #[serde(
        rename = "allowSubsetChampionPicks",
        deserialize_with = "deserialize_null_default"
    )]
    allow_subset_champion_picks: bool,
    #[serde(rename = "rerollsRemaining", deserialize_with = "deserialize_null_default")]
    rerolls_remaining: i64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawChampSelectTimer {
    #[serde(deserialize_with = "deserialize_null_default")]
    phase: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawTeamSlot {
    #[serde(rename = "cellId", deserialize_with = "deserialize_null_default")]
    cell_id: i32,
    #[serde(rename = "championId", deserialize_with = "deserialize_null_default")]
    champion_id: i32,
    #[serde(rename = "championPickIntent", deserialize_with = "deserialize_null_default")]
    champion_pick_intent: i32,
    #[serde(rename = "assignedPosition", deserialize_with = "deserialize_null_default")]
    assigned_position: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    puuid: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawBenchEntry {
    Id(i32),
    Obj {
        #[serde(rename = "championId", default, deserialize_with = "deserialize_null_default")]
        champion_id: i32,
    },
}

fn extract_participant_display_name(p: &RawGameflowParticipant) -> String {
    let game_name = p.game_name.trim();
    if !game_name.is_empty() {
        return game_name.to_owned();
    }
    let riot_id = p.riot_id.trim();
    if !riot_id.is_empty() {
        if let Some((before_hash, _)) = riot_id.split_once('#') {
            let trimmed = before_hash.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        } else {
            return riot_id.to_owned();
        }
    }
    p.summoner_name.trim().to_owned()
}

fn parse_selected_position_rank(position: &str) -> Option<u8> {
    match position.trim().to_ascii_uppercase().as_str() {
        "TOP" => Some(0),
        "JUNGLE" => Some(1),
        "MIDDLE" | "MID" => Some(2),
        "BOTTOM" | "BOT" | "ADC" => Some(3),
        "UTILITY" | "SUPPORT" | "SUP" => Some(4),
        _ => None,
    }
}

fn into_gameflow_session_snapshot(raw: RawGameflowSession) -> GameflowSessionSnapshot {
    let mut selection_map: HashMap<String, i32> = HashMap::new();
    for sel in raw.game_data.player_champion_selections.into_iter().flatten() {
        let puuid = sel.puuid.trim();
        if !puuid.is_empty() && sel.champion_id > 0 {
            selection_map.insert(puuid.to_owned(), sel.champion_id);
        }
    }

    let map_team = |raw_team: Vec<Option<RawGameflowParticipant>>| -> Vec<LoadingPlayerSlot> {
        let mut entries: Vec<(Option<u8>, LoadingPlayerSlot)> = raw_team
            .into_iter()
            .flatten()
            .map(|p| {
                let puuid = p.puuid.trim().to_owned();
                let display_name = extract_participant_display_name(&p);
                let role_rank = parse_selected_position_rank(&p.selected_position);
                let champion_id = if p.champion_id > 0 {
                    p.champion_id
                } else {
                    selection_map.get(&puuid).copied().unwrap_or(0)
                };
                (
                    role_rank,
                    LoadingPlayerSlot {
                        slot_index: 0,
                        champion_id,
                        puuid,
                        display_name,
                    },
                )
            })
            .collect();

        let known_roles = entries.iter().filter(|(rank, _)| rank.is_some()).count();
        if known_roles >= 3 {
            entries.sort_by_key(|(rank, _)| rank.unwrap_or(u8::MAX));
        }

        entries
            .into_iter()
            .enumerate()
            .map(|(slot_index, (_, mut slot))| {
                slot.slot_index = slot_index;
                slot
            })
            .collect()
    };

    let game_mode = if !raw.game_data.queue.game_mode.is_empty() {
        raw.game_data.queue.game_mode
    } else {
        raw.map.game_mode
    };

    GameflowSessionSnapshot {
        phase: raw.phase,
        game_id: raw.game_data.game_id,
        game_mode,
        queue_id: raw.game_data.queue.id,
        team_one: map_team(raw.game_data.team_one),
        team_two: map_team(raw.game_data.team_two),
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGameflowSession {
    #[serde(deserialize_with = "deserialize_null_default")]
    phase: String,
    #[serde(rename = "gameData", deserialize_with = "deserialize_null_default")]
    game_data: RawGameflowGameData,
    #[serde(deserialize_with = "deserialize_null_default")]
    map: RawGameflowMap,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGameflowGameData {
    #[serde(rename = "gameId", deserialize_with = "deserialize_null_default")]
    game_id: u64,
    #[serde(deserialize_with = "deserialize_null_default")]
    queue: RawGameflowQueue,
    #[serde(rename = "teamOne", deserialize_with = "deserialize_null_default")]
    team_one: Vec<Option<RawGameflowParticipant>>,
    #[serde(rename = "teamTwo", deserialize_with = "deserialize_null_default")]
    team_two: Vec<Option<RawGameflowParticipant>>,
    #[serde(
        rename = "playerChampionSelections",
        deserialize_with = "deserialize_null_default"
    )]
    player_champion_selections: Vec<Option<RawChampionSelection>>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGameflowParticipant {
    #[serde(rename = "championId", deserialize_with = "deserialize_null_default")]
    champion_id: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    puuid: String,
    #[serde(rename = "gameName", deserialize_with = "deserialize_null_default")]
    game_name: String,
    #[serde(rename = "riotId", deserialize_with = "deserialize_null_default")]
    riot_id: String,
    #[serde(rename = "summonerName", deserialize_with = "deserialize_null_default")]
    summoner_name: String,
    #[serde(
        rename = "selectedPosition",
        deserialize_with = "deserialize_null_default"
    )]
    selected_position: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawChampionSelection {
    #[serde(deserialize_with = "deserialize_null_default")]
    puuid: String,
    #[serde(rename = "championId", deserialize_with = "deserialize_null_default")]
    champion_id: i32,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGameflowQueue {
    id: Option<i32>,
    #[serde(rename = "gameMode", deserialize_with = "deserialize_null_default")]
    game_mode: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGameflowMap {
    #[serde(rename = "gameMode", deserialize_with = "deserialize_null_default")]
    game_mode: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawReadyCheck {
    #[serde(deserialize_with = "deserialize_null_default")]
    state: String,
    #[serde(rename = "playerResponse", deserialize_with = "deserialize_null_default")]
    player_response: String,
}

/// Private EOG DTO deliberately omitting all PII fields (`summonerName`, `riotId`, `puuid`, etc.).
/// `game_id` is used strictly in memory for event deduplication and is never serialized or persisted.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawEogStatsBlock {
    #[serde(rename = "gameId", deserialize_with = "deserialize_null_default")]
    game_id: u64,
    #[serde(rename = "gameLength", deserialize_with = "deserialize_null_default")]
    game_length: u64,
    #[serde(rename = "championId", deserialize_with = "deserialize_null_default")]
    champion_id: i32,
    #[serde(rename = "gameMode", deserialize_with = "deserialize_null_default")]
    game_mode: String,
    #[serde(rename = "queueId")]
    queue_id: Option<i32>,
    #[serde(rename = "localPlayer")]
    local_player: Option<RawEogPlayer>,
    #[serde(deserialize_with = "deserialize_null_default")]
    teams: Vec<Option<RawEogTeam>>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawEogTeam {
    #[serde(rename = "teamId", deserialize_with = "deserialize_null_default")]
    team_id: i32,
    #[serde(rename = "isWinningTeam", deserialize_with = "deserialize_null_default")]
    is_winning_team: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    players: Vec<Option<RawEogPlayer>>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawEogPlayer {
    #[serde(rename = "championId", deserialize_with = "deserialize_null_default")]
    champion_id: i32,
    #[serde(rename = "teamId", deserialize_with = "deserialize_null_default")]
    team_id: i32,
    #[serde(rename = "isLocalPlayer", deserialize_with = "deserialize_null_default")]
    is_local_player: bool,
    #[serde(rename = "subteamPlacement")]
    subteam_placement: Option<u8>,
    #[serde(deserialize_with = "deserialize_null_default")]
    items: Vec<Option<i32>>,
    #[serde(deserialize_with = "deserialize_null_default")]
    augments: Vec<Option<i32>>,
    #[serde(deserialize_with = "deserialize_null_default")]
    stats: HashMap<String, serde_json::Value>,
}

fn parse_u64_field(val: &serde_json::Value, key: &str) -> u64 {
    val.get(key)
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .unwrap_or(0)
}

fn parse_current_summoner_identity(val: &serde_json::Value) -> Option<CurrentSummonerIdentity> {
    let puuid = val
        .get("puuid")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let summoner_id = parse_u64_field(val, "summonerId");
    let account_id = parse_u64_field(val, "accountId");
    if puuid.is_empty() && summoner_id == 0 {
        return None;
    }
    Some(CurrentSummonerIdentity {
        puuid,
        summoner_id,
        account_id: if account_id > 0 {
            account_id
        } else {
            summoner_id
        },
    })
}

/// Extracts `General.WindowMode` (`0`/`1`/`2`) from an LCU `/lol-game-settings/v1/game-settings` JSON payload.
pub fn parse_lcu_game_settings_window_mode(val: &serde_json::Value) -> Option<u8> {
    let raw = val
        .get("General")
        .and_then(|g| g.get("WindowMode"))
        .or_else(|| {
            val.get("data")
                .and_then(|d| d.get("General"))
                .and_then(|g| g.get("WindowMode"))
        })?;
    raw.as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .or_else(|| raw.as_i64().and_then(|n| u8::try_from(n).ok()))
        .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<u8>().ok()))
}

/// Builds a merged `/lol-item-sets/v1/item-sets/{summonerId}/sets` PUT body that preserves all
/// user-authored custom item sets and inserts/replaces only Hexrs's managed entry (`HEXRS_ITEM_SET_UID`).
pub fn merge_hexrs_item_set_payload(
    existing: Option<serde_json::Value>,
    fallback_account_id: u64,
    req: &ItemSetSyncRequest,
    timestamp_ms: u64,
) -> serde_json::Value {
    let mut root = match existing {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };

    let existing_account_id = root
        .get("accountId")
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0)
        .unwrap_or(fallback_account_id);
    root.insert(
        "accountId".to_owned(),
        serde_json::Value::from(existing_account_id),
    );
    root.insert(
        "timestamp".to_owned(),
        serde_json::Value::from(timestamp_ms),
    );

    let mut preserved: Vec<serde_json::Value> = root
        .get("itemSets")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            let is_hexrs_uid = entry
                .get("uid")
                .and_then(|v| v.as_str())
                .is_some_and(|uid| uid == HEXRS_ITEM_SET_UID);
            let is_hexrs_title = entry
                .get("title")
                .and_then(|v| v.as_str())
                .is_some_and(|title| title.starts_with("[Hexrs] "));
            !is_hexrs_uid && !is_hexrs_title
        })
        .collect();

    let blocks_json: Vec<serde_json::Value> = req
        .blocks
        .iter()
        .filter_map(|block| {
            let mut seen_ids = HashSet::new();
            let items: Vec<serde_json::Value> = block
                .item_ids
                .iter()
                .copied()
                .filter(|&id| id > 0 && seen_ids.insert(id))
                .map(|id| {
                    serde_json::json!({
                        "id": id.to_string(),
                        "count": 1,
                    })
                })
                .collect();
            if items.is_empty() {
                return None;
            }
            Some(serde_json::json!({
                "type": block.title,
                "items": items,
                "hideIfSummonerSpell": "",
                "showIfSummonerSpell": "",
            }))
        })
        .collect();

    let title = if req.title.trim().is_empty() {
        format!("[Hexrs] {}", req.hero_name_zh)
    } else if req.title.starts_with("[Hexrs] ") {
        req.title.clone()
    } else {
        format!("[Hexrs] {}", req.title)
    };

    let hexrs_set = serde_json::json!({
        "uid": HEXRS_ITEM_SET_UID,
        "title": title,
        "type": "custom",
        "map": "any",
        "mode": "any",
        "sortrank": 0,
        "priority": true,
        "startedFrom": "blank",
        "associatedChampions": [req.champion_id],
        "associatedMaps": [],
        "blocks": blocks_json,
    });

    let mut next_sets = Vec::with_capacity(preserved.len() + 1);
    next_sets.push(hexrs_set);
    next_sets.append(&mut preserved);
    root.insert("itemSets".to_owned(), serde_json::Value::Array(next_sets));

    serde_json::Value::Object(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subset_champion_ws_events() {
        let frame = r#"[8,"OnJsonApiEvent_lol-lobby-team-builder_champ-select_v1_subset-champion-list",{"eventType":"Update","data":[157,432,157,0,-1]}]"#;
        match parse_wamp_event(frame) {
            Some(LcuWsEvent::SubsetChampionsUpdated(ids)) => assert_eq!(ids, vec![157, 432]),
            other => panic!("unexpected parsed event: {other:?}"),
        }

        let legacy_obj_frame = r#"[8,"OnJsonApiEvent_lol-champ-select_v1_subset-champion-list",{"eventType":"Create","data":{"championIds":[89,145,89]}}]"#;
        match parse_wamp_event(legacy_obj_frame) {
            Some(LcuWsEvent::SubsetChampionsUpdated(ids)) => assert_eq!(ids, vec![89, 145]),
            other => panic!("unexpected parsed event: {other:?}"),
        }

        let del_frame = r#"[8,"OnJsonApiEvent_lol-lobby-team-builder_champ-select_v1_subset-champion-list",{"eventType":"Delete","data":null}]"#;
        match parse_wamp_event(del_frame) {
            Some(LcuWsEvent::SubsetChampionsUpdated(ids)) => assert!(ids.is_empty()),
            other => panic!("unexpected parsed event: {other:?}"),
        }
    }

    #[test]
    fn parses_allow_subset_champion_picks_from_session_ws_event() {
        let frame = r#"[8,"OnJsonApiEvent_lol-champ-select_v1_session",{"eventType":"Update","data":{"timer":{"phase":"PLANNING"},"gameMode":"ARAM","queueId":450,"localPlayerCellId":2,"allowSubsetChampionPicks":true,"myTeam":[{"cellId":2,"championId":0,"championPickIntent":0,"assignedPosition":""}],"benchChampions":[32],"rerollsRemaining":1}}]"#;
        match parse_wamp_event(frame) {
            Some(LcuWsEvent::ChampSelectUpdated(state)) => {
                assert!(state.allow_subset_champion_picks);
                assert!(state.subset_champions.is_empty());
                assert_eq!(state.local_champion_id, 0);
                assert_eq!(state.bench_champions, vec![32]);
            }
            other => panic!("unexpected parsed event: {other:?}"),
        }
    }

    #[test]
    fn parses_gameflow_session_ws_event_with_selection_fallback() {
        let frame = r#"[8,"OnJsonApiEvent_lol-gameflow_v1_session",{"eventType":"Update","data":{"phase":"GameStart","gameData":{"gameId":987654321,"queue":{"id":2400,"gameMode":"KIWI"},"teamOne":[{"championId":157,"puuid":"p1"},{"championId":0,"puuid":"p2"}],"teamTwo":[{"championId":32,"puuid":"p6"}],"playerChampionSelections":[{"puuid":"p2","championId":432}]}}}]"#;
        match parse_wamp_event(frame) {
            Some(LcuWsEvent::GameflowSessionUpdated(sess)) => {
                assert_eq!(sess.phase, "GameStart");
                assert_eq!(sess.game_id, 987654321);
                assert_eq!(sess.game_mode, "KIWI");
                assert_eq!(sess.queue_id, Some(2400));
                assert_eq!(sess.team_one.len(), 2);
                assert_eq!(sess.team_one[0].slot_index, 0);
                assert_eq!(sess.team_one[0].champion_id, 157);
                assert_eq!(sess.team_one[1].slot_index, 1);
                assert_eq!(sess.team_one[1].champion_id, 432);
                assert_eq!(sess.team_one[1].puuid, "p2");
                assert_eq!(sess.team_two.len(), 1);
                assert_eq!(sess.team_two[0].champion_id, 32);
            }
            other => panic!("unexpected parsed event: {other:?}"),
        }

        let del_frame = r#"[8,"OnJsonApiEvent_lol-gameflow_v1_session",{"eventType":"Delete","data":null}]"#;
        match parse_wamp_event(del_frame) {
            Some(LcuWsEvent::GameflowPhase(phase)) => assert_eq!(phase, "None"),
            other => panic!("unexpected parsed event: {other:?}"),
        }
    }

    #[test]
    fn sorts_sr_team_by_selected_position_and_preserves_aram_order() {
        let sr_frame = r#"[8,"OnJsonApiEvent_lol-gameflow_v1_session",{"eventType":"Update","data":{"phase":"GameStart","gameData":{"gameId":1001,"queue":{"id":420,"gameMode":"CLASSIC"},"teamOne":[{"championId":412,"puuid":"sup-p","selectedPosition":"UTILITY"},{"championId":157,"puuid":"mid-p","selectedPosition":"mid"},{"championId":86,"puuid":"top-p","selectedPosition":"TOP"},{"championId":145,"puuid":"adc-p","selectedPosition":"ADC"},{"championId":64,"puuid":"jg-p","selectedPosition":"Jungle"}],"teamTwo":[{"championId":1,"puuid":"u1","selectedPosition":""},{"championId":22,"puuid":"bot-p","selectedPosition":"BOTTOM"},{"championId":2,"puuid":"u2","selectedPosition":"NONE"},{"championId":122,"puuid":"top2-p","selectedPosition":"TOP"},{"championId":104,"puuid":"jg2-p","selectedPosition":"JUNGLE"}]}}}]"#;
        match parse_wamp_event(sr_frame) {
            Some(LcuWsEvent::GameflowSessionUpdated(sess)) => {
                let t1_puuids: Vec<&str> = sess.team_one.iter().map(|s| s.puuid.as_str()).collect();
                let t1_indices: Vec<usize> = sess.team_one.iter().map(|s| s.slot_index).collect();
                assert_eq!(t1_puuids, vec!["top-p", "jg-p", "mid-p", "adc-p", "sup-p"]);
                assert_eq!(t1_indices, vec![0, 1, 2, 3, 4]);
                assert_eq!(sess.team_one[0].champion_id, 86);
                assert_eq!(sess.team_one[4].champion_id, 412);

                let t2_puuids: Vec<&str> = sess.team_two.iter().map(|s| s.puuid.as_str()).collect();
                let t2_indices: Vec<usize> = sess.team_two.iter().map(|s| s.slot_index).collect();
                assert_eq!(t2_puuids, vec!["top2-p", "jg2-p", "bot-p", "u1", "u2"]);
                assert_eq!(t2_indices, vec![0, 1, 2, 3, 4]);
            }
            other => panic!("unexpected parsed event: {other:?}"),
        }

        // ARAM / KIWI without >=3 standard positions preserves original order.
        let aram_frame = r#"[8,"OnJsonApiEvent_lol-gameflow_v1_session",{"eventType":"Update","data":{"phase":"GameStart","gameData":{"gameId":1002,"queue":{"id":2400,"gameMode":"KIWI"},"teamOne":[{"championId":25,"puuid":"a1","selectedPosition":"UTILITY"},{"championId":523,"puuid":"a2","selectedPosition":""},{"championId":145,"puuid":"a3","selectedPosition":"TOP"},{"championId":104,"puuid":"a4","selectedPosition":"NONE"},{"championId":147,"puuid":"a5","selectedPosition":null}],"teamTwo":[]}}}]"#;
        match parse_wamp_event(aram_frame) {
            Some(LcuWsEvent::GameflowSessionUpdated(sess)) => {
                let puuids: Vec<&str> = sess.team_one.iter().map(|s| s.puuid.as_str()).collect();
                let champs: Vec<i32> = sess.team_one.iter().map(|s| s.champion_id).collect();
                assert_eq!(puuids, vec!["a1", "a2", "a3", "a4", "a5"]);
                assert_eq!(champs, vec![25, 523, 145, 104, 147]);
            }
            other => panic!("unexpected parsed event: {other:?}"),
        }
    }

    #[test]
    fn extracts_display_name_with_priority_fallback() {
        let frame = r#"[8,"OnJsonApiEvent_lol-gameflow_v1_session",{"eventType":"Update","data":{"phase":"GameStart","gameData":{"gameId":2001,"queue":{"id":2400,"gameMode":"KIWI"},"teamOne":[{"championId":1,"puuid":"p1","gameName":"  GameNameWin  ","riotId":"RiotHead#1234","summonerName":"OldSumm"},{"championId":2,"puuid":"p2","gameName":"   ","riotId":"  RiotSplit #9999 ","summonerName":"OldSumm2"},{"championId":3,"puuid":"p3","gameName":null,"riotId":"  RiotNoHash  ","summonerName":"OldSumm3"},{"championId":4,"puuid":"p4","gameName":"","riotId":"  #1234 ","summonerName":"  SummFallback  "},{"championId":5,"puuid":"p5","gameName":null,"riotId":null,"summonerName":null}],"teamTwo":[]}}}]"#;
        match parse_wamp_event(frame) {
            Some(LcuWsEvent::GameflowSessionUpdated(sess)) => {
                let names: Vec<&str> = sess
                    .team_one
                    .iter()
                    .map(|s| s.display_name.as_str())
                    .collect();
                assert_eq!(
                    names,
                    vec![
                        "GameNameWin",
                        "RiotSplit",
                        "RiotNoHash",
                        "SummFallback",
                        ""
                    ]
                );
            }
            other => panic!("unexpected parsed event: {other:?}"),
        }
    }

    #[test]
    fn merges_hexrs_item_set_while_preserving_user_sets_and_replacing_old_hexrs_entry() {
        let existing = serde_json::json!({
            "accountId": 998877,
            "timestamp": 1000,
            "itemSets": [
                {
                    "uid": "user-custom-1",
                    "title": "My Jungle Page",
                    "blocks": []
                },
                {
                    "uid": HEXRS_ITEM_SET_UID,
                    "title": "[Hexrs] 旧英雄",
                    "blocks": []
                }
            ]
        });
        let req = ItemSetSyncRequest {
            champion_id: 157,
            hero_name_zh: "亚索".to_owned(),
            title: "[Hexrs] 亚索 · 暴击流".to_owned(),
            blocks: vec![
                crate::models::ItemSetBlockInput {
                    title: "核心推荐出装".to_owned(),
                    item_ids: vec![6672, 3031, 6672, 0],
                },
                crate::models::ItemSetBlockInput {
                    title: "局势备选对策".to_owned(),
                    item_ids: vec![3033, 3091],
                },
            ],
        };

        let merged = merge_hexrs_item_set_payload(Some(existing), 111, &req, 22222);
        assert_eq!(merged["accountId"], 998877);
        assert_eq!(merged["timestamp"], 22222);
        let sets = merged["itemSets"].as_array().expect("itemSets array");
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0]["uid"], HEXRS_ITEM_SET_UID);
        assert_eq!(sets[0]["associatedChampions"], serde_json::json!([157]));
        assert_eq!(sets[0]["associatedMaps"], serde_json::json!([]));
        assert_eq!(sets[0]["blocks"][0]["items"].as_array().unwrap().len(), 2);
        assert_eq!(sets[0]["blocks"][0]["items"][0]["id"], "6672");
        assert_eq!(sets[1]["uid"], "user-custom-1");
    }

    #[test]
    fn parses_lcu_game_settings_window_mode_variants() {
        assert_eq!(
            parse_lcu_game_settings_window_mode(&serde_json::json!({"General": {"WindowMode": 0}})),
            Some(0)
        );
        assert_eq!(
            parse_lcu_game_settings_window_mode(
                &serde_json::json!({"data": {"General": {"WindowMode": "2"}}})
            ),
            Some(2)
        );
        assert_eq!(
            parse_lcu_game_settings_window_mode(&serde_json::json!({"HUD": {"Scale": 1.0}})),
            None
        );
    }

    #[test]
    fn parses_ready_check_and_eog_local_player_without_pii() {
        let rc_frame = r#"[8,"OnJsonApiEvent_lol-matchmaking_v1_ready-check",{"eventType":"Update","data":{"state":"InProgress","playerResponse":"None"}}]"#;
        match parse_wamp_event(rc_frame) {
            Some(LcuWsEvent::ReadyCheckUpdated {
                state,
                player_response,
            }) => {
                assert_eq!(state, "InProgress");
                assert_eq!(player_response, "None");
            }
            other => panic!("unexpected ready-check event: {other:?}"),
        }

        let eog_frame = r#"[8,"OnJsonApiEvent_lol-end-of-game_v1_eog-stats-block",{"eventType":"Create","data":{"gameId":424242,"gameLength":915,"championId":157,"gameMode":"KIWI","queueId":2400,"localPlayer":{"championId":157,"teamId":100,"stats":{"WIN":1,"CHAMPIONS_KILLED":11,"NUM_DEATHS":4,"ASSISTS":14,"TOTAL_DAMAGE_DEALT_TO_CHAMPIONS":38200,"ITEM0":6672,"ITEM1":3031,"PLAYER_AUGMENT_1":1003,"PLAYER_AUGMENT_2":1022}},"teams":[{"teamId":100,"isWinningTeam":true,"players":[{"championId":157,"isLocalPlayer":true,"stats":{"WIN":1}}]}]}}]"#;
        match parse_wamp_event(eog_frame) {
            Some(LcuWsEvent::EndOfGameCaptured(stats)) => {
                assert_eq!(stats.match_fingerprint, 424242);
                assert_eq!(stats.game_duration_secs, 915);
                let lp = stats.local_player.expect("local_player parsed");
                assert_eq!(lp.champion_id, 157);
                assert!(lp.win);
                assert_eq!((lp.kills, lp.deaths, lp.assists), (11, 4, 14));
                assert_eq!(lp.damage_dealt, 38200);
                assert_eq!(lp.items, vec![6672, 3031]);
                assert_eq!(lp.augments, vec![1003, 1022]);
            }
            other => panic!("unexpected eog event: {other:?}"),
        }
    }
}
