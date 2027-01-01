use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
};

const LVM_FIRST: u32 = 0x1000;
const LVM_HITTEST: u32 = LVM_FIRST + 18;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LvHitTestInfo {
    pt: Point,
    flags: u32,
    item: i32,
    sub_item: i32,
    group: i32,
}

/// How long Explorer may take to answer. The hit test runs inside the low-level mouse hook, which
/// Windows removes without notice when it takes too long (300 ms by default).
const HIT_TEST_TIMEOUT_MS: u32 = 100;

/// Returns true if the given screen point hits an icon in the listview, or if Explorer does not
/// answer in time and it is unknown.
pub fn hit_test_icon(listview: HWND, screen_pt: (i32, i32)) -> bool {
    unsafe {
        // Convert screen coordinates to listview client coordinates
        let mut client_pt = windows::Win32::Foundation::POINT {
            x: screen_pt.0,
            y: screen_pt.1,
        };
        // SAFETY: ScreenToClient converts in-place; listview is a valid HWND.
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(listview, &mut client_pt);

        let mut pid: u32 = 0;
        // SAFETY: listview is valid; pid is a valid pointer to local stack memory.
        GetWindowThreadProcessId(listview, Some(&mut pid));
        if pid == 0 {
            return false;
        }

        // SAFETY: Opening explorer.exe process with VM operation permissions.
        let Ok(hproc) = OpenProcess(
            PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
            false,
            pid,
        ) else {
            return false;
        };

        // SAFETY: Allocating memory in the remote process for LVHITTESTINFO.
        let remote_buf = VirtualAllocEx(
            hproc,
            None,
            std::mem::size_of::<LvHitTestInfo>(),
            MEM_COMMIT,
            PAGE_READWRITE,
        );
        if remote_buf.is_null() {
            let _ = windows::Win32::Foundation::CloseHandle(hproc);
            return false;
        }

        let hit_info = LvHitTestInfo {
            pt: Point {
                x: client_pt.x,
                y: client_pt.y,
            },
            flags: 0,
            item: -1,
            sub_item: 0,
            group: 0,
        };

        // SAFETY: Writing LVHITTESTINFO into remote memory.
        let _ = windows::Win32::System::Diagnostics::Debug::WriteProcessMemory(
            hproc,
            remote_buf,
            &hit_info as *const LvHitTestInfo as *const _,
            std::mem::size_of::<LvHitTestInfo>(),
            None,
        );

        let mut item = 0usize;
        // SAFETY: Sending LVM_HITTEST to the listview with remote buffer.
        let answered = SendMessageTimeoutW(
            listview,
            LVM_HITTEST,
            WPARAM(0),
            LPARAM(remote_buf as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            HIT_TEST_TIMEOUT_MS,
            Some(&mut item),
        )
        .0 != 0;
        if !answered {
            // Explorer may still process the message later and write to the buffer, so freeing it
            // now could crash Explorer. Leaking a page there is the lesser evil.
            let _ = windows::Win32::Foundation::CloseHandle(hproc);
            return true;
        }

        // SAFETY: Freeing remote memory and closing process handle.
        let _ = VirtualFreeEx(hproc, remote_buf, 0, MEM_RELEASE);
        let _ = windows::Win32::Foundation::CloseHandle(hproc);

        // LVM_HITTEST returns the item index, or -1 if no item was hit
        item as i32 != -1
    }
}
