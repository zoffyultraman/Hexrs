//! Core state machine, process monitoring, LCU WebSocket, and Live Client Data API.

pub mod lcu;
pub mod live;
pub mod models;
pub mod player_rating;
pub mod process;
pub mod sgp;
pub mod state_machine;

pub use lcu::{
    merge_hexrs_item_set_payload, parse_lcu_game_settings_window_mode, CurrentSummonerIdentity,
    GameflowSessionSnapshot, LcuClient, LcuWsEvent, HEXRS_ITEM_SET_UID,
};
pub use live::LiveClient;
pub use models::{
    AppEvent, AppMode, AspectRoiPreset, AugmentOfferLayout, ChampSelectState,
    EndOfGameLocalPlayer, EndOfGameParticipant, EndOfGameStats, GameWindowMode,
    GameWindowModeInfo, HeroTier, ItemSetBlockInput, ItemSetSyncRequest, ItemSetSyncStatus,
    LiveDeathThreat, LiveGameState, LiveInhibitorTimer, LiveOwnedItem, LivePlayerEntry,
    LoadingPlayerSlot, LoadingScreenSnapshot, LoadingTeamSide, PremadeGroupSummary,
    RatingTierRule, RatingTitlesConfig, RoiManifest, RoiRect, SummonerRatingStatus,
    SummonerRatingSummary, TeamRatingsSnapshot, TeamSlot,
};
pub use player_rating::{
    analyze_team_ratings, is_valid_kiwi_match, score_single_match_performance, MatchFetchResult,
    NormalizedMatch, NormalizedParticipant,
};
pub use process::{
    detect_local_game_window_mode, is_current_process_elevated, parse_game_cfg_window_mode,
    parse_raw_cmdline_credentials, parse_raw_cmdline_credentials_full, window_mode_from_raw,
    LcuCredentials, ProcessMonitor, ProcessSnapshot,
};
pub use sgp::{get_sgp_match_history_url, get_sgp_server_id, SgpClient};
pub use state_machine::{spawn_core_service, CoreDiagnostics, CoreHandle, CoreRuntime};

/// Crate identifier helper verifying workspace linkage.
pub fn crate_name() -> &'static str {
    "hex-core"
}
