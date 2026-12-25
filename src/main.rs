#![windows_subsystem = "windows"]

mod annotations;
mod capture;
mod export;
mod overlay;
mod win32;

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use win32::*;

const WM_TRAYICON: UINT = WM_USER + 1;
const HOTKEY_ID: i32 = 1;

const IDM_CAPTURE: usize = 1001;
const IDM_HK_CTRL_ALT_A: usize = 2001;
const IDM_HK_CTRL_SHIFT_A: usize = 2002;
const IDM_HK_F1: usize = 2003;
const IDM_HK_PRTSC: usize = 2004;
const IDM_EXIT: usize = 9001;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyPreset {
    CtrlAltA,
    CtrlShiftA,
    F1,
    PrintScreen,
}

static mut CURRENT_HOTKEY: HotkeyPreset = HotkeyPreset::CtrlAltA;
static mut TRAY_ICON: HICON = null_mut();

fn main() {
    unsafe {
        // 1. Enable Per-Monitor DPI Awareness v2 before any window or screen API call
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // 2. Single-instance guard
        let mutex_name = to_wide("Local\\SnapLite_SingleInstance_Mutex");
        let _mutex = CreateMutexW(null_mut(), TRUE, mutex_name.as_ptr());
        if GetLastError() == 183 {
            // ERROR_ALREADY_EXISTS
            let msg = to_wide("SnapLite 已在后台运行，请使用快捷键或托盘图标截图。");
            let cap = to_wide("SnapLite");
            MessageBoxW(null_mut(), msg.as_ptr(), cap.as_ptr(), 0x40);
            return;
        }

        // 3. Startup GDI+
        let mut gp_token: usize = 0;
        let gp_input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: null_mut(),
            SuppressBackgroundThread: FALSE,
            SuppressExternalCodecs: FALSE,
        };
        if GdiplusStartup(&mut gp_token, &gp_input, null_mut()) != 0 {
            return;
        }

        // 4. Create hidden owner window for tray + global hotkey
        let hinst = GetModuleHandleW(null_mut());
        let cls_name = to_wide("SnapLiteTrayHostClass");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as UINT,
            style: 0,
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: cls_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let title = to_wide("SnapLite");
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );

        if !hwnd.is_null() {
            TRAY_ICON = create_tray_icon();
            add_tray_icon(hwnd, TRAY_ICON);
            register_preset_hotkey(hwnd, HotkeyPreset::CtrlAltA);

            let mut msg = MSG {
                hwnd: null_mut(),
                message: 0,
                wParam: 0,
                lParam: 0,
                time: 0,
                pt: POINT::default(),
            };
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            remove_tray_icon(hwnd);
            if !TRAY_ICON.is_null() {
                DestroyIcon(TRAY_ICON);
            }
        }

        GdiplusShutdown(gp_token);
    }
}

unsafe fn register_preset_hotkey(hwnd: HWND, preset: HotkeyPreset) {
    UnregisterHotKey(hwnd, HOTKEY_ID);
    let (mods, vk) = match preset {
        HotkeyPreset::CtrlAltA => (MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'A' as UINT),
        HotkeyPreset::CtrlShiftA => (MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 'A' as UINT),
        HotkeyPreset::F1 => (MOD_NOREPEAT, VK_F1),
        HotkeyPreset::PrintScreen => (MOD_NOREPEAT, VK_SNAPSHOT),
    };
    if RegisterHotKey(hwnd, HOTKEY_ID, mods, vk) != 0 {
        CURRENT_HOTKEY = preset;
    } else {
        let msg = to_wide("快捷键注册失败，可能已被其他程序占用，请在托盘菜单中切换其他快捷键。");
        let cap = to_wide("SnapLite");
        MessageBoxW(null_mut(), msg.as_ptr(), cap.as_ptr(), 0x30);
    }
}

unsafe fn create_tray_icon() -> HICON {
    let size = 32i32;
    let screen_dc = GetDC(null_mut());
    let mem_dc = CreateCompatibleDC(screen_dc);

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as DWORD;
    bmi.bmiHeader.biWidth = size;
    bmi.bmiHeader.biHeight = -size;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let mut bits: *mut c_void = null_mut();
    let color_bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let mask_bmp = CreateCompatibleBitmap(screen_dc, size, size);
    let old = SelectObject(mem_dc, color_bmp);

    if !bits.is_null() {
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                // Rounded blue badge with white viewfinder frame
                let dx = (x as f32 - 15.5).abs();
                let dy = (y as f32 - 15.5).abs();
                let in_badge = dx <= 14.0 && dy <= 14.0 && !(dx > 11.0 && dy > 11.0 && (dx - 11.0) * (dx - 11.0) + (dy - 11.0) * (dy - 11.0) > 9.0);
                let is_corner = (x >= 6 && x <= 11 && (y == 6 || y == 7))
                    || (y >= 6 && y <= 11 && (x == 6 || x == 7))
                    || (x >= 20 && x <= 25 && (y == 6 || y == 7))
                    || (y >= 6 && y <= 11 && (x == 24 || x == 25))
                    || (x >= 6 && x <= 11 && (y == 24 || y == 25))
                    || (y >= 20 && y <= 25 && (x == 6 || x == 7))
                    || (x >= 20 && x <= 25 && (y == 24 || y == 25))
                    || (y >= 20 && y <= 25 && (x == 24 || x == 25));
                let is_dot = (x - 16) * (x - 16) + (y - 16) * (y - 16) <= 6;

                px[(y * size + x) as usize] = if !in_badge {
                    0x0000_0000
                } else if is_corner || is_dot {
                    0xFFFF_FFFF
                } else {
                    0xFF00_7AFF
                };
            }
        }
    }

    SelectObject(mem_dc, old);
    DeleteDC(mem_dc);
    ReleaseDC(null_mut(), screen_dc);

    let ii = ICONINFO {
        fIcon: TRUE,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };
    let icon = CreateIconIndirect(&ii);
    DeleteObject(color_bmp);
    DeleteObject(mask_bmp);
    icon
}

unsafe fn add_tray_icon(hwnd: HWND, icon: HICON) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as DWORD,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO,
        uCallbackMessage: WM_TRAYICON,
        hIcon: icon,
        szTip: [0; 128],
        dwState: 0,
        dwStateMask: 0,
        szInfo: [0; 256],
        uVersion: 0,
        szInfoTitle: [0; 64],
        dwInfoFlags: NIIF_INFO,
        guidItem: GUID::default(),
        hBalloonIcon: null_mut(),
    };
    copy_wide("SnapLite 高清自适应截图 (Ctrl+Alt+A)", &mut nid.szTip);
    copy_wide("SnapLite 已就绪", &mut nid.szInfoTitle);
    copy_wide("按 Ctrl+Alt+A 或点击托盘图标即可截图，支持高DPI 1:1无损截取与画板标注。", &mut nid.szInfo);
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as DWORD,
        hWnd: hwnd,
        uID: 1,
        uFlags: 0,
        uCallbackMessage: 0,
        hIcon: null_mut(),
        szTip: [0; 128],
        dwState: 0,
        dwStateMask: 0,
        szInfo: [0; 256],
        uVersion: 0,
        szInfoTitle: [0; 64],
        dwInfoFlags: 0,
        guidItem: GUID::default(),
        hBalloonIcon: null_mut(),
    };
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

fn copy_wide(s: &str, dst: &mut [u16]) {
    let w: Vec<u16> = s.encode_utf16().collect();
    let n = w.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&w[..n]);
    dst[n] = 0;
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let cur = CURRENT_HOTKEY;
    AppendMenuW(menu, MF_STRING, IDM_CAPTURE, to_wide("立即截图").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
    AppendMenuW(
        menu,
        MF_STRING | if cur == HotkeyPreset::CtrlAltA { MF_CHECKED } else { 0 },
        IDM_HK_CTRL_ALT_A,
        to_wide("快捷键: Ctrl + Alt + A").as_ptr(),
    );
    AppendMenuW(
        menu,
        MF_STRING | if cur == HotkeyPreset::CtrlShiftA { MF_CHECKED } else { 0 },
        IDM_HK_CTRL_SHIFT_A,
        to_wide("快捷键: Ctrl + Shift + A").as_ptr(),
    );
    AppendMenuW(
        menu,
        MF_STRING | if cur == HotkeyPreset::F1 { MF_CHECKED } else { 0 },
        IDM_HK_F1,
        to_wide("快捷键: F1").as_ptr(),
    );
    AppendMenuW(
        menu,
        MF_STRING | if cur == HotkeyPreset::PrintScreen { MF_CHECKED } else { 0 },
        IDM_HK_PRTSC,
        to_wide("快捷键: PrintScreen").as_ptr(),
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
    AppendMenuW(menu, MF_STRING, IDM_EXIT, to_wide("退出 SnapLite").as_ptr());

    let mut pt = POINT::default();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
        pt.x,
        pt.y,
        0,
        hwnd,
        null_mut(),
    );
    DestroyMenu(menu);

    match cmd as usize {
        IDM_CAPTURE => overlay::start_capture(),
        IDM_HK_CTRL_ALT_A => register_preset_hotkey(hwnd, HotkeyPreset::CtrlAltA),
        IDM_HK_CTRL_SHIFT_A => register_preset_hotkey(hwnd, HotkeyPreset::CtrlShiftA),
        IDM_HK_F1 => register_preset_hotkey(hwnd, HotkeyPreset::F1),
        IDM_HK_PRTSC => register_preset_hotkey(hwnd, HotkeyPreset::PrintScreen),
        IDM_EXIT => {
            UnregisterHotKey(hwnd, HOTKEY_ID);
            PostQuitMessage(0);
        }
        _ => {}
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_ID {
                overlay::start_capture();
            }
            0
        }
        WM_TRAYICON => {
            let mouse_msg = (lparam & 0xFFFF) as UINT;
            if mouse_msg == WM_LBUTTONUP {
                overlay::start_capture();
            } else if mouse_msg == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            0
        }
        WM_DESTROY => {
            UnregisterHotKey(hwnd, HOTKEY_ID);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
