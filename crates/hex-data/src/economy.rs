//! Real-time fountain shop & gold economy reminder engine for ARAM Mayhem, Arena, and SR.

use hex_core::LiveGameState;

use crate::db::{BuildItemInfo, DynamicBuildPlan};
use crate::seed::lookup_item_price;

const TIER2_BOOT_IDS: &[i32] = &[3006, 3009, 3020, 3047, 3111, 3158, 3010, 3013];
const TRINKET_OR_SNACK_IDS: &[i32] = &[2052, 3340, 3363, 3364, 3513];

/// Urgency level for the in-game economy reminder bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EconomyAlertLevel {
    /// Calm gold display; not yet near the next recommended item.
    #[default]
    Neutral,
    /// Within `<= 400g` of the next recommended core item.
    Approaching,
    /// Player can afford the next item (or sits on high unspent gold in ARAM / full build elixir).
    CanBuy,
    /// Player is dead/respawning in fountain AND can afford their next item right now.
    FountainNow,
}

/// Evaluated in-game gold economy reminder and affordable item highlight set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EconomyReminder {
    pub current_gold: u32,
    pub level: EconomyAlertLevel,
    pub next_item_id: Option<i32>,
    pub next_item_name: Option<String>,
    pub next_item_price: Option<u32>,
    /// Unowned core/situational item IDs whose full known price is `<= current_gold`.
    pub affordable_item_ids: Vec<i32>,
    pub summary_text: String,
}

/// Evaluates fountain buyability, next-item gold progress, and affordable slot highlights.
pub fn evaluate_economy_reminder(
    live: &LiveGameState,
    plan: Option<&DynamicBuildPlan>,
) -> EconomyReminder {
    let gold = if live.current_gold.is_finite() && live.current_gold > 0.0 {
        live.current_gold.floor() as u32
    } else {
        0
    };
    let is_aram = live.game_mode.eq_ignore_ascii_case("ARAM")
        || live.game_mode.eq_ignore_ascii_case("KIWI");

    let mut affordable_item_ids = Vec::new();
    let mut next_item: Option<&BuildItemInfo> = None;

    if let Some(p) = plan {
        for item in p.items.iter().take(6).chain(p.situational_items.iter().take(3)) {
            if item.already_owned {
                continue;
            }
            if let Some(price) = lookup_item_price(item.id) {
                if gold >= price && !affordable_item_ids.contains(&item.id) {
                    affordable_item_ids.push(item.id);
                }
            }
        }
        next_item = p
            .items
            .iter()
            .take(6)
            .find(|it| !it.already_owned)
            .or_else(|| p.situational_items.iter().take(3).find(|it| !it.already_owned));
    }

    let completed_owned_count = live
        .owned_items
        .iter()
        .filter(|it| {
            !it.consumable
                && !TRINKET_OR_SNACK_IDS.contains(&it.item_id)
                && (it.price >= 2100
                    || TIER2_BOOT_IDS.contains(&it.item_id)
                    || lookup_item_price(it.item_id).is_some())
        })
        .count();

    let largest_component_gold = live
        .owned_items
        .iter()
        .filter(|it| {
            !it.consumable
                && !TRINKET_OR_SNACK_IDS.contains(&it.item_id)
                && !TIER2_BOOT_IDS.contains(&it.item_id)
                && lookup_item_price(it.item_id).is_none()
                && (700..=1800).contains(&it.price)
        })
        .map(|it| it.price)
        .max()
        .unwrap_or(0);

    if completed_owned_count >= 6 {
        let (level, summary_text) = if gold >= 500 {
            let lvl = if live.is_dead {
                EconomyAlertLevel::FountainNow
            } else {
                EconomyAlertLevel::CanBuy
            };
            (lvl, "满神装 · 可买合剂 (500g)".to_owned())
        } else {
            (EconomyAlertLevel::Neutral, "已满神装".to_owned())
        };
        return EconomyReminder {
            current_gold: gold,
            level,
            next_item_id: None,
            next_item_name: None,
            next_item_price: None,
            affordable_item_ids,
            summary_text,
        };
    }

    if let Some(target) = next_item {
        let short_name = truncate_item_name(&target.name_zh, 5);
        if let Some(price) = lookup_item_price(target.id) {
            let (level, summary_text) = if gold >= price {
                if live.is_dead {
                    (
                        EconomyAlertLevel::FountainNow,
                        format!("泉水可买 {short_name} ({price}g)"),
                    )
                } else if is_aram {
                    (
                        EconomyAlertLevel::CanBuy,
                        format!("够买 {short_name} · 可找机会回家"),
                    )
                } else {
                    (
                        EconomyAlertLevel::CanBuy,
                        format!("够买 {short_name} ({price}g)"),
                    )
                }
            } else if largest_component_gold >= 700
                && gold >= 1000
                && gold.saturating_add(largest_component_gold) >= price
            {
                if live.is_dead {
                    (
                        EconomyAlertLevel::FountainNow,
                        format!("泉水含散件可合 {short_name}"),
                    )
                } else if is_aram {
                    (
                        EconomyAlertLevel::CanBuy,
                        format!("含散件可合 {short_name} · 可回家"),
                    )
                } else {
                    (
                        EconomyAlertLevel::CanBuy,
                        format!("含散件可合 {short_name}"),
                    )
                }
            } else if price.saturating_sub(gold) <= 400 {
                (
                    EconomyAlertLevel::Approaching,
                    format!("差 {}g 买 {short_name}", price.saturating_sub(gold)),
                )
            } else if is_aram && !live.is_dead && gold >= 2800 {
                (
                    EconomyAlertLevel::CanBuy,
                    format!("经济充足 · 建议回家买 {short_name}"),
                )
            } else {
                (
                    EconomyAlertLevel::Neutral,
                    format!("下件 {short_name} ({price}g)"),
                )
            };

            return EconomyReminder {
                current_gold: gold,
                level,
                next_item_id: Some(target.id),
                next_item_name: Some(target.name_zh.clone()),
                next_item_price: Some(price),
                affordable_item_ids,
                summary_text,
            };
        }
    }

    let (level, summary_text) = if gold >= 3000 {
        if live.is_dead {
            (
                EconomyAlertLevel::FountainNow,
                "泉水经济充足 · 记得买装".to_owned(),
            )
        } else if is_aram {
            (
                EconomyAlertLevel::CanBuy,
                "手握大额经济 · 可找机会回家".to_owned(),
            )
        } else {
            (EconomyAlertLevel::CanBuy, "经济充足 · 可买大件".to_owned())
        }
    } else {
        (EconomyAlertLevel::Neutral, "积攒经济中".to_owned())
    };

    EconomyReminder {
        current_gold: gold,
        level,
        next_item_id: next_item.map(|it| it.id),
        next_item_name: next_item.map(|it| it.name_zh.clone()),
        next_item_price: None,
        affordable_item_ids,
        summary_text,
    }
}

fn truncate_item_name(name: &str, max_chars: usize) -> String {
    let mut chars = name.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_core::LiveOwnedItem;

    fn sample_plan() -> DynamicBuildPlan {
        DynamicBuildPlan {
            playstyle_tag: "暴击流".to_owned(),
            win_rate: 55.0,
            items: vec![
                BuildItemInfo {
                    id: 6672,
                    name_zh: "海妖杀手".to_owned(),
                    already_owned: true,
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 3031,
                    name_zh: "无尽之刃".to_owned(),
                    already_owned: false,
                    situational_tag: None,
                },
                BuildItemInfo {
                    id: 3006,
                    name_zh: "狂战士胫甲".to_owned(),
                    already_owned: false,
                    situational_tag: None,
                },
            ],
            situational_items: Vec::new(),
            situation_summary: None,
        }
    }

    #[test]
    fn reminds_fountain_buy_and_aram_reset_thresholds() {
        let plan = sample_plan();

        let dead_rich = LiveGameState {
            game_mode: "KIWI".to_owned(),
            current_gold: 3450.0,
            is_dead: true,
            ..Default::default()
        };
        let r1 = evaluate_economy_reminder(&dead_rich, Some(&plan));
        assert_eq!(r1.level, EconomyAlertLevel::FountainNow);
        assert!(r1.summary_text.contains("泉水可买"));
        assert!(r1.affordable_item_ids.contains(&3031));
        assert!(r1.affordable_item_ids.contains(&3006));

        let alive_rich = LiveGameState {
            game_mode: "KIWI".to_owned(),
            current_gold: 3420.0,
            is_dead: false,
            ..Default::default()
        };
        let r2 = evaluate_economy_reminder(&alive_rich, Some(&plan));
        assert_eq!(r2.level, EconomyAlertLevel::CanBuy);
        assert!(r2.summary_text.contains("回家"));

        let approaching = LiveGameState {
            game_mode: "KIWI".to_owned(),
            current_gold: 3100.0,
            is_dead: false,
            ..Default::default()
        };
        let r3 = evaluate_economy_reminder(&approaching, Some(&plan));
        assert_eq!(r3.level, EconomyAlertLevel::Approaching);
        assert!(r3.summary_text.contains("差 300g"));

        let with_bf_sword = LiveGameState {
            game_mode: "KIWI".to_owned(),
            current_gold: 2150.0,
            is_dead: true,
            owned_items: vec![LiveOwnedItem {
                item_id: 1038,
                price: 1300,
                consumable: false,
            }],
            ..Default::default()
        };
        let r4 = evaluate_economy_reminder(&with_bf_sword, Some(&plan));
        assert_eq!(r4.level, EconomyAlertLevel::FountainNow);
        assert!(r4.summary_text.contains("含散件可合"));
    }

    #[test]
    fn reminds_elixir_at_full_six_items() {
        let full_items = vec![6672, 3031, 3006, 3036, 3046, 3072]
            .into_iter()
            .map(|id| LiveOwnedItem {
                item_id: id,
                price: 3000,
                consumable: false,
            })
            .collect();
        let live = LiveGameState {
            game_mode: "KIWI".to_owned(),
            current_gold: 650.0,
            is_dead: false,
            owned_items: full_items,
            ..Default::default()
        };
        let r = evaluate_economy_reminder(&live, None);
        assert_eq!(r.level, EconomyAlertLevel::CanBuy);
        assert!(r.summary_text.contains("合剂"));
    }
}
