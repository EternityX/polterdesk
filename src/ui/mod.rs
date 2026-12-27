pub mod hotkey_input;
pub mod icons;
pub mod layouts_tab;
pub mod settings_window;
pub mod theme;

use crate::app_state::{AppEvent, SharedState};
use crate::settings::{CloseBehavior, MinimizeBehavior, Settings};
use gpui::*;
use settings_window::SettingsView;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

pub struct SettingsWindow {
    pub handle: AnyWindowHandle,
    pub view: Entity<SettingsView>,
}

/// Helper to extract the HWND from a GPUI Window and call a closure with it.
fn with_hwnd(window: &Window, f: impl FnOnce(windows::Win32::Foundation::HWND)) {
    if let Ok(rwh) = raw_window_handle::HasWindowHandle::window_handle(window) {
        if let raw_window_handle::RawWindowHandle::Win32(handle) = rwh.as_raw() {
            f(windows::Win32::Foundation::HWND(handle.hwnd.get() as *mut _));
        }
    }
}

/// Opens the settings window.
/// Returns both the window handle and settings entity for re-showing and event updates.
pub fn open_settings(
    cx: &mut App,
    settings: Settings,
    event_tx: mpsc::Sender<AppEvent>,
    state: SharedState,
) -> Option<SettingsWindow> {
    let close_state = state.clone();
    let close_tx = event_tx.clone();
    let bounds = Bounds::centered(None, size(px(680.0), px(560.0)), cx);
    let view_slot = Rc::new(RefCell::new(None));
    let opened_view = view_slot.clone();
    let window_handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Polterdesk".into()),
                    ..Default::default()
                }),
                is_resizable: false,
                ..Default::default()
            },
            |window, cx| {
                // Remove maximize button
                with_hwnd(window, |hwnd| {
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetWindowLongW, SetWindowLongW, GWL_STYLE, WS_MAXIMIZEBOX,
                    };
                    // SAFETY: Getting and setting window style on our own valid HWND.
                    unsafe {
                        let style = GetWindowLongW(hwnd, GWL_STYLE);
                        SetWindowLongW(hwnd, GWL_STYLE, style & !(WS_MAXIMIZEBOX.0 as i32));
                    }
                });

                // Intercept close: behavior depends on settings
                window.on_window_should_close(cx, move |window, _cx| {
                    let behavior = close_state.lock().unwrap().settings.close_behavior;
                    match behavior {
                        CloseBehavior::Tray => {
                            with_hwnd(window, |hwnd| {
                                // SAFETY: Hiding the window to tray on close button click.
                                unsafe {
                                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                                        hwnd,
                                        windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                                    );
                                }
                            });
                            false // Prevent GPUI from destroying the window
                        }
                        CloseBehavior::Exit => {
                            let _ = close_tx.send(AppEvent::ExitRequested);
                            false // Let the exit handler do cleanup
                        }
                    }
                });

                let view = cx.new(|cx| SettingsView::new(settings, event_tx, state, window, cx));
                opened_view.replace(Some(view.clone()));
                cx.new(|cx| gpui_component::Root::new(view.clone(), window, cx))
            },
        )
        .ok();

    let view = view_slot.borrow_mut().take();
    match (window_handle, view) {
        (Some(handle), Some(view)) => Some(SettingsWindow {
            handle: handle.into(),
            view,
        }),
        _ => None,
    }
}

/// Checks if the window is minimized. Depending on settings, either leaves it
/// minimized to taskbar or hides it to tray.
/// Called from the polling loop in main.rs.
pub fn check_minimize_behavior(handle: AnyWindowHandle, state: &SharedState, cx: &mut App) {
    let behavior = state.lock().unwrap().settings.minimize_behavior;
    if behavior == MinimizeBehavior::Taskbar {
        return; // Let Windows handle normal minimize to taskbar
    }

    handle
        .update(cx, |_, window, _cx| {
            with_hwnd(window, |hwnd| {
                // SAFETY: IsIconic is a read-only query.
                let is_minimized =
                    unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd) }.as_bool();
                if is_minimized {
                    // SAFETY: SW_HIDE hides the window; SW_RESTORE is needed first
                    // to clear the minimized state so re-show works correctly later.
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                            hwnd,
                            windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                        );
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                            hwnd,
                            windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                        );
                    }
                }
            });
        })
        .ok();
}

/// Hides the settings window to tray.
pub fn hide_window(handle: AnyWindowHandle, cx: &mut App) {
    handle
        .update(cx, |_, window, _cx| {
            with_hwnd(window, |hwnd| {
                // SAFETY: Hiding the window to tray.
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        hwnd,
                        windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                    );
                }
            });
        })
        .ok();
}

/// Re-shows a previously hidden settings window.
pub fn show_window(handle: AnyWindowHandle, cx: &mut App) {
    handle
        .update(cx, |_, window, _cx| {
            with_hwnd(window, |hwnd| {
                // SAFETY: Re-showing a previously hidden window and bringing to foreground.
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        hwnd,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                    );
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
                }
            });
        })
        .ok();
}
