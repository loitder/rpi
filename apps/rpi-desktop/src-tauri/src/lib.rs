//! Tauri v2 thin-client host for `rpi-desktop`.
//!
//! Strictly depends only on `rpi-client` (HTTP/Unix + daemon), `rpi-protocol`, and `rpi-config`
//! — never links `rpi-server`, `rpi-harness`, `rpi-agent`, or `rpi-ai`.

mod commands;
mod config_editor;
mod daemon;
mod error;
mod keychain;
mod state;

use state::DesktopState;
use tauri::{
    Manager, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

/// Boots the Tauri desktop application, registers IPC commands, system tray, and close-to-tray
/// lifecycle semantics.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let desktop_state =
        DesktopState::discover().expect("failed to discover $RPI_HOME or $HOME for rpi-desktop");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(desktop_state)
        .setup(|app| {
            let show_item = MenuItem::with_id(app, "show", "Show rpi", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit rpi", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .tooltip("rpi Desktop")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "quit" => quit_application(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            tray_builder.build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Closing the main window hides to the system tray so global SSE subscriptions
                // and native approval/completion notifications stay active.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::connect_active_profile,
            commands::connect_profile,
            commands::get_connection_snapshot,
            commands::list_profiles,
            commands::upsert_profile,
            commands::delete_profile,
            commands::get_daemon_status,
            commands::restart_local_daemon,
            commands::stop_local_daemon,
            commands::read_daemon_logs,
            commands::get_desktop_preferences,
            commands::update_desktop_preferences,
            commands::get_host_settings,
            commands::update_host_settings,
            commands::fetch_provider_models_cmd,
            commands::update_tray_summary,
            commands::focus_main_window,
            commands::subscribe_global_events,
            commands::server_info,
            commands::public_config,
            commands::list_models,
            commands::list_sessions,
            commands::create_session,
            commands::get_session,
            commands::update_session,
            commands::open_session,
            commands::close_session,
            commands::delete_session,
            commands::fork_session,
            commands::session_resources,
            commands::expand_skill,
            commands::get_session_permissions,
            commands::update_session_permissions,
            commands::revoke_session_grant,
            commands::clear_session_grants,
            commands::list_items,
            commands::get_session_context,
            commands::read_artifact_lines,
            commands::prune_session,
            commands::compact_session,
            commands::session_tree,
            commands::session_node,
            commands::checkout_session,
            commands::list_runs,
            commands::start_run,
            commands::list_steps,
            commands::enqueue_input,
            commands::clear_inputs,
            commands::cancel_run,
            commands::list_approvals,
            commands::reply_approval,
        ])
        .run(tauri::generate_context!())
        .expect("error while running rpi-desktop application");
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn quit_application(app: &tauri::AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<DesktopState>();
        state.abort_event_stream().await;
        // Never kill the local daemon by default; only attempt graceful stop (zero active runs)
        // when the user explicitly opted into `stopIdleDaemonOnExit`.
        let stop_idle = state.prefs.read().await.stop_idle_daemon_on_exit;
        if stop_idle {
            let _ = daemon::stop_local_daemon(&state.home, false).await;
        }
        handle.exit(0);
    });
}
