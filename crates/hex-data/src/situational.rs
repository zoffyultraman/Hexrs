//! Match-aware situational build adaptation driven by official Live Client Data API snapshots.
//!
//! Strictly zero PII: consumes only champion IDs/attributes, item IDs, KDA, and aggregated
//! enemy champion death counts.

use crate::db::{BuildItemInfo, DynamicBuildPlan};
use crate::seed::lookup_item_name_zh;

const TIER2_BOOTS: &[i32] = &[3006, 3009, 3020, 3047, 3111, 3158, 3010, 3013];
const GW_ITEMS: &[i32] = &[3123, 3916, 3076, 3033, 6609, 3165, 3075];
const PCT_ARMOR_PEN_GROUP: &[i32] = &[3033, 3036, 6694, 3071];
const PCT_MAGIC_PEN_GROUP: &[i32] = &[3135, 3137];
const LIFELINE_GROUP: &[i32] = &[3156, 3053, 6673, 3040];

const AP_DAMAGE_ITEMS: &[i32] = &[
    2503, 3003, 3040, 3041, 3089, 3100, 3102, 3115, 3116, 3118, 3135, 3137, 3152, 3157, 3165, 4628,
    4629, 4633, 4645, 4646, 6653, 6655, 6657, 8010,
];

const AD_DAMAGE_ITEMS: &[i32] = &[
    3004, 3026, 3031, 3032, 3033, 3036, 3042, 3046, 3053, 3071, 3072, 3073, 3074, 3078, 3085, 3087,
    3091, 3094, 3124, 3139, 3142, 3153, 3156, 3161, 3181, 3302, 3508, 3748, 3814, 6333, 6609, 6610,
    6631, 6672, 6673, 6675, 6676, 6692, 6694, 6695, 6696, 6697, 6698, 6699, 6701,
];

const CRIT_ITEMS: &[i32] = &[
    3031, 3032, 3033, 3036, 3046, 3085, 3094, 3508, 6673, 6675, 6676,
];

const ONHIT_ITEMS: &[i32] = &[3091, 3115, 3124, 3153, 3302, 6672];

const LETHALITY_ITEMS: &[i32] = &[3142, 3814, 6692, 6694, 6695, 6696, 6697, 6698, 6699, 6701];

const FIGHTER_ITEMS: &[i32] = &[3053, 3071, 3074, 3078, 3161, 3181, 3748, 6333, 6610, 6631];

const ARMOR_ITEMS: &[i32] = &[
    2502, 3002, 3026, 3050, 3068, 3075, 3109, 3110, 3143, 3157, 3190, 3742, 6333, 6662, 6665,
];

const MR_ITEMS: &[i32] = &[
    2504, 3050, 3065, 3091, 3102, 3139, 3156, 3190, 4401, 6664, 6665, 8020,
];

const HP_TANK_ITEMS: &[i32] = &[
    2501, 2502, 2504, 3065, 3068, 3083, 3084, 3121, 3143, 3742, 3748, 6664, 6665,
];

const PURE_TANK_ITEMS: &[i32] = &[
    2502, 2504, 3002, 3050, 3065, 3068, 3075, 3083, 3084, 3109, 3110, 3121, 3143, 3190, 3742, 4401,
    6662, 6664, 6665, 8020,
];

const HEAL_ITEMS: &[i32] = &[
    2502, 3065, 3072, 3074, 3083, 3107, 3153, 3222, 4633, 6610, 6617, 6620, 6621, 6657,
];

const SHIELD_ITEMS: &[i32] = &[3040, 3053, 3072, 3121, 3156, 3190, 6617, 6673, 6692, 2504];

const CORE_HEAL_HEROES: &[i32] = &[
    8, 16, 19, 36, 37, 50, 57, 154, 233, 266, 267, 350, 420, 517,
];

const SECONDARY_HEAL_HEROES: &[i32] = &[
    2, 39, 48, 58, 75, 82, 106, 114, 120, 122, 141, 147, 360, 895, 902,
];

const CORE_SHIELD_HEROES: &[i32] = &[
    37, 40, 43, 61, 82, 98, 99, 117, 147, 223, 350, 427, 875, 888, 902,
];

const SECONDARY_SHIELD_HEROES: &[i32] = &[72, 77, 92, 111, 112, 799];

const CRIT_HEROES: &[i32] = &[
    15, 18, 21, 22, 23, 41, 51, 104, 119, 157, 202, 203, 222, 236, 360, 498, 523, 777, 895, 901,
];

const HP_JUGGERNAUT_HEROES: &[i32] = &[2, 14, 31, 36, 57, 122, 154, 223, 420, 875];

/// Enemy participant input for situational threat evaluation (zero PII).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SituationalEnemyInput {
    pub hero_id: Option<i32>,
    pub ad_weight: f64,
    pub ap_weight: f64,
    pub tank_score: f64,
    pub cc_score: f64,
    pub level: u32,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub item_ids: Vec<i32>,
    pub killed_me_count: u32,
    pub assisted_kill_me_count: u32,
}

/// Local champion base attribute context used to infer build archetype.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OwnHeroContext {
    pub hero_id: Option<i32>,
    pub ad_weight: f64,
    pub ap_weight: f64,
    pub tank_score: f64,
    pub cc_score: f64,
    pub playstyle_tag: String,
}

/// Aggregated threat profile computed from live enemy stats, builds, attributes, and deaths.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MatchThreatProfile {
    pub enemy_count: usize,
    pub ad_share: f64,
    pub ap_share: f64,
    pub heal_score: f64,
    pub shield_score: f64,
    pub enemy_armor_items: usize,
    pub high_armor_enemies: usize,
    pub enemy_mr_items: usize,
    pub high_mr_enemies: usize,
    pub enemy_hp_tanks: usize,
    pub crit_threat_weight: f64,
    pub cc_score_sum: f64,
    pub ap_killer_deaths: u32,
    pub ad_killer_deaths: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnArchetype {
    ApMage,
    Tank,
    AdCrit,
    AdOnHit,
    AdAssassin,
    AdFighter,
}

const MAX_SITUATIONAL_ITEMS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyOutcome {
    Added,
    AlreadyInBase,
    AlreadyOwned,
    Conflict,
    Skipped,
}

fn is_tier2_boot(id: i32) -> bool {
    TIER2_BOOTS.contains(&id)
}

fn is_completed_non_boot_item(id: i32) -> bool {
    !is_tier2_boot(id)
        && (AP_DAMAGE_ITEMS.contains(&id)
            || AD_DAMAGE_ITEMS.contains(&id)
            || PURE_TANK_ITEMS.contains(&id)
            || HEAL_ITEMS.contains(&id)
            || SHIELD_ITEMS.contains(&id))
}

fn exclusive_group(item_id: i32) -> Option<&'static [i32]> {
    if PCT_ARMOR_PEN_GROUP.contains(&item_id) {
        Some(PCT_ARMOR_PEN_GROUP)
    } else if PCT_MAGIC_PEN_GROUP.contains(&item_id) {
        Some(PCT_MAGIC_PEN_GROUP)
    } else if LIFELINE_GROUP.contains(&item_id) {
        Some(LIFELINE_GROUP)
    } else {
        None
    }
}

/// Evaluates enemy team threat distribution from live KDA, purchased items, champion attributes,
/// and deaths suffered by the local player.
pub fn analyze_match_threats(enemies: &[SituationalEnemyInput]) -> MatchThreatProfile {
    if enemies.is_empty() {
        return MatchThreatProfile {
            ad_share: 0.5,
            ap_share: 0.5,
            ..MatchThreatProfile::default()
        };
    }

    let mut total_ad_w = 0.0;
    let mut total_ap_w = 0.0;
    let mut heal_score = 0.0;
    let mut shield_score = 0.0;
    let mut enemy_armor_items = 0usize;
    let mut high_armor_enemies = 0usize;
    let mut enemy_mr_items = 0usize;
    let mut high_mr_enemies = 0usize;
    let mut enemy_hp_tanks = 0usize;
    let mut crit_threat_weight = 0.0;
    let mut cc_score_sum = 0.0;
    let mut ap_killer_deaths = 0u32;
    let mut ad_killer_deaths = 0u32;

    for enemy in enemies {
        let completed_items = enemy
            .item_ids
            .iter()
            .filter(|&&id| is_completed_non_boot_item(id))
            .count() as f64;
        let kda_term = (enemy.kills as f64 * 0.14 + enemy.assists as f64 * 0.04
            - enemy.deaths as f64 * 0.04)
            .clamp(-0.25, 1.35);
        let item_term = (completed_items * 0.12).min(0.72);
        let death_term = (enemy.killed_me_count as f64 * 0.55
            + enemy.assisted_kill_me_count as f64 * 0.22)
            .min(2.2);
        let enemy_weight = 1.0 + kda_term + item_term + death_term;

        let base_sum = enemy.ad_weight + enemy.ap_weight;
        let (base_ad, base_ap) = if base_sum > 0.01 {
            (enemy.ad_weight / base_sum, enemy.ap_weight / base_sum)
        } else {
            (0.5, 0.5)
        };

        let ad_items = enemy
            .item_ids
            .iter()
            .filter(|&&id| AD_DAMAGE_ITEMS.contains(&id))
            .count();
        let ap_items = enemy
            .item_ids
            .iter()
            .filter(|&&id| AP_DAMAGE_ITEMS.contains(&id))
            .count();
        let dmg_items = ad_items + ap_items;

        let (eff_ad, eff_ap) = if dmg_items > 0 {
            let item_trust = (0.35 + 0.15 * (dmg_items.min(3) as f64)).min(0.80);
            let item_ad_ratio = ad_items as f64 / dmg_items as f64;
            let item_ap_ratio = ap_items as f64 / dmg_items as f64;
            (
                base_ad * (1.0 - item_trust) + item_ad_ratio * item_trust,
                base_ap * (1.0 - item_trust) + item_ap_ratio * item_trust,
            )
        } else {
            (base_ad, base_ap)
        };

        total_ad_w += eff_ad * enemy_weight;
        total_ap_w += eff_ap * enemy_weight;

        if enemy.killed_me_count > 0 {
            if eff_ap >= 0.58 {
                ap_killer_deaths = ap_killer_deaths.saturating_add(enemy.killed_me_count);
            }
            if eff_ad >= 0.58 {
                ad_killer_deaths = ad_killer_deaths.saturating_add(enemy.killed_me_count);
            }
        }

        let hid = enemy.hero_id.unwrap_or(0);
        let scaled_w = enemy_weight.clamp(0.75, 1.85);

        let hero_heal = if CORE_HEAL_HEROES.contains(&hid) {
            1.15 * scaled_w
        } else if SECONDARY_HEAL_HEROES.contains(&hid) {
            0.65 * scaled_w
        } else {
            0.0
        };
        let item_heal = enemy
            .item_ids
            .iter()
            .filter(|&&id| HEAL_ITEMS.contains(&id))
            .count() as f64
            * 0.55;
        heal_score += hero_heal + item_heal;

        let hero_shield = if CORE_SHIELD_HEROES.contains(&hid) {
            1.05 * scaled_w
        } else if SECONDARY_SHIELD_HEROES.contains(&hid) {
            0.65 * scaled_w
        } else {
            0.0
        };
        let item_shield = enemy
            .item_ids
            .iter()
            .filter(|&&id| SHIELD_ITEMS.contains(&id))
            .count() as f64
            * 0.65;
        shield_score += hero_shield + item_shield;

        let armor_cnt = enemy
            .item_ids
            .iter()
            .filter(|&&id| ARMOR_ITEMS.contains(&id))
            .count();
        enemy_armor_items += armor_cnt;
        if armor_cnt >= 2 || (enemy.tank_score >= 0.75 && armor_cnt >= 1) {
            high_armor_enemies += 1;
        }

        let mr_cnt = enemy
            .item_ids
            .iter()
            .filter(|&&id| MR_ITEMS.contains(&id))
            .count();
        enemy_mr_items += mr_cnt;
        if mr_cnt >= 2 || (enemy.tank_score >= 0.70 && mr_cnt >= 1) {
            high_mr_enemies += 1;
        }

        let hp_cnt = enemy
            .item_ids
            .iter()
            .filter(|&&id| HP_TANK_ITEMS.contains(&id))
            .count();
        let has_signature_hp = enemy.item_ids.contains(&3084) || enemy.item_ids.contains(&3083);
        if hp_cnt >= 2
            || has_signature_hp
            || (enemy.tank_score >= 0.75 && hp_cnt >= 1)
            || HP_JUGGERNAUT_HEROES.contains(&hid)
        {
            enemy_hp_tanks += 1;
        }

        let crit_cnt = enemy
            .item_ids
            .iter()
            .filter(|&&id| CRIT_ITEMS.contains(&id))
            .count();
        if crit_cnt >= 2 || (CRIT_HEROES.contains(&hid) && crit_cnt >= 1) {
            crit_threat_weight += enemy_weight * (0.65 + 0.25 * (crit_cnt.min(3) as f64));
        }

        cc_score_sum += enemy.cc_score.max(0.0);
    }

    let dmg_total = total_ad_w + total_ap_w;
    let (ad_share, ap_share) = if dmg_total > 0.01 {
        (total_ad_w / dmg_total, total_ap_w / dmg_total)
    } else {
        (0.5, 0.5)
    };

    MatchThreatProfile {
        enemy_count: enemies.len(),
        ad_share,
        ap_share,
        heal_score,
        shield_score,
        enemy_armor_items,
        high_armor_enemies,
        enemy_mr_items,
        high_mr_enemies,
        enemy_hp_tanks,
        crit_threat_weight,
        cc_score_sum,
        ap_killer_deaths,
        ad_killer_deaths,
    }
}

fn infer_own_archetype(own: &OwnHeroContext, plan: &DynamicBuildPlan) -> OwnArchetype {
    let mut ap_cnt = 0usize;
    let mut tank_cnt = 0usize;
    let mut crit_cnt = 0usize;
    let mut onhit_cnt = 0usize;
    let mut lethality_cnt = 0usize;
    let mut fighter_cnt = 0usize;

    for item in &plan.items {
        if AP_DAMAGE_ITEMS.contains(&item.id) {
            ap_cnt += 1;
        }
        if PURE_TANK_ITEMS.contains(&item.id) {
            tank_cnt += 1;
        }
        if CRIT_ITEMS.contains(&item.id) {
            crit_cnt += 1;
        }
        if ONHIT_ITEMS.contains(&item.id) {
            onhit_cnt += 1;
        }
        if LETHALITY_ITEMS.contains(&item.id) {
            lethality_cnt += 1;
        }
        if FIGHTER_ITEMS.contains(&item.id) {
            fighter_cnt += 1;
        }
    }

    let tag = if own.playstyle_tag.is_empty() {
        plan.playstyle_tag.as_str()
    } else {
        own.playstyle_tag.as_str()
    };

    if tank_cnt >= 3 || (own.tank_score >= 0.72 && tank_cnt >= 2 && ap_cnt <= 1 && crit_cnt == 0) {
        return OwnArchetype::Tank;
    }
    if ap_cnt >= 2
        || (own.ap_weight >= 0.65 && crit_cnt == 0 && lethality_cnt == 0 && fighter_cnt < 2)
    {
        return OwnArchetype::ApMage;
    }
    if onhit_cnt >= 2 || (onhit_cnt >= 1 && tag.contains("特效")) {
        return OwnArchetype::AdOnHit;
    }
    if crit_cnt >= 2 || (crit_cnt >= 1 && tag.contains("暴击")) {
        return OwnArchetype::AdCrit;
    }
    if lethality_cnt >= 2
        || (lethality_cnt >= 1 && (tag.contains("穿甲") || tag.contains("刺客")))
    {
        return OwnArchetype::AdAssassin;
    }
    if own.tank_score >= 0.78 && own.ad_weight < 0.65 && own.ap_weight < 0.65 {
        return OwnArchetype::Tank;
    }
    OwnArchetype::AdFighter
}

fn player_owns_any(items: &[BuildItemInfo], owned_item_ids: &[i32], group: &[i32]) -> bool {
    group.iter().any(|&id| {
        owned_item_ids.contains(&id) || items.iter().any(|it| it.id == id && it.already_owned)
    })
}

fn try_push_situational_item(
    base_items: &[BuildItemInfo],
    situational: &mut Vec<BuildItemInfo>,
    owned_item_ids: &[i32],
    candidate_id: i32,
    tag: &str,
) -> ApplyOutcome {
    if situational.len() >= MAX_SITUATIONAL_ITEMS {
        return ApplyOutcome::Skipped;
    }

    // 1. Do not duplicate an item already present in the standard 6-item build or situational row.
    if base_items.iter().any(|it| it.id == candidate_id) {
        return ApplyOutcome::AlreadyInBase;
    }
    if situational.iter().any(|it| it.id == candidate_id) {
        return ApplyOutcome::Skipped;
    }

    // 2. Enforce strict unique-passive mutual exclusion against owned items and existing selections.
    if let Some(group) = exclusive_group(candidate_id) {
        let already_owns_candidate = owned_item_ids.contains(&candidate_id);
        let owns_other_in_group = group
            .iter()
            .any(|&id| id != candidate_id && owned_item_ids.contains(&id));
        if owns_other_in_group {
            return ApplyOutcome::Conflict;
        }
        // Lifeline (`3156` Maw vs Sterak's/Shieldbow/Seraph's): also avoid recommending a second
        // Lifeline item when the standard 6-item path already relies on one.
        if LIFELINE_GROUP.contains(&candidate_id)
            && !already_owns_candidate
            && base_items.iter().any(|it| LIFELINE_GROUP.contains(&it.id))
        {
            return ApplyOutcome::Conflict;
        }
        if situational.iter().any(|it| group.contains(&it.id)) {
            return ApplyOutcome::Conflict;
        }
    }

    let already_owned = owned_item_ids.contains(&candidate_id);
    situational.push(BuildItemInfo {
        id: candidate_id,
        name_zh: lookup_item_name_zh(candidate_id).to_owned(),
        already_owned,
        situational_tag: Some(tag.to_owned()),
    });
    if already_owned {
        ApplyOutcome::AlreadyOwned
    } else {
        ApplyOutcome::Added
    }
}

fn build_situation_summary(profile: &MatchThreatProfile) -> Option<String> {
    let mut tags: Vec<&'static str> = Vec::new();
    if profile.ap_share >= 0.64 || profile.ap_killer_deaths >= 2 {
        tags.push("敌偏AP");
    } else if profile.ad_share >= 0.66 || profile.ad_killer_deaths >= 2 {
        tags.push("敌偏AD");
    }

    if profile.heal_score >= 2.2 {
        tags.push("需重伤");
    }
    if profile.shield_score >= 2.5 {
        tags.push("多护盾");
    }
    if profile.high_armor_enemies >= 2 || profile.enemy_armor_items >= 4 {
        tags.push("多护甲");
    }
    if profile.high_mr_enemies >= 2 || profile.enemy_mr_items >= 3 {
        tags.push("多魔抗");
    }
    if profile.enemy_hp_tanks >= 2 {
        tags.push("多坦克");
    }
    if profile.crit_threat_weight >= 1.8 {
        tags.push("强暴击");
    }
    if profile.cc_score_sum >= 2.6 {
        tags.push("多控制");
    }

    tags.truncate(2);
    if tags.is_empty() {
        None
    } else {
        Some(tags.join("·"))
    }
}

/// Computes up to 3 independent situational counter items (`situational_items`) for the active
/// match threat profile while leaving the standard 6-item core build (`items`) completely intact.
///
/// Guarantees:
/// - Never mutates or overwrites any slot in `base_plan.items`.
/// - Deduplicates against `base_plan.items` and existing `situational_items`.
/// - Enforces unique-passive mutual exclusion for percent armor pen, percent magic pen, and Lifeline.
/// - Leaves `situational_items` empty when no threat thresholds trigger (e.g. early balanced match).
pub fn adapt_build_for_situation(
    mut base_plan: DynamicBuildPlan,
    own: &OwnHeroContext,
    owned_item_ids: &[i32],
    profile: &MatchThreatProfile,
) -> DynamicBuildPlan {
    base_plan.situational_items.clear();
    base_plan.situation_summary = None;

    if profile.enemy_count == 0 || base_plan.items.is_empty() {
        return base_plan;
    }

    let archetype = infer_own_archetype(own, &base_plan);
    let mut situational: Vec<BuildItemInfo> = Vec::with_capacity(MAX_SITUATIONAL_ITEMS);

    // Priority 1: Grievous Wounds (`重伤`).
    if profile.heal_score >= 2.2 && !player_owns_any(&base_plan.items, owned_item_ids, GW_ITEMS) {
        let gw_item = match archetype {
            OwnArchetype::AdCrit => 3033,
            OwnArchetype::AdFighter | OwnArchetype::AdAssassin | OwnArchetype::AdOnHit => 6609,
            OwnArchetype::ApMage => 3165,
            OwnArchetype::Tank => 3075,
        };
        let _ = try_push_situational_item(
            &base_plan.items,
            &mut situational,
            owned_item_ids,
            gw_item,
            "重伤",
        );
    }

    // Priority 2: Shield Break (`破盾`) for physical archetypes.
    if profile.shield_score >= 2.5
        && matches!(
            archetype,
            OwnArchetype::AdCrit
                | OwnArchetype::AdOnHit
                | OwnArchetype::AdAssassin
                | OwnArchetype::AdFighter
        )
    {
        let _ = try_push_situational_item(
            &base_plan.items,
            &mut situational,
            owned_item_ids,
            6695,
            "破盾",
        );
    }

    // Priority 3: Armor/MR penetration & anti-tank (`破甲` / `法穿` / `打坦`).
    if profile.high_armor_enemies >= 2 || profile.enemy_armor_items >= 4 {
        let armor_counter = match archetype {
            OwnArchetype::AdCrit => Some((3036, "破甲")),
            OwnArchetype::AdAssassin => Some((6694, "破甲")),
            OwnArchetype::AdFighter => Some((3071, "破甲")),
            OwnArchetype::AdOnHit => Some((3153, "打坦")),
            OwnArchetype::ApMage | OwnArchetype::Tank => None,
        };
        if let Some((item_id, tag)) = armor_counter {
            let _ = try_push_situational_item(
                &base_plan.items,
                &mut situational,
                owned_item_ids,
                item_id,
                tag,
            );
        }
    }

    if (profile.high_mr_enemies >= 2 || profile.enemy_mr_items >= 3)
        && archetype == OwnArchetype::ApMage
    {
        let _ = try_push_situational_item(
            &base_plan.items,
            &mut situational,
            owned_item_ids,
            3135,
            "法穿",
        );
    }

    if profile.enemy_hp_tanks >= 2 {
        let hp_counter = match archetype {
            OwnArchetype::ApMage => Some((6653, "打坦")),
            OwnArchetype::AdOnHit | OwnArchetype::AdCrit => Some((3153, "打坦")),
            OwnArchetype::Tank | OwnArchetype::AdAssassin | OwnArchetype::AdFighter => None,
        };
        if let Some((item_id, tag)) = hp_counter {
            let _ = try_push_situational_item(
                &base_plan.items,
                &mut situational,
                owned_item_ids,
                item_id,
                tag,
            );
        }
    }

    // Priority 4: Defensive resistances & survival (`抗AP` / `抗暴击` / `抗AD` / `防刺客`).
    if profile.ap_share >= 0.64 || profile.ap_killer_deaths >= 2 {
        match archetype {
            OwnArchetype::Tank => {
                let res = try_push_situational_item(
                    &base_plan.items,
                    &mut situational,
                    owned_item_ids,
                    2504,
                    "抗AP",
                );
                if matches!(res, ApplyOutcome::AlreadyInBase | ApplyOutcome::AlreadyOwned) {
                    let _ = try_push_situational_item(
                        &base_plan.items,
                        &mut situational,
                        owned_item_ids,
                        4401,
                        "抗AP",
                    );
                }
            }
            OwnArchetype::AdOnHit => {
                let _ = try_push_situational_item(
                    &base_plan.items,
                    &mut situational,
                    owned_item_ids,
                    3091,
                    "抗AP",
                );
            }
            OwnArchetype::AdCrit | OwnArchetype::AdFighter | OwnArchetype::AdAssassin => {
                let maw_res = try_push_situational_item(
                    &base_plan.items,
                    &mut situational,
                    owned_item_ids,
                    3156,
                    "抗AP",
                );
                if maw_res == ApplyOutcome::Conflict {
                    let fallback = match archetype {
                        OwnArchetype::AdFighter => 2504,
                        _ => 3091,
                    };
                    let _ = try_push_situational_item(
                        &base_plan.items,
                        &mut situational,
                        owned_item_ids,
                        fallback,
                        "抗AP",
                    );
                }
            }
            OwnArchetype::ApMage => {
                let _ = try_push_situational_item(
                    &base_plan.items,
                    &mut situational,
                    owned_item_ids,
                    3102,
                    "抗AP",
                );
            }
        }
    }

    if profile.crit_threat_weight >= 1.8 && archetype == OwnArchetype::Tank {
        let _ = try_push_situational_item(
            &base_plan.items,
            &mut situational,
            owned_item_ids,
            3143,
            "抗暴击",
        );
    }

    if profile.ad_share >= 0.66 || profile.ad_killer_deaths >= 2 {
        let ad_counter = match archetype {
            OwnArchetype::Tank => (3110, "抗AD"),
            OwnArchetype::AdFighter => (6333, "抗AD"),
            OwnArchetype::ApMage => (3157, "防刺客"),
            OwnArchetype::AdCrit | OwnArchetype::AdAssassin | OwnArchetype::AdOnHit => {
                (3026, "防刺客")
            }
        };
        let _ = try_push_situational_item(
            &base_plan.items,
            &mut situational,
            owned_item_ids,
            ad_counter.0,
            ad_counter.1,
        );
    }

    // Priority 5: Defensive Tier-2 boot recommendation when player owns no Tier-2 boots yet.
    if !player_owns_any(&base_plan.items, owned_item_ids, TIER2_BOOTS) {
        let target_boot = if profile.cc_score_sum >= 2.6 || profile.ap_share >= 0.66 {
            Some((3111, "水银鞋"))
        } else if profile.ad_share >= 0.68 {
            Some((3047, "铁板靴"))
        } else {
            None
        };
        if let Some((boot_id, boot_tag)) = target_boot {
            let _ = try_push_situational_item(
                &base_plan.items,
                &mut situational,
                owned_item_ids,
                boot_id,
                boot_tag,
            );
        }
    }

    base_plan.situation_summary = if situational.is_empty() {
        None
    } else {
        build_situation_summary(profile)
    };
    base_plan.situational_items = situational;
    base_plan
}

/// Builds a champion-archetype-appropriate pool of situational counter items for the native
/// in-game shop item set block (deduplicated against `base_plan.items` and Lifeline-safe).
pub fn build_counter_item_pool_for_hero(
    own: &OwnHeroContext,
    base_plan: &DynamicBuildPlan,
) -> Vec<i32> {
    let archetype = infer_own_archetype(own, base_plan);
    let has_lifeline_in_base = base_plan
        .items
        .iter()
        .any(|it| LIFELINE_GROUP.contains(&it.id));

    let candidates: &[i32] = match archetype {
        OwnArchetype::AdCrit => &[3033, 3036, 6695, 3153, 3156, 3091, 3026, 3111, 3047],
        OwnArchetype::AdOnHit => &[6609, 3033, 3153, 6695, 3091, 3026, 3111, 3047],
        OwnArchetype::AdAssassin => &[6609, 6695, 6694, 3156, 3026, 3111, 3047],
        OwnArchetype::AdFighter => &[6609, 6695, 3071, 3156, 2504, 6333, 3111, 3047],
        OwnArchetype::ApMage => &[3165, 3135, 6653, 3102, 3157, 3111],
        OwnArchetype::Tank => &[3075, 2504, 4401, 3143, 3110, 3111, 3047],
    };

    let mut out = Vec::new();
    for &id in candidates {
        if base_plan.items.iter().any(|it| it.id == id) || out.contains(&id) {
            continue;
        }
        if has_lifeline_in_base && LIFELINE_GROUP.contains(&id) {
            continue;
        }
        out.push(id);
        if out.len() >= 8 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(id: i32, owned: bool) -> BuildItemInfo {
        BuildItemInfo {
            id,
            name_zh: lookup_item_name_zh(id).to_owned(),
            already_owned: owned,
            situational_tag: None,
        }
    }

    fn make_plan(tag: &str, ids: &[i32], owned: &[i32]) -> DynamicBuildPlan {
        DynamicBuildPlan {
            playstyle_tag: tag.to_owned(),
            win_rate: 54.0,
            items: ids
                .iter()
                .map(|&id| make_item(id, owned.contains(&id)))
                .collect(),
            situational_items: Vec::new(),
            situation_summary: None,
        }
    }

    #[test]
    fn detects_ap_malphite_inversion_and_ap_killer_deaths_for_mr_adaptation() {
        // Malphite with tank/AD base weights who built full AP (Luden + Shadowflame + Rabadon)
        // and killed the player twice, plus two mages.
        let enemies = vec![
            SituationalEnemyInput {
                hero_id: Some(54),
                ad_weight: 0.70,
                ap_weight: 0.30,
                tank_score: 0.90,
                cc_score: 0.90,
                kills: 7,
                deaths: 1,
                assists: 4,
                item_ids: vec![6655, 4645, 3089],
                killed_me_count: 2,
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(134),
                ad_weight: 0.05,
                ap_weight: 0.95,
                cc_score: 0.60,
                kills: 5,
                deaths: 2,
                assists: 5,
                item_ids: vec![6655, 4645],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(103),
                ad_weight: 0.10,
                ap_weight: 0.90,
                cc_score: 0.50,
                kills: 3,
                deaths: 3,
                assists: 6,
                item_ids: vec![2503],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(89),
                ad_weight: 0.25,
                ap_weight: 0.75,
                tank_score: 0.90,
                cc_score: 0.95,
                item_ids: vec![3190],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(222),
                ad_weight: 0.95,
                ap_weight: 0.05,
                kills: 1,
                deaths: 5,
                item_ids: vec![6672],
                ..Default::default()
            },
        ];

        let profile = analyze_match_threats(&enemies);
        assert!(profile.ap_share >= 0.66, "ap_share={}", profile.ap_share);
        assert_eq!(profile.ap_killer_deaths, 2);
        assert!(profile.cc_score_sum >= 2.6);

        let own = OwnHeroContext {
            hero_id: Some(54),
            ad_weight: 0.20,
            ap_weight: 0.40,
            tank_score: 0.92,
            cc_score: 0.85,
            playstyle_tag: "前排坦克".to_owned(),
        };
        let base = make_plan("前排坦克", &[3068, 3084, 3047, 3075, 3742, 3110], &[]);
        let base_ids: Vec<i32> = base.items.iter().map(|i| i.id).collect();
        let adapted = adapt_build_for_situation(base, &own, &[], &profile);

        // Standard 6 items stay untouched; situational row receives Kaenic (2504) + Mercs (3111).
        assert_eq!(
            adapted.items.iter().map(|i| i.id).collect::<Vec<_>>(),
            base_ids
        );
        assert!(adapted
            .situational_items
            .iter()
            .any(|i| i.id == 2504 && i.situational_tag.as_deref() == Some("抗AP")));
        assert!(adapted
            .situational_items
            .iter()
            .any(|i| i.id == 3111 && i.situational_tag.as_deref() == Some("水银鞋")));
        assert!(adapted.situational_items.len() <= MAX_SITUATIONAL_ITEMS);
        assert!(adapted
            .situation_summary
            .as_deref()
            .unwrap_or("")
            .contains("敌偏AP"));
    }

    #[test]
    fn puts_mortal_reminder_in_situational_slots_while_keeping_base_6_items_intact() {
        let enemies = vec![
            SituationalEnemyInput {
                hero_id: Some(266), // Aatrox
                ad_weight: 0.95,
                ap_weight: 0.05,
                kills: 6,
                item_ids: vec![6610, 3074],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(16), // Soraka
                ad_weight: 0.05,
                ap_weight: 0.95,
                item_ids: vec![6617, 3107],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(36), // Mundo
                ad_weight: 0.70,
                ap_weight: 0.30,
                tank_score: 0.90,
                item_ids: vec![3084, 3065],
                ..Default::default()
            },
        ];
        let profile = analyze_match_threats(&enemies);
        assert!(profile.heal_score >= 2.2);

        let own = OwnHeroContext {
            hero_id: Some(222),
            ad_weight: 0.95,
            ap_weight: 0.05,
            playstyle_tag: "暴击流".to_owned(),
            ..Default::default()
        };
        let base_ids = [6672, 3031, 3006, 3036, 3046, 3072];
        let base = make_plan("暴击流", &base_ids, &[]);
        let adapted = adapt_build_for_situation(base, &own, &[], &profile);

        // Base 6 items remain completely intact.
        assert_eq!(
            adapted.items.iter().map(|i| i.id).collect::<Vec<_>>(),
            base_ids.to_vec()
        );
        // Situational row suggests Mortal Reminder (3033) for Grievous Wounds.
        assert!(adapted
            .situational_items
            .iter()
            .any(|i| i.id == 3033 && i.situational_tag.as_deref() == Some("重伤")));
    }

    #[test]
    fn lifeline_mutual_exclusion_avoids_maw_when_steraks_or_shieldbow_present() {
        let profile = MatchThreatProfile {
            enemy_count: 5,
            ad_share: 0.25,
            ap_share: 0.75,
            ap_killer_deaths: 2,
            ..Default::default()
        };
        let own = OwnHeroContext {
            hero_id: Some(875),
            ad_weight: 0.92,
            ap_weight: 0.08,
            tank_score: 0.60,
            playstyle_tag: "战士".to_owned(),
            ..Default::default()
        };
        // Sterak's Gage (3053) is in the build & owned -> must NOT recommend Maw (3156), fall back to 2504 Kaenic.
        let owned = [3078, 3053];
        let base_ids = [3078, 3053, 3047, 6333, 3071, 3748];
        let base = make_plan("战士", &base_ids, &owned);
        let adapted = adapt_build_for_situation(base, &own, &owned, &profile);

        assert!(!adapted.situational_items.iter().any(|i| i.id == 3156));
        assert!(adapted
            .situational_items
            .iter()
            .any(|i| i.id == 2504 && i.situational_tag.as_deref() == Some("抗AP")));
        assert_eq!(
            adapted.items.iter().map(|i| i.id).collect::<Vec<_>>(),
            base_ids.to_vec()
        );
    }

    #[test]
    fn leaves_situational_slots_empty_when_no_threat_triggers_and_respects_owned_pen_conflicts() {
        let balanced_profile = MatchThreatProfile {
            enemy_count: 5,
            ad_share: 0.50,
            ap_share: 0.50,
            ..Default::default()
        };
        let own = OwnHeroContext {
            hero_id: Some(222),
            ad_weight: 0.95,
            ap_weight: 0.05,
            playstyle_tag: "暴击流".to_owned(),
            ..Default::default()
        };
        let base_ids = [6672, 3031, 3006, 3036, 3046, 3072];
        let adapted_early = adapt_build_for_situation(
            make_plan("暴击流", &base_ids, &[]),
            &own,
            &[],
            &balanced_profile,
        );
        assert!(adapted_early.situational_items.is_empty());
        assert!(adapted_early.situation_summary.is_none());

        // When player already owns LDR (3036) & Berserker's (3006), do not recommend Mortal Reminder (3033) or boots.
        let threat_profile = MatchThreatProfile {
            enemy_count: 5,
            ad_share: 0.50,
            ap_share: 0.50,
            heal_score: 4.0,
            cc_score_sum: 4.0,
            ..Default::default()
        };
        let owned = [6672, 3031, 3006, 3036];
        let adapted_owned = adapt_build_for_situation(
            make_plan("暴击流", &base_ids, &owned),
            &own,
            &owned,
            &threat_profile,
        );
        assert!(!adapted_owned.situational_items.iter().any(|i| i.id == 3033));
        assert!(!adapted_owned.situational_items.iter().any(|i| i.id == 3111));
        assert_eq!(
            adapted_owned.items.iter().map(|i| i.id).collect::<Vec<_>>(),
            base_ids.to_vec()
        );
    }

    #[test]
    fn handles_heavy_armor_heavy_shield_and_crit_threat_scenarios() {
        // 1. Heavy shields -> Serpent's Fang (6695) for AD Assassin + heavy armor -> Serylda's (6694).
        let shield_armor_enemies = vec![
            SituationalEnemyInput {
                hero_id: Some(117), // Lulu
                ad_weight: 0.1,
                ap_weight: 0.9,
                item_ids: vec![3190, 6617],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(875), // Sett
                ad_weight: 0.9,
                ap_weight: 0.1,
                tank_score: 0.85,
                item_ids: vec![3053, 3068, 3075],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(223), // Tahm Kench
                ad_weight: 0.3,
                ap_weight: 0.7,
                tank_score: 0.92,
                item_ids: vec![3084, 3110, 3143],
                ..Default::default()
            },
        ];
        let profile = analyze_match_threats(&shield_armor_enemies);
        assert!(profile.shield_score >= 2.5);
        assert!(profile.high_armor_enemies >= 2);

        let assassin_own = OwnHeroContext {
            hero_id: Some(238),
            ad_weight: 0.95,
            ap_weight: 0.05,
            playstyle_tag: "穿甲刺客".to_owned(),
            ..Default::default()
        };
        let assassin_base = make_plan("穿甲刺客", &[3142, 6692, 3158, 6696, 3814, 6701], &[]);
        let assassin_adapted = adapt_build_for_situation(assassin_base, &assassin_own, &[], &profile);
        assert!(assassin_adapted
            .situational_items
            .iter()
            .any(|i| i.id == 6695 && i.situational_tag.as_deref() == Some("破盾")));
        assert!(assassin_adapted
            .situational_items
            .iter()
            .any(|i| i.id == 6694 && i.situational_tag.as_deref() == Some("破甲")));

        // 2. Heavy crit enemies -> Tank gets Randuin's Omen (3143) tagged `抗暴击` in situational row.
        let crit_enemies = vec![
            SituationalEnemyInput {
                hero_id: Some(157), // Yasuo
                ad_weight: 0.95,
                ap_weight: 0.05,
                kills: 6,
                item_ids: vec![3031, 6673],
                ..Default::default()
            },
            SituationalEnemyInput {
                hero_id: Some(222), // Jinx
                ad_weight: 0.95,
                ap_weight: 0.05,
                kills: 5,
                item_ids: vec![3031, 3085, 6676],
                ..Default::default()
            },
        ];
        let crit_profile = analyze_match_threats(&crit_enemies);
        assert!(crit_profile.crit_threat_weight >= 1.8);

        let tank_own = OwnHeroContext {
            hero_id: Some(54),
            ad_weight: 0.2,
            ap_weight: 0.4,
            tank_score: 0.95,
            playstyle_tag: "坦克".to_owned(),
            ..Default::default()
        };
        let tank_base = make_plan("坦克", &[3068, 3084, 3111, 3075, 3742, 3065], &[]);
        let tank_adapted = adapt_build_for_situation(tank_base, &tank_own, &[], &crit_profile);
        assert!(tank_adapted
            .situational_items
            .iter()
            .any(|i| i.id == 3143 && i.situational_tag.as_deref() == Some("抗暴击")));
    }

    #[test]
    fn builds_archetype_counter_pool_without_base_duplicates_or_lifeline_conflict() {
        let fighter_own = OwnHeroContext {
            hero_id: Some(875),
            ad_weight: 0.92,
            ap_weight: 0.08,
            tank_score: 0.60,
            playstyle_tag: "战士".to_owned(),
            ..Default::default()
        };
        let base = make_plan("战士", &[3078, 3053, 3047, 6333, 3071, 3748], &[]);
        let pool = build_counter_item_pool_for_hero(&fighter_own, &base);
        // 3053 Sterak's is in base -> Maw (3156) must be omitted; base items 3047/6333/3071 omitted.
        assert!(!pool.contains(&3156));
        assert!(!pool.contains(&3047));
        assert!(!pool.contains(&6333));
        assert!(!pool.contains(&3071));
        assert!(pool.contains(&6609)); // Chempunk GW
        assert!(pool.contains(&2504)); // Kaenic MR
    }
}
