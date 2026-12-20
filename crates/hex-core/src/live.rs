//! Client for the local League Live Client Data API (`https://127.0.0.1:2999/liveclientdata/allgamedata`).

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::StatusCode;
use serde::Deserialize;

use crate::models::{
    LiveDeathThreat, LiveGameState, LiveInhibitorTimer, LiveOwnedItem, LivePlayerEntry,
    LoadingTeamSide,
};

const LIVE_ALL_GAME_DATA_URL: &str = "https://127.0.0.1:2999/liveclientdata/allgamedata";
const INHIBITOR_RESPAWN_SECS: f64 = 300.0;
const INHIBITOR_RESPAWNING_SOON_SECS: f64 = 15.0;

/// Polls the official local Live Client Data API during active games.
#[derive(Clone)]
pub struct LiveClient {
    http: reqwest::Client,
}

impl LiveClient {
    /// Creates a `LiveClient` configured for the local self-signed HTTPS endpoint with a 1.5s timeout.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_millis(1500))
            .build()
            .context("failed to build Live API reqwest client")?;
        Ok(Self { http })
    }

    /// Fetches `/liveclientdata/allgamedata` and strips player identifiers, retaining only champion/items/gold/mode.
    pub async fn fetch_all_game_data(&self) -> Result<Option<LiveGameState>> {
        let resp = match self.http.get(LIVE_ALL_GAME_DATA_URL).send().await {
            Ok(resp) => resp,
            Err(err) if err.is_connect() || err.is_timeout() => {
                // Port 2999 is unavailable during loading screen or right as the match exits.
                return Ok(None);
            }
            Err(err) => return Err(err).context("Live API request failed"),
        };

        if resp.status() == StatusCode::NOT_FOUND || resp.status() == StatusCode::SERVICE_UNAVAILABLE
        {
            return Ok(None);
        }

        let payload: RawAllGameData = resp
            .error_for_status()
            .context("Live API returned error status")?
            .json()
            .await
            .context("failed to deserialize Live API allgamedata payload")?;

        Ok(Some(into_live_game_state(payload)))
    }
}

fn extract_live_player_display_name(p: &RawLivePlayer) -> String {
    let game_name = p.riot_id_game_name.trim();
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

fn parse_live_position_rank(position: &str) -> Option<u8> {
    match position.trim().to_ascii_uppercase().as_str() {
        "TOP" => Some(0),
        "JUNGLE" => Some(1),
        "MIDDLE" | "MID" => Some(2),
        "BOTTOM" | "BOT" | "ADC" => Some(3),
        "UTILITY" | "SUPPORT" | "SUP" => Some(4),
        _ => None,
    }
}

fn sort_team_live_players(mut entries: Vec<(Option<u8>, LivePlayerEntry)>) -> Vec<LivePlayerEntry> {
    let known_roles = entries.iter().filter(|(rank, _)| rank.is_some()).count();
    if known_roles >= 3 {
        entries.sort_by_key(|(rank, _)| rank.unwrap_or(u8::MAX));
    }
    entries.into_iter().map(|(_, entry)| entry).collect()
}

fn parse_live_team(team: &str) -> LoadingTeamSide {
    if team.trim().eq_ignore_ascii_case("CHAOS") {
        LoadingTeamSide::Red
    } else {
        LoadingTeamSide::Blue
    }
}

fn into_live_game_state(raw: RawAllGameData) -> LiveGameState {
    // Match activePlayer transiently against allPlayers, then discard summoner/riotId PII.
    // Only fall back to the sole player in 1-player modes (Practice Tool); never grab player 0 in multiplayer.
    let matched_idx = raw
        .all_players
        .iter()
        .position(|player| player_matches_active(player, &raw.active_player))
        .or_else(|| {
            if raw.all_players.len() == 1 {
                Some(0)
            } else {
                None
            }
        });
    let matched_player = matched_idx.and_then(|idx| raw.all_players.get(idx));

    let active_team = matched_player.map(|p| parse_live_team(&p.team));
    let active_champion_name = matched_player
        .map(|p| p.champion_name.clone())
        .unwrap_or_default();
    let active_champion_raw_name = matched_player
        .map(|p| p.raw_champion_name.clone())
        .unwrap_or_default();

    let owned_items: Vec<LiveOwnedItem> = matched_player
        .map(|p| {
            p.items
                .iter()
                .filter(|item| item.item_id > 0)
                .map(|item| LiveOwnedItem {
                    item_id: item.item_id,
                    price: item.price,
                    consumable: item.consumable,
                })
                .collect()
        })
        .unwrap_or_default();
    let owned_item_ids: Vec<i32> = owned_items.iter().map(|item| item.item_id).collect();

    let is_dead = matched_player.map(|p| p.is_dead).unwrap_or(false);
    let respawn_timer = matched_player.map(|p| p.respawn_timer).unwrap_or(0.0);
    let game_started_event = raw
        .events
        .events
        .iter()
        .any(|e| matches!(e.event_name.as_str(), "GameStart" | "MinionsSpawning"));

    let mut blue_entries = Vec::new();
    let mut red_entries = Vec::new();
    for (idx, p) in raw.all_players.iter().enumerate() {
        let team = parse_live_team(&p.team);
        let role_rank = parse_live_position_rank(&p.position);
        let item_ids = p
            .items
            .iter()
            .map(|item| item.item_id)
            .filter(|&id| id > 0)
            .collect();
        let entry = LivePlayerEntry {
            team,
            champion_name: p.champion_name.clone(),
            raw_champion_name: p.raw_champion_name.clone(),
            display_name: extract_live_player_display_name(p),
            position: p.position.trim().to_owned(),
            level: p.level,
            kills: p.scores.kills,
            deaths: p.scores.deaths,
            assists: p.scores.assists,
            item_ids,
            is_active_player: Some(idx) == matched_idx,
        };
        match team {
            LoadingTeamSide::Blue => blue_entries.push((role_rank, entry)),
            LoadingTeamSide::Red => red_entries.push((role_rank, entry)),
        }
    }
    let mut players = sort_team_live_players(blue_entries);
    players.extend(sort_team_live_players(red_entries));

    let death_threats = if let Some(me) = matched_player {
        let my_team = parse_live_team(&me.team);
        let enemies: Vec<&RawLivePlayer> = raw
            .all_players
            .iter()
            .filter(|p| parse_live_team(&p.team) != my_team)
            .collect();
        let mut threat_map: HashMap<String, LiveDeathThreat> = HashMap::new();

        for ev in &raw.events.events {
            if ev.event_name != "ChampionKill" || !event_name_matches_player(&ev.victim_name, me) {
                continue;
            }
            if let Some(killer) = enemies
                .iter()
                .copied()
                .find(|enemy| event_name_matches_player(&ev.killer_name, enemy))
            {
                let key = threat_key_for_player(killer);
                if !key.is_empty() {
                    let entry = threat_map.entry(key).or_insert_with(|| LiveDeathThreat {
                        champion_name: killer.champion_name.clone(),
                        raw_champion_name: killer.raw_champion_name.clone(),
                        killer_count: 0,
                        assist_count: 0,
                    });
                    entry.killer_count = entry.killer_count.saturating_add(1);
                }
            }
            let mut seen_assister_indices: Vec<usize> = Vec::new();
            for assister_name in &ev.assisters {
                if let Some((e_idx, enemy)) = enemies
                    .iter()
                    .copied()
                    .enumerate()
                    .find(|(_, enemy)| event_name_matches_player(assister_name, enemy))
                {
                    if seen_assister_indices.contains(&e_idx) {
                        continue;
                    }
                    seen_assister_indices.push(e_idx);
                    let key = threat_key_for_player(enemy);
                    if !key.is_empty() {
                        let entry = threat_map.entry(key).or_insert_with(|| LiveDeathThreat {
                            champion_name: enemy.champion_name.clone(),
                            raw_champion_name: enemy.raw_champion_name.clone(),
                            killer_count: 0,
                            assist_count: 0,
                        });
                        entry.assist_count = entry.assist_count.saturating_add(1);
                    }
                }
            }
        }

        let mut list: Vec<LiveDeathThreat> = threat_map.into_values().collect();
        list.sort_by(|a, b| {
            b.killer_count
                .cmp(&a.killer_count)
                .then_with(|| b.assist_count.cmp(&a.assist_count))
                .then_with(|| b.champion_name.cmp(&a.champion_name))
        });
        list
    } else {
        Vec::new()
    };

    let downed_inhibitors = compute_downed_inhibitors(
        &raw.events.events,
        raw.game_data.game_time,
        &raw.game_data.game_mode,
        active_team,
    );

    LiveGameState {
        game_mode: raw.game_data.game_mode,
        game_time_secs: raw.game_data.game_time,
        active_champion_name,
        active_champion_raw_name,
        active_champion_id: None,
        level: raw.active_player.level,
        current_gold: raw.active_player.current_gold,
        owned_item_ids,
        owned_items,
        is_dead,
        respawn_timer,
        game_started_event,
        players,
        active_team,
        death_threats,
        downed_inhibitors,
    }
}

fn parse_inhibitor_team_and_lane(raw_name: &str) -> (LoadingTeamSide, &'static str) {
    let upper = raw_name.trim().to_ascii_uppercase();
    let team = if upper.contains("_T2_")
        || upper.contains("T2_")
        || upper.contains("CHAOS")
        || upper.contains("RED")
    {
        LoadingTeamSide::Red
    } else {
        LoadingTeamSide::Blue
    };

    let lane = if upper.contains("_L1") || upper.contains("_L0") || upper.contains("TOP") {
        "上"
    } else if upper.contains("_R1") || upper.contains("_R0") || upper.contains("BOT") {
        "下"
    } else if upper.contains("_C1") || upper.contains("_C0") || upper.contains("MID") {
        "中"
    } else {
        ""
    };
    (team, lane)
}

fn compute_downed_inhibitors(
    events: &[RawLiveEvent],
    game_time_secs: f64,
    game_mode: &str,
    active_team: Option<LoadingTeamSide>,
) -> Vec<LiveInhibitorTimer> {
    let mut active_downs: HashMap<String, (f64, bool)> = HashMap::new();

    for ev in events {
        match ev.event_name.as_str() {
            "InhibKilled" | "InhibitorKilled" => {
                let name = ev.inhib_killed.trim();
                if !name.is_empty() {
                    active_downs.insert(
                        name.to_owned(),
                        (ev.event_time + INHIBITOR_RESPAWN_SECS, false),
                    );
                }
            }
            "InhibRespawningSoon" | "InhibitorRespawningSoon" => {
                let name = ev.inhib_respawning_soon.trim();
                if !name.is_empty() {
                    active_downs.insert(
                        name.to_owned(),
                        (ev.event_time + INHIBITOR_RESPAWNING_SOON_SECS, true),
                    );
                }
            }
            "InhibRespawned" | "InhibitorRespawned" => {
                let name = ev.inhib_respawned.trim();
                if !name.is_empty() {
                    active_downs.remove(name);
                }
            }
            _ => {}
        }
    }

    let is_single_lane_mode = game_mode.eq_ignore_ascii_case("ARAM")
        || game_mode.eq_ignore_ascii_case("KIWI");

    let mut timers = Vec::new();
    for (raw_name, (respawn_at, soon_event)) in active_downs {
        let remaining = respawn_at - game_time_secs;
        if remaining <= 0.5 || !remaining.is_finite() {
            continue;
        }
        let (team, lane) = parse_inhibitor_team_and_lane(&raw_name);
        let is_ally = active_team
            .map(|my_team| my_team == team)
            .unwrap_or(team == LoadingTeamSide::Blue);
        let side_prefix = if is_ally { "我方" } else { "敌方" };
        let label = if is_single_lane_mode || lane.is_empty() {
            format!("{side_prefix}水晶")
        } else {
            format!("{side_prefix}{lane}水晶")
        };
        timers.push(LiveInhibitorTimer {
            raw_name,
            team,
            is_ally,
            label,
            remaining_secs: remaining,
            respawning_soon: soon_event || remaining <= INHIBITOR_RESPAWNING_SOON_SECS,
        });
    }

    timers.sort_by(|a, b| {
        a.remaining_secs
            .total_cmp(&b.remaining_secs)
            .then_with(|| a.raw_name.cmp(&b.raw_name))
    });
    timers
}

fn threat_key_for_player(player: &RawLivePlayer) -> String {
    let raw = normalize_identity(&player.raw_champion_name);
    if !raw.is_empty() {
        raw
    } else {
        normalize_identity(&player.champion_name)
    }
}

fn event_name_matches_player(event_player_name: &str, player: &RawLivePlayer) -> bool {
    let ev_full = normalize_identity(event_player_name);
    if ev_full.is_empty() {
        return false;
    }

    let p_riot = normalize_identity(&player.riot_id);
    if !p_riot.is_empty() {
        if ev_full == p_riot {
            return true;
        }
        if ev_full.contains('#') && p_riot.contains('#') {
            return false;
        }
    }

    let p_game = normalize_identity(&player.riot_id_game_name);
    let p_summ = normalize_identity(&player.summoner_name);
    let player_full = [p_riot.as_str(), p_game.as_str(), p_summ.as_str()];

    if player_full.iter().any(|&pf| !pf.is_empty() && pf == ev_full) {
        return true;
    }

    let ev_base = strip_riot_tag(&ev_full);
    if ev_base.is_empty() {
        return false;
    }

    player_full.iter().any(|&pf| {
        let pb = strip_riot_tag(pf);
        !pb.is_empty() && pb == ev_base
    })
}

fn normalize_identity(raw: &str) -> String {
    raw.trim().to_lowercase()
}

fn strip_riot_tag(normalized: &str) -> &str {
    match normalized.split_once('#') {
        Some((head, _)) => head.trim(),
        None => normalized,
    }
}

fn player_matches_active(player: &RawLivePlayer, active: &RawActivePlayer) -> bool {
    let a_riot = normalize_identity(&active.riot_id);
    let p_riot = normalize_identity(&player.riot_id);
    if !a_riot.is_empty() && !p_riot.is_empty() {
        if a_riot == p_riot {
            return true;
        }
        if a_riot.contains('#') && p_riot.contains('#') {
            return false;
        }
    }

    let a_game = normalize_identity(&active.riot_id_game_name);
    let p_game = normalize_identity(&player.riot_id_game_name);
    let a_summ = normalize_identity(&active.summoner_name);
    let p_summ = normalize_identity(&player.summoner_name);

    let active_full = [a_riot.as_str(), a_game.as_str(), a_summ.as_str()];
    let player_full = [p_riot.as_str(), p_game.as_str(), p_summ.as_str()];

    for &af in &active_full {
        if af.is_empty() {
            continue;
        }
        if player_full.iter().any(|&pf| !pf.is_empty() && pf == af) {
            return true;
        }
    }

    for &af in &active_full {
        let ab = strip_riot_tag(af);
        if ab.is_empty() {
            continue;
        }
        if player_full.iter().any(|&pf| {
            let pb = strip_riot_tag(pf);
            !pb.is_empty() && pb == ab
        }) {
            return true;
        }
    }

    false
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawAllGameData {
    #[serde(rename = "activePlayer")]
    active_player: RawActivePlayer,
    #[serde(rename = "allPlayers")]
    all_players: Vec<RawLivePlayer>,
    #[serde(rename = "gameData")]
    game_data: RawGameData,
    #[serde(default)]
    events: RawLiveEvents,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawLiveEvents {
    #[serde(rename = "Events", default)]
    events: Vec<RawLiveEvent>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawLiveEvent {
    #[serde(rename = "EventName", default)]
    event_name: String,
    #[serde(rename = "EventTime", default)]
    event_time: f64,
    #[serde(rename = "KillerName", default)]
    killer_name: String,
    #[serde(rename = "VictimName", default)]
    victim_name: String,
    #[serde(rename = "Assisters", default)]
    assisters: Vec<String>,
    #[serde(rename = "InhibKilled", default)]
    inhib_killed: String,
    #[serde(rename = "InhibRespawningSoon", default)]
    inhib_respawning_soon: String,
    #[serde(rename = "InhibRespawned", default)]
    inhib_respawned: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawLiveScores {
    kills: u32,
    deaths: u32,
    assists: u32,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawActivePlayer {
    level: u32,
    #[serde(rename = "currentGold")]
    current_gold: f64,
    #[serde(rename = "summonerName")]
    summoner_name: String,
    #[serde(rename = "riotId")]
    riot_id: String,
    #[serde(rename = "riotIdGameName")]
    riot_id_game_name: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawLivePlayer {
    #[serde(rename = "championName")]
    champion_name: String,
    #[serde(rename = "rawChampionName")]
    raw_champion_name: String,
    #[serde(rename = "summonerName")]
    summoner_name: String,
    #[serde(rename = "riotId")]
    riot_id: String,
    #[serde(rename = "riotIdGameName")]
    riot_id_game_name: String,
    #[serde(default)]
    team: String,
    #[serde(default)]
    position: String,
    level: u32,
    scores: RawLiveScores,
    #[serde(rename = "isDead")]
    is_dead: bool,
    #[serde(rename = "respawnTimer")]
    respawn_timer: f64,
    items: Vec<RawLiveItem>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawLiveItem {
    #[serde(rename = "itemID")]
    item_id: i32,
    #[serde(default)]
    price: u32,
    #[serde(default)]
    consumable: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGameData {
    #[serde(rename = "gameMode")]
    game_mode: String,
    #[serde(rename = "gameTime")]
    game_time: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_game_started_event_from_live_events() {
        let empty_raw: RawAllGameData = serde_json::from_str(
            r#"{"gameData":{"gameMode":"KIWI","gameTime":0.03},"events":{"Events":[]}}"#,
        )
        .expect("parse empty events");
        let empty_state = into_live_game_state(empty_raw);
        assert!(!empty_state.game_started_event);

        let started_raw: RawAllGameData = serde_json::from_str(
            r#"{"gameData":{"gameMode":"KIWI","gameTime":2.4},"events":{"Events":[{"EventName":"GameStart"}]}}"#,
        )
        .expect("parse GameStart event");
        let started_state = into_live_game_state(started_raw);
        assert!(started_state.game_started_event);
    }

    #[test]
    fn matches_active_player_with_tag_stripping_case_folding_and_raw_champion_name() {
        let raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {
                    "level": 9,
                    "currentGold": 1250.0,
                    "summonerName": "  MidPlayer#12345 ",
                    "riotId": "MidPlayer#12345",
                    "riotIdGameName": ""
                },
                "allPlayers": [
                    {
                        "championName": "亚索",
                        "rawChampionName": "game_character_displayname_Yasuo",
                        "summonerName": "TopLaner",
                        "riotId": "TopLaner#11111",
                        "items": [{"itemID": 3031}]
                    },
                    {
                        "championName": "辛德拉",
                        "rawChampionName": "game_character_displayname_Syndra",
                        "summonerName": "midplayer",
                        "riotId": "",
                        "riotIdGameName": "MIDPLAYER",
                        "items": [{"itemID": 3089}, {"itemID": 3020}]
                    }
                ],
                "gameData": {"gameMode": "KIWI", "gameTime": 420.0}
            }"#,
        )
        .expect("parse live game data");

        let state = into_live_game_state(raw);
        assert_eq!(state.active_champion_name, "辛德拉");
        assert_eq!(
            state.active_champion_raw_name,
            "game_character_displayname_Syndra"
        );
        assert_eq!(state.owned_item_ids, vec![3089, 3020]);

        // Distinct `#tag` accounts sharing the same base name must match exact tag only.
        let same_base_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {"riotId": "SameName#2222"},
                "allPlayers": [
                    {"championName": "亚索", "rawChampionName": "game_character_displayname_Yasuo", "riotId": "SameName#1111", "items": [{"itemID": 3031}]},
                    {"championName": "卡莎", "rawChampionName": "game_character_displayname_Kaisa", "riotId": "samename#2222", "items": [{"itemID": 3124}]}
                ],
                "gameData": {"gameMode": "KIWI", "gameTime": 100.0}
            }"#,
        )
        .expect("parse same base name payload");
        let same_base_state = into_live_game_state(same_base_raw);
        assert_eq!(same_base_state.active_champion_name, "卡莎");
        assert_eq!(
            same_base_state.active_champion_raw_name,
            "game_character_displayname_Kaisa"
        );
        assert_eq!(same_base_state.owned_item_ids, vec![3124]);
    }

    #[test]
    fn does_not_fallback_to_first_player_in_multiplayer_when_unmatched() {
        let multi_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {"summonerName": "UnmatchedPlayer#9999"},
                "allPlayers": [
                    {"championName": "亚索", "rawChampionName": "game_character_displayname_Yasuo", "summonerName": "PlayerOne", "items": [{"itemID": 3031}]},
                    {"championName": "辛德拉", "rawChampionName": "game_character_displayname_Syndra", "summonerName": "PlayerTwo", "items": [{"itemID": 3089}]}
                ],
                "gameData": {"gameMode": "KIWI", "gameTime": 200.0}
            }"#,
        )
        .expect("parse unmatched multiplayer payload");
        let multi_state = into_live_game_state(multi_raw);
        assert!(multi_state.active_champion_name.is_empty());
        assert!(multi_state.active_champion_raw_name.is_empty());
        assert!(multi_state.owned_item_ids.is_empty());

        // Single-player Practice Tool still falls back to the only player.
        let solo_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {},
                "allPlayers": [
                    {"championName": "亚索", "rawChampionName": "game_character_displayname_Yasuo", "summonerName": "SoloTester", "items": [{"itemID": 1055}]}
                ],
                "gameData": {"gameMode": "PRACTICETOOL", "gameTime": 15.0}
            }"#,
        )
        .expect("parse solo payload");
        let solo_state = into_live_game_state(solo_raw);
        assert_eq!(solo_state.active_champion_name, "亚索");
        assert_eq!(
            solo_state.active_champion_raw_name,
            "game_character_displayname_Yasuo"
        );
        assert_eq!(solo_state.owned_item_ids, vec![1055]);
    }

    #[test]
    fn extracts_ten_live_players_with_sr_role_presort_and_aram_order() {
        let sr_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {"riotIdGameName": "MidStar"},
                "allPlayers": [
                    {"team": "ORDER", "position": "UTILITY", "championName": "锤石", "rawChampionName": "game_character_displayname_Thresh", "summonerName": "匿名玩家1"},
                    {"team": "ORDER", "position": "MID", "championName": "辛德拉", "rawChampionName": "game_character_displayname_Syndra", "riotIdGameName": "MidStar", "riotId": "MidStar#111"},
                    {"team": "ORDER", "position": "TOP", "championName": "赛恩", "rawChampionName": "game_character_displayname_Sion", "riotId": "TopHero#222"},
                    {"team": "ORDER", "position": "ADC", "championName": "卡莎", "rawChampionName": "game_character_displayname_Kaisa", "summonerName": "BotCarry"},
                    {"team": "ORDER", "position": "JUNGLE", "championName": "李青", "rawChampionName": "game_character_displayname_LeeSin", "riotIdGameName": "JgKing"},
                    {"team": "CHAOS", "position": "BOTTOM", "championName": "厄斐琉斯", "rawChampionName": "game_character_displayname_Aphelios", "summonerName": "RedBot"},
                    {"team": "CHAOS", "position": "TOP", "championName": "墨菲特", "rawChampionName": "game_character_displayname_Malphite", "summonerName": "奥术先驱"},
                    {"team": "CHAOS", "position": "SUPPORT", "championName": "莫甘娜", "rawChampionName": "game_character_displayname_Morgana", "riotId": "RedSup#888"},
                    {"team": "CHAOS", "position": "JUNGLE", "championName": "格雷福斯", "rawChampionName": "game_character_displayname_Graves", "summonerName": "RedJg"},
                    {"team": "CHAOS", "position": "MIDDLE", "championName": "泽拉斯", "rawChampionName": "game_character_displayname_Xerath", "riotIdGameName": "BattlecastXerat"}
                ],
                "gameData": {"gameMode": "CLASSIC", "gameTime": 180.0}
            }"#,
        )
        .expect("parse 10-player SR payload");
        let sr_state = into_live_game_state(sr_raw);
        assert_eq!(sr_state.players.len(), 10);

        let blue_names: Vec<&str> = sr_state
            .players
            .iter()
            .filter(|p| p.team == LoadingTeamSide::Blue)
            .map(|p| p.display_name.as_str())
            .collect();
        let red_names: Vec<&str> = sr_state
            .players
            .iter()
            .filter(|p| p.team == LoadingTeamSide::Red)
            .map(|p| p.display_name.as_str())
            .collect();
        assert_eq!(
            blue_names,
            vec!["TopHero", "JgKing", "MidStar", "BotCarry", "匿名玩家1"]
        );
        assert_eq!(
            red_names,
            vec!["奥术先驱", "RedJg", "BattlecastXerat", "RedBot", "RedSup"]
        );
        assert_eq!(
            sr_state.players[2].raw_champion_name,
            "game_character_displayname_Syndra"
        );

        // ARAM / KIWI without positions preserves original per-team order including anonymous names.
        let aram_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {"summonerName": "烟花花火"},
                "allPlayers": [
                    {"team": "ORDER", "position": "NONE", "championName": "辛德拉", "rawChampionName": "game_character_displayname_Syndra", "summonerName": "烟花花火"},
                    {"team": "CHAOS", "position": "", "championName": "泽拉斯", "rawChampionName": "game_character_displayname_Xerath", "summonerName": "BattlecastXerat"},
                    {"team": "ORDER", "position": "NONE", "championName": "卡莎", "rawChampionName": "game_character_displayname_Kaisa", "summonerName": "奇异行者"},
                    {"team": "CHAOS", "position": "NONE", "championName": "墨菲特", "rawChampionName": "game_character_displayname_Malphite", "riotId": "输也很厉害了#9999"}
                ],
                "gameData": {"gameMode": "KIWI", "gameTime": 90.0}
            }"#,
        )
        .expect("parse ARAM payload");
        let aram_state = into_live_game_state(aram_raw);
        let aram_order: Vec<(LoadingTeamSide, &str)> = aram_state
            .players
            .iter()
            .map(|p| (p.team, p.display_name.as_str()))
            .collect();
        assert_eq!(
            aram_order,
            vec![
                (LoadingTeamSide::Blue, "烟花花火"),
                (LoadingTeamSide::Blue, "奇异行者"),
                (LoadingTeamSide::Red, "BattlecastXerat"),
                (LoadingTeamSide::Red, "输也很厉害了"),
            ]
        );
    }

    #[test]
    fn extracts_scores_items_active_team_and_aggregates_own_death_threats() {
        let raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {
                    "level": 11,
                    "currentGold": 900.0,
                    "riotId": "MyCarry#CN1",
                    "riotIdGameName": "MyCarry"
                },
                "allPlayers": [
                    {
                        "team": "ORDER",
                        "championName": "卡莎",
                        "rawChampionName": "game_character_displayname_Kaisa",
                        "riotId": "MyCarry#CN1",
                        "riotIdGameName": "MyCarry",
                        "level": 11,
                        "scores": {"kills": 5, "deaths": 3, "assists": 7},
                        "items": [{"itemID": 6672}, {"itemID": 0}, {"itemID": 3006}]
                    },
                    {
                        "team": "ORDER",
                        "championName": "锤石",
                        "rawChampionName": "game_character_displayname_Thresh",
                        "summonerName": "AllySup",
                        "level": 10,
                        "scores": {"kills": 1, "deaths": 4, "assists": 12},
                        "items": [{"itemID": 3190}]
                    },
                    {
                        "team": "CHAOS",
                        "championName": "辛德拉",
                        "rawChampionName": "game_character_displayname_Syndra",
                        "riotId": "EnemyMid#9999",
                        "riotIdGameName": "EnemyMid",
                        "level": 12,
                        "scores": {"kills": 8, "deaths": 1, "assists": 4},
                        "items": [{"itemID": 6655}, {"itemID": 4645}]
                    },
                    {
                        "team": "CHAOS",
                        "championName": "阿木木",
                        "rawChampionName": "game_character_displayname_Amumu",
                        "summonerName": "EnemyJg",
                        "level": 11,
                        "scores": {"kills": 2, "deaths": 3, "assists": 10},
                        "items": [{"itemID": 3068}]
                    }
                ],
                "events": {
                    "Events": [
                        {
                            "EventName": "ChampionKill",
                            "KillerName": "EnemyMid",
                            "VictimName": "mycarry#cn1",
                            "Assisters": ["EnemyJg#1234", "AllySup"]
                        },
                        {
                            "EventName": "ChampionKill",
                            "KillerName": "EnemyMid#9999",
                            "VictimName": "MyCarry",
                            "Assisters": []
                        },
                        {
                            "EventName": "ChampionKill",
                            "KillerName": "EnemyJg",
                            "VictimName": "AllySup",
                            "Assisters": ["EnemyMid"]
                        }
                    ]
                },
                "gameData": {"gameMode": "KIWI", "gameTime": 600.0}
            }"#,
        )
        .expect("parse live events and scores payload");

        let state = into_live_game_state(raw);
        assert_eq!(state.active_team, Some(LoadingTeamSide::Blue));

        let me = state
            .players
            .iter()
            .find(|p| p.is_active_player)
            .expect("active player flag set");
        assert_eq!(me.champion_name, "卡莎");
        assert_eq!(me.level, 11);
        assert_eq!((me.kills, me.deaths, me.assists), (5, 3, 7));
        assert_eq!(me.item_ids, vec![6672, 3006]);
        assert_eq!(
            state.players.iter().filter(|p| p.is_active_player).count(),
            1
        );

        let enemy_mid = state
            .players
            .iter()
            .find(|p| p.raw_champion_name == "game_character_displayname_Syndra")
            .expect("enemy mid present");
        assert_eq!((enemy_mid.kills, enemy_mid.deaths, enemy_mid.assists), (8, 1, 4));
        assert_eq!(enemy_mid.item_ids, vec![6655, 4645]);

        // Only deaths where MyCarry was the victim count; AllySup death and AllySup in Assisters are excluded.
        assert_eq!(
            state.death_threats,
            vec![
                LiveDeathThreat {
                    champion_name: "辛德拉".to_owned(),
                    raw_champion_name: "game_character_displayname_Syndra".to_owned(),
                    killer_count: 2,
                    assist_count: 0,
                },
                LiveDeathThreat {
                    champion_name: "阿木木".to_owned(),
                    raw_champion_name: "game_character_displayname_Amumu".to_owned(),
                    killer_count: 0,
                    assist_count: 1,
                },
            ]
        );
    }

    #[test]
    fn tracks_inhibitor_respawn_timers_including_respawning_soon_and_respawned() {
        let aram_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {"riotIdGameName": "Hero1", "currentGold": 2650.0},
                "allPlayers": [
                    {
                        "team": "ORDER",
                        "championName": "亚索",
                        "rawChampionName": "game_character_displayname_Yasuo",
                        "riotIdGameName": "Hero1",
                        "items": [{"itemID": 1038, "price": 1300, "consumable": false}]
                    }
                ],
                "events": {
                    "Events": [
                        {"EventName": "InhibKilled", "EventTime": 600.0, "InhibKilled": "Barracks_T2_C1"},
                        {"EventName": "InhibKilled", "EventTime": 750.0, "InhibKilled": "Barracks_T1_C1"},
                        {"EventName": "InhibRespawningSoon", "EventTime": 885.0, "InhibRespawningSoon": "Barracks_T2_C1"}
                    ]
                },
                "gameData": {"gameMode": "KIWI", "gameTime": 890.0}
            }"#,
        )
        .expect("parse ARAM inhibitor events");

        let aram_state = into_live_game_state(aram_raw);
        assert_eq!(aram_state.owned_items.len(), 1);
        assert_eq!(aram_state.owned_items[0].price, 1300);
        assert_eq!(aram_state.downed_inhibitors.len(), 2);
        // Enemy inhib recalibrated to 10s left (soon=true), sorted before ally inhib (160s left).
        assert_eq!(aram_state.downed_inhibitors[0].label, "敌方水晶");
        assert!(!aram_state.downed_inhibitors[0].is_ally);
        assert!(aram_state.downed_inhibitors[0].respawning_soon);
        assert!((aram_state.downed_inhibitors[0].remaining_secs - 10.0).abs() < 0.01);
        assert_eq!(aram_state.downed_inhibitors[1].label, "我方水晶");
        assert!(aram_state.downed_inhibitors[1].is_ally);
        assert!((aram_state.downed_inhibitors[1].remaining_secs - 160.0).abs() < 0.01);

        // Once InhibRespawned arrives, that inhibitor is cleared while Summoner's Rift lane labels persist.
        let sr_raw: RawAllGameData = serde_json::from_str(
            r#"{
                "activePlayer": {"riotIdGameName": "RedPlayer"},
                "allPlayers": [
                    {"team": "CHAOS", "championName": "劫", "riotIdGameName": "RedPlayer"}
                ],
                "events": {
                    "Events": [
                        {"EventName": "InhibKilled", "EventTime": 1000.0, "InhibKilled": "Barracks_T1_L1"},
                        {"EventName": "InhibKilled", "EventTime": 1100.0, "InhibKilled": "Barracks_T2_R1"},
                        {"EventName": "InhibRespawned", "EventTime": 1300.0, "InhibRespawned": "Barracks_T1_L1"}
                    ]
                },
                "gameData": {"gameMode": "CLASSIC", "gameTime": 1320.0}
            }"#,
        )
        .expect("parse SR inhibitor events");
        let sr_state = into_live_game_state(sr_raw);
        assert_eq!(sr_state.downed_inhibitors.len(), 1);
        assert_eq!(sr_state.downed_inhibitors[0].label, "我方下水晶");
        assert!(sr_state.downed_inhibitors[0].is_ally);
        assert!((sr_state.downed_inhibitors[0].remaining_secs - 80.0).abs() < 0.01);
    }
}
