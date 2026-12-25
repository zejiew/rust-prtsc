use crate::win32::*;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

pub struct ScreenCapture {
    pub vx: i32,
    pub vy: i32,
    pub vw: i32,
    pub vh: i32,
    pub dc: HDC,
    pub bmp: HBITMAP,
    pub old_bmp: HGDIOBJ,
    pub pixels: *mut u32,
}

impl ScreenCapture {
    pub fn capture_virtual_screen() -> Option<Self> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 {
                return None;
            }

            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return None;
            }

            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }

            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as DWORD;
            bmi.bmiHeader.biWidth = vw;
            bmi.bmiHeader.biHeight = -vh; // Top-down DIB for direct row-major pixel access
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }

            let old_bmp = SelectObject(mem_dc, bmp);
            BitBlt(mem_dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY | CAPTUREBLT);
            ReleaseDC(null_mut(), screen_dc);

            Some(Self {
                vx,
                vy,
                vw,
                vh,
                dc: mem_dc,
                bmp,
                old_bmp,
                pixels: bits as *mut u32,
            })
        }
    }

    /// Read pixel (BGRA u32) at window-local coordinates (0..vw, 0..vh).
    #[inline]
    pub fn get_pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.vw || y >= self.vh {
            return 0;
        }
        unsafe { *self.pixels.add((y as usize) * (self.vw as usize) + (x as usize)) }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                if !self.old_bmp.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                }
                if !self.bmp.is_null() {
                    DeleteObject(self.bmp);
                }
                DeleteDC(self.dc);
            }
        }
    }
}

/// Query effective DPI (e.g. 96, 120, 144, 192) at physical screen coordinates.
pub fn get_dpi_at_point(screen_x: i32, screen_y: i32) -> u32 {
    unsafe {
        let pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !mon.is_null() {
            let mut dx: UINT = 96;
            let mut dy: UINT = 96;
            if GetDpiForMonitor(mon, 0, &mut dx, &mut dy) == 0 && dx > 0 {
                return dx;
            }
        }
        96
    }
}

/// Get monitor work/full rect in physical pixels containing the given physical screen point.
pub fn get_monitor_rect_at_point(screen_x: i32, screen_y: i32) -> RECT {
    unsafe {
        let pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as DWORD,
            rcMonitor: RECT::default(),
            rcWork: RECT::default(),
            dwFlags: 0,
        };
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            return mi.rcMonitor;
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}
