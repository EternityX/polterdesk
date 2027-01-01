use crate::app_state::{AppEvent, SharedState};
use crate::layout::service::{LayoutCommand, LayoutEvent};
use crate::settings::{
    CloseBehavior, HotkeyBinding, MinimizeBehavior, Modifier, Settings, VirtualKey,
};
use crate::ui::layouts_tab::LayoutsTab;
use crate::ui::theme::HideIconsTheme;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::link::Link;
use gpui_component::radio::RadioGroup;
use gpui_component::scroll::ScrollableElement;
use gpui_component::tab::{Tab, TabBar};
use std::sync::mpsc;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Icons,
    Taskbar,
    System,
    Layouts,
    About,
}

const TAB_ORDER: [SettingsTab; 5] = [
    SettingsTab::Icons,
    SettingsTab::Taskbar,
    SettingsTab::System,
    SettingsTab::Layouts,
    SettingsTab::About,
];

pub struct SettingsView {
    /// What is on screen. A copy: changes go through `change_settings`.
    pub(crate) settings: Settings,
    pub hotkey_conflict: bool,
    pub taskbar_hotkey_conflict: bool,
    pub capturing_hotkey: bool,
    pub capturing_taskbar_hotkey: bool,
    hotkey_focus: FocusHandle,
    taskbar_hotkey_focus: FocusHandle,
    active_tab: SettingsTab,
    pub(crate) layouts: LayoutsTab,
    state: SharedState,
    #[allow(dead_code)]
    event_tx: mpsc::Sender<AppEvent>,
}

impl SettingsView {
    pub fn new(
        settings: Settings,
        event_tx: mpsc::Sender<AppEvent>,
        state: SharedState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            settings,
            hotkey_conflict: false,
            taskbar_hotkey_conflict: false,
            capturing_hotkey: false,
            capturing_taskbar_hotkey: false,
            hotkey_focus: cx.focus_handle(),
            taskbar_hotkey_focus: cx.focus_handle(),
            active_tab: SettingsTab::Icons,
            layouts: LayoutsTab::new(window, cx),
            state,
            event_tx,
        }
    }

    fn format_hotkey(binding: &HotkeyBinding) -> String {
        let mut parts: Vec<String> = Vec::new();
        for m in &binding.modifiers {
            parts.push(
                match m {
                    Modifier::Ctrl => "Ctrl",
                    Modifier::Alt => "Alt",
                    Modifier::Shift => "Shift",
                    Modifier::Win => "Win",
                }
                .to_string(),
            );
        }
        match &binding.key {
            VirtualKey::Char(c) => parts.push(c.to_uppercase().to_string()),
            VirtualKey::F(n) => parts.push(format!("F{n}")),
        }
        parts.join(" + ")
    }

    /// Try to parse a GPUI Keystroke into our HotkeyBinding.
    /// Returns None if only modifiers were pressed (no primary key).
    fn parse_keystroke(keystroke: &Keystroke) -> Option<HotkeyBinding> {
        let key_str = keystroke.key.as_str();

        // Skip if only modifier keys were pressed
        if matches!(key_str, "control" | "alt" | "shift" | "platform" | "fn") {
            return None;
        }

        let mut modifiers = Vec::new();
        if keystroke.modifiers.control {
            modifiers.push(Modifier::Ctrl);
        }
        if keystroke.modifiers.alt {
            modifiers.push(Modifier::Alt);
        }
        if keystroke.modifiers.shift {
            modifiers.push(Modifier::Shift);
        }
        if keystroke.modifiers.platform {
            modifiers.push(Modifier::Win);
        }

        // Must have at least one modifier for a valid hotkey
        if modifiers.is_empty() {
            return None;
        }

        // Parse the primary key
        let key = if key_str.len() == 1 {
            let c = key_str.chars().next().unwrap();
            if c.is_ascii_alphanumeric() {
                VirtualKey::Char(c.to_ascii_uppercase())
            } else {
                return None;
            }
        } else {
            let number = key_str.strip_prefix('f')?.parse::<u8>().ok()?;
            if !(1..=24).contains(&number) {
                return None;
            }
            VirtualKey::F(number)
        };

        let binding = HotkeyBinding { modifiers, key };
        if binding.is_valid() {
            Some(binding)
        } else {
            None
        }
    }

    /// Changes settings in the shared state, saves them, updates startup, and re-registers hotkeys
    /// on the WinAPI thread.
    pub(crate) fn change_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let started_with_windows = self.settings.start_with_windows;
        self.settings = crate::app_state::change_settings(&self.state, change);
        if self.settings.start_with_windows != started_with_windows {
            crate::startup::set_startup(self.settings.start_with_windows);
        }
        let winapi_hwnd = self.state.lock().unwrap().winapi_hwnd;

        // Re-register hotkeys on the WinAPI thread
        if let Some(raw_hwnd) = winapi_hwnd {
            let hwnd = windows::Win32::Foundation::HWND(raw_hwnd as *mut _);
            // SAFETY: Posting a custom message to the WinAPI thread to re-register hotkeys.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(hwnd),
                    crate::winapi_thread::WM_REREGISTER_HOTKEY,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        }
    }

    /// Shows settings that were changed elsewhere, such as from the tray.
    pub fn reload_settings(&mut self, cx: &mut Context<Self>) {
        self.settings = self.state.lock().unwrap().settings.clone();
        cx.notify();
    }

    /// Explains why a hotkey was not accepted, on the tab where it is set.
    pub fn show_hotkey_conflict(&mut self, taskbar: bool, cx: &mut Context<Self>) {
        if taskbar {
            self.taskbar_hotkey_conflict = true;
            self.active_tab = SettingsTab::Taskbar;
        } else {
            self.hotkey_conflict = true;
            self.active_tab = SettingsTab::Icons;
        }
        self.reload_settings(cx);
    }

    pub fn handle_layout_event(&mut self, event: LayoutEvent, cx: &mut Context<Self>) {
        if let Some(dismissal) = self.layouts.apply_event(event) {
            cx.spawn(async move |view, cx| {
                Timer::after(dismissal.delay()).await;
                let _ = view.update(cx, |view, cx| {
                    if view.layouts.model.dismiss_status(dismissal.revision()) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn send_layout_command(&mut self, command: LayoutCommand) {
        let sender = self.state.lock().unwrap().layout_tx.clone();
        match sender {
            Some(sender) => match sender.send(command.clone()) {
                Ok(()) => self.layouts.model.mark_command_sent(&command),
                Err(_) => self
                    .layouts
                    .model
                    .set_local_error("Layouts stopped working. Restart Polterdesk to fix it."),
            },
            None => self
                .layouts
                .model
                .set_local_error("Layouts couldn't start. Restart Polterdesk to try again."),
        }
    }

    /// Renders a toggle switch with a label.
    pub(crate) fn render_toggle(
        id: &str,
        enabled: bool,
        label: &str,
        on_click: impl Fn(&mut Self, &MouseDownEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let bg = if enabled {
            HideIconsTheme::primary()
        } else {
            HideIconsTheme::border()
        };
        let offset = if enabled { px(18.0) } else { px(2.0) };

        div()
            .id(SharedString::from(id.to_string()))
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(on_click))
            .child(
                div()
                    .w(px(36.0))
                    .h(px(20.0))
                    .rounded(px(10.0))
                    .bg(bg)
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .ml(offset)
                            .size(px(16.0))
                            .rounded(px(8.0))
                            .bg(gpui::rgb(0xffffff)),
                    ),
            )
            .child(SharedString::from(label.to_string()))
    }

    fn render_icons_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let hotkey_text = if self.capturing_hotkey {
            "Press a key combination... (Esc to clear)".to_string()
        } else if let Some(ref binding) = self.settings.hotkey {
            Self::format_hotkey(binding)
        } else {
            "Click to set hotkey".to_string()
        };

        let conflict_warning = if self.hotkey_conflict {
            Some(
                div()
                    .text_color(HideIconsTheme::primary())
                    .text_sm()
                    .child("That hotkey is already in use. Choose another one."),
            )
        } else {
            None
        };

        let hotkey_border = if self.capturing_hotkey {
            HideIconsTheme::primary()
        } else {
            HideIconsTheme::border()
        };

        div()
            .flex()
            .flex_col()
            .gap_4()
            // Hotkey section
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_color(HideIconsTheme::text_secondary())
                            .text_sm()
                            .child("Hotkey"),
                    )
                    .child(
                        div()
                            .id("hotkey-capture")
                            .track_focus(&self.hotkey_focus)
                            .px_3()
                            .py_2()
                            .rounded_sm()
                            .border_1()
                            .border_color(hotkey_border)
                            .bg(HideIconsTheme::surface())
                            .cursor_pointer()
                            .child(hotkey_text)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, _cx| {
                                    this.capturing_hotkey = true;
                                    this.hotkey_conflict = false;
                                    window.focus(&this.hotkey_focus);
                                }),
                            )
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                                if !this.capturing_hotkey {
                                    return;
                                }
                                if event.keystroke.key.as_str() == "escape" {
                                    this.capturing_hotkey = false;
                                    this.change_settings(|settings| settings.hotkey = None);
                                    cx.notify();
                                    return;
                                }
                                if let Some(binding) =
                                    SettingsView::parse_keystroke(&event.keystroke)
                                {
                                    this.capturing_hotkey = false;
                                    this.change_settings(|settings| {
                                        settings.hotkey = Some(binding);
                                    });
                                    cx.notify();
                                }
                            })),
                    )
                    .children(conflict_warning),
            )
    }

    fn render_taskbar_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let hide_taskbar = self.settings.hide_taskbar_with_icons;

        let mut section = div().flex().flex_col().gap_4();

        section = section.child(Self::render_toggle(
            "taskbar-toggle",
            hide_taskbar,
            "Double-click hides taskbar",
            |this, _, _, _| {
                this.change_settings(|settings| {
                    settings.hide_taskbar_with_icons = !settings.hide_taskbar_with_icons;
                });
            },
            cx,
        ));

        // Taskbar toggle hotkey input
        let tb_hotkey_text = if self.capturing_taskbar_hotkey {
            "Press a key combination... (Esc to clear)".to_string()
        } else if let Some(ref binding) = self.settings.taskbar_hotkey {
            Self::format_hotkey(binding)
        } else {
            "Click to set taskbar hotkey".to_string()
        };

        let tb_hotkey_border = if self.capturing_taskbar_hotkey {
            HideIconsTheme::primary()
        } else {
            HideIconsTheme::border()
        };

        let tb_conflict = if self.taskbar_hotkey_conflict {
            Some(
                div()
                    .text_color(HideIconsTheme::primary())
                    .text_sm()
                    .child("That hotkey is already in use. Choose another one."),
            )
        } else {
            None
        };

        section = section.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_color(HideIconsTheme::text_secondary())
                        .text_sm()
                        .child("Taskbar toggle hotkey"),
                )
                .child(
                    div()
                        .id("taskbar-hotkey-capture")
                        .track_focus(&self.taskbar_hotkey_focus)
                        .px_3()
                        .py_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(tb_hotkey_border)
                        .bg(HideIconsTheme::surface())
                        .cursor_pointer()
                        .child(tb_hotkey_text)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, _cx| {
                                this.capturing_taskbar_hotkey = true;
                                this.taskbar_hotkey_conflict = false;
                                window.focus(&this.taskbar_hotkey_focus);
                            }),
                        )
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                            if !this.capturing_taskbar_hotkey {
                                return;
                            }
                            if event.keystroke.key.as_str() == "escape" {
                                this.capturing_taskbar_hotkey = false;
                                this.change_settings(|settings| settings.taskbar_hotkey = None);
                                cx.notify();
                                return;
                            }
                            if let Some(binding) = SettingsView::parse_keystroke(&event.keystroke) {
                                this.capturing_taskbar_hotkey = false;
                                // Validate: must differ from icon hotkey
                                if this.settings.hotkey.as_ref() == Some(&binding) {
                                    this.taskbar_hotkey_conflict = true;
                                    cx.notify();
                                    return;
                                }
                                this.change_settings(|settings| {
                                    settings.taskbar_hotkey = Some(binding);
                                });
                                cx.notify();
                            }
                        })),
                )
                .children(tb_conflict),
        );

        section
    }

    fn render_system_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let minimize_ix = match self.settings.minimize_behavior {
            MinimizeBehavior::Taskbar => 0,
            MinimizeBehavior::Tray => 1,
        };

        let close_ix = match self.settings.close_behavior {
            CloseBehavior::Exit => 0,
            CloseBehavior::Tray => 1,
        };

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(Self::render_toggle(
                "startup-toggle",
                self.settings.start_with_windows,
                "Start with Windows",
                |this, _, _, _| {
                    this.change_settings(|settings| {
                        settings.start_with_windows = !settings.start_with_windows;
                    });
                },
                cx,
            ))
            .child(Self::render_toggle(
                "minimized-toggle",
                self.settings.start_minimized,
                "Start minimized to tray",
                |this, _, _, _| {
                    this.change_settings(|settings| {
                        settings.start_minimized = !settings.start_minimized;
                    });
                },
                cx,
            ))
            // Minimize behavior
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_color(HideIconsTheme::text_secondary())
                            .text_sm()
                            .child("When minimizing the window"),
                    )
                    .child(
                        RadioGroup::vertical("minimize-behavior")
                            .selected_index(Some(minimize_ix))
                            .on_click(cx.listener(|this, ix: &usize, _window, _cx| {
                                let behavior = match ix {
                                    0 => MinimizeBehavior::Taskbar,
                                    _ => MinimizeBehavior::Tray,
                                };
                                this.change_settings(|settings| {
                                    settings.minimize_behavior = behavior
                                });
                            }))
                            .child("Minimize to taskbar")
                            .child("Minimize to tray"),
                    ),
            )
            // Close behavior
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_color(HideIconsTheme::text_secondary())
                            .text_sm()
                            .child("When closing the window"),
                    )
                    .child(
                        RadioGroup::vertical("close-behavior")
                            .selected_index(Some(close_ix))
                            .on_click(cx.listener(|this, ix: &usize, _window, _cx| {
                                let behavior = match ix {
                                    0 => CloseBehavior::Exit,
                                    _ => CloseBehavior::Tray,
                                };
                                this.change_settings(|settings| settings.close_behavior = behavior);
                            }))
                            .child("Exit Polterdesk")
                            .child("Minimize to tray"),
                    ),
            )
    }
    fn render_about_tab(&mut self, _cx: &mut Context<Self>) -> Div {
        let logo_image = Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            include_bytes!("../../assets/logo.png").to_vec(),
        ));

        let mut content = div().flex().flex_col().gap_4();

        // Polterdesk section
        {
            let header = div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    img(ImageSource::from(logo_image))
                        .size(px(48.0))
                        .rounded_sm(),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::BOLD)
                                .child("Polterdesk"),
                        )
                        .child(
                            div()
                                .text_color(HideIconsTheme::text_secondary())
                                .text_sm()
                                .child(
                                    "Toggle desktop icon visibility via hotkey or double-click.",
                                ),
                        ),
                );

            let links = div()
                .flex()
                .gap_3()
                .text_sm()
                .child(
                    Link::new("website-link")
                        .href("https://polterdesk.com")
                        .child("Website"),
                )
                .child(
                    Link::new("github-link")
                        .href("https://github.com/EternityX/polterdesk")
                        .child("GitHub"),
                );

            content = content.child(div().flex().flex_col().gap_2().child(header).child(links));
        }

        // Separator
        content = content.child(div().h(px(1.0)).bg(HideIconsTheme::border()));

        // Licenses section
        content = content.child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_color(HideIconsTheme::text_secondary())
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Open Source Licenses"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child("GPUI — Zed Industries")
                                .child(
                                    Link::new("gpui-license")
                                        .href("https://github.com/zed-industries/zed/blob/main/LICENSE-APACHE")
                                        .text_xs()
                                        .child("Apache License 2.0"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child("gpui-component — Longbridge")
                                .child(
                                    Link::new("gpui-component-license")
                                        .href("https://github.com/longbridge/gpui-component/blob/main/LICENSE-APACHE")
                                        .text_xs()
                                        .child("Apache License 2.0"),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_color(HideIconsTheme::text_secondary())
                        .text_xs()
                        .child("\u{00a9} 2027 Jeramie (EternityX) \u{2014} MIT License"),
                ),
        );

        content
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_ix = TAB_ORDER
            .iter()
            .position(|t| *t == self.active_tab)
            .unwrap_or(0);

        let tab_content = match self.active_tab {
            SettingsTab::Icons => self.render_icons_tab(cx).into_any_element(),
            SettingsTab::Taskbar => self.render_taskbar_tab(cx).into_any_element(),
            SettingsTab::System => self.render_system_tab(cx).into_any_element(),
            SettingsTab::Layouts => self.layouts.render(
                self.settings.experimental_dpi_restore,
                self.settings.restore_maximized_windows,
                cx,
            ),
            SettingsTab::About => self.render_about_tab(cx).into_any_element(),
        };
        let settings_content = div().id("settings-content").flex_1().min_h(px(0.0)).p_4();
        let settings_content = if self.active_tab == SettingsTab::Layouts {
            settings_content
                // Keeps the list clear of the version number.
                .pb_8()
                .overflow_hidden()
                .child(tab_content)
                .into_any_element()
        } else {
            settings_content
                .overflow_y_scrollbar()
                .child(tab_content)
                .into_any_element()
        };

        div()
            .size_full()
            .relative()
            .bg(HideIconsTheme::background())
            .text_color(HideIconsTheme::text_primary())
            .flex()
            .flex_col()
            // Tab bar
            .child(
                div().px_4().pt_3().child(
                    TabBar::new("settings-tabs")
                        .w_full()
                        .segmented()
                        .selected_index(active_ix)
                        .on_click(cx.listener(|this, ix: &usize, _window, cx| {
                            if let Some(tab) = TAB_ORDER.get(*ix) {
                                this.active_tab = *tab;
                                cx.notify();
                            }
                        }))
                        .child(Tab::new().flex_1().label("Icons"))
                        .child(Tab::new().flex_1().label("Taskbar"))
                        .child(Tab::new().flex_1().label("System"))
                        .child(Tab::new().flex_1().label("Layouts"))
                        .child(Tab::new().flex_1().label("About")),
                ),
            )
            // Tip, on every tab except Layouts, which needs the room. It sits below the tabs so that
            // they stay put when switching.
            .when(self.active_tab != SettingsTab::Layouts, |view| {
                let tip = if self.settings.hide_taskbar_with_icons {
                    "Double-click on your desktop to toggle visibility of icons and taskbar."
                } else {
                    "Double-click on your desktop to toggle visibility of icons."
                };
                view.child(
                    div()
                        .mx_4()
                        .mt_4()
                        .px_3()
                        .py_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(HideIconsTheme::border())
                        .bg(HideIconsTheme::surface())
                        .text_color(HideIconsTheme::primary())
                        .text_sm()
                        .child(tip),
                )
            })
            // Scrollable content area
            .child(settings_content)
            // Version number (absolute bottom-right)
            .child(
                div()
                    .absolute()
                    .bottom_2()
                    .right_4()
                    .text_color(HideIconsTheme::text_secondary())
                    .text_xs()
                    .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
            )
    }
}
