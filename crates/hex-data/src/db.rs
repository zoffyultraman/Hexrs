//! In-memory SQLite query engine (`< 1ms` lookups) and dual-layer Arena/ARAM recommender.

use std::collections::HashSet;
use std::fs;
#[cfg(has_bundled_meta_db)]
use std::fs::File;
#[cfg(has_bundled_meta_db)]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use hex_core::HeroTier;
use rusqlite::backup::Backup;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::schema::init_schema;
use crate::seed::{lookup_item_name_zh, populate_seed_data};
use crate::situational::{
    adapt_build_for_situation, analyze_match_threats, build_counter_item_pool_for_hero,
    OwnHeroContext, SituationalEnemyInput,
};

const SYNERGY_LIFT_THRESHOLD: f64 = 1.15;
const SYNERGY_MIN_SAMPLES: i32 = 30;
#[cfg(has_bundled_meta_db)]
const SQLITE_MAGIC_HEADER: &[u8] = b"SQLite format 3\0";

#[cfg(has_bundled_meta_db)]
const BUNDLED_META_DB_ZST: &[u8] = include_bytes!("../assets/meta.db.zst");

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

fn is_dir_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".hexrs_write_probe_{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Returns the portable `<exe_dir>/data` directory, falling back to `%LOCALAPPDATA%/Hexrs` if unavailable or read-only.
pub fn data_dir() -> PathBuf {
    DATA_DIR
        .get_or_init(|| {
            if let Some(exe_data_dir) = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("data")))
            {
                if is_dir_writable(&exe_data_dir) {
                    return exe_data_dir;
                }
            }
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("Hexrs")
        })
        .clone()
}

/// Returns the default path to the local `meta.db` database file.
pub fn db_path() -> PathBuf {
    data_dir().join("meta.db")
}

/// Computes Bayesian-smoothed win rate per `code_artifact.md` Section 4.2.
///
/// Formula: `(wins + prior_c * base_rate) / (games + prior_c)`.
pub fn bayesian_smoothed_win_rate(wins: f64, games: f64, base_rate: f64, prior_c: f64) -> f64 {
    let denom = games + prior_c;
    if denom <= 0.0 {
        base_rate
    } else {
        (wins + prior_c * base_rate) / denom
    }
}

/// Overall net direction of a champion's ARAM balance adjustments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AramBalanceSummary {
    Buffed,
    Nerfed,
    Mixed,
    Neutral,
}

/// Single formatted ARAM balance modifier pill (e.g., `伤害 +10%`, `承伤 -10%`, `急速 +20`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AramBalanceChip {
    pub label: String,
    pub value_text: String,
    pub is_buff: bool,
}

/// Official Riot ARAM champion balance modifiers (`hero_aram_balance` table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AramBalanceBuff {
    pub dmg_dealt: f64,
    pub dmg_taken: f64,
    pub healing: f64,
    pub shielding: f64,
    pub ability_haste: f64,
    pub tenacity: f64,
    pub attack_speed: f64,
    pub energy_regen: f64,
    pub mana_regen: f64,
    pub move_speed: f64,
}

impl Default for AramBalanceBuff {
    fn default() -> Self {
        Self {
            dmg_dealt: 1.0,
            dmg_taken: 1.0,
            healing: 1.0,
            shielding: 1.0,
            ability_haste: 0.0,
            tenacity: 1.0,
            attack_speed: 1.0,
            energy_regen: 1.0,
            mana_regen: 1.0,
            move_speed: 1.0,
        }
    }
}

impl AramBalanceBuff {
    /// Returns `true` when at least one ARAM modifier differs from neutral.
    pub fn has_adjustments(&self) -> bool {
        (self.dmg_dealt - 1.0).abs() >= 1e-4
            || (self.dmg_taken - 1.0).abs() >= 1e-4
            || (self.healing - 1.0).abs() >= 1e-4
            || (self.shielding - 1.0).abs() >= 1e-4
            || self.ability_haste.abs() >= 1e-4
            || (self.tenacity - 1.0).abs() >= 1e-4
            || (self.attack_speed - 1.0).abs() >= 1e-4
            || (self.energy_regen - 1.0).abs() >= 1e-4
            || (self.mana_regen - 1.0).abs() >= 1e-4
            || (self.move_speed - 1.0).abs() >= 1e-4
    }

    /// Formats all active non-neutral ARAM modifiers into ordered UI pills.
    pub fn chips(&self) -> Vec<AramBalanceChip> {
        let mut out = Vec::new();
        let push_ratio = |out: &mut Vec<AramBalanceChip>, label: &str, ratio: f64, higher_is_buff: bool| {
            if (ratio - 1.0).abs() < 1e-4 {
                return;
            }
            let pct = (ratio - 1.0) * 100.0;
            let value_text = if (pct - pct.round()).abs() < 0.05 {
                format!("{:+.0}%", pct.round())
            } else {
                format!("{pct:+.1}%")
            };
            let is_buff = if higher_is_buff {
                ratio > 1.0
            } else {
                ratio < 1.0
            };
            out.push(AramBalanceChip {
                label: label.to_owned(),
                value_text,
                is_buff,
            });
        };

        push_ratio(&mut out, "伤害", self.dmg_dealt, true);
        push_ratio(&mut out, "承伤", self.dmg_taken, false);
        if self.ability_haste.abs() >= 1e-4 {
            let value_text = if (self.ability_haste - self.ability_haste.round()).abs() < 0.05 {
                format!("{:+.0}", self.ability_haste.round())
            } else {
                format!("{:+.1}", self.ability_haste)
            };
            out.push(AramBalanceChip {
                label: "急速".to_owned(),
                value_text,
                is_buff: self.ability_haste > 0.0,
            });
        }
        push_ratio(&mut out, "治疗", self.healing, true);
        push_ratio(&mut out, "护盾", self.shielding, true);
        push_ratio(&mut out, "韧性", self.tenacity, true);
        push_ratio(&mut out, "攻速", self.attack_speed, true);
        push_ratio(&mut out, "能量", self.energy_regen, true);
        push_ratio(&mut out, "回蓝", self.mana_regen, true);
        push_ratio(&mut out, "移速", self.move_speed, true);
        out
    }

    /// Summarizes whether the champion's ARAM adjustments are pure buffs, pure nerfs, or mixed.
    pub fn net_summary(&self) -> AramBalanceSummary {
        let chips = self.chips();
        if chips.is_empty() {
            return AramBalanceSummary::Neutral;
        }
        let has_buff = chips.iter().any(|c| c.is_buff);
        let has_nerf = chips.iter().any(|c| !c.is_buff);
        match (has_buff, has_nerf) {
            (true, false) => AramBalanceSummary::Buffed,
            (false, true) => AramBalanceSummary::Nerfed,
            (true, true) => AramBalanceSummary::Mixed,
            (false, false) => AramBalanceSummary::Neutral,
        }
    }
}

/// Champion strength and metadata entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeroStats {
    pub hero_id: i32,
    pub name_zh: String,
    pub title_zh: String,
    pub alias: String,
    pub tier: HeroTier,
    pub win_rate: f64,
    pub pick_rate: f64,
    pub tags: Vec<String>,
    #[serde(default)]
    pub aram_balance: Option<AramBalanceBuff>,
}

/// Highlighted bench champion card sorted by tier & win rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchHighlight {
    pub hero_id: i32,
    pub name_zh: String,
    pub tier: HeroTier,
    pub win_rate: f64,
    pub tags: Vec<String>,
    #[serde(default)]
    pub aram_balance: Option<AramBalanceBuff>,
}

/// Real-time team composition balance diagnosis.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TeamDiagnosis {
    pub ad_ratio: f64,
    pub ap_ratio: f64,
    pub tank_total: f64,
    pub cc_total: f64,
    pub warnings: Vec<String>,
}

/// Recommended champion combining duo synergy and comp balance adjustment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynergyRecommendation {
    pub hero_id: i32,
    pub name_zh: String,
    pub tier: HeroTier,
    pub win_rate: f64,
    pub tags: Vec<String>,
    pub composite_score: f64,
    pub synergy_reason: Option<String>,
    pub comp_reason: Option<String>,
}

/// Combined team diagnosis and ranked champion recommendations.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TeamRecommendations {
    pub diagnosis: TeamDiagnosis,
    pub top_picks: Vec<SynergyRecommendation>,
}

/// Single item entry in a recommended build path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildItemInfo {
    pub id: i32,
    pub name_zh: String,
    pub already_owned: bool,
    #[serde(default)]
    pub situational_tag: Option<String>,
}

/// Recommended build path tailored to playstyle, live item ownership, and match threats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicBuildPlan {
    pub playstyle_tag: String,
    pub win_rate: f64,
    pub items: Vec<BuildItemInfo>,
    #[serde(default)]
    pub situational_items: Vec<BuildItemInfo>,
    #[serde(default)]
    pub situation_summary: Option<String>,
}

/// Golden synergy alert badge triggered when `lift_score > 1.15 && sample_size >= 30`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynergyAlert {
    pub partner_augment_id: i32,
    pub partner_name_zh: String,
    pub lift_score: f64,
    pub sample_size: i32,
    pub badge: String,
}

/// Minimum recorded hero×augment sample games required to show reliable hero stats.
pub const AUGMENT_MIN_HERO_SAMPLES: i32 = 30;

/// Evaluation of an offered hextech augment card for the active champion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AugmentEvaluation {
    pub augment_id: i32,
    pub name_zh: String,
    pub rarity: String,
    pub desc_zh: String,
    pub tier: HeroTier,
    pub win_rate: f64,
    pub pick_rate: f64,
    #[serde(default)]
    pub sample_size: i32,
    #[serde(default)]
    pub low_sample: bool,
    pub synergy_alert: Option<SynergyAlert>,
}

/// Pre-match preview card containing top 3 augments and core 3-item builds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeroPreview {
    pub hero_id: i32,
    pub name_zh: String,
    pub tier: HeroTier,
    pub win_rate: f64,
    pub tags: Vec<String>,
    #[serde(default)]
    pub aram_balance: Option<AramBalanceBuff>,
    pub top_augments: Vec<AugmentEvaluation>,
    pub core_builds: Vec<DynamicBuildPlan>,
}

/// Perceptual hash dictionary entry used by `hex-vision` for `< 2ms` icon matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AugmentHashEntry {
    pub augment_id: i32,
    pub phash: u64,
}

/// Augment display metadata entry returned by `MetaEngine::list_augment_names`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AugmentNameEntry {
    pub augment_id: i32,
    pub name_zh: String,
    pub rarity: String,
}

/// Thread-safe in-memory SQLite engine serving sub-millisecond meta queries.
pub struct MetaEngine {
    conn: Mutex<Connection>,
}

impl MetaEngine {
    /// Opens the default `<exe_dir>/data/meta.db` (or `%LOCALAPPDATA%/Hexrs/meta.db` fallback), installing bundled/seed data if missing or outdated, and loads into RAM.
    pub fn open_default() -> Result<Self> {
        let dir = data_dir();
        fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create data directory {}", dir.display()))?;
        let path = db_path();

        let needs_init = if !path.exists() {
            true
        } else {
            let check_conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .with_context(|| format!("failed to inspect existing {}", path.display()))?;
            let hero_count: i64 = check_conn
                .query_row("SELECT COUNT(*) FROM hero_tier_stats", [], |row| row.get(0))
                .unwrap_or(0);
            let aug_count: i64 = check_conn
                .query_row("SELECT COUNT(*) FROM augment_meta", [], |row| row.get(0))
                .unwrap_or(0);
            let data_version: String = check_conn
                .query_row(
                    "SELECT value FROM meta_info WHERE key = 'data_version'",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or_default();
            let builds_hero_count: i64 = check_conn
                .query_row(
                    "SELECT COUNT(DISTINCT hero_id) FROM hero_builds",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            let aram_balance_count: i64 = check_conn
                .query_row("SELECT COUNT(*) FROM hero_aram_balance", [], |row| row.get(0))
                .unwrap_or(0);

            hero_count == 0
                || (cfg!(has_bundled_meta_db)
                    && (aug_count < 100
                        || !data_version.starts_with("aramhex8-")
                        || builds_hero_count < 100
                        || aram_balance_count == 0))
        };

        if needs_init {
            let installed_bundled = try_install_bundled_db(&dir, &path);
            if !installed_bundled {
                info!(path = %path.display(), "initializing cold-start meta.db seed dataset");
                let disk_conn = Connection::open(&path)
                    .with_context(|| format!("failed to create/open {}", path.display()))?;
                init_schema(&disk_conn)?;
                populate_seed_data(&disk_conn)?;
            }
        }

        Self::open_from_path(&path)
    }

    /// Returns `(champion_count, augment_count)` from the active in-memory SQLite database.
    pub fn stats_counts(&self) -> (usize, usize) {
        let Ok(conn) = self.conn.lock() else {
            return (0, 0);
        };
        let champs: i64 = conn
            .query_row("SELECT COUNT(*) FROM champions", [], |row| row.get(0))
            .unwrap_or(0);
        let augs: i64 = conn
            .query_row("SELECT COUNT(*) FROM augment_meta", [], |row| row.get(0))
            .unwrap_or(0);
        (champs.max(0) as usize, augs.max(0) as usize)
    }

    /// Returns the `data_version` stored in `meta_info`, or empty string if missing.
    pub fn data_version(&self) -> String {
        let Ok(conn) = self.conn.lock() else {
            return String::new();
        };
        conn.query_row(
            "SELECT value FROM meta_info WHERE key = 'data_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or_default()
    }

    /// Lists all non-empty augment names and rarities stored in `augment_meta`,
    /// prioritizing augments that have real `hero_id > 0` statistics over duplicate-named Arena IDs.
    pub fn list_augment_names(&self) -> Vec<AugmentNameEntry> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT m.augment_id, m.name_zh, m.rarity
             FROM augment_meta m
             LEFT JOIN (
                 SELECT augment_id, COUNT(*) AS hero_cnt
                 FROM hero_augment_stats
                 WHERE hero_id > 0
                 GROUP BY augment_id
             ) h ON h.augment_id = m.augment_id
             WHERE TRIM(m.name_zh) != ''
             ORDER BY COALESCE(h.hero_cnt, 0) DESC, m.augment_id DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok(AugmentNameEntry {
                augment_id: row.get(0)?,
                name_zh: row.get(1)?,
                rarity: row.get(2)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    /// Loads an existing SQLite `meta.db` file read-only into an in-memory SQLite connection.
    pub fn open_from_path(path: &Path) -> Result<Self> {
        let mem_conn = load_path_into_memory(path)?;
        Ok(Self {
            conn: Mutex::new(mem_conn),
        })
    }

    /// Atomically reloads the in-memory database from a newly hot-updated SQLite file on disk.
    pub fn reload_from_path(&mut self, path: &Path) -> Result<()> {
        let next_conn = load_path_into_memory(path)?;
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| anyhow!("MetaEngine connection mutex poisoned"))?;
        *guard = next_conn;
        Ok(())
    }

    /// Resolves a champion ID from a Live API `championName`, `rawChampionName`, alias, Chinese name, or Chinese title.
    pub fn resolve_champion_id_by_alias(&self, alias_or_name: &str) -> Option<i32> {
        let trimmed = alias_or_name.trim();
        if trimmed.is_empty() {
            return None;
        }

        const RAW_PREFIX: &str = "game_character_displayname_";
        let stripped = if trimmed
            .get(..RAW_PREFIX.len())
            .map(|prefix| prefix.eq_ignore_ascii_case(RAW_PREFIX))
            .unwrap_or(false)
        {
            trimmed[RAW_PREFIX.len()..].trim()
        } else {
            trimmed
        };

        let target_ascii = normalize_identifier(trimmed);
        let stripped_ascii = normalize_identifier(stripped);

        let conn = self.conn.lock().ok()?;
        let mut stmt = conn
            .prepare("SELECT hero_id, alias, name_zh, title_zh FROM champions")
            .ok()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i32>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .ok()?;

        for (hero_id, alias, name_zh, title_zh) in rows.flatten() {
            let alias_norm = normalize_identifier(&alias);
            if !alias_norm.is_empty()
                && ((!target_ascii.is_empty() && alias_norm == target_ascii)
                    || (!stripped_ascii.is_empty() && alias_norm == stripped_ascii))
            {
                return Some(hero_id);
            }

            let name_trimmed = name_zh.trim();
            let title_trimmed = title_zh.trim();
            if (!name_trimmed.is_empty() && (name_trimmed == trimmed || name_trimmed == stripped))
                || (!title_trimmed.is_empty()
                    && (title_trimmed == trimmed || title_trimmed == stripped))
            {
                return Some(hero_id);
            }
        }
        None
    }

    /// Fetches tier, win rate, pick rate, and playstyle tags for a single champion.
    pub fn get_hero_stats(&self, hero_id: i32) -> Option<HeroStats> {
        let conn = self.conn.lock().ok()?;
        query_hero_stats(&conn, hero_id)
    }

    /// Returns the champion's DataDragon alias (e.g. `"Yasuo"`) for `hero_id`, if present.
    pub fn get_hero_alias(&self, hero_id: i32) -> Option<String> {
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT alias FROM champions WHERE hero_id = ?1",
            params![hero_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Returns up to `limit` highest-priority bench champions sorted by tier then win rate.
    pub fn highlight_bench(&self, bench_ids: &[i32], limit: usize) -> Vec<BenchHighlight> {
        if bench_ids.is_empty() || limit == 0 {
            return Vec::new();
        }
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };

        let mut seen = HashSet::new();
        let mut highlights = Vec::new();
        for &hero_id in bench_ids {
            if hero_id <= 0 || !seen.insert(hero_id) {
                continue;
            }
            if let Some(stats) = query_hero_stats(&conn, hero_id) {
                highlights.push(BenchHighlight {
                    hero_id: stats.hero_id,
                    name_zh: stats.name_zh,
                    tier: stats.tier,
                    win_rate: stats.win_rate,
                    tags: stats.tags,
                    aram_balance: stats.aram_balance,
                });
            }
        }

        highlights.sort_by(|a, b| {
            a.tier
                .sort_rank()
                .cmp(&b.tier.sort_rank())
                .then_with(|| b.win_rate.total_cmp(&a.win_rate))
        });
        highlights.truncate(limit);
        highlights
    }

    /// Runs the two-layer team recommender: duo synergy lift + team composition gap diagnosis.
    pub fn recommend_for_team(
        &self,
        teammate_ids: &[i32],
        candidate_ids: &[i32],
        top_n: usize,
    ) -> TeamRecommendations {
        let Ok(conn) = self.conn.lock() else {
            return TeamRecommendations::default();
        };

        let diagnosis = compute_team_diagnosis(&conn, teammate_ids);
        if top_n == 0 {
            return TeamRecommendations {
                diagnosis,
                top_picks: Vec::new(),
            };
        }

        let teammate_set: HashSet<i32> = teammate_ids.iter().copied().filter(|&id| id > 0).collect();
        let pool: Vec<i32> = if candidate_ids.is_empty() {
            list_all_hero_ids(&conn)
        } else {
            candidate_ids.to_vec()
        };

        let need_ap = diagnosis.warnings.iter().any(|w| w == "缺魔法伤害");
        let need_ad = diagnosis.warnings.iter().any(|w| w == "缺物理伤害");
        let need_tank = diagnosis.warnings.iter().any(|w| w == "缺前排开团");
        let need_cc = diagnosis.warnings.iter().any(|w| w == "缺硬控");

        let mut seen_candidates = HashSet::new();
        let mut recs = Vec::new();

        for cand_id in pool {
            if cand_id <= 0 || teammate_set.contains(&cand_id) || !seen_candidates.insert(cand_id) {
                continue;
            }
            let Some(stats) = query_hero_stats(&conn, cand_id) else {
                continue;
            };

            let mut score = stats.win_rate + f64::from(5 - stats.tier.sort_rank()) * 1.4;
            let mut best_synergy: Option<(f64, String)> = None;

            for &mate_id in &teammate_set {
                if let Some((mate_name, duo_wr, lift)) = query_duo_synergy(&conn, cand_id, mate_id) {
                    let bonus = (duo_wr - 50.0).max(0.0) * 0.45 + (lift - 1.0).max(0.0) * 18.0;
                    let replace = best_synergy
                        .as_ref()
                        .map(|(best_bonus, _)| bonus > *best_bonus)
                        .unwrap_or(true);
                    if replace {
                        best_synergy = Some((
                            bonus,
                            format!("与{mate_name}搭配胜率 {duo_wr:.1}%"),
                        ));
                    }
                }
            }

            let synergy_reason = best_synergy.map(|(bonus, reason)| {
                score += bonus;
                reason
            });

            let mut comp_reasons = Vec::new();
            if let Some(attrs) = query_hero_attributes(&conn, cand_id) {
                if need_ap && attrs.ap_weight >= 0.60 {
                    score += attrs.ap_weight * 4.5;
                    comp_reasons.push("补魔法伤害");
                }
                if need_ad && attrs.ad_weight >= 0.60 {
                    score += attrs.ad_weight * 4.5;
                    comp_reasons.push("补物理伤害");
                }
                if need_tank && attrs.tank_score >= 0.60 {
                    score += attrs.tank_score * 5.0;
                    comp_reasons.push("补前排开团");
                }
                if need_cc && attrs.cc_score >= 0.60 {
                    score += attrs.cc_score * 4.0;
                    comp_reasons.push("补硬控");
                }
            }

            let comp_reason = if comp_reasons.is_empty() {
                None
            } else {
                Some(comp_reasons.join(" · "))
            };

            recs.push(SynergyRecommendation {
                hero_id: stats.hero_id,
                name_zh: stats.name_zh,
                tier: stats.tier,
                win_rate: stats.win_rate,
                tags: stats.tags,
                composite_score: score,
                synergy_reason,
                comp_reason,
            });
        }

        recs.sort_by(|a, b| {
            b.composite_score
                .total_cmp(&a.composite_score)
                .then_with(|| b.win_rate.total_cmp(&a.win_rate))
        });
        recs.truncate(top_n);

        TeamRecommendations {
            diagnosis,
            top_picks: recs,
        }
    }

    /// Returns a champion's pre-match preview (top 3 augments + core 6-item builds).
    pub fn get_hero_preview(&self, hero_id: i32) -> Option<HeroPreview> {
        let conn = self.conn.lock().ok()?;
        let stats = query_hero_stats(&conn, hero_id)?;
        let has_sample_col = has_hero_augment_sample_size_col(&conn);

        let top_augments = if has_sample_col {
            let mut aug_stmt = conn
                .prepare(
                    "SELECT m.augment_id, m.name_zh, m.rarity, m.desc_zh, s.tier, s.win_rate, s.pick_rate, s.sample_size
                     FROM hero_augment_stats s
                     JOIN augment_meta m ON m.augment_id = s.augment_id
                     WHERE s.hero_id = ?1
                     ORDER BY CASE WHEN s.sample_size >= ?2 THEN 0 ELSE 1 END, s.win_rate DESC
                     LIMIT 3",
                )
                .ok()?;

            let mapped = aug_stmt
                .query_map(params![hero_id, AUGMENT_MIN_HERO_SAMPLES], |row| {
                    let tier_str: String = row.get(4)?;
                    let win_rate: f64 = row.get(5)?;
                    let sample_size: i32 = row.get(7)?;
                    Ok(AugmentEvaluation {
                        augment_id: row.get(0)?,
                        name_zh: row.get(1)?,
                        rarity: row.get(2)?,
                        desc_zh: row.get(3)?,
                        tier: HeroTier::from_label(&tier_str)
                            .unwrap_or_else(|| tier_from_win_rate(win_rate)),
                        win_rate,
                        pick_rate: row.get(6)?,
                        sample_size,
                        low_sample: sample_size < AUGMENT_MIN_HERO_SAMPLES,
                        synergy_alert: None,
                    })
                })
                .ok()?
                .flatten()
                .collect::<Vec<_>>();
            mapped
        } else {
            let mut aug_stmt = conn
                .prepare(
                    "SELECT m.augment_id, m.name_zh, m.rarity, m.desc_zh, s.tier, s.win_rate, s.pick_rate
                     FROM hero_augment_stats s
                     JOIN augment_meta m ON m.augment_id = s.augment_id
                     WHERE s.hero_id = ?1
                     ORDER BY s.win_rate DESC
                     LIMIT 3",
                )
                .ok()?;

            let mapped = aug_stmt
                .query_map(params![hero_id], |row| {
                    let tier_str: String = row.get(4)?;
                    let win_rate: f64 = row.get(5)?;
                    Ok(AugmentEvaluation {
                        augment_id: row.get(0)?,
                        name_zh: row.get(1)?,
                        rarity: row.get(2)?,
                        desc_zh: row.get(3)?,
                        tier: HeroTier::from_label(&tier_str)
                            .unwrap_or_else(|| tier_from_win_rate(win_rate)),
                        win_rate,
                        pick_rate: row.get(6)?,
                        sample_size: 0,
                        low_sample: false,
                        synergy_alert: None,
                    })
                })
                .ok()?
                .flatten()
                .collect::<Vec<_>>();
            mapped
        };

        let core_builds = query_hero_builds(&conn, hero_id, &[]);

        Some(HeroPreview {
            hero_id: stats.hero_id,
            name_zh: stats.name_zh,
            tier: stats.tier,
            win_rate: stats.win_rate,
            tags: stats.tags,
            aram_balance: stats.aram_balance,
            top_augments,
            core_builds,
        })
    }

    /// Lists all augment perceptual hashes (`u64`) for `hex-vision` matching.
    pub fn list_augment_hashes(&self) -> Vec<AugmentHashEntry> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare("SELECT augment_id, phash FROM augment_meta") else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, i32>(0)?, row.get::<_, String>(1)?))
        }) else {
            return Vec::new();
        };

        rows.flatten()
            .filter_map(|(augment_id, hex)| {
                let cleaned = hex.trim().trim_start_matches("0x");
                u64::from_str_radix(cleaned, 16)
                    .ok()
                    .map(|phash| AugmentHashEntry { augment_id, phash })
            })
            .collect()
    }

    /// Evaluates offered augments for `hero_id`, flagging golden `⚡ 完美协同` against `owned_aug_ids`
    /// and marking hero×augment entries missing or below `AUGMENT_MIN_HERO_SAMPLES` as `low_sample`.
    pub fn evaluate_augment_offer(
        &self,
        hero_id: i32,
        offered_aug_ids: &[i32],
        owned_aug_ids: &[i32],
    ) -> Vec<AugmentEvaluation> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let has_sample_col = has_hero_augment_sample_size_col(&conn);

        let mut results = Vec::with_capacity(offered_aug_ids.len());
        for &aug_id in offered_aug_ids {
            let Some((name_zh, rarity, desc_zh)) = conn
                .query_row(
                    "SELECT name_zh, rarity, desc_zh FROM augment_meta WHERE augment_id = ?1",
                    params![aug_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
                )
                .optional()
                .ok()
                .flatten()
            else {
                continue;
            };

            let (tier, win_rate, pick_rate, sample_size, low_sample, synergy_alert) = if hero_id > 0 {
                let primary = query_hero_augment_stat(&conn, hero_id, aug_id, has_sample_col);
                let best = match primary {
                    Some((_, _, _, n)) if n >= AUGMENT_MIN_HERO_SAMPLES => {
                        primary.map(|(t, wr, pr, n)| (aug_id, t, wr, pr, n))
                    }
                    _ => {
                        let primary_n = primary.as_ref().map(|(_, _, _, n)| *n).unwrap_or(-1);
                        let sibling = query_sibling_hero_augment_stat(
                            &conn,
                            hero_id,
                            &name_zh,
                            aug_id,
                            has_sample_col,
                        );
                        match (primary, sibling) {
                            (Some(p), Some(s)) => {
                                if s.4 > primary_n {
                                    Some(s)
                                } else {
                                    Some((aug_id, p.0, p.1, p.2, p.3))
                                }
                            }
                            (Some(p), None) => Some((aug_id, p.0, p.1, p.2, p.3)),
                            (None, Some(s)) => Some(s),
                            (None, None) => None,
                        }
                    }
                };

                match best {
                    Some((resolved_aug_id, tier_str, wr, pr, n)) if n >= AUGMENT_MIN_HERO_SAMPLES => (
                        HeroTier::from_label(&tier_str).unwrap_or_else(|| tier_from_win_rate(wr)),
                        wr,
                        pr,
                        n,
                        false,
                        find_best_augment_synergy(&conn, hero_id, resolved_aug_id, owned_aug_ids),
                    ),
                    Some((_, _, wr, pr, n)) => (HeroTier::D, wr, pr, n.max(0), true, None),
                    None => (HeroTier::D, 0.0, 0.0, 0, true, None),
                }
            } else {
                let avg: Option<(f64, f64)> = conn
                    .query_row(
                        "SELECT AVG(win_rate), AVG(pick_rate) FROM hero_augment_stats WHERE augment_id = ?1",
                        params![aug_id],
                        |row| Ok((row.get::<_, Option<f64>>(0)?, row.get::<_, Option<f64>>(1)?)),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .and_then(|(w, p)| Some((w?, p?)));
                let (wr, pr) = avg.unwrap_or((50.0, 5.0));
                (
                    tier_from_win_rate(wr),
                    (wr * 10.0).round() / 10.0,
                    pr,
                    0,
                    false,
                    find_best_augment_synergy(&conn, hero_id, aug_id, owned_aug_ids),
                )
            };

            results.push(AugmentEvaluation {
                augment_id: aug_id,
                name_zh,
                rarity,
                desc_zh,
                tier,
                win_rate,
                pick_rate,
                sample_size,
                low_sample,
                synergy_alert,
            });
        }

        results
    }

    /// Selects the highest-fit core item build plan given owned augments and already-purchased items.
    pub fn get_dynamic_build(
        &self,
        hero_id: i32,
        owned_aug_ids: &[i32],
        owned_item_ids: &[i32],
    ) -> Option<DynamicBuildPlan> {
        let conn = self.conn.lock().ok()?;
        let builds = query_hero_builds(&conn, hero_id, owned_item_ids);
        if builds.is_empty() {
            return None;
        }

        if owned_aug_ids.is_empty() {
            return builds.into_iter().next();
        }

        builds.into_iter().max_by(|a, b| {
            let score_a = score_build_for_augments(a, owned_aug_ids);
            let score_b = score_build_for_augments(b, owned_aug_ids);
            score_a.total_cmp(&score_b)
        })
    }

    /// Returns the champion's dynamic build plan, or a generic 6-item fallback when unknown.
    pub fn get_dynamic_build_or_fallback(
        &self,
        hero_id: Option<i32>,
        owned_aug_ids: &[i32],
        owned_item_ids: &[i32],
    ) -> DynamicBuildPlan {
        if let Some(id) = hero_id {
            if let Some(plan) = self.get_dynamic_build(id, owned_aug_ids, owned_item_ids) {
                return plan;
            }
        }

        DynamicBuildPlan {
            playstyle_tag: "通用推荐".to_owned(),
            win_rate: 50.0,
            items: vec![
                BuildItemInfo {
                    id: 3078,
                    name_zh: "三相之力".to_owned(),
                    already_owned: owned_item_ids.contains(&3078),
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 3053,
                    name_zh: "斯特拉克的挑战护手".to_owned(),
                    already_owned: owned_item_ids.contains(&3053),
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 6333,
                    name_zh: "死亡之舞".to_owned(),
                    already_owned: owned_item_ids.contains(&6333),
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 3111,
                    name_zh: "水银之靴".to_owned(),
                    already_owned: owned_item_ids.contains(&3111),
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 3071,
                    name_zh: "黑色切割者".to_owned(),
                    already_owned: owned_item_ids.contains(&3071),
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 3065,
                    name_zh: "振奋盔甲".to_owned(),
                    already_owned: owned_item_ids.contains(&3065),
                    situational_tag: None,
                },
            ],
            situational_items: Vec::new(),
            situation_summary: None,
        }
    }

    /// Returns a situation-adapted dynamic build plan using live enemy composition, items,
    /// KDA, and local-player death threats, falling back to `get_dynamic_build_or_fallback`
    /// when live team context is unavailable.
    pub fn get_situational_dynamic_build_or_fallback(
        &self,
        hero_id: Option<i32>,
        owned_aug_ids: &[i32],
        owned_item_ids: &[i32],
        live: Option<&hex_core::LiveGameState>,
    ) -> DynamicBuildPlan {
        let base = self.get_dynamic_build_or_fallback(hero_id, owned_aug_ids, owned_item_ids);
        let Some(live_state) = live else {
            return base;
        };
        let Some(my_team) = live_state.active_team else {
            return base;
        };

        let enemies_raw: Vec<&hex_core::LivePlayerEntry> = live_state
            .players
            .iter()
            .filter(|p| p.team != my_team)
            .collect();
        if enemies_raw.is_empty() {
            return base;
        }

        // Resolve enemy champion IDs before acquiring `self.conn` lock to avoid recursive locking.
        let resolved_enemy_ids: Vec<Option<i32>> = enemies_raw
            .iter()
            .map(|enemy| {
                self.resolve_champion_id_by_alias(&enemy.raw_champion_name)
                    .or_else(|| self.resolve_champion_id_by_alias(&enemy.champion_name))
            })
            .collect();

        let (own_attr, enemy_attrs): (Option<HeroAttrRow>, Vec<Option<HeroAttrRow>>) =
            if let Ok(conn) = self.conn.lock() {
                let own_a = hero_id.and_then(|id| query_hero_attributes(&conn, id));
                let e_attrs = resolved_enemy_ids
                    .iter()
                    .map(|eid| eid.and_then(|id| query_hero_attributes(&conn, id)))
                    .collect();
                (own_a, e_attrs)
            } else {
                (None, vec![None; resolved_enemy_ids.len()])
            };

        let enemy_inputs: Vec<SituationalEnemyInput> = enemies_raw
            .iter()
            .zip(resolved_enemy_ids.into_iter())
            .zip(enemy_attrs.into_iter())
            .map(|((enemy, eid), attr)| {
                let (killed_me_count, assisted_kill_me_count) =
                    match_death_threat_counts(enemy, &live_state.death_threats);
                let (ad_weight, ap_weight, tank_score, cc_score) = attr
                    .map(|a| (a.ad_weight, a.ap_weight, a.tank_score, a.cc_score))
                    .unwrap_or((0.5, 0.5, 0.25, 0.25));
                SituationalEnemyInput {
                    hero_id: eid,
                    ad_weight,
                    ap_weight,
                    tank_score,
                    cc_score,
                    level: enemy.level,
                    kills: enemy.kills,
                    deaths: enemy.deaths,
                    assists: enemy.assists,
                    item_ids: enemy.item_ids.clone(),
                    killed_me_count,
                    assisted_kill_me_count,
                }
            })
            .collect();

        let own_ctx = OwnHeroContext {
            hero_id,
            ad_weight: own_attr.map(|a| a.ad_weight).unwrap_or(0.5),
            ap_weight: own_attr.map(|a| a.ap_weight).unwrap_or(0.5),
            tank_score: own_attr.map(|a| a.tank_score).unwrap_or(0.25),
            cc_score: own_attr.map(|a| a.cc_score).unwrap_or(0.25),
            playstyle_tag: base.playstyle_tag.clone(),
        };

        let profile = analyze_match_threats(&enemy_inputs);
        adapt_build_for_situation(base, &own_ctx, owned_item_ids, &profile)
    }

    /// Returns `(name_zh, rarity)` for an `augment_id` from `augment_meta`, if known.
    pub fn get_augment_display_info(&self, augment_id: i32) -> Option<(String, String)> {
        if augment_id <= 0 {
            return None;
        }
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT name_zh, rarity FROM augment_meta WHERE augment_id = ?1",
            params![augment_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Returns the Chinese display name for `hero_id` from `champions`, if known.
    pub fn get_champion_name_zh(&self, hero_id: i32) -> Option<String> {
        if hero_id <= 0 {
            return None;
        }
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT name_zh FROM champions WHERE hero_id = ?1",
            params![hero_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Builds an LCU native in-game shop item set payload for `hero_id` containing the primary
    /// 6-item build, optional secondary playstyle build, and archetype-matched situational counters.
    pub fn build_shop_item_set_request(
        &self,
        hero_id: i32,
        owned_aug_ids: &[i32],
    ) -> Option<hex_core::ItemSetSyncRequest> {
        if hero_id <= 0 {
            return None;
        }
        let hero_stats = self.get_hero_stats(hero_id);
        let hero_name_zh = hero_stats
            .as_ref()
            .map(|s| s.name_zh.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("英雄#{hero_id}"));

        let primary = self.get_dynamic_build_or_fallback(Some(hero_id), owned_aug_ids, &[]);
        let primary_ids: Vec<i32> = primary
            .items
            .iter()
            .take(6)
            .map(|it| it.id)
            .filter(|&id| id > 0)
            .collect();
        if primary_ids.is_empty() {
            return None;
        }

        let mut blocks = Vec::new();
        let primary_block_title = if primary.playstyle_tag.is_empty() {
            "核心推荐出装".to_owned()
        } else {
            format!("核心推荐出装 · {}", primary.playstyle_tag)
        };
        blocks.push(hex_core::ItemSetBlockInput {
            title: primary_block_title,
            item_ids: primary_ids,
        });

        let own_attr = self
            .conn
            .lock()
            .ok()
            .and_then(|conn| query_hero_attributes(&conn, hero_id));
        let own_ctx = OwnHeroContext {
            hero_id: Some(hero_id),
            ad_weight: own_attr.map(|a| a.ad_weight).unwrap_or(0.5),
            ap_weight: own_attr.map(|a| a.ap_weight).unwrap_or(0.5),
            tank_score: own_attr.map(|a| a.tank_score).unwrap_or(0.25),
            cc_score: own_attr.map(|a| a.cc_score).unwrap_or(0.25),
            playstyle_tag: primary.playstyle_tag.clone(),
        };
        let counter_pool = build_counter_item_pool_for_hero(&own_ctx, &primary);
        if !counter_pool.is_empty() {
            blocks.push(hex_core::ItemSetBlockInput {
                title: "局势对策备选 (重伤 / 破盾 / 抗AP / 抗AD)".to_owned(),
                item_ids: counter_pool,
            });
        }

        if let Some(preview) = self.get_hero_preview(hero_id) {
            if let Some(alt) = preview
                .core_builds
                .into_iter()
                .find(|b| b.playstyle_tag != primary.playstyle_tag && !b.items.is_empty())
            {
                let alt_ids: Vec<i32> = alt
                    .items
                    .iter()
                    .take(6)
                    .map(|it| it.id)
                    .filter(|&id| id > 0)
                    .collect();
                if !alt_ids.is_empty() {
                    let alt_title = if alt.playstyle_tag.is_empty() {
                        "备选出装流派".to_owned()
                    } else {
                        format!("备选流派 · {}", alt.playstyle_tag)
                    };
                    blocks.push(hex_core::ItemSetBlockInput {
                        title: alt_title,
                        item_ids: alt_ids,
                    });
                }
            }
        }

        let set_title = if primary.playstyle_tag.is_empty() {
            format!("[Hexrs] {hero_name_zh}")
        } else {
            format!("[Hexrs] {hero_name_zh} · {}", primary.playstyle_tag)
        };

        Some(hex_core::ItemSetSyncRequest {
            champion_id: hero_id,
            hero_name_zh,
            title: set_title,
            blocks,
        })
    }
}

fn match_death_threat_counts(
    enemy: &hex_core::LivePlayerEntry,
    threats: &[hex_core::LiveDeathThreat],
) -> (u32, u32) {
    let enemy_raw = enemy.raw_champion_name.trim();
    let enemy_name = enemy.champion_name.trim();
    for threat in threats {
        let t_raw = threat.raw_champion_name.trim();
        let t_name = threat.champion_name.trim();
        if (!enemy_raw.is_empty() && !t_raw.is_empty() && enemy_raw.eq_ignore_ascii_case(t_raw))
            || (!enemy_name.is_empty() && !t_name.is_empty() && enemy_name == t_name)
        {
            return (threat.killer_count, threat.assist_count);
        }
    }
    (0, 0)
}

#[cfg(has_bundled_meta_db)]
fn try_install_bundled_db(dir: &Path, target_db: &Path) -> bool {
    use tracing::warn;

    let decompressed = match zstd::stream::decode_all(BUNDLED_META_DB_ZST) {
        Ok(bytes) => bytes,
        Err(err) => {
            warn!(error = %err, "failed to decompress bundled meta.db.zst; falling back to seed");
            return false;
        }
    };

    if !decompressed.starts_with(SQLITE_MAGIC_HEADER) {
        warn!("bundled meta.db.zst did not decode to a valid SQLite 3 header");
        return false;
    }

    let tmp_path = dir.join("meta.db.tmp");
    {
        let mut tmp_file = match File::create(&tmp_path) {
            Ok(f) => f,
            Err(err) => {
                warn!(error = %err, "failed to create meta.db.tmp for bundled DB");
                return false;
            }
        };
        if let Err(err) = tmp_file.write_all(&decompressed).and_then(|_| tmp_file.sync_all()) {
            warn!(error = %err, "failed to write bundled meta.db.tmp");
            let _ = fs::remove_file(&tmp_path);
            return false;
        }
    }

    if let Err(err) = fs::rename(&tmp_path, target_db) {
        warn!(error = %err, "failed to install bundled meta.db");
        let _ = fs::remove_file(&tmp_path);
        return false;
    }

    if let Ok(conn) = Connection::open_with_flags(target_db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        if let Ok(Some(ver)) = conn
            .query_row(
                "SELECT value FROM meta_info WHERE key = 'data_version'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
        {
            let _ = fs::write(dir.join("version.txt"), ver.trim());
        }
    }

    info!(path = %target_db.display(), "installed bundled CDragon meta.db");
    true
}

#[cfg(not(has_bundled_meta_db))]
fn try_install_bundled_db(_dir: &Path, _target_db: &Path) -> bool {
    false
}

fn load_path_into_memory(path: &Path) -> Result<Connection> {
    let disk_conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("failed to open SQLite file read-only at {}", path.display()))?;
    let mut mem_conn =
        Connection::open_in_memory().context("failed to allocate in-memory SQLite database")?;
    {
        let backup = Backup::new(&disk_conn, &mut mem_conn)
            .context("failed to initialize SQLite backup into memory")?;
        backup
            .run_to_completion(256, Duration::ZERO, None)
            .context("failed to load meta.db into memory")?;
    }
    Ok(mem_conn)
}

#[derive(Debug, Clone, Copy)]
struct HeroAttrRow {
    ad_weight: f64,
    ap_weight: f64,
    tank_score: f64,
    cc_score: f64,
}

fn query_hero_aram_balance(conn: &Connection, hero_id: i32) -> Option<AramBalanceBuff> {
    conn.query_row(
        "SELECT dmg_dealt, dmg_taken, healing, shielding, ability_haste,
                tenacity, attack_speed, energy_regen, mana_regen, move_speed
         FROM hero_aram_balance
         WHERE hero_id = ?1",
        params![hero_id],
        |row| {
            Ok(AramBalanceBuff {
                dmg_dealt: row.get(0)?,
                dmg_taken: row.get(1)?,
                healing: row.get(2)?,
                shielding: row.get(3)?,
                ability_haste: row.get(4)?,
                tenacity: row.get(5)?,
                attack_speed: row.get(6)?,
                energy_regen: row.get(7)?,
                mana_regen: row.get(8)?,
                move_speed: row.get(9)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
    .filter(AramBalanceBuff::has_adjustments)
}

fn query_hero_stats(conn: &Connection, hero_id: i32) -> Option<HeroStats> {
    let aram_balance = query_hero_aram_balance(conn, hero_id);
    conn.query_row(
        "SELECT c.hero_id, c.name_zh, c.title_zh, c.alias, t.tier, t.win_rate, t.pick_rate, t.tags
         FROM champions c
         JOIN hero_tier_stats t ON t.hero_id = c.hero_id
         WHERE c.hero_id = ?1",
        params![hero_id],
        |row| {
            let tier_str: String = row.get(4)?;
            let win_rate: f64 = row.get(5)?;
            let tags_raw: String = row.get(7)?;
            Ok(HeroStats {
                hero_id: row.get(0)?,
                name_zh: row.get(1)?,
                title_zh: row.get(2)?,
                alias: row.get(3)?,
                tier: HeroTier::from_label(&tier_str).unwrap_or_else(|| tier_from_win_rate(win_rate)),
                win_rate,
                pick_rate: row.get(6)?,
                tags: parse_tags(&tags_raw),
                aram_balance: aram_balance.clone(),
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

fn query_hero_attributes(conn: &Connection, hero_id: i32) -> Option<HeroAttrRow> {
    conn.query_row(
        "SELECT ad_weight, ap_weight, tank_score, cc_score FROM hero_attributes WHERE hero_id = ?1",
        params![hero_id],
        |row| {
            Ok(HeroAttrRow {
                ad_weight: row.get(0)?,
                ap_weight: row.get(1)?,
                tank_score: row.get(2)?,
                cc_score: row.get(3)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

fn query_duo_synergy(conn: &Connection, hero_x: i32, hero_y: i32) -> Option<(String, f64, f64)> {
    let (a, b) = if hero_x <= hero_y {
        (hero_x, hero_y)
    } else {
        (hero_y, hero_x)
    };

    conn.query_row(
        "SELECT c.name_zh, d.duo_win_rate, d.lift_score
         FROM hero_duo_synergy d
         JOIN champions c ON c.hero_id = ?3
         WHERE d.hero_a = ?1 AND d.hero_b = ?2",
        params![a, b, hero_y],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?, row.get::<_, f64>(2)?)),
    )
    .optional()
    .ok()
    .flatten()
}

fn list_all_hero_ids(conn: &Connection) -> Vec<i32> {
    let Ok(mut stmt) = conn.prepare("SELECT hero_id FROM hero_tier_stats") else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, i32>(0)) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn compute_team_diagnosis(conn: &Connection, teammate_ids: &[i32]) -> TeamDiagnosis {
    let mut ad_sum = 0.0;
    let mut ap_sum = 0.0;
    let mut tank_total = 0.0;
    let mut cc_total = 0.0;
    let mut count = 0usize;

    for &hero_id in teammate_ids {
        if hero_id <= 0 {
            continue;
        }
        if let Some(attrs) = query_hero_attributes(conn, hero_id) {
            ad_sum += attrs.ad_weight;
            ap_sum += attrs.ap_weight;
            tank_total += attrs.tank_score;
            cc_total += attrs.cc_score;
            count += 1;
        }
    }

    if count == 0 {
        return TeamDiagnosis {
            ad_ratio: 0.5,
            ap_ratio: 0.5,
            tank_total: 0.0,
            cc_total: 0.0,
            warnings: Vec::new(),
        };
    }

    let total_dmg = ad_sum + ap_sum;
    let (ad_ratio, ap_ratio) = if total_dmg > 0.0 {
        (ad_sum / total_dmg, ap_sum / total_dmg)
    } else {
        (0.5, 0.5)
    };

    let mut warnings = Vec::new();
    if ap_ratio < 0.25 {
        warnings.push("缺魔法伤害".to_owned());
    }
    if ad_ratio < 0.25 {
        warnings.push("缺物理伤害".to_owned());
    }
    if tank_total < 0.80 {
        warnings.push("缺前排开团".to_owned());
    }
    if cc_total < 0.80 {
        warnings.push("缺硬控".to_owned());
    }

    TeamDiagnosis {
        ad_ratio,
        ap_ratio,
        tank_total,
        cc_total,
        warnings,
    }
}

fn find_best_augment_synergy(
    conn: &Connection,
    hero_id: i32,
    offered_aug_id: i32,
    owned_aug_ids: &[i32],
) -> Option<SynergyAlert> {
    let mut best: Option<SynergyAlert> = None;

    for &owned_id in owned_aug_ids {
        if owned_id <= 0 || owned_id == offered_aug_id {
            continue;
        }
        let (a, b) = if offered_aug_id <= owned_id {
            (offered_aug_id, owned_id)
        } else {
            (owned_id, offered_aug_id)
        };

        let found = conn
            .query_row(
                "SELECT s.lift_score, s.sample_size, m.name_zh
                 FROM augment_synergy s
                 JOIN augment_meta m ON m.augment_id = ?4
                 WHERE s.aug_a = ?1
                   AND s.aug_b = ?2
                   AND (s.hero_id = ?3 OR s.hero_id = 0)
                   AND s.lift_score > ?5
                   AND s.sample_size >= ?6
                 ORDER BY CASE WHEN s.hero_id = ?3 THEN 0 ELSE 1 END, s.lift_score DESC
                 LIMIT 1",
                params![
                    a,
                    b,
                    hero_id,
                    owned_id,
                    SYNERGY_LIFT_THRESHOLD,
                    SYNERGY_MIN_SAMPLES
                ],
                |row| {
                    Ok(SynergyAlert {
                        partner_augment_id: owned_id,
                        partner_name_zh: row.get(2)?,
                        lift_score: row.get(0)?,
                        sample_size: row.get(1)?,
                        badge: "⚡ 完美协同".to_owned(),
                    })
                },
            )
            .optional()
            .ok()
            .flatten();

        if let Some(alert) = found {
            let replace = best
                .as_ref()
                .map(|curr| alert.lift_score > curr.lift_score)
                .unwrap_or(true);
            if replace {
                best = Some(alert);
            }
        }
    }

    best
}

fn query_hero_builds(
    conn: &Connection,
    hero_id: i32,
    owned_item_ids: &[i32],
) -> Vec<DynamicBuildPlan> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT playstyle_tag, core_items_json, win_rate
         FROM hero_builds
         WHERE hero_id = ?1
         ORDER BY win_rate DESC",
    ) else {
        return Vec::new();
    };

    let Ok(rows) = stmt.query_map(params![hero_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, f64>(2)?,
        ))
    }) else {
        return Vec::new();
    };

    rows.flatten()
        .map(|(playstyle_tag, items_json, win_rate)| DynamicBuildPlan {
            playstyle_tag,
            win_rate,
            items: parse_core_items(&items_json, owned_item_ids),
            situational_items: Vec::new(),
            situation_summary: None,
        })
        .filter(|plan| !plan.items.is_empty())
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawCoreItemEntry {
    Id(i32),
    Obj {
        id: i32,
        #[serde(default)]
        name_zh: String,
    },
}

fn parse_core_items(raw_json: &str, owned_item_ids: &[i32]) -> Vec<BuildItemInfo> {
    let Ok(entries) = serde_json::from_str::<Vec<RawCoreItemEntry>>(raw_json) else {
        return Vec::new();
    };

    entries
        .into_iter()
        .map(|entry| match entry {
            RawCoreItemEntry::Id(id) => BuildItemInfo {
                id,
                name_zh: lookup_item_name_zh(id).to_owned(),
                already_owned: owned_item_ids.contains(&id),
                situational_tag: None,
            },
            RawCoreItemEntry::Obj { id, name_zh } => BuildItemInfo {
                id,
                name_zh: if name_zh.is_empty() {
                    lookup_item_name_zh(id).to_owned()
                } else {
                    name_zh
                },
                already_owned: owned_item_ids.contains(&id),
                situational_tag: None,
            },
        })
        .collect()
}

fn score_build_for_augments(build: &DynamicBuildPlan, owned_aug_ids: &[i32]) -> f64 {
    let mut score = build.win_rate;
    let tag = build.playstyle_tag.as_str();

    let has_onhit_aug = owned_aug_ids
        .iter()
        .any(|id| matches!(id, 1003 | 1015 | 1020 | 1022));
    let has_ap_aug = owned_aug_ids.iter().any(|id| matches!(id, 1001 | 1010));
    let has_tank_aug = owned_aug_ids
        .iter()
        .any(|id| matches!(id, 1014 | 1017 | 1009 | 1021));

    if has_onhit_aug && (tag.contains("特效") || tag.contains("攻速") || tag.contains("暴击")) {
        score += 3.0;
    }
    if has_ap_aug && (tag.contains("AP") || tag.contains("法") || tag.contains("灼烧")) {
        score += 3.0;
    }
    if has_tank_aug && (tag.contains("坦") || tag.contains("重装") || tag.contains("半肉")) {
        score += 3.0;
    }

    score
}

fn parse_tags(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(list) = serde_json::from_str::<Vec<String>>(trimmed) {
        return list;
    }
    trimmed
        .split([',', '，', '|', '/'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn normalize_identifier(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn has_hero_augment_sample_size_col(conn: &Connection) -> bool {
    let Ok(mut stmt) = conn.prepare("PRAGMA table_info(hero_augment_stats)") else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return false;
    };
    let found = rows.flatten().any(|name| name == "sample_size");
    found
}

fn query_hero_augment_stat(
    conn: &Connection,
    hero_id: i32,
    aug_id: i32,
    has_sample_col: bool,
) -> Option<(String, f64, f64, i32)> {
    if has_sample_col {
        conn.query_row(
            "SELECT tier, win_rate, pick_rate, sample_size
             FROM hero_augment_stats
             WHERE hero_id = ?1 AND augment_id = ?2",
            params![hero_id, aug_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .ok()
        .flatten()
    } else {
        conn.query_row(
            "SELECT tier, win_rate, pick_rate
             FROM hero_augment_stats
             WHERE hero_id = ?1 AND augment_id = ?2",
            params![hero_id, aug_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, AUGMENT_MIN_HERO_SAMPLES)),
        )
        .optional()
        .ok()
        .flatten()
    }
}

fn query_sibling_hero_augment_stat(
    conn: &Connection,
    hero_id: i32,
    name_zh: &str,
    exclude_aug_id: i32,
    has_sample_col: bool,
) -> Option<(i32, String, f64, f64, i32)> {
    if has_sample_col {
        conn.query_row(
            "SELECT m.augment_id, s.tier, s.win_rate, s.pick_rate, s.sample_size
             FROM augment_meta m
             JOIN hero_augment_stats s ON s.augment_id = m.augment_id AND s.hero_id = ?1
             WHERE m.name_zh = ?2 AND m.augment_id != ?3
             ORDER BY s.sample_size DESC, s.win_rate DESC
             LIMIT 1",
            params![hero_id, name_zh, exclude_aug_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()
        .ok()
        .flatten()
    } else {
        conn.query_row(
            "SELECT m.augment_id, s.tier, s.win_rate, s.pick_rate
             FROM augment_meta m
             JOIN hero_augment_stats s ON s.augment_id = m.augment_id AND s.hero_id = ?1
             WHERE m.name_zh = ?2 AND m.augment_id != ?3
             ORDER BY s.win_rate DESC
             LIMIT 1",
            params![hero_id, name_zh, exclude_aug_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    AUGMENT_MIN_HERO_SAMPLES,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    }
}

fn tier_from_win_rate(win_rate: f64) -> HeroTier {
    if win_rate >= 57.0 {
        HeroTier::SPlus
    } else if win_rate >= 54.5 {
        HeroTier::S
    } else if win_rate >= 52.5 {
        HeroTier::A
    } else if win_rate >= 50.0 {
        HeroTier::B
    } else if win_rate >= 47.5 {
        HeroTier::C
    } else {
        HeroTier::D
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_engine_with_fixture() -> MetaEngine {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        init_schema(&conn).expect("init schema");

        conn.execute(
            "INSERT INTO augment_meta (augment_id, name_zh, rarity, phash, desc_zh) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![6, "全能", "黄金", "0000000000000000", "Arena duplicate"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO augment_meta (augment_id, name_zh, rarity, phash, desc_zh) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![1006, "全能", "黄金", "0000000000000000", "ARAM Mayhem variant"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO augment_meta (augment_id, name_zh, rarity, phash, desc_zh) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![2001, "稀有海克斯", "棱彩", "0000000000000000", "Low sample test"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO augment_meta (augment_id, name_zh, rarity, phash, desc_zh) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![2002, "无统计海克斯", "白银", "0000000000000000", "Missing stats test"],
        )
        .unwrap();

        // 1006 has real hero stats (hero_id=157, sample_size=120 >= 30); 6 has 0 hero stats.
        conn.execute(
            "INSERT INTO hero_augment_stats (hero_id, augment_id, tier, win_rate, pick_rate, sample_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![157, 1006, "S", 55.4, 18.2, 120],
        )
        .unwrap();
        // 2001 has < 30 samples for hero 157.
        conn.execute(
            "INSERT INTO hero_augment_stats (hero_id, augment_id, tier, win_rate, pick_rate, sample_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![157, 2001, "S+", 61.0, 2.1, 12],
        )
        .unwrap();
        // Global row for 6 has zero hero stats (hero_id = 0).
        conn.execute(
            "INSERT INTO hero_augment_stats (hero_id, augment_id, tier, win_rate, pick_rate, sample_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![0, 6, "B", 50.5, 4.0, 0],
        )
        .unwrap();

        MetaEngine {
            conn: Mutex::new(conn),
        }
    }

    #[test]
    fn list_augment_names_prioritizes_real_hero_stats_over_duplicate_names() {
        let engine = test_engine_with_fixture();
        let names = engine.list_augment_names();
        let ids: Vec<i32> = names
            .into_iter()
            .filter(|e| e.name_zh == "全能")
            .map(|e| e.augment_id)
            .collect();
        assert_eq!(ids, vec![1006, 6]);
    }

    #[test]
    fn evaluate_augment_offer_flags_low_sample_and_missing_and_resolves_sibling() {
        let engine = test_engine_with_fixture();
        let evals = engine.evaluate_augment_offer(157, &[6, 2001, 2002], &[]);
        assert_eq!(evals.len(), 3);

        // 6 resolves to sibling 1006's real hero stats (sample_size = 120 >= 30)
        assert!(!evals[0].low_sample);
        assert_eq!(evals[0].sample_size, 120);
        assert_eq!(evals[0].tier, HeroTier::S);
        assert!((evals[0].win_rate - 55.4).abs() < 1e-6);

        // 2001 has 12 < 30 samples -> flagged low_sample
        assert!(evals[1].low_sample);
        assert_eq!(evals[1].sample_size, 12);
        assert_eq!(evals[1].tier, HeroTier::D);
        assert!(evals[1].synergy_alert.is_none());

        // 2002 missing completely -> sample_size == 0 & low_sample == true
        assert!(evals[2].low_sample);
        assert_eq!(evals[2].sample_size, 0);
        assert_eq!(evals[2].tier, HeroTier::D);
        assert!((evals[2].win_rate - 0.0).abs() < 1e-6);
    }

    #[test]
    fn resolve_champion_id_supports_alias_raw_prefix_name_zh_and_title_zh() {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        init_schema(&conn).expect("init schema");
        conn.execute(
            "INSERT INTO champions (hero_id, name_zh, title_zh, alias) VALUES (?1, ?2, ?3, ?4)",
            params![157, "亚索", "疾风剑豪", "Yasuo"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO champions (hero_id, name_zh, title_zh, alias) VALUES (?1, ?2, ?3, ?4)",
            params![134, "辛德拉", "暗黑元首", "Syndra"],
        )
        .unwrap();
        let engine = MetaEngine {
            conn: Mutex::new(conn),
        };

        assert_eq!(engine.resolve_champion_id_by_alias("Yasuo"), Some(157));
        assert_eq!(engine.resolve_champion_id_by_alias("  yasuo "), Some(157));
        assert_eq!(
            engine.resolve_champion_id_by_alias("game_character_displayname_Syndra"),
            Some(134)
        );
        assert_eq!(
            engine.resolve_champion_id_by_alias("GAME_CHARACTER_DISPLAYNAME_Yasuo"),
            Some(157)
        );
        assert_eq!(engine.resolve_champion_id_by_alias("亚索"), Some(157));
        assert_eq!(engine.resolve_champion_id_by_alias("疾风剑豪"), Some(157));
        assert_eq!(engine.resolve_champion_id_by_alias("辛德拉"), Some(134));
        assert_eq!(engine.resolve_champion_id_by_alias("暗黑元首"), Some(134));
        assert_eq!(engine.resolve_champion_id_by_alias(""), None);
        assert_eq!(engine.resolve_champion_id_by_alias("   "), None);
        assert_eq!(
            engine.resolve_champion_id_by_alias("game_character_displayname_"),
            None
        );
    }

    #[test]
    fn formats_aram_balance_chips_and_queries_seeded_hero_balance() {
        let buff = AramBalanceBuff {
            dmg_dealt: 1.10,
            dmg_taken: 0.90,
            ability_haste: 20.0,
            ..Default::default()
        };
        let chips = buff.chips();
        assert_eq!(chips.len(), 3);
        assert_eq!(chips[0].label, "伤害");
        assert_eq!(chips[0].value_text, "+10%");
        assert!(chips[0].is_buff);
        assert_eq!(chips[1].label, "承伤");
        assert_eq!(chips[1].value_text, "-10%");
        assert!(chips[1].is_buff);
        assert_eq!(chips[2].label, "急速");
        assert_eq!(chips[2].value_text, "+20");
        assert!(chips[2].is_buff);
        assert_eq!(buff.net_summary(), AramBalanceSummary::Buffed);

        let nerf = AramBalanceBuff {
            dmg_dealt: 0.90,
            dmg_taken: 1.10,
            shielding: 0.90,
            ..Default::default()
        };
        assert_eq!(nerf.net_summary(), AramBalanceSummary::Nerfed);
        assert!(nerf.chips().iter().all(|c| !c.is_buff));

        let mixed = AramBalanceBuff {
            healing: 0.80,
            tenacity: 1.20,
            ..Default::default()
        };
        assert_eq!(mixed.net_summary(), AramBalanceSummary::Mixed);
        assert_eq!(AramBalanceBuff::default().net_summary(), AramBalanceSummary::Neutral);

        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        init_schema(&conn).expect("init schema");
        populate_seed_data(&conn).expect("seed data");
        let engine = MetaEngine {
            conn: Mutex::new(conn),
        };
        let lux = engine.get_hero_stats(99).expect("lux stats");
        let lux_bal = lux.aram_balance.expect("lux aram balance");
        assert_eq!(lux_bal.net_summary(), AramBalanceSummary::Nerfed);
        let lee = engine.get_hero_preview(64).expect("lee sin preview");
        let lee_bal = lee.aram_balance.expect("lee sin aram balance");
        assert_eq!(lee_bal.net_summary(), AramBalanceSummary::Buffed);
    }
}
