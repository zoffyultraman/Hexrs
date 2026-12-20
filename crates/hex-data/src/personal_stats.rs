//! Local zero-PII personal Hextech augment review SQLite store and user preferences persistence.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::db::data_dir;

/// Persistent local user preferences saved in `data_dir()/settings.json` (zero PII).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPreferences {
    pub auto_accept_match: bool,
    pub auto_sync_item_sets: bool,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            auto_accept_match: true,
            auto_sync_item_sets: true,
        }
    }
}

impl UserPreferences {
    /// Returns the path to `settings.json` inside `data_dir()`.
    pub fn default_path() -> PathBuf {
        data_dir().join("settings.json")
    }

    /// Loads preferences from disk or returns defaults if missing/unreadable.
    pub fn load_default() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Loads preferences from a specific file path.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    /// Saves preferences to `data_dir()/settings.json`.
    pub fn save_default(&self) -> Result<()> {
        self.save_to(&Self::default_path())
    }

    /// Saves preferences cleanly to `path`.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create settings dir {}", parent.display()))?;
        }
        let body =
            serde_json::to_string_pretty(self).context("failed to serialize UserPreferences")?;
        fs::write(path, body)
            .with_context(|| format!("failed to write settings file {}", path.display()))?;
        Ok(())
    }
}

/// Filter applied to the local personal Hextech review & statistics dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PersonalHistoryModeFilter {
    #[default]
    All,
    KiwiAram,
    Arena,
}

impl PersonalHistoryModeFilter {
    /// Returns `true` when `(game_mode, queue_id)` satisfies this filter.
    pub fn matches(self, game_mode: &str, queue_id: Option<i32>) -> bool {
        match self {
            Self::All => true,
            Self::KiwiAram => {
                matches!(queue_id, Some(2400) | Some(450))
                    || game_mode.eq_ignore_ascii_case("KIWI")
                    || game_mode.eq_ignore_ascii_case("ARAM")
            }
            Self::Arena => {
                matches!(queue_id, Some(1700)) || game_mode.eq_ignore_ascii_case("CHERRY")
            }
        }
    }
}

/// One locally recorded zero-PII match entry for personal Hextech review.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PersonalMatchRecord {
    pub id: i64,
    pub played_at_unix: i64,
    pub game_mode: String,
    pub queue_id: Option<i32>,
    pub champion_id: i32,
    pub win: bool,
    pub placement: u8,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub damage_dealt: u64,
    pub duration_secs: u64,
    pub items: Vec<i32>,
    pub augments: Vec<i32>,
}

/// Aggregated personal performance for one Hextech augment ID.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalAugmentStat {
    pub augment_id: i32,
    pub picks: u32,
    pub wins: u32,
    pub win_rate: f64,
}

/// Aggregated personal performance for one champion ID.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalChampionStat {
    pub champion_id: i32,
    pub games: u32,
    pub wins: u32,
    pub win_rate: f64,
    pub avg_kda: f64,
}

/// Aggregated personal Hextech review and match statistics snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PersonalReviewSummary {
    pub total_games: u32,
    pub wins: u32,
    pub win_rate: f64,
    pub avg_kda: f64,
    /// Positive for win streak, negative for loss streak, `0` when no games.
    pub current_streak: i32,
    pub total_augments_picked: u32,
    pub top_augments: Vec<PersonalAugmentStat>,
    pub top_champions: Vec<PersonalChampionStat>,
    pub recent_matches: Vec<PersonalMatchRecord>,
}

/// Local SQLite repository for personal zero-PII match & augment review (`personal_history.db`).
/// Stored separately from `meta.db` so cloud meta hot-updates never erase personal history.
pub struct PersonalHistoryStore {
    conn: Mutex<Connection>,
}

impl PersonalHistoryStore {
    /// Returns the default path (`data_dir()/personal_history.db`).
    pub fn default_path() -> PathBuf {
        data_dir().join("personal_history.db")
    }

    /// Opens or creates `data_dir()/personal_history.db`.
    pub fn open_default() -> Result<Self> {
        let path = Self::default_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create personal history dir {}", parent.display())
            })?;
        }
        let conn = Connection::open(&path).with_context(|| {
            format!(
                "failed to open personal history database at {}",
                path.display()
            )
        })?;
        Self::init_conn(conn)
    }

    /// Opens an isolated in-memory SQLite store for unit tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .context("failed to open in-memory personal history database")?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS personal_matches (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                played_at_unix  INTEGER NOT NULL,
                game_mode       TEXT NOT NULL,
                queue_id        INTEGER,
                champion_id     INTEGER NOT NULL,
                win             INTEGER NOT NULL,
                placement       INTEGER NOT NULL,
                kills           INTEGER NOT NULL DEFAULT 0,
                deaths          INTEGER NOT NULL DEFAULT 0,
                assists         INTEGER NOT NULL DEFAULT 0,
                damage_dealt    INTEGER NOT NULL DEFAULT 0,
                duration_secs   INTEGER NOT NULL DEFAULT 0,
                items_json      TEXT NOT NULL,
                augments_json   TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_personal_matches_time
                ON personal_matches (played_at_unix DESC, id DESC);
            "#,
        )
        .context("failed to initialize personal_history.db schema")?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Records a completed match unless an identical record was already saved within the last 30s.
    /// Returns `Ok(true)` if inserted, `Ok(false)` if deduplicated.
    pub fn record_match(&self, rec: &PersonalMatchRecord) -> Result<bool> {
        if rec.champion_id <= 0 {
            return Ok(false);
        }
        let played_at = if rec.played_at_unix > 0 {
            rec.played_at_unix
        } else {
            now_unix_secs()
        };

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("personal history db mutex poisoned"))?;

        let duplicate: bool = conn
            .query_row(
                "SELECT played_at_unix, champion_id, win, kills, deaths, assists, duration_secs
                 FROM personal_matches
                 ORDER BY played_at_unix DESC, id DESC
                 LIMIT 1",
                [],
                |row| {
                    let prev_ts: i64 = row.get(0)?;
                    let prev_champ: i32 = row.get(1)?;
                    let prev_win: i32 = row.get(2)?;
                    let prev_k: i64 = row.get(3)?;
                    let prev_d: i64 = row.get(4)?;
                    let prev_a: i64 = row.get(5)?;
                    let prev_dur: i64 = row.get(6)?;
                    Ok((played_at - prev_ts).abs() <= 30
                        && prev_champ == rec.champion_id
                        && (prev_win != 0) == rec.win
                        && prev_k == rec.kills as i64
                        && prev_d == rec.deaths as i64
                        && prev_a == rec.assists as i64
                        && prev_dur == rec.duration_secs as i64)
                },
            )
            .unwrap_or(false);

        if duplicate {
            return Ok(false);
        }

        let items: Vec<i32> = rec.items.iter().copied().filter(|&id| id > 0).collect();
        let augments: Vec<i32> = rec.augments.iter().copied().filter(|&id| id > 0).collect();
        let items_json = serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned());
        let augments_json = serde_json::to_string(&augments).unwrap_or_else(|_| "[]".to_owned());

        conn.execute(
            "INSERT INTO personal_matches (
                played_at_unix, game_mode, queue_id, champion_id, win, placement,
                kills, deaths, assists, damage_dealt, duration_secs, items_json, augments_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                played_at,
                rec.game_mode,
                rec.queue_id,
                rec.champion_id,
                if rec.win { 1_i32 } else { 0_i32 },
                rec.placement as i64,
                rec.kills as i64,
                rec.deaths as i64,
                rec.assists as i64,
                rec.damage_dealt as i64,
                rec.duration_secs as i64,
                items_json,
                augments_json,
            ],
        )
        .context("failed to insert personal match record")?;

        Ok(true)
    }

    /// Aggregates overall win rate, KDA, streak, top augments, top champions, and recent matches.
    pub fn build_review_summary(
        &self,
        filter: PersonalHistoryModeFilter,
        recent_limit: usize,
    ) -> PersonalReviewSummary {
        let Ok(conn) = self.conn.lock() else {
            return PersonalReviewSummary::default();
        };

        let Ok(mut stmt) = conn.prepare(
            "SELECT id, played_at_unix, game_mode, queue_id, champion_id, win, placement,
                    kills, deaths, assists, damage_dealt, duration_secs, items_json, augments_json
             FROM personal_matches
             ORDER BY played_at_unix DESC, id DESC
             LIMIT 500",
        ) else {
            return PersonalReviewSummary::default();
        };

        let rows = match stmt.query_map([], |row| {
            let items_raw: String = row.get(12)?;
            let augs_raw: String = row.get(13)?;
            Ok(PersonalMatchRecord {
                id: row.get(0)?,
                played_at_unix: row.get(1)?,
                game_mode: row.get(2)?,
                queue_id: row.get(3)?,
                champion_id: row.get(4)?,
                win: row.get::<_, i32>(5)? != 0,
                placement: row.get::<_, i64>(6)?.clamp(0, 255) as u8,
                kills: row.get::<_, i64>(7)?.max(0) as u32,
                deaths: row.get::<_, i64>(8)?.max(0) as u32,
                assists: row.get::<_, i64>(9)?.max(0) as u32,
                damage_dealt: row.get::<_, i64>(10)?.max(0) as u64,
                duration_secs: row.get::<_, i64>(11)?.max(0) as u64,
                items: serde_json::from_str::<Vec<i32>>(&items_raw).unwrap_or_default(),
                augments: serde_json::from_str::<Vec<i32>>(&augs_raw).unwrap_or_default(),
            })
        }) {
            Ok(iter) => iter.filter_map(Result::ok).collect::<Vec<_>>(),
            Err(_) => return PersonalReviewSummary::default(),
        };

        let filtered: Vec<PersonalMatchRecord> = rows
            .into_iter()
            .filter(|r| filter.matches(&r.game_mode, r.queue_id))
            .collect();

        if filtered.is_empty() {
            return PersonalReviewSummary::default();
        }

        let total_games = filtered.len() as u32;
        let mut wins = 0u32;
        let mut total_kda = 0.0f64;
        let mut total_augments_picked = 0u32;

        // Current win/loss streak starting from the latest match.
        let first_win = filtered[0].win;
        let mut streak_len = 0i32;
        for m in &filtered {
            if m.win == first_win {
                streak_len += 1;
            } else {
                break;
            }
        }
        let current_streak = if first_win { streak_len } else { -streak_len };

        let mut aug_map: HashMap<i32, (u32, u32)> = HashMap::new();
        let mut champ_map: HashMap<i32, (u32, u32, f64)> = HashMap::new();

        for m in &filtered {
            if m.win {
                wins += 1;
            }
            let kda = (m.kills as f64 + m.assists as f64) / (m.deaths.max(1) as f64);
            total_kda += kda;

            let c_entry = champ_map.entry(m.champion_id).or_insert((0, 0, 0.0));
            c_entry.0 += 1;
            if m.win {
                c_entry.1 += 1;
            }
            c_entry.2 += kda;

            let mut seen_augs = Vec::new();
            for &aug_id in &m.augments {
                if aug_id <= 0 || seen_augs.contains(&aug_id) {
                    continue;
                }
                seen_augs.push(aug_id);
                total_augments_picked += 1;
                let a_entry = aug_map.entry(aug_id).or_insert((0, 0));
                a_entry.0 += 1;
                if m.win {
                    a_entry.1 += 1;
                }
            }
        }

        let mut top_augments: Vec<PersonalAugmentStat> = aug_map
            .into_iter()
            .map(|(augment_id, (picks, aug_wins))| PersonalAugmentStat {
                augment_id,
                picks,
                wins: aug_wins,
                win_rate: (aug_wins as f64 / picks.max(1) as f64) * 100.0,
            })
            .collect();
        top_augments.sort_by(|a, b| {
            b.picks
                .cmp(&a.picks)
                .then_with(|| b.win_rate.total_cmp(&a.win_rate))
                .then_with(|| a.augment_id.cmp(&b.augment_id))
        });
        top_augments.truncate(10);

        let mut top_champions: Vec<PersonalChampionStat> = champ_map
            .into_iter()
            .map(|(champion_id, (games, c_wins, kda_sum))| PersonalChampionStat {
                champion_id,
                games,
                wins: c_wins,
                win_rate: (c_wins as f64 / games.max(1) as f64) * 100.0,
                avg_kda: kda_sum / games.max(1) as f64,
            })
            .collect();
        top_champions.sort_by(|a, b| {
            b.games
                .cmp(&a.games)
                .then_with(|| b.win_rate.total_cmp(&a.win_rate))
                .then_with(|| a.champion_id.cmp(&b.champion_id))
        });
        top_champions.truncate(6);

        let recent_matches = filtered.into_iter().take(recent_limit).collect();

        PersonalReviewSummary {
            total_games,
            wins,
            win_rate: (wins as f64 / total_games as f64) * 100.0,
            avg_kda: total_kda / total_games as f64,
            current_streak,
            total_augments_picked,
            top_augments,
            top_champions,
            recent_matches,
        }
    }

    /// Clears all locally stored personal match records.
    pub fn clear_all(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("personal history db mutex poisoned"))?;
        conn.execute("DELETE FROM personal_matches", [])
            .context("failed to clear personal_matches table")?;
        Ok(())
    }
}

/// Returns current UNIX timestamp in seconds.
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_deduplicates_and_aggregates_personal_hextech_review() {
        let store = PersonalHistoryStore::open_in_memory().expect("open memory store");
        let rec1 = PersonalMatchRecord {
            id: 0,
            played_at_unix: 1_700_000_100,
            game_mode: "KIWI".to_owned(),
            queue_id: Some(2400),
            champion_id: 157,
            win: true,
            placement: 1,
            kills: 10,
            deaths: 5,
            assists: 10,
            damage_dealt: 32000,
            duration_secs: 900,
            items: vec![6672, 3031],
            augments: vec![1003, 1022],
        };
        assert!(store.record_match(&rec1).expect("insert rec1"));
        // Identical match within 30s must be deduplicated.
        assert!(!store.record_match(&rec1).expect("dedupe rec1"));

        let rec2 = PersonalMatchRecord {
            id: 0,
            played_at_unix: 1_700_001_500,
            game_mode: "KIWI".to_owned(),
            queue_id: Some(2400),
            champion_id: 157,
            win: true,
            placement: 1,
            kills: 8,
            deaths: 2,
            assists: 8,
            damage_dealt: 28000,
            duration_secs: 840,
            items: vec![6672, 3031],
            augments: vec![1003, 1015],
        };
        assert!(store.record_match(&rec2).expect("insert rec2"));

        let rec3 = PersonalMatchRecord {
            id: 0,
            played_at_unix: 1_700_002_500,
            game_mode: "CHERRY".to_owned(),
            queue_id: Some(1700),
            champion_id: 134,
            win: false,
            placement: 4,
            kills: 3,
            deaths: 6,
            assists: 3,
            damage_dealt: 18000,
            duration_secs: 760,
            items: vec![6655],
            augments: vec![1001],
        };
        assert!(store.record_match(&rec3).expect("insert rec3"));

        let all = store.build_review_summary(PersonalHistoryModeFilter::All, 10);
        assert_eq!(all.total_games, 3);
        assert_eq!(all.wins, 2);
        assert_eq!(all.current_streak, -1);
        assert_eq!(all.top_augments[0].augment_id, 1003);
        assert_eq!(all.top_augments[0].picks, 2);
        assert_eq!(all.top_augments[0].wins, 2);
        assert_eq!(all.top_champions[0].champion_id, 157);
        assert_eq!(all.top_champions[0].games, 2);

        let kiwi = store.build_review_summary(PersonalHistoryModeFilter::KiwiAram, 10);
        assert_eq!(kiwi.total_games, 2);
        assert_eq!(kiwi.wins, 2);
        assert_eq!(kiwi.current_streak, 2);

        let arena = store.build_review_summary(PersonalHistoryModeFilter::Arena, 10);
        assert_eq!(arena.total_games, 1);
        assert_eq!(arena.wins, 0);
    }
}
