use polterdesk::desktop::{finder, toggle};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

const LVM_GETITEMCOUNT: u32 = 0x1004;
const LVM_GETITEMPOSITION: u32 = 0x1010;

fn icon_positions(listview: HWND) -> Vec<[i32; 2]> {
    // SAFETY: Read-only messages. The listview writes each position to memory that is allocated
    // in its own process and freed after the last message was answered.
    unsafe {
        let process = OpenProcess(
            PROCESS_VM_OPERATION | PROCESS_VM_READ,
            false,
            finder::window_pid(listview),
        )
        .expect("open explorer");
        let remote = VirtualAllocEx(process, None, 8, MEM_COMMIT, PAGE_READWRITE);
        assert!(!remote.is_null());
        let count = SendMessageW(listview, LVM_GETITEMCOUNT, None, None).0 as usize;
        let positions = (0..count)
            .map(|index| {
                SendMessageW(
                    listview,
                    LVM_GETITEMPOSITION,
                    Some(WPARAM(index)),
                    Some(LPARAM(remote as isize)),
                );
                let mut point = [0i32; 2];
                ReadProcessMemory(process, remote, point.as_mut_ptr().cast(), 8, None)
                    .expect("read icon position");
                point
            })
            .collect();
        let _ = VirtualFreeEx(process, remote, 0, MEM_RELEASE);
        let _ = CloseHandle(process);
        positions
    }
}

#[test]
#[ignore = "briefly hides and shows the icons on the real desktop"]
fn toggle_cycle_preserves_positions() {
    let listview =
        finder::find_desktop_listview().expect("desktop listview not found - is Explorer running?");
    assert!(
        toggle::is_visible(listview),
        "show the desktop icons before running this test"
    );
    let before = icon_positions(listview);

    toggle::hide_icons(listview);
    let hidden = !toggle::is_visible(listview);
    toggle::show_icons(listview);

    assert!(hidden, "hide_icons must hide the listview");
    assert!(toggle::is_visible(listview));
    assert!(!before.is_empty(), "the desktop needs at least one icon");
    assert_eq!(icon_positions(listview), before);
}
