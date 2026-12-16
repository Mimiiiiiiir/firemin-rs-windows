#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg(windows)]

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetStockObject, DEFAULT_GUI_FONT};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, GetWindowTextW, IDI_APPLICATION, LoadCursorW, LoadIconW,
    PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetWindowTextW, ShowWindow, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT, IDC_ARROW, MF_STRING,
    MSG, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_COMMAND,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_SETFONT, WM_SIZE, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE, WNDCLASSW,
};

const ID_EDIT_LIMIT: isize = 101;
const ID_EDIT_INTERVAL: isize = 102;
const ID_BTN_TOGGLE: isize = 103;
const ID_LBL_STATUS: isize = 104;
const ID_LBL_STATS: isize = 105;

const ID_TRAY_OPEN: usize = 201;
const ID_TRAY_TOGGLE: usize = 202;
const ID_TRAY_EXIT: usize = 203;

const WM_TRAYICON: u32 = 0x8000 + 1; // WM_APP + 1

struct SharedState {
    running: AtomicBool,
    limit_mb: AtomicU64,
    interval_ms: AtomicU64,
    proc_count: AtomicU64,
    total_ws_mb: AtomicU64,
    trim_total: AtomicU64,
    last_event: Mutex<String>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide_to_array<const N: usize>(s: &str, dst: &mut [u16; N]) {
    let encoded: Vec<u16> = s.encode_utf16().collect();
    let max_len = N.saturating_sub(1);
    let copy_len = encoded.len().min(max_len);
    dst[..copy_len].copy_from_slice(&encoded[..copy_len]);
    dst[copy_len] = 0;
}

fn from_wide_trim_null(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn find_firefox_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let snap: HANDLE = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE || snap.is_null() {
            return pids;
        }

        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let exe_name = from_wide_trim_null(&entry.szExeFile);
                if exe_name.eq_ignore_ascii_case("firefox.exe") {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    pids
}

fn get_working_set_bytes(pid: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut counters: PROCESS_MEMORY_COUNTERS = zeroed();
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = GetProcessMemoryInfo(
            handle,
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        );
        CloseHandle(handle);
        if ok != 0 {
            Some(counters.WorkingSetSize as u64)
        } else {
            None
        }
    }
}

fn trim_working_set(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = EmptyWorkingSet(handle);
        CloseHandle(handle);
        ok != 0
    }
}

fn monitor_loop(state: Arc<SharedState>) {
    loop {
        let interval = state.interval_ms.load(Ordering::Relaxed).max(250);
        thread::sleep(Duration::from_millis(interval));

        if !state.running.load(Ordering::Relaxed) {
            continue;
        }

        let limit_mb = state.limit_mb.load(Ordering::Relaxed).max(64);
        let threshold_bytes = limit_mb * 1024 * 1024;

        let pids = find_firefox_pids();
        let mut total_bytes: u64 = 0;
        let mut active_pids: Vec<u32> = Vec::with_capacity(pids.len());

        for pid in pids {
            if let Some(ws) = get_working_set_bytes(pid) {
                total_bytes = total_bytes.saturating_add(ws);
                active_pids.push(pid);
            }
        }

        let tenths_mb = (total_bytes * 10) / (1024 * 1024);
        state
            .proc_count
            .store(active_pids.len() as u64, Ordering::Relaxed);
        state.total_ws_mb.store(tenths_mb, Ordering::Relaxed);

        if active_pids.is_empty() {
            if let Ok(mut ev) = state.last_event.lock() {
                *ev = "Firefox در حال اجرا نیست".to_string();
            }
            continue;
        }

        if total_bytes > threshold_bytes {
            let mut trimmed = 0u64;
            for pid in active_pids {
                if trim_working_set(pid) {
                    trimmed += 1;
                }
            }
            state.trim_total.fetch_add(trimmed, Ordering::Relaxed);
            if let Ok(mut ev) = state.last_event.lock() {
                *ev = format!("حد مجاز رد شد -> Trim روی {} پردازش انجام شد", trimmed);
            }
        } else if let Ok(mut ev) = state.last_event.lock() {
            *ev = "در حال پایش عادی".to_string();
        }
    }
}

struct UiHandles {
    edit_limit: HWND,
    edit_interval: HWND,
    btn_toggle: HWND,
    lbl_status: HWND,
    lbl_stats: HWND,
    state: Arc<SharedState>,
}

static mut UI: *mut UiHandles = null_mut();

unsafe fn set_text(hwnd: HWND, text: &str) {
    if hwnd.is_null() {
        return;
    }
    let w = to_wide(text);
    SetWindowTextW(hwnd, w.as_ptr());
}

unsafe fn read_u64(hwnd: HWND, default_val: u64) -> u64 {
    if hwnd.is_null() {
        return default_val;
    }
    let mut buf = [0u16; 32];
    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len <= 0 {
        return default_val;
    }
    let s = String::from_utf16_lossy(&buf[..len as usize]);
    s.trim().parse::<u64>().unwrap_or(default_val)
}

unsafe fn apply_font(hwnd: HWND, font: LPARAM) {
    if !hwnd.is_null() {
        SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
    }
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
    copy_wide_to_array("Firemin Native", &mut nid.szTip);
    Shell_NotifyIconW(NIM_ADD, &mut nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    Shell_NotifyIconW(NIM_DELETE, &mut nid);
}

unsafe fn restore_window(hwnd: HWND) {
    ShowWindow(hwnd, SW_SHOW);
    ShowWindow(hwnd, SW_RESTORE);
    SetForegroundWindow(hwnd);
}

unsafe fn toggle_monitoring(ui: &UiHandles) {
    let limit = read_u64(ui.edit_limit, 700).clamp(64, 65536);
    let interval = read_u64(ui.edit_interval, 2000).clamp(250, 60000);

    ui.state.limit_mb.store(limit, Ordering::Relaxed);
    ui.state.interval_ms.store(interval, Ordering::Relaxed);

    let now_running = !ui.state.running.load(Ordering::Relaxed);
    ui.state.running.store(now_running, Ordering::Relaxed);

    if now_running {
        set_text(ui.btn_toggle, "توقف پایش");
        set_text(ui.lbl_status, "وضعیت: در حال اجرا");
    } else {
        set_text(ui.btn_toggle, "شروع پایش");
        set_text(ui.lbl_status, "وضعیت: متوقف");
    }
}

unsafe fn show_tray_menu(hwnd: HWND, is_running: bool) {
    let hmenu = CreatePopupMenu();
    if hmenu.is_null() {
        return;
    }

    let open_label = to_wide("نمایش پنجره");
    let toggle_label = to_wide(if is_running {
        "توقف پایش"
    } else {
        "شروع پایش"
    });
    let exit_label = to_wide("خروج کامل");

    AppendMenuW(hmenu, MF_STRING, ID_TRAY_OPEN, open_label.as_ptr());
    AppendMenuW(hmenu, MF_STRING, ID_TRAY_TOGGLE, toggle_label.as_ptr());
    AppendMenuW(hmenu, MF_STRING, ID_TRAY_EXIT, exit_label.as_ptr());

    let mut pt = zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(
        hmenu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        null_mut(),
    );
    PostMessageW(hwnd, 0, 0, 0);
    DestroyMenu(hmenu);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            if wparam == SIZE_MINIMIZED {
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TRAYICON => {
            let event = (lparam & 0xFFFF) as u32;
            match event {
                WM_LBUTTONDBLCLK => {
                    restore_window(hwnd);
                }
                WM_RBUTTONUP => {
                    let running = if !UI.is_null() {
                        (&*UI).state.running.load(Ordering::Relaxed)
                    } else {
                        false
                    };
                    show_tray_menu(hwnd, running);
                }
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            if !UI.is_null() {
                let ui = &*UI;
                if id == ID_BTN_TOGGLE as usize || id == ID_TRAY_TOGGLE {
                    toggle_monitoring(ui);
                } else if id == ID_TRAY_OPEN {
                    restore_window(hwnd);
                } else if id == ID_TRAY_EXIT {
                    remove_tray_icon(hwnd);
                    PostQuitMessage(0);
                }
            }
            0
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    let state = Arc::new(SharedState {
        running: AtomicBool::new(false),
        limit_mb: AtomicU64::new(700),
        interval_ms: AtomicU64::new(2000),
        proc_count: AtomicU64::new(0),
        total_ws_mb: AtomicU64::new(0),
        trim_total: AtomicU64::new(0),
        last_event: Mutex::new("آماده".to_string()),
    });

    let worker_state = Arc::clone(&state);
    thread::spawn(move || monitor_loop(worker_state));

    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let class_name = to_wide("FireminNativeWndClass");
        let title = to_wide("Firemin Native");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (windows_sys::Win32::UI::WindowsAndMessaging::COLOR_WINDOW + 1) as _,
            ..zeroed()
        };

        RegisterClassW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            420,
            250,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );

        let font = GetStockObject(DEFAULT_GUI_FONT) as LPARAM;

        let lbl_limit = CreateWindowExW(
            0,
            to_wide("STATIC").as_ptr(),
            to_wide("حد حافظه (MB):").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            20,
            22,
            130,
            20,
            hwnd,
            null_mut(),
            hinstance,
            null_mut(),
        );

        let edit_limit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            to_wide("EDIT").as_ptr(),
            to_wide("700").as_ptr(),
            WS_CHILD | WS_VISIBLE | 0x2000,
            160,
            20,
            90,
            22,
            hwnd,
            ID_EDIT_LIMIT as _,
            hinstance,
            null_mut(),
        );

        let lbl_interval = CreateWindowExW(
            0,
            to_wide("STATIC").as_ptr(),
            to_wide("بازه زمانی (ms):").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            20,
            54,
            130,
            20,
            hwnd,
            null_mut(),
            hinstance,
            null_mut(),
        );

        let edit_interval = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            to_wide("EDIT").as_ptr(),
            to_wide("2000").as_ptr(),
            WS_CHILD | WS_VISIBLE | 0x2000,
            160,
            52,
            90,
            22,
            hwnd,
            ID_EDIT_INTERVAL as _,
            hinstance,
            null_mut(),
        );

        let btn_toggle = CreateWindowExW(
            0,
            to_wide("BUTTON").as_ptr(),
            to_wide("شروع پایش").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            270,
            20,
            115,
            54,
            hwnd,
            ID_BTN_TOGGLE as _,
            hinstance,
            null_mut(),
        );

        let lbl_status = CreateWindowExW(
            0,
            to_wide("STATIC").as_ptr(),
            to_wide("وضعیت: متوقف").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            20,
            92,
            365,
            20,
            hwnd,
            ID_LBL_STATUS as _,
            hinstance,
            null_mut(),
        );

        let lbl_stats = CreateWindowExW(
            0,
            to_wide("STATIC").as_ptr(),
            to_wide("پردازش‌های Firefox: 0 | Working Set: 0.0 MB | Trim: 0").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            20,
            120,
            365,
            65,
            hwnd,
            ID_LBL_STATS as _,
            hinstance,
            null_mut(),
        );

        for h in [
            lbl_limit,
            edit_limit,
            lbl_interval,
            edit_interval,
            btn_toggle,
            lbl_status,
            lbl_stats,
        ] {
            apply_font(h, font);
        }

        let ui_box = Box::new(UiHandles {
            edit_limit,
            edit_interval,
            btn_toggle,
            lbl_status,
            lbl_stats,
            state: Arc::clone(&state),
        });
        UI = Box::into_raw(ui_box);

        add_tray_icon(hwnd);
        ShowWindow(hwnd, SW_SHOW);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);

            if !UI.is_null() {
                let ui = &*UI;
                let procs = ui.state.proc_count.load(Ordering::Relaxed);
                let tenths = ui.state.total_ws_mb.load(Ordering::Relaxed);
                let trims = ui.state.trim_total.load(Ordering::Relaxed);
                let ev = ui
                    .state
                    .last_event
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();

                let summary = format!(
                    "پردازش‌ها: {} | Working Set: {}.{} MB | Trim: {}\n{}",
                    procs,
                    tenths / 10,
                    tenths % 10,
                    trims,
                    ev
                );
                set_text(ui.lbl_stats, &summary);
            }
        }

        remove_tray_icon(hwnd);

        if !UI.is_null() {
            drop(Box::from_raw(UI));
            UI = null_mut();
        }
    }
}
