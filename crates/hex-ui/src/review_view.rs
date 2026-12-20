//! Local zero-PII personal Hextech augment review & match statistics panel view.

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, SharedString};
use hex_data::{
    lookup_item_name_zh, PersonalAugmentStat, PersonalChampionStat, PersonalHistoryModeFilter,
    PersonalMatchRecord,
};

use crate::app::HexrsApp;
use crate::theme;

/// Renders the scrollable personal Hextech review & statistics tab inside the floating panel.
pub fn render_personal_review_body(app: &HexrsApp, cx: &mut Context<HexrsApp>) -> AnyElement {
    let summary = &app.personal_review_summary;
    let active_filter = app.personal_review_filter;
    let confirm_clear = app.confirm_clear_history;

    let filter_bar = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(render_filter_pill(
                    "review-filter-all",
                    "全部",
                    PersonalHistoryModeFilter::All,
                    active_filter == PersonalHistoryModeFilter::All,
                    cx,
                ))
                .child(render_filter_pill(
                    "review-filter-kiwi",
                    "海克斯大乱斗",
                    PersonalHistoryModeFilter::KiwiAram,
                    active_filter == PersonalHistoryModeFilter::KiwiAram,
                    cx,
                ))
                .child(render_filter_pill(
                    "review-filter-arena",
                    "斗魂竞技场",
                    PersonalHistoryModeFilter::Arena,
                    active_filter == PersonalHistoryModeFilter::Arena,
                    cx,
                )),
        )
        .when(summary.total_games > 0, |bar| {
            bar.child(
                div()
                    .id("clear-personal-history-btn")
                    .cursor_pointer()
                    .px_2()
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .bg(if confirm_clear {
                        theme::warning_bg()
                    } else {
                        theme::card_bg()
                    })
                    .border_1()
                    .border_color(if confirm_clear {
                        theme::warning_border()
                    } else {
                        theme::border_subtle()
                    })
                    .hover(|s| s.bg(theme::warning_bg()))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if confirm_clear {
                        theme::warning_text()
                    } else {
                        theme::text_muted()
                    })
                    .child(if confirm_clear { "再次点击确认清空" } else { "清空记录" })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_clear_personal_history_click(cx);
                    })),
            )
        });

    if summary.total_games == 0 {
        return div()
            .id("personal-review-scroll")
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(filter_bar)
            .child(
                div()
                    .p_3()
                    .rounded(px(4.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::gold())
                            .child("暂无本地个人对局记录"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_secondary())
                            .child("每局游戏结束进入结算界面时，Hexrs 会自动记录你本场的英雄、胜负、KDA、出装与已选海克斯符文，并在此生成个人海克斯胜率榜与复盘记录。"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_muted())
                            .child("• 100% 本地存储 (personal_history.db)，严格零 PII，不保存昵称与账号标识。"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_muted())
                            .child("• 与 meta.db 物理隔离，数据热更新不会覆盖你的个人战绩。"),
                    ),
            )
            .into_any_element();
    }

    let streak_text = if summary.current_streak > 0 {
        format!("🔥 {}连胜", summary.current_streak)
    } else if summary.current_streak < 0 {
        format!("❄ {}连败", summary.current_streak.unsigned_abs())
    } else {
        "-".to_owned()
    };
    let streak_color = if summary.current_streak >= 2 {
        theme::cyan()
    } else if summary.current_streak <= -2 {
        theme::warning_text()
    } else {
        theme::text_primary()
    };

    let kpi_strip = div()
        .flex()
        .flex_row()
        .gap_2()
        .child(render_kpi_card(
            "总场次",
            format!("{}场", summary.total_games),
            theme::text_primary(),
        ))
        .child(render_kpi_card(
            "个人胜率",
            format!("{:.1}%", summary.win_rate),
            theme::win_rate_color(summary.win_rate),
        ))
        .child(render_kpi_card(
            "场均 KDA",
            format!("{:.2}", summary.avg_kda),
            theme::gold(),
        ))
        .child(render_kpi_card("当前走势", streak_text, streak_color));

    let aug_section = render_augment_stats_section(app, &summary.top_augments);
    let champ_section = render_champion_stats_section(app, &summary.top_champions);
    let recent_section = render_recent_matches_section(app, &summary.recent_matches);

    div()
        .id("personal-review-scroll")
        .flex_1()
        .overflow_y_scroll()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(filter_bar)
        .child(kpi_strip)
        .child(aug_section)
        .child(champ_section)
        .child(recent_section)
        .into_any_element()
}

fn render_filter_pill(
    id: &'static str,
    label: &'static str,
    filter: PersonalHistoryModeFilter,
    active: bool,
    cx: &mut Context<HexrsApp>,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py(px(2.5))
        .rounded(px(3.0))
        .bg(if active {
            theme::cyan_dim()
        } else {
            theme::card_bg()
        })
        .border_1()
        .border_color(if active {
            theme::border_cyan()
        } else {
            theme::border_subtle()
        })
        .hover(|s| s.bg(theme::card_elevated_bg()))
        .text_xs()
        .font_weight(if active {
            FontWeight::BOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            theme::cyan()
        } else {
            theme::text_secondary()
        })
        .child(label)
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.set_personal_review_filter(filter, cx);
        }))
}

fn render_kpi_card(label: &'static str, value: String, value_color: gpui::Rgba) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .p_2()
        .rounded(px(4.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .flex()
        .flex_col()
        .items_center()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(10.0))
                .text_color(theme::text_muted())
                .child(label),
        )
        .child(
            div()
                .text_sm()
                .font_family(theme::MONO_FONT)
                .font_weight(FontWeight::BOLD)
                .text_color(value_color)
                .child(value),
        )
}

fn render_augment_stats_section(app: &HexrsApp, stats: &[PersonalAugmentStat]) -> Div {
    let mut rows = div().flex().flex_col().gap_1();
    if stats.is_empty() {
        rows = rows.child(
            div()
                .text_xs()
                .text_color(theme::text_muted())
                .child("当前筛选下暂无海克斯符文选取记录"),
        );
    } else {
        for stat in stats.iter().take(8) {
            let (name_zh, rarity) = app
                .meta
                .as_ref()
                .and_then(|m| m.get_augment_display_info(stat.augment_id))
                .unwrap_or_else(|| (format!("海克斯 #{}", stat.augment_id), String::new()));
            let (rarity_bg, rarity_border, rarity_text) = rarity_colors(&rarity);
            let has_rarity = !rarity.is_empty();

            rows = rows.child(
                div()
                    .px_2()
                    .py(px(3.0))
                    .rounded(px(3.0))
                    .bg(theme::card_elevated_bg())
                    .border_1()
                    .border_color(theme::border_cool())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(has_rarity, |r| {
                                r.child(
                                    div()
                                        .px(px(4.0))
                                        .py(px(0.5))
                                        .rounded(px(2.0))
                                        .bg(rarity_bg)
                                        .border_1()
                                        .border_color(rarity_border)
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rarity_text)
                                        .child(rarity),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_primary())
                                    .child(name_zh),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(theme::MONO_FONT)
                                    .text_color(theme::text_muted())
                                    .child(format!("{}胜/{}次", stat.wins, stat.picks)),
                            )
                            .child(
                                div()
                                    .w(px(42.0))
                                    .flex()
                                    .justify_end()
                                    .text_xs()
                                    .font_family(theme::MONO_FONT)
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::win_rate_color(stat.win_rate))
                                    .child(format!("{:.0}%", stat.win_rate)),
                            ),
                    ),
            );
        }
    }

    div()
        .p_2()
        .rounded(px(4.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::gold())
                        .child("个人海克斯胜率榜"),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme::text_muted())
                        .child("按选取次数与胜率排序"),
                ),
        )
        .child(rows)
}

fn render_champion_stats_section(app: &HexrsApp, stats: &[PersonalChampionStat]) -> Div {
    let mut rows = div().flex().flex_wrap().gap_1();
    for stat in stats.iter().take(6) {
        let champ_name = app
            .meta
            .as_ref()
            .and_then(|m| m.get_champion_name_zh(stat.champion_id))
            .unwrap_or_else(|| format!("英雄#{}", stat.champion_id));
        rows = rows.child(
            div()
                .w(px(192.0))
                .px_2()
                .py(px(4.0))
                .rounded(px(3.0))
                .bg(theme::card_elevated_bg())
                .border_1()
                .border_color(theme::border_cool())
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(champ_name),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(px(10.5))
                        .font_family(theme::MONO_FONT)
                        .child(
                            div()
                                .text_color(theme::text_muted())
                                .child(format!("{}场", stat.games)),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::win_rate_color(stat.win_rate))
                                .child(format!("{:.0}%", stat.win_rate)),
                        )
                        .child(
                            div()
                                .text_color(theme::gold())
                                .child(format!("{:.1}", stat.avg_kda)),
                        ),
                ),
        );
    }

    div()
        .p_2()
        .rounded(px(4.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::cyan())
                        .child("常用英雄战绩"),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme::text_muted())
                        .child("场次 · 胜率 · KDA"),
                ),
        )
        .child(rows)
}

fn render_recent_matches_section(app: &HexrsApp, matches: &[PersonalMatchRecord]) -> Div {
    let mut list = div().flex().flex_col().gap_1();
    for m in matches.iter().take(10) {
        let champ_name = app
            .meta
            .as_ref()
            .and_then(|meta| meta.get_champion_name_zh(m.champion_id))
            .unwrap_or_else(|| format!("英雄#{}", m.champion_id));
        let (res_label, res_bg, res_border, res_text) = if m.win {
            ("胜", theme::cyan_dim(), theme::border_cyan(), theme::cyan())
        } else {
            (
                "负",
                theme::warning_bg(),
                theme::warning_border(),
                theme::warning_text(),
            )
        };
        let mode_label = format_short_mode(&m.game_mode, m.queue_id);
        let dur_label = if m.duration_secs > 0 {
            format!("{}:{:02}", m.duration_secs / 60, m.duration_secs % 60)
        } else {
            "--:--".to_owned()
        };

        let mut aug_chips = div().flex().flex_wrap().gap_1();
        for &aug_id in m.augments.iter().take(4) {
            let (aug_name, rarity) = app
                .meta
                .as_ref()
                .and_then(|meta| meta.get_augment_display_info(aug_id))
                .unwrap_or_else(|| (format!("#{aug_id}"), String::new()));
            let (bg, border, text) = rarity_colors(&rarity);
            aug_chips = aug_chips.child(
                div()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(2.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(text)
                    .child(aug_name),
            );
        }

        let item_summary: String = m
            .items
            .iter()
            .copied()
            .filter(|&id| id > 0)
            .take(6)
            .map(lookup_item_name_zh)
            .collect::<Vec<_>>()
            .join(" · ");
        let has_item_summary = !item_summary.is_empty();

        list = list.child(
            div()
                .id(SharedString::from(format!("recent-match-{}", m.id)))
                .p_2()
                .rounded(px(3.0))
                .bg(theme::card_elevated_bg())
                .border_1()
                .border_color(theme::border_cool())
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(2.0))
                                        .bg(res_bg)
                                        .border_1()
                                        .border_color(res_border)
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(res_text)
                                        .child(res_label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(theme::text_primary())
                                        .child(champ_name),
                                )
                                .child(
                                    div()
                                        .px(px(4.0))
                                        .py(px(0.5))
                                        .rounded(px(2.0))
                                        .bg(theme::card_bg())
                                        .border_1()
                                        .border_color(theme::border_subtle())
                                        .text_size(px(9.5))
                                        .text_color(theme::text_muted())
                                        .child(mode_label),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .font_family(theme::MONO_FONT)
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::text_primary())
                                        .child(format!("{}/{}/{}", m.kills, m.deaths, m.assists)),
                                )
                                .child(
                                    div()
                                        .text_color(theme::text_muted())
                                        .child(dur_label),
                                ),
                        ),
                )
                .when(!m.augments.is_empty(), |card| card.child(aug_chips))
                .when(has_item_summary, |card| {
                    card.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme::text_muted())
                            .child(item_summary),
                    )
                }),
        );
    }

    div()
        .p_2()
        .rounded(px(4.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(theme::gold())
                .child("近期对局复盘"),
        )
        .child(list)
}

fn rarity_colors(rarity: &str) -> (gpui::Rgba, gpui::Rgba, gpui::Rgba) {
    if rarity.contains("棱彩") || rarity.eq_ignore_ascii_case("prismatic") {
        (theme::cyan_dim(), theme::border_cyan(), theme::cyan())
    } else if rarity.contains("黄金") || rarity.eq_ignore_ascii_case("gold") {
        (theme::gold_dim(), theme::border_gold(), theme::gold())
    } else {
        (
            theme::card_bg(),
            theme::border_subtle(),
            theme::text_secondary(),
        )
    }
}

fn format_short_mode(raw: &str, queue_id: Option<i32>) -> &'static str {
    if matches!(queue_id, Some(2400)) || raw.eq_ignore_ascii_case("KIWI") {
        "海克斯大乱斗"
    } else if matches!(queue_id, Some(1700)) || raw.eq_ignore_ascii_case("CHERRY") {
        "斗魂竞技场"
    } else if matches!(queue_id, Some(450)) || raw.eq_ignore_ascii_case("ARAM") {
        "极地大乱斗"
    } else if raw.eq_ignore_ascii_case("CLASSIC") {
        "召唤师峡谷"
    } else {
        "其他模式"
    }
}
