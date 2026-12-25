use crate::annotations::{render_annotations, Annotation};
use crate::capture::ScreenCapture;
use crate::win32::*;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{copy_nonoverlapping, null_mut};

pub struct ComposedBitmap {
    pub bmp: HBITMAP,
    pub width: i32,
    pub height: i32,
}

impl Drop for ComposedBitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_null() {
                DeleteObject(self.bmp);
            }
        }
    }
}

pub fn compose_selection(
    capture: &ScreenCapture,
    sel: RECT,
    annotations: &[Annotation],
) -> Option<ComposedBitmap> {
    let w = sel.right - sel.left;
    let h = sel.bottom - sel.top;
    if w <= 0 || h <= 0 {
        return None;
    }

    unsafe {
        let screen_dc = GetDC(null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as DWORD;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = h; // bottom-up standard DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut c_void = null_mut();
        let bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            return None;
        }

        let old = SelectObject(mem_dc, bmp);
        BitBlt(mem_dc, 0, 0, w, h, capture.dc, sel.left, sel.top, SRCCOPY);

        let clip = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        render_annotations(mem_dc, annotations, capture, -sel.left, -sel.top, clip);

        SelectObject(mem_dc, old);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);

        Some(ComposedBitmap {
            bmp,
            width: w,
            height: h,
        })
    }
}

pub fn copy_to_clipboard(hwnd: HWND, composed: &ComposedBitmap) -> bool {
    let w = composed.width;
    let h = composed.height;
    if w <= 0 || h <= 0 {
        return false;
    }

    unsafe {
        // 24-bit BI_RGB DIB with 4-byte aligned rows is universally compatible across Windows apps
        let row_bytes = ((w * 3 + 3) / 4) * 4;
        let pixel_bytes = (row_bytes * h) as usize;
        let header_size = size_of::<BITMAPINFOHEADER>();
        let total_size = header_size + pixel_bytes;

        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_size);
        if hmem.is_null() {
            return false;
        }

        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            GlobalFree(hmem);
            return false;
        }

        let mut hdr = BITMAPINFOHEADER::default();
        hdr.biSize = header_size as DWORD;
        hdr.biWidth = w;
        hdr.biHeight = h; // bottom-up
        hdr.biPlanes = 1;
        hdr.biBitCount = 24;
        hdr.biCompression = BI_RGB;
        hdr.biSizeImage = pixel_bytes as DWORD;

        copy_nonoverlapping(&hdr as *const BITMAPINFOHEADER as *const u8, ptr, header_size);

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = hdr;

        let screen_dc = GetDC(null_mut());
        let ok_bits = GetDIBits(
            screen_dc,
            composed.bmp,
            0,
            h as UINT,
            ptr.add(header_size) as *mut c_void,
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(null_mut(), screen_dc);
        GlobalUnlock(hmem);

        if ok_bits == 0 {
            GlobalFree(hmem);
            return false;
        }

        if OpenClipboard(hwnd) == 0 {
            GlobalFree(hmem);
            return false;
        }
        EmptyClipboard();
        if SetClipboardData(CF_DIB, hmem).is_null() {
            CloseClipboard();
            GlobalFree(hmem);
            return false;
        }
        CloseClipboard();
        // Clipboard now owns hmem
        true
    }
}

pub fn save_to_file(hwnd: HWND, composed: &ComposedBitmap) -> bool {
    unsafe {
        let mut st = SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        GetLocalTime(&mut st);
        let default_name = format!(
            "SnapLite_{:04}{:02}{:02}_{:02}{:02}{:02}.png",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        );

        let mut file_buf = vec![0u16; 1024];
        let name_w: Vec<u16> = default_name.encode_utf16().collect();
        let copy_len = name_w.len().min(file_buf.len() - 1);
        file_buf[..copy_len].copy_from_slice(&name_w[..copy_len]);

        // Filter: PNG, JPEG, BMP
        let filter: Vec<u16> = "PNG 图片 (*.png)\0*.png\0JPEG 图片 (*.jpg)\0*.jpg\0BMP 位图 (*.bmp)\0*.bmp\0\0"
            .encode_utf16()
            .collect();
        let def_ext = to_wide("png");
        let title = to_wide("保存截图");

        let mut ofn = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as DWORD,
            hwndOwner: hwnd,
            hInstance: null_mut(),
            lpstrFilter: filter.as_ptr(),
            lpstrCustomFilter: null_mut(),
            nMaxCustFilter: 0,
            nFilterIndex: 1,
            lpstrFile: file_buf.as_mut_ptr(),
            nMaxFile: file_buf.len() as DWORD,
            lpstrFileTitle: null_mut(),
            nMaxFileTitle: 0,
            lpstrInitialDir: null_mut(),
            lpstrTitle: title.as_ptr(),
            Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            nFileOffset: 0,
            nFileExtension: 0,
            lpstrDefExt: def_ext.as_ptr(),
            lCustData: 0,
            lpfnHook: null_mut(),
            lpTemplateName: null_mut(),
            pvReserved: null_mut(),
            dwReserved: 0,
            FlagsEx: 0,
        };

        if GetSaveFileNameW(&mut ofn) == 0 {
            return false;
        }

        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let path = String::from_utf16_lossy(&file_buf[..end]);
        let lower = path.to_lowercase();
        let mime = if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
            "image/jpeg"
        } else if lower.ends_with(".bmp") {
            "image/bmp"
        } else {
            "image/png"
        };

        let clsid = match get_encoder_clsid(mime) {
            Some(c) => c,
            None => return false,
        };

        let mut gp_bmp: GpBitmap = null_mut();
        if GdipCreateBitmapFromHBITMAP(composed.bmp, null_mut(), &mut gp_bmp) != 0
            || gp_bmp.is_null()
        {
            return false;
        }

        let path_w = to_wide(&path);
        let status = GdipSaveImageToFile(gp_bmp, path_w.as_ptr(), &clsid, null_mut());
        GdipDisposeImage(gp_bmp);
        status == 0
    }
}

unsafe fn get_encoder_clsid(mime: &str) -> Option<GUID> {
    let mut num: UINT = 0;
    let mut size: UINT = 0;
    if GdipGetImageEncodersSize(&mut num, &mut size) != 0 || size == 0 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    let encoders = buf.as_mut_ptr() as *mut ImageCodecInfo;
    if GdipGetImageEncoders(num, size, encoders) != 0 {
        return None;
    }

    let target = to_wide(mime);
    let target_slice = &target[..target.len() - 1];

    for i in 0..(num as usize) {
        let info = &*encoders.add(i);
        if !info.MimeType.is_null() {
            let mut len = 0usize;
            while *info.MimeType.add(len) != 0 {
                len += 1;
            }
            let s = std::slice::from_raw_parts(info.MimeType, len);
            if s == target_slice {
                return Some(info.Clsid);
            }
        }
    }
    None
}
