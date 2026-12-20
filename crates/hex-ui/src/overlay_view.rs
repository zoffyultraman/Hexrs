//! In-game overlay views: compact `324x334` corner HUD (economy + inhibitor timers + 6 core + 3 situational slots) and non-blocking 3/4-column S+~D augment strip.

use std::path::PathBuf;

use gpui::{div, img, prelude::*, px, Context, Div, FontWeight, ObjectFit};
use hex_core::{HeroTier, LiveInhibitorTimer};
use hex_data::{
    AugmentEvaluation, BuildItemInfo, DynamicBuildPlan, EconomyAlertLevel, EconomyReminder,
};

use crate::app::HexrsApp;
use crate::components::{self, AccentBar, TierBadgeSize};
use crate::theme;
use crate::win32::{AUGMENT_BAR_CARD_HEIGHT_DIP, AUGMENT_BAR_TOP_PAD_DIP};

/// Renders either the 3-card augment strip (when an offer is active) or the compact corner equipment HUD.
pub fn render_in_game_overlay(app: &HexrsApp, cx: &mut Context<HexrsApp>) -> Div {
    if !app.overlay_visible {
        return div().size_full().bg(theme::transparent());
    }

    if !app.offered_augments.is_empty() {
        return render_augment_offer_bar(app);
    }

    let hero_name = app
        .active_hero_name_zh
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            app.live_game
                .as_ref()
                .map(|l| l.active_champion_name.as_str())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("对局识别中...")
        .to_owned();

    let situation_summary = app
        .dynamic_build
        .as_ref()
        .and_then(|plan| plan.situation_summary.clone())
        .filter(|s| !s.is_empty());
    let playstyle_tag = app
        .dynamic_build
        .as_ref()
        .map(|plan| plan.playstyle_tag.clone())
        .filter(|tag| !tag.is_empty());

    let economy = app.current_economy_reminder();
    let downed_inhibitors = app.current_downed_inhibitors();

    if app.in_game_hud_collapsed {
        let urgent_inhib_badge = downed_inhibitors.first().map(|inh| {
            format!(
                "{} {}",
                inh.label,
                format_countdown_mmss(inh.remaining_secs)
            )
        });
        let economy_badge = economy.as_ref().and_then(|ec| match ec.level {
            EconomyAlertLevel::FountainNow => Some(format!("可买 {}g", ec.current_gold)),
            EconomyAlertLevel::CanBuy => Some(format!("{}g 可买", ec.current_gold)),
            _ => None,
        });
        let is_situational_badge =
            urgent_inhib_badge.is_some() || economy_badge.is_some() || situation_summary.is_some();
        let collapsed_badge = urgent_inhib_badge
            .or(economy_badge)
            .or(situation_summary)
            .or(playstyle_tag);
        return components::hud_container(
            theme::overlay_card_bg(),
            Some(theme::border_subtle()),
            AccentBar::Top(2.0, theme::gold()),
        )
        .size_full()
        .overflow_hidden()
        .px_2()
        .py(px(4.0))
        .rounded(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .text_color(theme::text_primary())
        .child(render_hero_identity(
            app.active_hero_icon.clone(),
            hero_name,
            collapsed_badge,
            is_situational_badge,
            true,
        ))
        .child(render_hud_collapse_button(true, cx));
    }

    let is_dead = app.live_game.as_ref().is_some_and(|g| g.is_dead);
    let respawn_secs = app
        .live_game
        .as_ref()
        .map(|g| g.respawn_timer)
        .unwrap_or(0.0);
    let affordable_ids: &[i32] = economy
        .as_ref()
        .map(|ec| ec.affordable_item_ids.as_slice())
        .unwrap_or(&[]);

    components::hud_container(
        theme::overlay_card_bg(),
        Some(theme::border_subtle()),
        AccentBar::Top(2.0, theme::gold()),
    )
    .size_full()
    .overflow_hidden()
    .p_2()
    .rounded(px(4.0))
    .flex()
    .flex_col()
    .justify_between()
    .gap(px(4.0))
    .text_color(theme::text_primary())
    .child(render_hero_header(
        app.active_hero_icon.clone(),
        hero_name,
        playstyle_tag,
        false,
        cx,
    ))
    .child(render_economy_bar(economy.as_ref(), is_dead, respawn_secs))
    .when(!downed_inhibitors.is_empty(), |hud| {
        hud.child(render_inhibitor_countdown_bar(&downed_inhibitors))
    })
    .child(render_item_grid(
        app,
        app.dynamic_build.as_ref(),
        affordable_ids,
    ))
}

fn pick_recommended_augment_index(evals: &[AugmentEvaluation]) -> Option<usize> {
    let (best_idx, best_eval) = evals
        .iter()
        .take(4)
        .enumerate()
        .filter(|(_, eval)| eval.augment_id > 0 && !eval.low_sample)
        .min_by(|(idx_a, a), (idx_b, b)| {
            a.tier
                .sort_rank()
                .cmp(&b.tier.sort_rank())
                .then_with(|| b.win_rate.total_cmp(&a.win_rate))
                .then_with(|| b.pick_rate.total_cmp(&a.pick_rate))
                .then_with(|| idx_a.cmp(idx_b))
        })?;

    if best_eval.win_rate < 48.5 || matches!(best_eval.tier, HeroTier::C | HeroTier::D) {
        return None;
    }

    Some(best_idx)
}

fn render_augment_offer_bar(app: &HexrsApp) -> Div {
    let recommended_idx = pick_recommended_augment_index(&app.offered_augments);
    let mut columns = div()
        .size_full()
        .pt(px(AUGMENT_BAR_TOP_PAD_DIP))
        .pb(px(2.0))
        .bg(theme::transparent())
        .flex()
        .flex_row()
        .gap(px(app.augment_bar_gap_dip))
        .text_color(theme::text_primary());
    for (idx, eval) in app.offered_augments.iter().take(4).enumerate() {
        columns = columns.child(render_augment_slot_card(eval, recommended_idx == Some(idx)));
    }
    columns
}

fn render_augment_slot_card(eval: &AugmentEvaluation, is_recommended: bool) -> Div {
    if eval.augment_id <= 0 {
        return div()
            .flex_1()
            .min_w_0()
            .h(px(AUGMENT_BAR_CARD_HEIGHT_DIP))
            .relative()
            .child(
                components::hud_container(
                    theme::bg_surface_dense(),
                    Some(theme::border_cool()),
                    AccentBar::None,
                )
                .size_full()
                .overflow_hidden()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme::text_muted())
                        .child("海克斯未识别 · 请按效果选择"),
                ),
            );
    }

    if eval.low_sample {
        return div()
            .flex_1()
            .min_w_0()
            .h(px(AUGMENT_BAR_CARD_HEIGHT_DIP))
            .relative()
            .child(
                components::hud_container(
                    theme::bg_danger_subtle(),
                    Some(theme::danger_border()),
                    AccentBar::None,
                )
                .size_full()
                .overflow_hidden()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::warning_text())
                        .child("⚠ 数据过少 · 建议刷新"),
                ),
            );
    }

    let wr_color = theme::win_rate_color(eval.win_rate);
    let wr_suffix_color = theme::win_rate_suffix_color(eval.win_rate);

    let inner_base = if is_recommended {
        components::hud_container(theme::bg_highlight(), None, AccentBar::None)
            .border_2()
            .border_color(theme::border_gold_strong())
    } else {
        components::hud_container(
            theme::bg_surface(),
            Some(theme::border_cool()),
            AccentBar::None,
        )
    };

    let inner = inner_base
        .size_full()
        .overflow_hidden()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .min_w_0()
                .child(components::tier_badge(eval.tier, TierBadgeSize::Lg))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_end()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::BOLD)
                                .font_family(theme::MONO_FONT)
                                .text_color(wr_color)
                                .child(format!("{:.1}%", eval.win_rate)),
                        )
                        .child(
                            div()
                                .pb(px(1.5))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(wr_suffix_color)
                                .child("胜率"),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .when(is_recommended, |pick| pick.pt(px(5.0)))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_muted())
                        .child("选取"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .font_family(theme::MONO_FONT)
                        .text_color(theme::text_muted())
                        .child(format!("{:.1}%", eval.pick_rate)),
                ),
        );

    div()
        .flex_1()
        .min_w_0()
        .h(px(AUGMENT_BAR_CARD_HEIGHT_DIP))
        .relative()
        .child(inner)
        .when(is_recommended, |slot| {
            slot.child(
                components::recommended_badge()
                    .absolute()
                    .top(px(-9.0))
                    .right(px(8.0)),
            )
        })
}

#[allow(dead_code)]
fn sanitize_augment_desc(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{{") {
            if let Some(end) = after.find("}}") {
                let inner = after[..end].trim();
                if inner.eq_ignore_ascii_case("Item_Keyword_OnHit") {
                    out.push_str("攻击特效");
                }
                rest = &after[end + 2..];
            } else {
                break;
            }
        } else if rest.starts_with("%i:") || rest.starts_with("%I:") {
            let after = &rest[3..];
            let token_end = after.find(|c: char| c == '%' || c.is_whitespace());
            if let Some(idx) = token_end {
                if after.as_bytes()[idx] == b'%' {
                    rest = &after[idx + 1..];
                    continue;
                }
            }
            out.push('%');
            rest = &rest[1..];
        } else if let Some(after) = rest.strip_prefix('<') {
            if let Some(end) = after.find('>') {
                let tag = after[..end].trim();
                if tag
                    .as_bytes()
                    .get(..2)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"br"))
                {
                    out.push(' ');
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        } else if let Some(after) = rest.strip_prefix('@') {
            if let Some(end) = after.find('@') {
                rest = &after[end + 1..];
            } else {
                break;
            }
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }

    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render_hud_collapse_button(
    collapsed: bool,
    cx: &mut Context<HexrsApp>,
) -> impl IntoElement {
    let label = if collapsed { "展开 ▾" } else { "收起 ▴" };
    div()
        .id("toggle-in-game-hud-collapse-btn")
        .cursor_pointer()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(3.0))
        .bg(theme::card_elevated_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .hover(|s| s.bg(theme::bg_highlight()))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::gold())
        .child(label)
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_in_game_hud_collapsed(cx);
        }))
}

fn render_hero_identity(
    hero_icon: Option<PathBuf>,
    hero_name: String,
    header_badge: Option<String>,
    is_situational_badge: bool,
    collapsed: bool,
) -> Div {
    let portrait_size = if collapsed { 28.0 } else { 36.0 };
    let portrait = match hero_icon {
        Some(path) => div()
            .w(px(portrait_size))
            .h(px(portrait_size))
            .rounded(px(3.0))
            .overflow_hidden()
            .border_1()
            .border_color(theme::border_gold())
            .child(
                img(path)
                    .w(px(portrait_size))
                    .h(px(portrait_size))
                    .rounded(px(3.0))
                    .object_fit(ObjectFit::Cover),
            ),
        None => div()
            .w(px(portrait_size))
            .h(px(portrait_size))
            .rounded(px(3.0))
            .bg(theme::gold_dim())
            .border_1()
            .border_color(theme::border_gold())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(if collapsed { 10.0 } else { 11.0 }))
            .font_weight(FontWeight::BOLD)
            .text_color(theme::gold())
            .child("HEX"),
    };

    let max_tag_chars = if collapsed { 8 } else { 8 };
    let tag_badge = header_badge.map(|tag| truncate_label(&tag, max_tag_chars));
    let (badge_bg, badge_border, badge_text) = if is_situational_badge {
        (theme::gold_dim(), theme::border_gold(), theme::gold())
    } else {
        (theme::cyan_dim(), theme::border_cyan(), theme::cyan())
    };

    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(if collapsed { 6.0 } else { 8.0 }))
        .child(portrait)
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(theme::text_primary())
                .child(truncate_label(&hero_name, if collapsed { 6 } else { 8 })),
        )
        .when_some(tag_badge, |row, tag| {
            row.child(
                div()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(2.0))
                    .bg(badge_bg)
                    .border_1()
                    .border_color(badge_border)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(badge_text)
                    .child(tag),
            )
        })
}

fn render_hero_header(
    hero_icon: Option<PathBuf>,
    hero_name: String,
    header_badge: Option<String>,
    is_situational_badge: bool,
    cx: &mut Context<HexrsApp>,
) -> Div {
    div()
        .w_full()
        .h(px(36.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(render_hero_identity(
            hero_icon,
            hero_name,
            header_badge,
            is_situational_badge,
            false,
        ))
        .child(render_hud_collapse_button(false, cx))
}

fn render_economy_bar(
    economy: Option<&EconomyReminder>,
    is_dead: bool,
    respawn_secs: f64,
) -> Div {
    let Some(ec) = economy else {
        return div()
            .w_full()
            .h(px(24.0))
            .px(px(6.0))
            .rounded(px(3.0))
            .bg(theme::card_bg())
            .border_1()
            .border_color(theme::border_cool())
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(10.5))
                    .font_family(theme::MONO_FONT)
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::gold())
                    .child("💰 --g"),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme::text_muted())
                    .child("等待对局实时经济…"),
            );
    };

    let (bar_bg, bar_border, text_color) = match ec.level {
        EconomyAlertLevel::FountainNow => (theme::cyan_dim(), theme::border_cyan(), theme::cyan()),
        EconomyAlertLevel::CanBuy => (theme::gold_dim(), theme::border_gold(), theme::gold()),
        EconomyAlertLevel::Approaching => (
            theme::card_bg(),
            theme::border_subtle(),
            theme::text_primary(),
        ),
        EconomyAlertLevel::Neutral => (theme::card_bg(), theme::border_cool(), theme::text_muted()),
    };

    let gold_label = if is_dead && respawn_secs >= 1.0 {
        format!("复活{}s · {}g", respawn_secs.ceil() as u32, ec.current_gold)
    } else if is_dead {
        format!("泉水 · {}g", ec.current_gold)
    } else {
        format!("💰 {}g", ec.current_gold)
    };

    div()
        .w_full()
        .h(px(24.0))
        .px(px(6.0))
        .rounded(px(3.0))
        .bg(bar_bg)
        .border_1()
        .border_color(bar_border)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(10.5))
                .font_family(theme::MONO_FONT)
                .font_weight(FontWeight::BOLD)
                .text_color(if is_dead { theme::cyan() } else { theme::gold() })
                .child(gold_label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .justify_end()
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_color)
                .child(truncate_label(&ec.summary_text, 16)),
        )
}

fn render_inhibitor_countdown_bar(inhibitors: &[LiveInhibitorTimer]) -> Div {
    let mut row = div()
        .w_full()
        .h(px(22.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0));

    for inh in inhibitors.iter().take(3) {
        let (bg, border, text) = if inh.respawning_soon {
            (
                theme::warning_bg(),
                theme::warning_border(),
                theme::warning_text(),
            )
        } else if inh.is_ally {
            (
                theme::bg_danger_subtle(),
                theme::danger_border(),
                theme::warning_text(),
            )
        } else {
            (theme::cyan_dim(), theme::border_cyan(), theme::cyan())
        };
        let label = format!("{} {}", inh.label, format_countdown_mmss(inh.remaining_secs));
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .px(px(5.0))
                .rounded(px(3.0))
                .bg(bg)
                .border_1()
                .border_color(border)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .font_family(theme::MONO_FONT)
                .font_weight(FontWeight::BOLD)
                .text_color(text)
                .child(label),
        );
    }

    row
}

fn format_countdown_mmss(secs: f64) -> String {
    let total = secs.max(0.0).ceil() as u32;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins}:{rem:02}")
}

fn render_item_grid(
    app: &HexrsApp,
    build: Option<&DynamicBuildPlan>,
    affordable_ids: &[i32],
) -> Div {
    let Some(plan) = build else {
        return div()
            .w_full()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(theme::text_muted())
            .child("正在加载推荐出装...");
    };

    if plan.items.is_empty() {
        return div()
            .w_full()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(theme::text_muted())
            .child("暂无推荐装备");
    }

    let items: Vec<&BuildItemInfo> = plan.items.iter().take(6).collect();
    let mut core_grid = div()
        .w_full()
        .h(px(142.0))
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(6.0));

    for chunk in items.chunks(3) {
        let mut row = div()
            .w_full()
            .h(px(68.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.0));
        for item in chunk {
            let icon_path = app.item_icons.get(&item.id).cloned();
            let affordable = !item.already_owned && affordable_ids.contains(&item.id);
            row = row.child(render_item_slot(item, icon_path, affordable));
        }
        for _ in chunk.len()..3 {
            row = row.child(div().w(px(96.0)).h(px(66.0)));
        }
        core_grid = core_grid.child(row);
    }

    let situation_summary = plan
        .situation_summary
        .as_deref()
        .filter(|s| !s.is_empty());

    let situational_header = div()
        .w_full()
        .h(px(16.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::gold())
                .child("局势动态推荐"),
        )
        .when_some(situation_summary, |row, summary| {
            row.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(2.0))
                    .bg(theme::gold_dim())
                    .border_1()
                    .border_color(theme::border_gold())
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::gold())
                    .child(truncate_label(summary, 10)),
            )
        });

    let mut situational_row = div()
        .w_full()
        .h(px(68.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0));
    for idx in 0..3 {
        if let Some(item) = plan.situational_items.get(idx) {
            let icon_path = app.item_icons.get(&item.id).cloned();
            let affordable = !item.already_owned && affordable_ids.contains(&item.id);
            situational_row = situational_row.child(render_item_slot(item, icon_path, affordable));
        } else {
            situational_row = situational_row.child(render_empty_situational_slot());
        }
    }

    let situational_section = div()
        .w_full()
        .pt(px(5.0))
        .border_t_1()
        .border_color(theme::border_subtle())
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(situational_header)
        .child(situational_row);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(core_grid)
        .child(situational_section)
}

fn render_empty_situational_slot() -> Div {
    div()
        .w(px(96.0))
        .h(px(66.0))
        .rounded(px(4.0))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border_cool())
}

fn render_item_slot(
    item: &BuildItemInfo,
    icon_path: Option<PathBuf>,
    affordable: bool,
) -> Div {
    let situational_tag = item.situational_tag.as_deref().filter(|s| !s.is_empty());
    let (bg, border, name_color) = if item.already_owned {
        (
            theme::owned_item_bg(),
            theme::owned_item_border(),
            theme::cyan(),
        )
    } else if affordable {
        (
            theme::bg_highlight(),
            theme::border_gold_strong(),
            theme::gold(),
        )
    } else if situational_tag.is_some() {
        (
            theme::card_bg(),
            theme::border_gold(),
            theme::text_primary(),
        )
    } else {
        (
            theme::card_bg(),
            theme::border_subtle(),
            theme::text_primary(),
        )
    };

    let icon = match icon_path {
        Some(path) => div()
            .w(px(30.0))
            .h(px(30.0))
            .rounded(px(3.0))
            .overflow_hidden()
            .border_1()
            .border_color(border)
            .child(
                img(path)
                    .w(px(30.0))
                    .h(px(30.0))
                    .rounded(px(3.0))
                    .object_fit(ObjectFit::Cover),
            ),
        None => div()
            .w(px(30.0))
            .h(px(30.0))
            .rounded(px(3.0))
            .bg(theme::card_elevated_bg())
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .text_color(theme::gold())
            .child("装"),
    };

    div()
        .relative()
        .w(px(96.0))
        .h(px(66.0))
        .p(px(4.0))
        .rounded(px(4.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .child(icon)
        .child(
            div()
                .text_xs()
                .font_weight(if item.already_owned {
                    FontWeight::BOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(name_color)
                .child(truncate_label(&item.name_zh, 6)),
        )
        .when(affordable && !item.already_owned, |slot| {
            slot.child(
                div()
                    .absolute()
                    .top(px(2.0))
                    .left(px(2.0))
                    .px(px(3.0))
                    .py(px(0.5))
                    .rounded(px(2.0))
                    .bg(theme::gold_dim())
                    .border_1()
                    .border_color(theme::border_gold_strong())
                    .text_size(px(8.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::gold())
                    .child("可买"),
            )
        })
        .when_some(situational_tag, |slot, tag| {
            let (tag_bg, tag_border, tag_text) = if item.already_owned {
                (theme::cyan_dim(), theme::border_cyan(), theme::cyan())
            } else {
                (theme::gold_dim(), theme::border_gold(), theme::gold())
            };
            slot.child(
                div()
                    .absolute()
                    .top(px(2.0))
                    .right(px(2.0))
                    .px(px(3.0))
                    .py(px(0.5))
                    .rounded(px(2.0))
                    .bg(tag_bg)
                    .border_1()
                    .border_color(tag_border)
                    .text_size(px(8.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(tag_text)
                    .child(tag.to_owned()),
            )
        })
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::{pick_recommended_augment_index, sanitize_augment_desc};
    use hex_core::HeroTier;
    use hex_data::AugmentEvaluation;

    fn make_eval(
        augment_id: i32,
        tier: HeroTier,
        win_rate: f64,
        pick_rate: f64,
        low_sample: bool,
    ) -> AugmentEvaluation {
        AugmentEvaluation {
            augment_id,
            name_zh: format!("aug_{augment_id}"),
            rarity: "黄金".to_owned(),
            desc_zh: String::new(),
            tier,
            win_rate,
            pick_rate,
            sample_size: if low_sample { 12 } else { 200 },
            low_sample,
            synergy_alert: None,
        }
    }

    #[test]
    fn sanitizes_cdragon_mustache_inline_icons_and_html_tokens() {
        assert_eq!(
            sanitize_augment_desc("你的技能可施加{{ Item_Keyword_OnHit }}。"),
            "你的技能可施加攻击特效。"
        );
        assert_eq!(
            sanitize_augment_desc("{{Cherry_SpiritLink@TeamSize@_Summary}}"),
            ""
        );
        assert_eq!(
            sanitize_augment_desc(
                "获得<crit>%i:scaleCrit%@CritChance*100@%暴击几率</crit>。<br>50%有效"
            ),
            "获得%暴击几率。 50%有效"
        );
    }

    #[test]
    fn pick_recommended_augment_respects_tier_winrate_and_filters() {
        // 1. Picks highest tier (S > A > B), breaking same-tier ties by highest win_rate.
        let tier_and_tie = vec![
            make_eval(1, HeroTier::A, 56.0, 20.0, false),
            make_eval(2, HeroTier::S, 51.2, 12.0, false),
            make_eval(3, HeroTier::S, 54.0, 10.0, false),
        ];
        assert_eq!(pick_recommended_augment_index(&tier_and_tie), Some(2));

        // 2. Ignores low_sample = true and augment_id <= 0 even if their win_rate/tier is high.
        let filtered = vec![
            make_eval(0, HeroTier::SPlus, 60.0, 30.0, false),
            make_eval(10, HeroTier::SPlus, 59.0, 25.0, true),
            make_eval(11, HeroTier::A, 50.5, 14.0, false),
        ];
        assert_eq!(pick_recommended_augment_index(&filtered), Some(2));

        // 3. Returns None when best card has win_rate < 48.5 OR all valid are C/D OR all low_sample.
        let low_wr = vec![
            make_eval(20, HeroTier::B, 48.4, 15.0, false),
            make_eval(21, HeroTier::C, 53.0, 12.0, false),
        ];
        assert_eq!(pick_recommended_augment_index(&low_wr), None);

        let only_cd = vec![
            make_eval(30, HeroTier::C, 55.0, 18.0, false),
            make_eval(31, HeroTier::D, 52.0, 10.0, false),
        ];
        assert_eq!(pick_recommended_augment_index(&only_cd), None);

        let all_low_sample = vec![
            make_eval(40, HeroTier::SPlus, 58.0, 20.0, true),
            make_eval(41, HeroTier::S, 54.0, 15.0, true),
        ];
        assert_eq!(pick_recommended_augment_index(&all_low_sample), None);
    }
}
