use crate::settings::{HotkeyBinding, Modifier, VirtualKey};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

const ICON_HOTKEY_IDS: [i32; 2] = [1, 3];
const TASKBAR_HOTKEY_IDS: [i32; 2] = [2, 4];

/// Whether a `WM_HOTKEY` identifier belongs to the taskbar hotkey.
pub fn is_taskbar_hotkey(id: i32) -> bool {
    TASKBAR_HOTKEY_IDS.contains(&id)
}

#[derive(Debug)]
pub enum HotkeyError {
    Conflict,
    #[allow(dead_code)]
    Other(windows::core::Error),
}

/// Maps modifier enums to Win32 HOT_KEY_MODIFIERS flags.
pub fn make_mods(binding: &HotkeyBinding) -> HOT_KEY_MODIFIERS {
    let mut mods = MOD_NOREPEAT;
    for m in &binding.modifiers {
        mods |= match m {
            Modifier::Ctrl => MOD_CONTROL,
            Modifier::Alt => MOD_ALT,
            Modifier::Shift => MOD_SHIFT,
            Modifier::Win => MOD_WIN,
        };
    }
    mods
}

/// Maps a VirtualKey to a Win32 virtual key code.
fn vk_code(key: &VirtualKey) -> u32 {
    match key {
        VirtualKey::Char(c) => {
            // For A-Z and 0-9, the virtual key code is the uppercase ASCII value
            c.to_ascii_uppercase() as u32
        }
        VirtualKey::F(n) => {
            // F1 = 0x70, F2 = 0x71, etc.
            0x6F + (*n as u32)
        }
    }
}

/// Registration of system-wide hotkeys, replaceable in tests.
pub trait HotkeyRegistry {
    fn register(&mut self, id: i32, binding: &HotkeyBinding) -> Result<(), HotkeyError>;
    fn unregister(&mut self, id: i32);
}

/// Hotkeys that are delivered to a window as `WM_HOTKEY`. Only usable on the window's own thread.
pub struct WindowHotkeys(pub HWND);

impl HotkeyRegistry for WindowHotkeys {
    fn register(&mut self, id: i32, binding: &HotkeyBinding) -> Result<(), HotkeyError> {
        // SAFETY: RegisterHotKey only associates the hotkey with this window. It fails if the
        // hotkey is already registered, by this or by another application.
        unsafe { RegisterHotKey(Some(self.0), id, make_mods(binding), vk_code(&binding.key)) }
            .map_err(|error| {
                // ERROR_HOTKEY_ALREADY_REGISTERED = 1409
                if error.code().0 as u32 == 0x80070581 {
                    HotkeyError::Conflict
                } else {
                    HotkeyError::Other(error)
                }
            })
    }

    fn unregister(&mut self, id: i32) {
        // SAFETY: Unregistering a hotkey associated with this window.
        let _ = unsafe { UnregisterHotKey(Some(self.0), id) };
    }
}

/// One configurable hotkey. It alternates between two identifiers, so that a new binding is
/// registered before the old one is given up.
pub struct HotkeySlot {
    ids: [i32; 2],
    active: Option<(i32, HotkeyBinding)>,
}

impl HotkeySlot {
    pub fn icons() -> Self {
        Self {
            ids: ICON_HOTKEY_IDS,
            active: None,
        }
    }

    pub fn taskbar() -> Self {
        Self {
            ids: TASKBAR_HOTKEY_IDS,
            active: None,
        }
    }

    /// The binding that currently works.
    pub fn active(&self) -> Option<&HotkeyBinding> {
        self.active.as_ref().map(|(_, binding)| binding)
    }

    /// Switches to `binding`, or to no hotkey. On failure the active binding keeps working.
    pub fn set(
        &mut self,
        registry: &mut impl HotkeyRegistry,
        binding: Option<&HotkeyBinding>,
    ) -> Result<(), HotkeyError> {
        if self.active() == binding {
            return Ok(());
        }
        let replacement = match binding {
            Some(binding) => {
                let in_use = self.active.as_ref().map(|(id, _)| *id);
                let id = if in_use == Some(self.ids[0]) {
                    self.ids[1]
                } else {
                    self.ids[0]
                };
                registry.register(id, binding)?;
                Some((id, binding.clone()))
            }
            None => None,
        };
        if let Some((id, _)) = std::mem::replace(&mut self.active, replacement) {
            registry.unregister(id);
        }
        Ok(())
    }
}
