use polterdesk::settings::{HotkeyBinding, Modifier, VirtualKey};
use polterdesk::winapi_thread::hotkey::{
    is_taskbar_hotkey, HotkeyError, HotkeyRegistry, HotkeySlot,
};

/// Stands in for Windows, where each binding can be registered only once.
#[derive(Default)]
struct FakeRegistry {
    registered: Vec<(i32, HotkeyBinding)>,
    taken: Vec<HotkeyBinding>,
}

impl HotkeyRegistry for FakeRegistry {
    fn register(&mut self, id: i32, binding: &HotkeyBinding) -> Result<(), HotkeyError> {
        assert!(self.registered.iter().all(|(used, _)| *used != id));
        if self.taken.contains(binding) || self.bindings().contains(&binding) {
            return Err(HotkeyError::Conflict);
        }
        self.registered.push((id, binding.clone()));
        Ok(())
    }

    fn unregister(&mut self, id: i32) {
        self.registered.retain(|(used, _)| *used != id);
    }
}

impl FakeRegistry {
    fn bindings(&self) -> Vec<&HotkeyBinding> {
        self.registered.iter().map(|(_, binding)| binding).collect()
    }
}

fn binding(key: char) -> HotkeyBinding {
    HotkeyBinding {
        modifiers: vec![Modifier::Ctrl, Modifier::Alt],
        key: VirtualKey::Char(key),
    }
}

#[test]
fn unavailable_hotkey_leaves_the_working_one_registered() {
    let mut registry = FakeRegistry {
        taken: vec![binding('X')],
        ..Default::default()
    };
    let mut slot = HotkeySlot::icons();
    slot.set(&mut registry, Some(&binding('A'))).unwrap();

    assert!(slot.set(&mut registry, Some(&binding('X'))).is_err());

    assert_eq!(slot.active(), Some(&binding('A')));
    assert_eq!(registry.bindings(), [&binding('A')]);
}

#[test]
fn replaced_and_cleared_hotkeys_are_released() {
    let mut registry = FakeRegistry::default();
    let mut slot = HotkeySlot::icons();

    for key in ['A', 'B', 'B', 'C', 'A'] {
        slot.set(&mut registry, Some(&binding(key))).unwrap();
        assert_eq!(registry.bindings(), [&binding(key)]);
    }
    slot.set(&mut registry, None).unwrap();

    assert_eq!(slot.active(), None);
    assert!(registry.registered.is_empty());
}

#[test]
fn icon_and_taskbar_hotkeys_are_told_apart_after_any_number_of_changes() {
    let mut registry = FakeRegistry::default();
    let mut icons = HotkeySlot::icons();
    let mut taskbar = HotkeySlot::taskbar();

    for (icon_key, taskbar_key) in [('A', 'B'), ('C', 'D'), ('E', 'F')] {
        icons.set(&mut registry, Some(&binding(icon_key))).unwrap();
        taskbar
            .set(&mut registry, Some(&binding(taskbar_key)))
            .unwrap();
        for (id, registered) in &registry.registered {
            assert_eq!(is_taskbar_hotkey(*id), *registered == binding(taskbar_key));
        }
    }
}
