// DIT Pro — Professional Card Offload Engine
// Core modules for the DIT Pro system

pub mod camera;
pub mod checkpoint;
pub mod cloud_sync;
#[cfg(feature = "desktop")]
pub mod commands;
pub mod config;
pub mod copy_engine;
pub mod db;
pub mod debug_bundle;
pub mod error;
pub mod error_log;
pub mod hash_engine;
pub mod io_scheduler;
pub mod mhl;
#[cfg(feature = "desktop")]
pub mod notify;
pub mod preset;
pub mod report;
#[cfg(any(feature = "desktop", feature = "nas"))]
pub mod rushes_log;
#[cfg(feature = "desktop")]
pub mod tray;
pub mod version;
pub mod volume;
pub mod workflow;

#[cfg(feature = "desktop")]
use std::collections::HashMap;
#[cfg(feature = "desktop")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "desktop")]
use std::sync::{Arc, Mutex};
#[cfg(feature = "desktop")]
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(feature = "desktop")]
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
#[cfg(feature = "desktop")]
use tauri::{Emitter, Manager};

#[cfg(feature = "desktop")]
use commands::AppState;
#[cfg(feature = "desktop")]
use io_scheduler::IoScheduler;

/// Monotonic millisecond timestamp for quit hold detection
#[cfg(feature = "desktop")]
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Timestamp of the first ⌘Q press in the current sequence
#[cfg(feature = "desktop")]
static QUIT_FIRST_MS: AtomicU64 = AtomicU64::new(0);
/// Timestamp of the most recent ⌘Q event (updated on every key repeat)
#[cfg(feature = "desktop")]
static QUIT_LAST_MS: AtomicU64 = AtomicU64::new(0);

/// Tauri command: get application version info
#[cfg(feature = "desktop")]
#[tauri::command]
fn get_app_version() -> version::VersionInfo {
    version::VersionInfo::current()
}

/// Tauri command: check for updates (GitHub → Gitee fallback)
#[cfg(feature = "desktop")]
#[tauri::command]
async fn check_for_update() -> Result<version::UpdateCheckResult, String> {
    version::check_for_update().await
}

#[cfg(feature = "desktop")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            // Always enable logging — Warn in release, Info in debug
            let log_level = if cfg!(debug_assertions) {
                log::LevelFilter::Info
            } else {
                log::LevelFilter::Warn
            };
            app.handle().plugin(
                tauri_plugin_log::Builder::default()
                    .level(log_level)
                    .build(),
            )?;

            // Initialize database
            let app_data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&app_data_dir)?;
            let db_path = app_data_dir.join("dit-pro.db");
            let conn = db::init_database(&db_path.to_string_lossy())?;
            log::info!("Database initialized at {:?}", db_path);

            // Load settings
            let settings = config::load_settings(&app_data_dir).unwrap_or_default();
            log::info!(
                "Settings loaded (offload defaults: src_verify={}, post_verify={})",
                settings.offload.source_verify,
                settings.offload.post_verify
            );

            // Initialize app state
            let state = AppState {
                db: Arc::new(Mutex::new(conn)),
                io_scheduler: Mutex::new(IoScheduler::new()),
                app_data_dir: app_data_dir.clone(),
                settings: Mutex::new(settings),
                active_workflows: Arc::new(Mutex::new(HashMap::new())),
            };
            app.manage(state);

            // Keep active transfers running when the user closes the window.
            if let Some(main_window) = app.get_webview_window("main") {
                let app_handle_close = app.handle().clone();
                main_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        if let Some(w) = app_handle_close.get_webview_window("main") {
                            // Some Linux desktops have no status notifier host.
                            // Keep the window available from the task switcher.
                            #[cfg(target_os = "linux")]
                            let _ = w.minimize();
                            #[cfg(not(target_os = "linux"))]
                            let _ = w.hide();
                        }
                    }
                });
            } else {
                log::warn!("Main window not found during setup");
            }

            // Initialize system tray
            if let Err(e) = tray::setup_tray(app.handle()) {
                log::warn!("Failed to setup system tray: {}", e);
            }

            // Custom application menu — platform-specific layout
            let quit_item =
                MenuItem::with_id(app, "app-quit", "Quit DIT Pro", true, Some("CmdOrCtrl+Q"))?;

            let edit_submenu = Submenu::with_items(
                app,
                "Edit",
                true,
                &[
                    &PredefinedMenuItem::undo(app, None)?,
                    &PredefinedMenuItem::redo(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::cut(app, None)?,
                    &PredefinedMenuItem::copy(app, None)?,
                    &PredefinedMenuItem::paste(app, None)?,
                    &PredefinedMenuItem::select_all(app, None)?,
                ],
            )?;

            let window_submenu = Submenu::with_items(
                app,
                "Window",
                true,
                &[
                    &PredefinedMenuItem::minimize(app, None)?,
                    &PredefinedMenuItem::close_window(app, None)?,
                ],
            )?;

            // macOS: "DIT Pro" app submenu with app-managed About, Hide, Show All, Quit
            #[cfg(target_os = "macos")]
            {
                let about_item =
                    MenuItem::with_id(app, "about", "About DIT Pro", true, None::<&str>)?;
                let app_submenu = Submenu::with_items(
                    app,
                    "DIT Pro",
                    true,
                    &[
                        &about_item,
                        &PredefinedMenuItem::separator(app)?,
                        &PredefinedMenuItem::hide(app, Some("Hide DIT Pro"))?,
                        &PredefinedMenuItem::hide_others(app, None)?,
                        &PredefinedMenuItem::show_all(app, None)?,
                        &PredefinedMenuItem::separator(app)?,
                        &quit_item,
                    ],
                )?;
                let menu = Menu::with_items(app, &[&app_submenu, &edit_submenu, &window_submenu])?;
                app.set_menu(menu)?;
            }

            // Windows: File menu with Quit, Help menu with About
            #[cfg(windows)]
            {
                let file_submenu = Submenu::with_items(app, "File", true, &[&quit_item])?;
                let about_item =
                    MenuItem::with_id(app, "about", "About DIT Pro", true, None::<&str>)?;
                let help_submenu = Submenu::with_items(app, "Help", true, &[&about_item])?;
                let menu = Menu::with_items(
                    app,
                    &[&file_submenu, &edit_submenu, &window_submenu, &help_submenu],
                )?;
                app.set_menu(menu)?;
            }

            // Linux/other: same as Windows layout
            #[cfg(not(any(target_os = "macos", windows)))]
            {
                let file_submenu = Submenu::with_items(app, "File", true, &[&quit_item])?;
                let menu = Menu::with_items(app, &[&file_submenu, &edit_submenu, &window_submenu])?;
                app.set_menu(menu)?;
            }

            // ⌘Q hold-to-quit: Rust-side detection using atomic timestamps.
            // - Hold ⌘Q for 1s (key repeat events stream in) → quit
            // - Tap ⌘Q once → show toast → tap again within 3s → quit
            // - Menu click "Quit" → same as tap (shows toast, click again to quit)
            app.on_menu_event(move |app_handle, event| match event.id().as_ref() {
                "about" => {
                    if let Some(w) = app_handle.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.unminimize();
                        let _ = w.set_focus();
                    }
                    app_handle.emit("show-about", ()).ok();
                }
                "app-quit" => {
                    let now = now_ms();
                    let first = QUIT_FIRST_MS.load(Ordering::Relaxed);
                    let last = QUIT_LAST_MS.load(Ordering::Relaxed);

                    if first == 0 || now.saturating_sub(last) > 500 {
                        // Gap > 500ms from last event → new press (not key repeat)
                        if first > 0 && now.saturating_sub(first) < 3000 {
                            // Toast is still showing — deliberate second press → quit
                            std::process::exit(0);
                        }
                        // First press — show toast
                        QUIT_FIRST_MS.store(now, Ordering::Relaxed);
                        QUIT_LAST_MS.store(now, Ordering::Relaxed);
                        if let Some(w) = app_handle.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                        app_handle.emit("quit-hint-show", ()).ok();

                        // Reset state after 3s if no further events
                        let handle = app_handle.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_secs(3));
                            let last = QUIT_LAST_MS.load(Ordering::Relaxed);
                            if now_ms().saturating_sub(last) > 500 {
                                QUIT_FIRST_MS.store(0, Ordering::Relaxed);
                                handle.emit("quit-hint-hide", ()).ok();
                            }
                        });
                    } else {
                        // Rapid event (< 500ms gap = key repeat from holding)
                        QUIT_LAST_MS.store(now, Ordering::Relaxed);
                        if now.saturating_sub(first) >= 1000 {
                            // Held for 1+ seconds → quit
                            std::process::exit(0);
                        }
                    }
                }
                _ => {}
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // App
            get_app_version,
            check_for_update,
            // Jobs
            commands::create_job,
            commands::get_job_progress,
            commands::list_jobs,
            commands::recover_job,
            // Volumes
            commands::list_volumes,
            commands::get_space_info,
            commands::reveal_in_finder,
            commands::benchmark_dest_speed,
            commands::preflight_check,
            commands::scan_source_size,
            // Hash
            commands::hash_file,
            // IO Scheduler
            commands::register_device,
            commands::get_scheduler_status,
            // MHL
            commands::create_mhl_generation,
            commands::verify_mhl_chain,
            commands::verify_mhl_path,
            // Conflict Detection
            commands::detect_conflicts,
            // Workflow
            commands::start_offload,
            commands::resume_offload,
            commands::rerun_offload,
            commands::get_job_config,
            commands::pause_offload,
            commands::resume_paused_offload,
            commands::terminate_offload,
            commands::batch_pause,
            commands::batch_terminate,
            commands::delete_job,
            commands::batch_delete,
            commands::clear_logs,
            // Settings
            commands::get_settings,
            commands::save_settings,
            commands::reset_settings,
            commands::test_cloud_connection,
            // Presets
            commands::list_presets,
            commands::create_preset,
            commands::update_preset,
            commands::delete_preset,
            commands::save_job_as_preset,
            // Reports
            commands::get_report_dates,
            commands::get_day_report,
            commands::get_job_report,
            commands::export_day_report,
            commands::export_job_report,
            // Rushes Log
            commands::get_rushes_log,
            commands::export_rushes_log,
            commands::copy_rushes_log_clipboard,
            // Notifications
            commands::send_test_email,
            commands::save_smtp_password,
            // Error Log & Diagnostics
            commands::get_error_log,
            commands::get_error_log_summary,
            commands::resolve_error_entry,
            commands::clear_error_log_entries,
            commands::export_debug_bundle,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            match &event {
                tauri::RunEvent::ExitRequested { api, .. } => {
                    // Prevent unexpected exit — show window so user can hold ⌘Q
                    api.prevent_exit();
                    if let Some(window) = app_handle.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => {
                    // macOS dock icon clicked — show/focus window
                    if let Some(window) = app_handle.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
                _ => {}
            }
        });
}
