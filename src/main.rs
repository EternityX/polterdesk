#![windows_subsystem = "windows"]

mod app_state;
mod boot;
mod desktop;
mod settings;
mod startup;
mod ui;
mod winapi_thread;

use app_state::{AppEvent, AppState};
use polterdesk::{files, layout};
use settings::Settings;
use std::sync::mpsc;
use windows::core::w;
use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
use windows::Win32::System::Threading::CreateMutexW;

fn main() {
    // SAFETY: CreateMutexW with no security attributes and a fixed name is safe.
    // We keep `_mutex` alive for the process lifetime to hold the lock.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Polterdesk_SingleInstance")) };
    if unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    // When launched at boot via the Run registry key, Explorer may not be fully initialized yet.
    wait_for_shell();

    let (mut settings, settings_path) = load_settings();

    // Read the actual desktop-icon and taskbar state now, so the app's
    // world-model matches the OS instead of assuming icons-visible / taskbar-normal.
    // This is what prevents stuck states — e.g. icons left hidden by a previous crash
    // (SW_HIDE survives our process), or a taskbar whose auto-hide was reset externally.
    // It reads state only; it never changes icon or taskbar visibility.
    // See app_state::resolve_initial_state.
    let (initial, listview_hwnd) = app_state::detect_initial_state(&mut settings);

    // Channel for WinAPI thread -> GPUI thread communication
    let (gpui_tx, gpui_rx) = mpsc::channel::<AppEvent>();

    let layout_service =
        layout::LayoutProfileStore::default_user_path_or_error().and_then(|store_path| {
            let layout_events = gpui_tx.clone();
            layout::service::spawn_windows_layout_worker(
                store_path,
                settings.experimental_dpi_restore,
                settings.restore_maximized_windows,
                move |event| {
                    let _ = layout_events.send(AppEvent::from(event));
                },
            )
        });
    let mut layout_service = match layout_service {
        Ok(service) => Some(service),
        Err(error) => {
            eprintln!("Failed to start layout worker: {error}");
            None
        }
    };

    let state = AppState::new(settings.clone(), gpui_tx);
    {
        let mut guard = state.lock().unwrap();
        guard.settings_path = settings_path;
        if initial.clear_persisted_original {
            guard.save_settings();
        }
        guard.toggle_state = initial.toggle_state;
        guard.taskbar_hidden = initial.taskbar_hidden;
        guard.taskbar_original_state = initial.taskbar_original_state;
        guard.listview_hwnd = listview_hwnd;
        guard.layout_tx = layout_service
            .as_ref()
            .map(layout::service::LayoutServiceHandle::command_sender);
    }

    // Spawn the WinAPI background thread (hotkey, tray, mouse hook).
    // Done before the font wait so the tray icon appears promptly at boot.
    let mut winapi_handle = Some(winapi_thread::spawn(state.clone()));

    // At logon the Windows Font Cache Service may still be starting, which makes
    // gpui::Application::new() -> WindowsPlatform::new() fail in DirectWrite and show a
    // system-modal "Failed to launch" error box, then abort. Gate GPUI construction on
    // the font subsystem actually being ready. See boot::wait_for_font_subsystem.
    boot::wait_for_font_subsystem();

    // Start the GPUI application on the main thread
    let application = gpui::Application::new().with_assets(ui::icons::Icons);
    application.run(move |cx| {
        ui::theme::apply_theme(cx);

        // Open the settings window on startup
        let settings_window = {
            let guard = state.lock().unwrap();
            let s = guard.settings.clone();
            let tx = guard.gpui_tx.clone();
            let start_minimized = s.start_minimized;
            drop(guard);
            let settings_window = ui::open_settings(cx, s, tx, state.clone());
            // If "start minimized" is enabled, hide the window immediately
            if start_minimized {
                if let Some(settings_window) = settings_window.as_ref() {
                    ui::hide_window(settings_window.handle, cx);
                }
            }
            settings_window
        };

        // Poll the event channel on a 50ms interval
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;

                // Check if the window was minimized - behavior depends on settings
                if let Some(settings_window) = settings_window.as_ref() {
                    let _ = cx.update(|cx| {
                        ui::check_minimize_behavior(settings_window.handle, &state, cx);
                    });
                }

                // Drain all pending events
                while let Ok(event) = gpui_rx.try_recv() {
                    match event {
                        AppEvent::SettingsWindowRequested => {
                            // Re-show the existing window instead of opening a new one
                            if let Some(settings_window) = settings_window.as_ref() {
                                let _ = cx.update(|cx| {
                                    ui::show_window(settings_window.handle, cx);
                                });
                            }
                        }
                        AppEvent::ExitRequested => {
                            if let Some(handle) = winapi_handle.take() {
                                if let Err(error) = handle.shutdown_and_join() {
                                    eprintln!("Failed to stop WinAPI background thread: {error}");
                                }
                            }
                            // Restore icons and taskbar before quitting
                            {
                                let mut guard = state.lock().unwrap();
                                if guard.toggle_state == app_state::ToggleState::Hidden {
                                    if let Some(raw_hwnd) = guard.listview_hwnd {
                                        let listview =
                                            windows::Win32::Foundation::HWND(raw_hwnd as *mut _);
                                        desktop::toggle::show_icons(listview);
                                        if let Some(ref snapshot) = guard.snapshot {
                                            desktop::positions::restore_snapshot(
                                                listview, snapshot,
                                            );
                                        }
                                        guard.toggle_state = app_state::ToggleState::Visible;
                                        guard.snapshot = None;
                                    }
                                }
                                app_state::restore_taskbar_for_exit(&mut guard);
                            }
                            if let Some(service) = layout_service.take() {
                                if let Err(error) = service.shutdown_and_join() {
                                    eprintln!("Failed to stop layout worker: {error}");
                                }
                            }
                            let _ = cx.update(|cx| {
                                cx.quit();
                            });
                            return Ok::<_, anyhow::Error>(());
                        }
                        AppEvent::SettingsChanged => {
                            if let Some(settings_window) = settings_window.as_ref() {
                                let view = settings_window.view.clone();
                                let _ = cx.update(|cx| {
                                    view.update(cx, |view, cx| view.reload_settings(cx));
                                });
                            }
                        }
                        AppEvent::HotkeyConflict(_binding) => {
                            if let Some(settings_window) = settings_window.as_ref() {
                                let _ = cx.update(|cx| {
                                    ui::show_window(settings_window.handle, cx);
                                });
                            }
                        }
                        AppEvent::TaskbarHotkeyConflict(_binding) => {
                            if let Some(settings_window) = settings_window.as_ref() {
                                let _ = cx.update(|cx| {
                                    ui::show_window(settings_window.handle, cx);
                                });
                            }
                        }
                        AppEvent::NativeToggleDetected
                        | AppEvent::ToggleTriggered
                        | AppEvent::TaskbarToggleTriggered => {}
                        AppEvent::Layout(event) => {
                            if let Some(settings_window) = settings_window.as_ref() {
                                let view = settings_window.view.clone();
                                let _ = cx.update(|cx| {
                                    view.update(cx, |view, cx| {
                                        view.handle_layout_event(event, cx);
                                    });
                                });
                            }
                        }
                    }
                }
            }
        })
        .detach();
    });
}

/// Loads the settings together with the path to save them to. If the file exists but cannot be
/// opened, this session runs on defaults and saves nothing, so that the file survives.
fn load_settings() -> (Settings, Option<std::path::PathBuf>) {
    let Some(path) = Settings::default_path() else {
        return (Settings::default(), None);
    };
    match Settings::load_from(&path) {
        Ok(settings) => (settings, Some(path)),
        Err(error) => {
            eprintln!("Settings are unavailable: {error}");
            (Settings::default(), None)
        }
    }
}

/// Blocks until the Explorer shell is ready (Shell_TrayWnd exists), up to 30 seconds.
fn wait_for_shell() {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

    let class = windows::core::HSTRING::from("Shell_TrayWnd");
    for _ in 0..60 {
        // SAFETY: FindWindowW is a read-only query for a top-level window by class name.
        if unsafe { FindWindowW(&class, None) }.is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
