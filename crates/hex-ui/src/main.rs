#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod components;
mod loading_overlay_view;
mod lobby_badge_view;
mod lobby_view;
mod overlay_view;
mod review_view;
mod theme;
mod tray;
mod win32;

use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use gpui::{
    prelude::*, px, size, App, Application, AsyncApp, Bounds, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions,
};
use tracing::{error, info, warn};
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::EnvFilter;

use crate::app::HexrsApp;
use crate::loading_overlay_view::{
    LoadingOverlayState, LoadingScreenOverlay, TabScoreboardSideOverlay, TabScoreboardSideState,
};
use crate::lobby_badge_view::{
    BenchBadgeOverlay, BenchBadgeState, CardBadgeOverlay, CardBadgeState, TeamBadgeOverlay,
    TeamBadgeState,
};
use crate::tray::TrayController;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(30);

/// Returns `%LOCALAPPDATA%/Hexrs/hexrs.log` (or platform equivalent).
pub fn log_file_path() -> PathBuf {
    hex_data::data_dir().join("hexrs.log")
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let data_dir = hex_data::data_dir();
    let _ = fs::create_dir_all(&data_dir);
    let log_path = log_file_path();

    match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => {
            let writer = std::io::stderr.and(Mutex::new(file));
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(writer)
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .try_init();
        }
    }
}

fn main() {
    init_tracing();
    hex_data::cleanup_stale_self_update_files();

    let (event_rx, core_handle) = match hex_core::spawn_core_service() {
        Ok(pair) => pair,
        Err(err) => {
            error!(error = %err, "failed to start hex-core background service");
            return;
        }
    };

    info!(
        log_path = %log_file_path().display(),
        app_version = crate::app::APP_VERSION,
        git_sha = crate::app::APP_GIT_SHA,
        "Hexrs starting GPUI event loop"
    );

    Application::new().run(move |cx: &mut App| {
        let tray = match TrayController::new(crate::app::APP_VERSION) {
            Ok(controller) => Some(controller),
            Err(err) => {
                warn!(error = %err, "failed to initialize system tray; continuing without tray icon");
                None
            }
        };

        let bounds = Bounds::centered(None, size(px(win32::SIDEBAR_WIDTH_DIP), px(680.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };

        let window_handle = match cx.open_window(options, |_window, cx| {
            cx.new(|_| HexrsApp::new(event_rx, core_handle, tray))
        }) {
            Ok(handle) => handle,
            Err(err) => {
                error!(error = %err, "failed to open Hexrs window");
                return;
            }
        };

        let mut bench_hwnd_raw: isize = 0;
        let bench_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };
        let bench_window_handle = match cx.open_window(bench_options, |window, cx| {
            if let Ok(raw) = win32::window_hwnd_raw(window) {
                bench_hwnd_raw = raw;
            }
            cx.new(|_| BenchBadgeOverlay::new())
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to open Hexrs bench badge strip window");
                None
            }
        };

        let mut team_hwnd_raw: isize = 0;
        let team_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };
        let team_window_handle = match cx.open_window(team_options, |window, cx| {
            if let Ok(raw) = win32::window_hwnd_raw(window) {
                team_hwnd_raw = raw;
            }
            cx.new(|_| TeamBadgeOverlay::new())
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to open Hexrs team badge strip window");
                None
            }
        };

        let mut card_hwnd_raw: isize = 0;
        let card_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };
        let card_window_handle = match cx.open_window(card_options, |window, cx| {
            if let Ok(raw) = win32::window_hwnd_raw(window) {
                card_hwnd_raw = raw;
            }
            cx.new(|_| CardBadgeOverlay::new())
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to open Hexrs card badge strip window");
                None
            }
        };

        let mut loading_hwnd_raw: isize = 0;
        let loading_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };
        let loading_window_handle = match cx.open_window(loading_options, |window, cx| {
            if let Ok(raw) = win32::window_hwnd_raw(window) {
                loading_hwnd_raw = raw;
            }
            cx.new(|_| LoadingScreenOverlay::new())
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to open Hexrs loading screen overlay window");
                None
            }
        };

        let mut tab_left_hwnd_raw: isize = 0;
        let tab_left_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };
        let tab_left_window_handle = match cx.open_window(tab_left_options, |window, cx| {
            if let Ok(raw) = win32::window_hwnd_raw(window) {
                tab_left_hwnd_raw = raw;
            }
            cx.new(|_| TabScoreboardSideOverlay::new())
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to open Hexrs left Tab scoreboard overlay window");
                None
            }
        };

        let mut tab_right_hwnd_raw: isize = 0;
        let tab_right_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            focus: false,
            show: true,
            ..Default::default()
        };
        let tab_right_window_handle = match cx.open_window(tab_right_options, |window, cx| {
            if let Ok(raw) = win32::window_hwnd_raw(window) {
                tab_right_hwnd_raw = raw;
            }
            cx.new(|_| TabScoreboardSideOverlay::new())
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "failed to open Hexrs right Tab scoreboard overlay window");
                None
            }
        };

        cx.spawn(async move |cx: &mut AsyncApp| loop {
            cx.background_executor().timer(EVENT_POLL_INTERVAL).await;
            let (
                main_cmd,
                bench_state,
                bench_cmd,
                team_state,
                team_cmd,
                card_state,
                card_cmd,
                loading_state,
                loading_cmd,
                tab_left_state,
                tab_left_cmd,
                tab_right_state,
                tab_right_cmd,
            ) = match window_handle.update(cx, |app, window, cx| {
                let main_cmd = app.tick(window, cx);
                let active_bench_hwnd = if bench_window_handle.is_some() {
                    bench_hwnd_raw
                } else {
                    0
                };
                let active_team_hwnd = if team_window_handle.is_some() {
                    team_hwnd_raw
                } else {
                    0
                };
                let active_card_hwnd = if card_window_handle.is_some() {
                    card_hwnd_raw
                } else {
                    0
                };
                let active_loading_hwnd = if loading_window_handle.is_some() {
                    loading_hwnd_raw
                } else {
                    0
                };
                let active_tab_left_hwnd = if tab_left_window_handle.is_some() {
                    tab_left_hwnd_raw
                } else {
                    0
                };
                let active_tab_right_hwnd = if tab_right_window_handle.is_some() {
                    tab_right_hwnd_raw
                } else {
                    0
                };

                let (bench_state, bench_cmd, team_state, team_cmd, card_state, card_cmd) =
                    if active_bench_hwnd == 0 && active_team_hwnd == 0 && active_card_hwnd == 0 {
                        (
                            BenchBadgeState::default(),
                            None,
                            TeamBadgeState::default(),
                            None,
                            CardBadgeState::default(),
                            None,
                        )
                    } else {
                        app.build_lobby_badge_sync(
                            active_bench_hwnd,
                            active_team_hwnd,
                            active_card_hwnd,
                        )
                    };

                let (loading_state, loading_cmd) = if active_loading_hwnd == 0 {
                    (LoadingOverlayState::default(), None)
                } else {
                    app.build_loading_overlay_sync(active_loading_hwnd)
                };

                let (tab_left_state, tab_left_cmd, tab_right_state, tab_right_cmd) =
                    if active_tab_left_hwnd == 0 && active_tab_right_hwnd == 0 {
                        (
                            TabScoreboardSideState::default(),
                            None,
                            TabScoreboardSideState::default(),
                            None,
                        )
                    } else {
                        app.build_tab_scoreboard_sync(active_tab_left_hwnd, active_tab_right_hwnd)
                    };

                (
                    main_cmd,
                    bench_state,
                    bench_cmd,
                    team_state,
                    team_cmd,
                    card_state,
                    card_cmd,
                    loading_state,
                    loading_cmd,
                    tab_left_state,
                    tab_left_cmd,
                    tab_right_state,
                    tab_right_cmd,
                )
            }) {
                Ok(tuple) => tuple,
                Err(_) => break,
            };

            if let Some(ref bench_handle) = bench_window_handle {
                let _ = bench_handle.update(cx, |overlay, _window, cx| {
                    overlay.update_state(bench_state, cx);
                });
            }

            if let Some(ref team_handle) = team_window_handle {
                let _ = team_handle.update(cx, |overlay, _window, cx| {
                    overlay.update_state(team_state, cx);
                });
            }

            if let Some(ref card_handle) = card_window_handle {
                let _ = card_handle.update(cx, |overlay, _window, cx| {
                    overlay.update_state(card_state, cx);
                });
            }

            if let Some(ref loading_handle) = loading_window_handle {
                let _ = loading_handle.update(cx, |overlay, _window, cx| {
                    overlay.update_state(loading_state, cx);
                });
            }

            if let Some(ref tab_left_handle) = tab_left_window_handle {
                let _ = tab_left_handle.update(cx, |overlay, _window, cx| {
                    overlay.update_state(tab_left_state, cx);
                });
            }

            if let Some(ref tab_right_handle) = tab_right_window_handle {
                let _ = tab_right_handle.update(cx, |overlay, _window, cx| {
                    overlay.update_state(tab_right_state, cx);
                });
            }

            if let Some(cmd) = main_cmd {
                let needs_refresh =
                    !matches!(cmd.action, win32::Win32WindowAction::RaiseTopmost);
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred Win32 window command");
                }
                if needs_refresh
                    && window_handle
                        .update(cx, |_app, window, cx| {
                            window.refresh();
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
            }

            if let Some(cmd) = bench_cmd {
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred bench badge strip command");
                }
                if let Some(ref bench_handle) = bench_window_handle {
                    let _ = bench_handle.update(cx, |_overlay, window, cx| {
                        window.refresh();
                        cx.notify();
                    });
                }
            }

            if let Some(cmd) = team_cmd {
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred team badge strip command");
                }
                if let Some(ref team_handle) = team_window_handle {
                    let _ = team_handle.update(cx, |_overlay, window, cx| {
                        window.refresh();
                        cx.notify();
                    });
                }
            }

            if let Some(cmd) = card_cmd {
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred card badge strip command");
                }
                if let Some(ref card_handle) = card_window_handle {
                    let _ = card_handle.update(cx, |_overlay, window, cx| {
                        window.refresh();
                        cx.notify();
                    });
                }
            }

            if let Some(cmd) = loading_cmd {
                let needs_refresh =
                    !matches!(cmd.action, win32::Win32WindowAction::RaiseTopmost);
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred loading screen overlay command");
                }
                if needs_refresh {
                    if let Some(ref loading_handle) = loading_window_handle {
                        let _ = loading_handle.update(cx, |_overlay, window, cx| {
                            window.refresh();
                            cx.notify();
                        });
                    }
                }
            }

            if let Some(cmd) = tab_left_cmd {
                let needs_refresh =
                    !matches!(cmd.action, win32::Win32WindowAction::RaiseTopmost);
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred left Tab scoreboard command");
                }
                if needs_refresh {
                    if let Some(ref tab_left_handle) = tab_left_window_handle {
                        let _ = tab_left_handle.update(cx, |_overlay, window, cx| {
                            window.refresh();
                            cx.notify();
                        });
                    }
                }
            }

            if let Some(cmd) = tab_right_cmd {
                let needs_refresh =
                    !matches!(cmd.action, win32::Win32WindowAction::RaiseTopmost);
                if let Err(err) = win32::apply_window_command(&cmd) {
                    warn!(error = %err, ?cmd.action, "failed to apply deferred right Tab scoreboard command");
                }
                if needs_refresh {
                    if let Some(ref tab_right_handle) = tab_right_window_handle {
                        let _ = tab_right_handle.update(cx, |_overlay, window, cx| {
                            window.refresh();
                            cx.notify();
                        });
                    }
                }
            }
        })
        .detach();
    });
}
