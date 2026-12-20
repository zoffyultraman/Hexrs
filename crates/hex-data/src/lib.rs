//! Local SQLite read-only meta queries, Zstd hot-update loader, icon cache, and anonymized EOG reporting.

pub mod app_update;
pub mod db;
pub mod economy;
pub mod icons;
pub mod personal_stats;
pub mod reporter;
pub mod schema;
pub mod seed;
pub mod situational;
pub mod updater;

pub use app_update::{
    check_app_update, check_app_update_async, cleanup_stale_self_update_files,
    spawn_app_update_check, spawn_self_update, AppUpdateConfig, AppUpdateOutcome,
    ParsedAppVersion, SelfUpdateProgress, SelfUpdateRequest, VersionChannel,
    DEFAULT_RELEASES_API_URL, DEFAULT_RELEASES_PAGE_URL,
};

pub use db::{
    bayesian_smoothed_win_rate, data_dir, db_path, AramBalanceBuff, AramBalanceChip,
    AramBalanceSummary, AugmentEvaluation, AugmentHashEntry, AugmentNameEntry, BenchHighlight,
    BuildItemInfo, DynamicBuildPlan, HeroPreview, HeroStats, MetaEngine, SynergyAlert,
    SynergyRecommendation, TeamDiagnosis, TeamRecommendations, AUGMENT_MIN_HERO_SAMPLES,
};
pub use economy::{evaluate_economy_reminder, EconomyAlertLevel, EconomyReminder};
pub use icons::IconCache;
pub use personal_stats::{
    now_unix_secs, PersonalAugmentStat, PersonalChampionStat, PersonalHistoryModeFilter,
    PersonalHistoryStore, PersonalMatchRecord, PersonalReviewSummary, UserPreferences,
};
pub use reporter::{EogReporter, ReporterConfig};
pub use schema::{init_schema, SCHEMA_VERSION};
pub use seed::{lookup_item_name_zh, lookup_item_price, populate_seed_data};
pub use situational::{
    adapt_build_for_situation, analyze_match_threats, build_counter_item_pool_for_hero,
    MatchThreatProfile, OwnHeroContext, SituationalEnemyInput,
};
pub use updater::{
    check_and_apply_update, check_and_apply_update_async, spawn_background_update,
    ManifestPayload, UpdateOutcome, UpdaterConfig, DEFAULT_MANIFEST_URL,
};

/// Crate identifier helper verifying workspace linkage.
pub fn crate_name() -> &'static str {
    "hex-data"
}
