use crate::annotations::{normalize_rect, render_annotations, Annotation, ToolKind};
use crate::capture::{get_dpi_at_point, get_monitor_rect_at_point, ScreenCapture};
use crate::export::{compose_selection, copy_to_clipboard, save_to_file};
use crate::win32::*;
use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Selecting,
    MovingSelection,
    Resizing(usize), // 0..8: TL, T, TR, R, BR, B, BL, L
    Drawing,
}

#[derive(Clone)]
struct ToolbarButton {
    rect: RECT,
    id: ButtonId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonId {
    Tool(ToolKind),
    Color(usize),
    Size(usize),
    Undo,
    Save,
    Copy,
    Cancel,
}

const COLORS: [ARGB; 6] = [
    argb(255, 255, 59, 48),  // Red
    argb(255, 255, 204, 0),  // Yellow
    argb(255, 0, 122, 255),  // Blue
    argb(255, 52, 199, 89),  // Green
    argb(255, 255, 255, 255), // White
    argb(255, 28, 28, 30),   // Black
];

const WIDTHS: [f32; 3] = [2.5, 5.0, 9.0];

struct OverlayState {
    hwnd: HWND,
    capture: ScreenCapture,
    dim_dc: HDC,
    dim_bmp: HBITMAP,
    dim_old: HGDIOBJ,
    back_dc: HDC,
    back_bmp: HBITMAP,
    back_old: HGDIOBJ,

    has_selection: bool,
    sel: RECT,
    drag_mode: DragMode,
    drag_start: POINT,
    orig_sel: RECT,
    mouse_pos: POINT,

    tool: ToolKind,
    color_idx: usize,
    size_idx: usize,
    annotations: Vec<Annotation>,
    active_ann: Option<Annotation>,

    toolbar_rect: RECT,
    buttons: Vec<ToolbarButton>,
    hover_btn: Option<ButtonId>,

    text_hwnd: HWND,
    text_pos: POINT,
    text_font: HFONT,
    text_brush: HBRUSH,
    text_dpi_scale: f32,
}

impl OverlayState {
    fn new(hwnd: HWND, capture: ScreenCapture) -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(null_mut());
            let vw = capture.vw;
            let vh = capture.vh;

            // Create pre-darkened background DIB
            let dim_dc = CreateCompatibleDC(screen_dc);
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as DWORD;
            bmi.bmiHeader.biWidth = vw;
            bmi.bmiHeader.biHeight = -vh;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut dim_bits: *mut c_void = null_mut();
            let dim_bmp =
                CreateDIBSection(dim_dc, &bmi, DIB_RGB_COLORS, &mut dim_bits, null_mut(), 0);
            if dim_bmp.is_null() || dim_bits.is_null() {
                DeleteDC(dim_dc);
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }
            let dim_old = SelectObject(dim_dc, dim_bmp);

            // Fast darken (~45% brightness)
            let count = (vw as usize) * (vh as usize);
            let src = std::slice::from_raw_parts(capture.pixels, count);
            let dst = std::slice::from_raw_parts_mut(dim_bits as *mut u32, count);
            for i in 0..count {
                let p = src[i];
                let r = ((p >> 16) & 0xFF) * 45 / 100;
                let g = ((p >> 8) & 0xFF) * 45 / 100;
                let b = (p & 0xFF) * 45 / 100;
                dst[i] = (0xFF << 24) | (r << 16) | (g << 8) | b;
            }

            // Create double-buffer DC
            let back_dc = CreateCompatibleDC(screen_dc);
            let back_bmp = CreateCompatibleBitmap(screen_dc, vw, vh);
            let back_old = SelectObject(back_dc, back_bmp);

            ReleaseDC(null_mut(), screen_dc);

            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            pt.x -= capture.vx;
            pt.y -= capture.vy;

            Some(Self {
                hwnd,
                capture,
                dim_dc,
                dim_bmp,
                dim_old,
                back_dc,
                back_bmp,
                back_old,
                has_selection: false,
                sel: RECT::default(),
                drag_mode: DragMode::None,
                drag_start: POINT::default(),
                orig_sel: RECT::default(),
                mouse_pos: pt,
                tool: ToolKind::Select,
                color_idx: 0,
                size_idx: 1,
                annotations: Vec::new(),
                active_ann: None,
                toolbar_rect: RECT::default(),
                buttons: Vec::new(),
                hover_btn: None,
                text_hwnd: null_mut(),
                text_pos: POINT::default(),
                text_font: null_mut(),
                text_brush: null_mut(),
                text_dpi_scale: 1.0,
            })
        }
    }

    fn dpi_scale_at(&self, local_x: i32, local_y: i32) -> f32 {
        let dpi = get_dpi_at_point(self.capture.vx + local_x, self.capture.vy + local_y);
        (dpi as f32 / 96.0).clamp(1.0, 4.0)
    }

    fn clamp_sel(&mut self) {
        self.sel.left = self.sel.left.clamp(0, self.capture.vw);
        self.sel.right = self.sel.right.clamp(0, self.capture.vw);
        self.sel.top = self.sel.top.clamp(0, self.capture.vh);
        self.sel.bottom = self.sel.bottom.clamp(0, self.capture.vh);
        if self.sel.left > self.sel.right {
            std::mem::swap(&mut self.sel.left, &mut self.sel.right);
        }
        if self.sel.top > self.sel.bottom {
            std::mem::swap(&mut self.sel.top, &mut self.sel.bottom);
        }
    }

    fn handle_rects(&self) -> [RECT; 8] {
        let s = self.dpi_scale_at((self.sel.left + self.sel.right) / 2, self.sel.bottom);
        let r = (4.5 * s).round() as i32;
        let cx = (self.sel.left + self.sel.right) / 2;
        let cy = (self.sel.top + self.sel.bottom) / 2;
        let pts = [
            (self.sel.left, self.sel.top),
            (cx, self.sel.top),
            (self.sel.right, self.sel.top),
            (self.sel.right, cy),
            (self.sel.right, self.sel.bottom),
            (cx, self.sel.bottom),
            (self.sel.left, self.sel.bottom),
            (self.sel.left, cy),
        ];
        let mut out = [RECT::default(); 8];
        for (i, (px, py)) in pts.iter().enumerate() {
            out[i] = RECT {
                left: px - r,
                top: py - r,
                right: px + r,
                bottom: py + r,
            };
        }
        out
    }

    fn hit_test_handle(&self, pt: POINT) -> Option<usize> {
        if !self.has_selection {
            return None;
        }
        let s = self.dpi_scale_at(pt.x, pt.y);
        let pad = (4.0 * s).round() as i32;
        for (i, rc) in self.handle_rects().iter().enumerate() {
            if pt.x >= rc.left - pad
                && pt.x <= rc.right + pad
                && pt.y >= rc.top - pad
                && pt.y <= rc.bottom + pad
            {
                return Some(i);
            }
        }
        None
    }

    fn point_in_rect(pt: POINT, rc: RECT) -> bool {
        pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.bottom
    }

    fn layout_toolbar(&mut self) {
        self.buttons.clear();
        if !self.has_selection
            || self.sel.right - self.sel.left < 4
            || self.sel.bottom - self.sel.top < 4
        {
            self.toolbar_rect = RECT::default();
            return;
        }

        let anchor_x = self.sel.right;
        let anchor_y = self.sel.bottom;
        let s = self.dpi_scale_at(anchor_x, anchor_y);

        let btn_w = (30.0 * s).round() as i32;
        let btn_h = (30.0 * s).round() as i32;
        let gap = (3.0 * s).round() as i32;
        let pad_x = (8.0 * s).round() as i32;
        let pad_y = (5.0 * s).round() as i32;
        let sep_w = (8.0 * s).round() as i32;
        let swatch_w = (18.0 * s).round() as i32;
        let size_w = (22.0 * s).round() as i32;
        let act_w = (34.0 * s).round() as i32;

        // Compute total width
        // 6 tools + sep + 6 colors + sep + 3 sizes + sep + 4 actions (Undo, Save, Copy, Cancel)
        let total_w = pad_x * 2
            + 6 * btn_w
            + 5 * gap
            + sep_w
            + 6 * swatch_w
            + 5 * gap
            + sep_w
            + 3 * size_w
            + 2 * gap
            + sep_w
            + 4 * act_w
            + 3 * gap;
        let total_h = pad_y * 2 + btn_h;

        let mon = get_monitor_rect_at_point(
            self.capture.vx + self.sel.right,
            self.capture.vy + self.sel.bottom,
        );
        let mon_l = mon.left - self.capture.vx;
        let mon_t = mon.top - self.capture.vy;
        let mon_r = mon.right - self.capture.vx;
        let mon_b = mon.bottom - self.capture.vy;

        let margin = (8.0 * s).round() as i32;
        let mut tx = (self.sel.right - total_w).max(mon_l + margin);
        if tx + total_w > mon_r - margin {
            tx = (mon_r - margin - total_w).max(mon_l + margin);
        }

        let mut ty = self.sel.bottom + margin;
        if ty + total_h > mon_b - margin {
            // Try above selection
            if self.sel.top - margin - total_h >= mon_t + margin {
                ty = self.sel.top - margin - total_h;
            } else {
                // Inside bottom-right of selection
                ty = (self.sel.bottom - margin - total_h).max(mon_t + margin);
            }
        }

        self.toolbar_rect = RECT {
            left: tx,
            top: ty,
            right: tx + total_w,
            bottom: ty + total_h,
        };

        let mut cx = tx + pad_x;
        let cy = ty + pad_y;

        let tools = [
            ToolKind::Pen,
            ToolKind::Rect,
            ToolKind::Ellipse,
            ToolKind::Arrow,
            ToolKind::Mosaic,
            ToolKind::Text,
        ];
        for (i, t) in tools.iter().enumerate() {
            self.buttons.push(ToolbarButton {
                rect: RECT {
                    left: cx,
                    top: cy,
                    right: cx + btn_w,
                    bottom: cy + btn_h,
                },
                id: ButtonId::Tool(*t),
            });
            cx += btn_w + if i + 1 < tools.len() { gap } else { 0 };
        }
        cx += sep_w;

        for i in 0..COLORS.len() {
            self.buttons.push(ToolbarButton {
                rect: RECT {
                    left: cx,
                    top: cy,
                    right: cx + swatch_w,
                    bottom: cy + btn_h,
                },
                id: ButtonId::Color(i),
            });
            cx += swatch_w + if i + 1 < COLORS.len() { gap } else { 0 };
        }
        cx += sep_w;

        for i in 0..WIDTHS.len() {
            self.buttons.push(ToolbarButton {
                rect: RECT {
                    left: cx,
                    top: cy,
                    right: cx + size_w,
                    bottom: cy + btn_h,
                },
                id: ButtonId::Size(i),
            });
            cx += size_w + if i + 1 < WIDTHS.len() { gap } else { 0 };
        }
        cx += sep_w;

        let actions = [ButtonId::Undo, ButtonId::Save, ButtonId::Copy, ButtonId::Cancel];
        for (i, act) in actions.iter().enumerate() {
            self.buttons.push(ToolbarButton {
                rect: RECT {
                    left: cx,
                    top: cy,
                    right: cx + act_w,
                    bottom: cy + btn_h,
                },
                id: *act,
            });
            cx += act_w + if i + 1 < actions.len() { gap } else { 0 };
        }
    }

    fn hit_test_toolbar(&self, pt: POINT) -> Option<ButtonId> {
        if !self.has_selection || !Self::point_in_rect(pt, self.toolbar_rect) {
            return None;
        }
        for b in &self.buttons {
            if Self::point_in_rect(pt, b.rect) {
                return Some(b.id);
            }
        }
        None
    }

    fn commit_text_edit(&mut self) {
        if self.text_hwnd.is_null() {
            return;
        }
        unsafe {
            let mut buf = vec![0u16; 1024];
            let len = GetWindowTextW(self.text_hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let text = String::from_utf16_lossy(&buf[..len as usize]);
                if !text.trim().is_empty() {
                    let font_size = (16.0 + WIDTHS[self.size_idx] * 2.0) * self.text_dpi_scale;
                    self.annotations.push(Annotation::Text {
                        pos: self.text_pos,
                        text,
                        color: COLORS[self.color_idx],
                        font_size,
                    });
                }
            }
            DestroyWindow(self.text_hwnd);
            self.text_hwnd = null_mut();
            if !self.text_font.is_null() {
                DeleteObject(self.text_font);
                self.text_font = null_mut();
            }
            if !self.text_brush.is_null() {
                DeleteObject(self.text_brush);
                self.text_brush = null_mut();
            }
            SetFocus(self.hwnd);
        }
    }

    fn cancel_text_edit(&mut self) {
        if self.text_hwnd.is_null() {
            return;
        }
        unsafe {
            DestroyWindow(self.text_hwnd);
            self.text_hwnd = null_mut();
            if !self.text_font.is_null() {
                DeleteObject(self.text_font);
                self.text_font = null_mut();
            }
            if !self.text_brush.is_null() {
                DeleteObject(self.text_brush);
                self.text_brush = null_mut();
            }
            SetFocus(self.hwnd);
        }
    }

    fn start_text_edit(&mut self, pt: POINT) {
        self.commit_text_edit();
        let s = self.dpi_scale_at(pt.x, pt.y);
        self.text_dpi_scale = s;
        self.text_pos = pt;

        let w = (220.0 * s).round() as i32;
        let h = (34.0 * s).round() as i32;
        let x = pt.x.min(self.sel.right - 60).max(self.sel.left);
        let y = pt.y.min(self.sel.bottom - h).max(self.sel.top);

        unsafe {
            let cls = to_wide("EDIT");
            let empty = to_wide("");
            let edit = CreateWindowExW(
                0,
                cls.as_ptr(),
                empty.as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL,
                x,
                y,
                w,
                h,
                self.hwnd,
                1001 as HMENU,
                GetModuleHandleW(null_mut()),
                null_mut(),
            );
            if !edit.is_null() {
                self.text_hwnd = edit;
                self.text_brush = CreateSolidBrush(0x0022_2222);
                let orig = SetWindowLongPtrW(edit, -4, text_edit_proc as *const () as isize); // GWLP_WNDPROC = -4
                SetWindowLongPtrW(edit, -21, orig); // GWLP_USERDATA = -21
                SetFocus(edit);
            }
        }
    }

    fn finish_copy(&mut self) {
        self.commit_text_edit();
        if self.has_selection {
            if let Some(composed) = compose_selection(&self.capture, self.sel, &self.annotations) {
                copy_to_clipboard(self.hwnd, &composed);
            }
        }
        unsafe {
            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
        }
    }

    fn prepare_save(&mut self) -> Option<crate::export::ComposedBitmap> {
        self.commit_text_edit();
        if !self.has_selection {
            return None;
        }
        compose_selection(&self.capture, self.sel, &self.annotations)
    }

    fn paint(&mut self) {
        self.layout_toolbar();
        unsafe {
            let vw = self.capture.vw;
            let vh = self.capture.vh;

            // 1. Pre-darkened background
            BitBlt(self.back_dc, 0, 0, vw, vh, self.dim_dc, 0, 0, SRCCOPY);

            // 2. Crisp bright selection + annotations
            if self.has_selection {
                let sw = self.sel.right - self.sel.left;
                let sh = self.sel.bottom - self.sel.top;
                if sw > 0 && sh > 0 {
                    BitBlt(
                        self.back_dc,
                        self.sel.left,
                        self.sel.top,
                        sw,
                        sh,
                        self.capture.dc,
                        self.sel.left,
                        self.sel.top,
                        SRCCOPY,
                    );

                    let mut all_anns = self.annotations.clone();
                    if let Some(ref active) = self.active_ann {
                        all_anns.push(active.clone());
                    }
                    render_annotations(
                        self.back_dc,
                        &all_anns,
                        &self.capture,
                        0,
                        0,
                        self.sel,
                    );
                }
            }

            // 3. GDI+ overlays: selection border, handles, size badge, magnifier, toolbar
            let mut g: GpGraphics = null_mut();
            if GdipCreateFromHDC(self.back_dc, &mut g) == 0 && !g.is_null() {
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);

                if self.has_selection {
                    let s = self.dpi_scale_at(self.sel.left, self.sel.top);
                    let mut border_pen: GpPen = null_mut();
                    GdipCreatePen1(
                        argb(255, 0, 153, 255),
                        (2.0 * s).max(1.5),
                        UnitPixel,
                        &mut border_pen,
                    );
                    if !border_pen.is_null() {
                        GdipDrawRectangle(
                            g,
                            border_pen,
                            self.sel.left as f32,
                            self.sel.top as f32,
                            (self.sel.right - self.sel.left) as f32,
                            (self.sel.bottom - self.sel.top) as f32,
                        );
                        GdipDeletePen(border_pen);
                    }

                    // 8 resize handles
                    let mut h_fill: GpSolidFill = null_mut();
                    let mut h_stroke: GpPen = null_mut();
                    GdipCreateSolidFill(argb(255, 255, 255, 255), &mut h_fill);
                    GdipCreatePen1(argb(255, 0, 153, 255), (1.5 * s).max(1.0), UnitPixel, &mut h_stroke);
                    for rc in self.handle_rects() {
                        let hw = (rc.right - rc.left) as f32;
                        let hh = (rc.bottom - rc.top) as f32;
                        if !h_fill.is_null() {
                            GdipFillRectangle(g, h_fill, rc.left as f32, rc.top as f32, hw, hh);
                        }
                        if !h_stroke.is_null() {
                            GdipDrawRectangle(g, h_stroke, rc.left as f32, rc.top as f32, hw, hh);
                        }
                    }
                    if !h_fill.is_null() {
                        GdipDeleteBrush(h_fill);
                    }
                    if !h_stroke.is_null() {
                        GdipDeletePen(h_stroke);
                    }

                    // Dimension + DPI badge
                    self.draw_size_badge(g);
                    // Floating toolbar (hide while actively dragging selection box for clarity)
                    if self.drag_mode != DragMode::Selecting {
                        self.draw_toolbar(g);
                    }
                } else {
                    // Magnifier before selection
                    self.draw_magnifier(g);
                }

                GdipDeleteGraphics(g);
            }

            let mut ps = PAINTSTRUCT {
                hdc: null_mut(),
                fErase: 0,
                rcPaint: RECT::default(),
                fRestore: 0,
                fIncUpdate: 0,
                rgbReserved: [0; 32],
            };
            let hdc = BeginPaint(self.hwnd, &mut ps);
            BitBlt(hdc, 0, 0, vw, vh, self.back_dc, 0, 0, SRCCOPY);
            EndPaint(self.hwnd, &ps);
        }
    }

    unsafe fn draw_size_badge(&self, g: GpGraphics) {
        let sw = (self.sel.right - self.sel.left).max(0);
        let sh = (self.sel.bottom - self.sel.top).max(0);
        let dpi = get_dpi_at_point(self.capture.vx + self.sel.left, self.capture.vy + self.sel.top);
        let scale_pct = (dpi * 100) / 96;
        let s = (dpi as f32 / 96.0).clamp(1.0, 4.0);

        let label = format!("{} × {} px · {}%", sw, sh, scale_pct);
        let bw = (label.len() as f32 * 7.5 + 16.0) * s;
        let bh = 24.0 * s;
        let bx = self.sel.left as f32;
        let mut by = self.sel.top as f32 - bh - 6.0 * s;
        if by < 4.0 {
            by = self.sel.top as f32 + 6.0 * s;
        }

        let mut bg: GpSolidFill = null_mut();
        GdipCreateSolidFill(argb(220, 24, 24, 28), &mut bg);
        if !bg.is_null() {
            GdipFillRectangle(g, bg, bx, by, bw, bh);
            GdipDeleteBrush(bg);
        }

        draw_ui_text(
            g,
            &label,
            bx + 8.0 * s,
            by + 4.0 * s,
            12.0 * s,
            argb(255, 245, 245, 247),
            false,
        );
    }

    unsafe fn draw_magnifier(&self, g: GpGraphics) {
        let mx = self.mouse_pos.x;
        let my = self.mouse_pos.y;
        let s = self.dpi_scale_at(mx, my);

        let grid = 11i32; // 11x11 physical pixels sampled
        let cell = (9.0 * s).round();
        let box_w = grid as f32 * cell;
        let box_h = grid as f32 * cell;
        let info_h = 38.0 * s;

        let mut ox = mx as f32 + 18.0 * s;
        let mut oy = my as f32 + 18.0 * s;
        if ox + box_w > self.capture.vw as f32 - 8.0 {
            ox = mx as f32 - box_w - 18.0 * s;
        }
        if oy + box_h + info_h > self.capture.vh as f32 - 8.0 {
            oy = my as f32 - box_h - info_h - 18.0 * s;
        }

        // Draw magnified pixels
        let half = grid / 2;
        for dy in -half..=half {
            for dx in -half..=half {
                let px = self.capture.get_pixel(mx + dx, my + dy);
                let r = ((px >> 16) & 0xFF) as u8;
                let gr = ((px >> 8) & 0xFF) as u8;
                let b = (px & 0xFF) as u8;
                let mut brush: GpSolidFill = null_mut();
                GdipCreateSolidFill(argb(255, r, gr, b), &mut brush);
                if !brush.is_null() {
                    GdipFillRectangle(
                        g,
                        brush,
                        ox + (dx + half) as f32 * cell,
                        oy + (dy + half) as f32 * cell,
                        cell,
                        cell,
                    );
                    GdipDeleteBrush(brush);
                }
            }
        }

        // Center pixel crosshair
        let mut cross_pen: GpPen = null_mut();
        GdipCreatePen1(argb(220, 0, 153, 255), (1.5 * s).max(1.0), UnitPixel, &mut cross_pen);
        if !cross_pen.is_null() {
            GdipDrawRectangle(
                g,
                cross_pen,
                ox + half as f32 * cell,
                oy + half as f32 * cell,
                cell,
                cell,
            );
            GdipDeletePen(cross_pen);
        }

        // Outer border & info bar
        let mut bg: GpSolidFill = null_mut();
        GdipCreateSolidFill(argb(230, 24, 24, 28), &mut bg);
        if !bg.is_null() {
            GdipFillRectangle(g, bg, ox, oy + box_h, box_w, info_h);
            GdipDeleteBrush(bg);
        }

        let mut frame_pen: GpPen = null_mut();
        GdipCreatePen1(argb(255, 90, 90, 100), (1.5 * s).max(1.0), UnitPixel, &mut frame_pen);
        if !frame_pen.is_null() {
            GdipDrawRectangle(g, frame_pen, ox, oy, box_w, box_h + info_h);
            GdipDeletePen(frame_pen);
        }

        let center_px = self.capture.get_pixel(mx, my);
        let r = (center_px >> 16) & 0xFF;
        let gr = (center_px >> 8) & 0xFF;
        let b = center_px & 0xFF;
        let line1 = format!("{}, {}", mx, my);
        let line2 = format!("#{:02X}{:02X}{:02X}  拖拽选区", r, gr, b);
        draw_ui_text(g, &line1, ox + 6.0 * s, oy + box_h + 3.0 * s, 10.5 * s, argb(255, 240, 240, 245), false);
        draw_ui_text(g, &line2, ox + 6.0 * s, oy + box_h + 19.0 * s, 10.0 * s, argb(255, 175, 180, 190), false);
    }

    unsafe fn draw_toolbar(&self, g: GpGraphics) {
        if self.buttons.is_empty() {
            return;
        }
        let s = self.dpi_scale_at(self.toolbar_rect.left, self.toolbar_rect.top);
        let tx = self.toolbar_rect.left as f32;
        let ty = self.toolbar_rect.top as f32;
        let tw = (self.toolbar_rect.right - self.toolbar_rect.left) as f32;
        let th = (self.toolbar_rect.bottom - self.toolbar_rect.top) as f32;

        // Toolbar background
        let mut bg: GpSolidFill = null_mut();
        GdipCreateSolidFill(argb(238, 30, 31, 36), &mut bg);
        if !bg.is_null() {
            GdipFillRectangle(g, bg, tx, ty, tw, th);
            GdipDeleteBrush(bg);
        }
        let mut border: GpPen = null_mut();
        GdipCreatePen1(argb(255, 68, 70, 80), (1.0 * s).max(1.0), UnitPixel, &mut border);
        if !border.is_null() {
            GdipDrawRectangle(g, border, tx, ty, tw, th);
            GdipDeletePen(border);
        }

        for btn in &self.buttons {
            let bx = btn.rect.left as f32;
            let by = btn.rect.top as f32;
            let bw = (btn.rect.right - btn.rect.left) as f32;
            let bh = (btn.rect.bottom - btn.rect.top) as f32;

            let is_active = match btn.id {
                ButtonId::Tool(t) => self.tool == t,
                ButtonId::Color(i) => self.color_idx == i,
                ButtonId::Size(i) => self.size_idx == i,
                _ => false,
            };
            let is_hover = self.hover_btn == Some(btn.id);

            if is_active || is_hover {
                let fill_col = if is_active {
                    argb(255, 0, 122, 255)
                } else {
                    argb(255, 58, 60, 70)
                };
                if !matches!(btn.id, ButtonId::Color(_)) {
                    let mut bfill: GpSolidFill = null_mut();
                    GdipCreateSolidFill(fill_col, &mut bfill);
                    if !bfill.is_null() {
                        GdipFillRectangle(g, bfill, bx, by, bw, bh);
                        GdipDeleteBrush(bfill);
                    }
                }
            }

            match btn.id {
                ButtonId::Tool(t) => {
                    let label = match t {
                        ToolKind::Pen => "画",
                        ToolKind::Rect => "框",
                        ToolKind::Ellipse => "圆",
                        ToolKind::Arrow => "↗",
                        ToolKind::Mosaic => "码",
                        ToolKind::Text => "T",
                        ToolKind::Select => "",
                    };
                    draw_ui_text(
                        g,
                        label,
                        bx + 7.5 * s,
                        by + 6.5 * s,
                        13.0 * s,
                        argb(255, 245, 245, 248),
                        true,
                    );
                }
                ButtonId::Color(i) => {
                    let d = 12.0 * s;
                    let cx = bx + (bw - d) / 2.0;
                    let cy = by + (bh - d) / 2.0;
                    let mut cfill: GpSolidFill = null_mut();
                    GdipCreateSolidFill(COLORS[i], &mut cfill);
                    if !cfill.is_null() {
                        GdipFillEllipse(g, cfill, cx, cy, d, d);
                        GdipDeleteBrush(cfill);
                    }
                    if is_active {
                        let mut ring: GpPen = null_mut();
                        GdipCreatePen1(argb(255, 255, 255, 255), (2.0 * s).max(1.5), UnitPixel, &mut ring);
                        if !ring.is_null() {
                            GdipDrawEllipse(g, ring, cx - 2.0 * s, cy - 2.0 * s, d + 4.0 * s, d + 4.0 * s);
                            GdipDeletePen(ring);
                        }
                    }
                }
                ButtonId::Size(i) => {
                    let d = (4.0 + i as f32 * 3.0) * s;
                    let cx = bx + (bw - d) / 2.0;
                    let cy = by + (bh - d) / 2.0;
                    let mut sfill: GpSolidFill = null_mut();
                    GdipCreateSolidFill(argb(255, 235, 235, 240), &mut sfill);
                    if !sfill.is_null() {
                        GdipFillEllipse(g, sfill, cx, cy, d, d);
                        GdipDeleteBrush(sfill);
                    }
                }
                ButtonId::Undo => {
                    draw_ui_text(g, "↩", bx + 9.0 * s, by + 6.0 * s, 14.0 * s, argb(255, 235, 235, 240), true);
                }
                ButtonId::Save => {
                    draw_ui_text(g, "存", bx + 9.0 * s, by + 6.5 * s, 13.0 * s, argb(255, 235, 235, 240), true);
                }
                ButtonId::Copy => {
                    let mut ok_bg: GpSolidFill = null_mut();
                    GdipCreateSolidFill(argb(255, 40, 167, 69), &mut ok_bg);
                    if !ok_bg.is_null() {
                        GdipFillRectangle(g, ok_bg, bx, by, bw, bh);
                        GdipDeleteBrush(ok_bg);
                    }
                    draw_ui_text(g, "✓", bx + 10.0 * s, by + 6.0 * s, 14.5 * s, argb(255, 255, 255, 255), true);
                }
                ButtonId::Cancel => {
                    draw_ui_text(g, "✕", bx + 10.0 * s, by + 6.5 * s, 13.5 * s, argb(255, 255, 110, 110), true);
                }
            }
        }
    }
}

impl Drop for OverlayState {
    fn drop(&mut self) {
        self.cancel_text_edit();
        unsafe {
            if !self.dim_dc.is_null() {
                SelectObject(self.dim_dc, self.dim_old);
                DeleteObject(self.dim_bmp);
                DeleteDC(self.dim_dc);
            }
            if !self.back_dc.is_null() {
                SelectObject(self.back_dc, self.back_old);
                DeleteObject(self.back_bmp);
                DeleteDC(self.back_dc);
            }
        }
    }
}

unsafe fn draw_ui_text(
    g: GpGraphics,
    text: &str,
    x: f32,
    y: f32,
    size: f32,
    color: ARGB,
    bold: bool,
) {
    let family_name = to_wide("Microsoft YaHei UI");
    let mut family: GpFontFamily = null_mut();
    GdipCreateFontFamilyFromName(family_name.as_ptr(), null_mut(), &mut family);
    if family.is_null() {
        return;
    }
    let style = if bold { FontStyleBold } else { FontStyleRegular };
    let mut font: GpFont = null_mut();
    GdipCreateFont(family, size, style, UnitPixel, &mut font);
    if !font.is_null() {
        let mut brush: GpSolidFill = null_mut();
        GdipCreateSolidFill(color, &mut brush);
        if !brush.is_null() {
            let wide = to_wide(text);
            let layout = GpRectF {
                X: x,
                Y: y,
                Width: 1000.0,
                Height: 200.0,
            };
            GdipDrawString(
                g,
                wide.as_ptr(),
                (wide.len() - 1) as i32,
                font,
                &layout,
                null_mut(),
                brush,
            );
            GdipDeleteBrush(brush);
        }
        GdipDeleteFont(font);
    }
    GdipDeleteFontFamily(family);
}

thread_local! {
    static STATE: RefCell<Option<OverlayState>> = const { RefCell::new(None) };
}

pub fn start_capture() {
    let already_open = STATE.with(|s| s.borrow().is_some());
    if already_open {
        return;
    }

    let capture = match ScreenCapture::capture_virtual_screen() {
        Some(c) => c,
        None => return,
    };

    unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let cls_name = to_wide("SnapLiteOverlayClass");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as UINT,
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_CROSS as *const u16),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: cls_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let vx = capture.vx;
        let vy = capture.vy;
        let vw = capture.vw;
        let vh = capture.vh;
        let title = to_wide("SnapLite Overlay");

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }

        if let Some(st) = OverlayState::new(hwnd, capture) {
            STATE.with(|s| {
                *s.borrow_mut() = Some(st);
            });
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                vx,
                vy,
                vw,
                vh,
                SWP_SHOWWINDOW,
            );
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
            InvalidateRect(hwnd, null_mut(), FALSE);
        } else {
            DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn text_edit_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig = GetWindowLongPtrW(hwnd, -21);
    if msg == WM_KEYDOWN {
        let vk = wparam as i32;
        if vk == VK_RETURN {
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    st.commit_text_edit();
                    InvalidateRect(st.hwnd, null_mut(), FALSE);
                }
            });
            return 0;
        } else if vk == VK_ESCAPE {
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    st.cancel_text_edit();
                    InvalidateRect(st.hwnd, null_mut(), FALSE);
                }
            });
            return 0;
        }
    }
    CallWindowProcW(orig, hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            STATE.with(|s| {
                if let Ok(mut guard) = s.try_borrow_mut() {
                    if let Some(ref mut st) = *guard {
                        st.paint();
                    }
                }
            });
            0
        }
        WM_CTLCOLOREDIT => {
            let mut res: LRESULT = 0;
            STATE.with(|s| {
                if let Ok(guard) = s.try_borrow() {
                    if let Some(ref st) = *guard {
                        let hdc = wparam as HDC;
                        SetTextColor(hdc, 0x00FF_FFFF);
                        SetBkColor(hdc, 0x0022_2222);
                        res = st.text_brush as LRESULT;
                    }
                }
            });
            if res != 0 {
                return res;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let code = ((wparam >> 16) & 0xFFFF) as WORD;
            if code == EN_KILLFOCUS {
                STATE.with(|s| {
                    if let Ok(mut guard) = s.try_borrow_mut() {
                        if let Some(ref mut st) = *guard {
                            st.commit_text_edit();
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        }
                    }
                });
            }
            0
        }
        WM_SETCURSOR => {
            let cursor_id = STATE.with(|s| {
                let borrow = s.borrow();
                let st = match borrow.as_ref() {
                    Some(x) => x,
                    None => return IDC_CROSS,
                };
                let pt = st.mouse_pos;
                if st.has_selection && OverlayState::point_in_rect(pt, st.toolbar_rect) {
                    return IDC_ARROW;
                }
                if let Some(h) = st.hit_test_handle(pt) {
                    return match h {
                        0 | 4 => IDC_SIZENWSE,
                        2 | 6 => IDC_SIZENESW,
                        1 | 5 => IDC_SIZENS,
                        _ => IDC_SIZEWE,
                    };
                }
                if st.has_selection && OverlayState::point_in_rect(pt, st.sel) {
                    return match st.tool {
                        ToolKind::Select => IDC_SIZEALL,
                        ToolKind::Text => IDC_IBEAM,
                        _ => IDC_CROSS,
                    };
                }
                IDC_CROSS
            });
            SetCursor(LoadCursorW(null_mut(), cursor_id as *const u16));
            1
        }
        WM_LBUTTONDOWN => {
            let pt = POINT {
                x: loword(lparam),
                y: hiword(lparam),
            };
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    if !st.text_hwnd.is_null() {
                        st.commit_text_edit();
                    }

                    // Check toolbar click first
                    if let Some(btn_id) = st.hit_test_toolbar(pt) {
                        match btn_id {
                            ButtonId::Tool(t) => {
                                st.tool = if st.tool == t { ToolKind::Select } else { t };
                            }
                            ButtonId::Color(i) => st.color_idx = i,
                            ButtonId::Size(i) => st.size_idx = i,
                            ButtonId::Undo => {
                                st.annotations.pop();
                            }
                            ButtonId::Save => {
                                let composed = st.prepare_save();
                                drop(s_borrow);
                                run_save_dialog(hwnd, composed);
                                return;
                            }
                            ButtonId::Copy => {
                                st.finish_copy();
                                return;
                            }
                            ButtonId::Cancel => {
                                PostMessageW(hwnd, WM_CLOSE, 0, 0);
                                return;
                            }
                        }
                        InvalidateRect(hwnd, null_mut(), FALSE);
                        return;
                    }

                    if !st.has_selection {
                        st.drag_mode = DragMode::Selecting;
                        st.drag_start = pt;
                        st.sel = RECT {
                            left: pt.x,
                            top: pt.y,
                            right: pt.x,
                            bottom: pt.y,
                        };
                        st.has_selection = true;
                        SetCapture(hwnd);
                        InvalidateRect(hwnd, null_mut(), FALSE);
                        return;
                    }

                    if let Some(h) = st.hit_test_handle(pt) {
                        st.drag_mode = DragMode::Resizing(h);
                        st.drag_start = pt;
                        st.orig_sel = st.sel;
                        SetCapture(hwnd);
                        return;
                    }

                    if OverlayState::point_in_rect(pt, st.sel) {
                        if st.tool == ToolKind::Select {
                            st.drag_mode = DragMode::MovingSelection;
                            st.drag_start = pt;
                            st.orig_sel = st.sel;
                            SetCapture(hwnd);
                        } else if st.tool == ToolKind::Text {
                            st.start_text_edit(pt);
                        } else {
                            st.drag_mode = DragMode::Drawing;
                            st.drag_start = pt;
                            let col = COLORS[st.color_idx];
                            let ds = st.dpi_scale_at(pt.x, pt.y);
                            let w = WIDTHS[st.size_idx] * ds;
                            st.active_ann = Some(match st.tool {
                                ToolKind::Pen => Annotation::Pen {
                                    points: vec![pt],
                                    color: col,
                                    width: w,
                                },
                                ToolKind::Rect => Annotation::Rect {
                                    rect: normalize_rect(pt, pt),
                                    color: col,
                                    width: w,
                                },
                                ToolKind::Ellipse => Annotation::Ellipse {
                                    rect: normalize_rect(pt, pt),
                                    color: col,
                                    width: w,
                                },
                                ToolKind::Arrow => Annotation::Arrow {
                                    start: pt,
                                    end: pt,
                                    color: col,
                                    width: w,
                                },
                                ToolKind::Mosaic => Annotation::Mosaic {
                                    rect: normalize_rect(pt, pt),
                                    block_size: (WIDTHS[st.size_idx] * 2.5 * ds).round() as i32,
                                },
                                _ => Annotation::Pen {
                                    points: vec![pt],
                                    color: col,
                                    width: w,
                                },
                            });
                            SetCapture(hwnd);
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        }
                    }
                }
            });
            0
        }
        WM_MOUSEMOVE => {
            let pt = POINT {
                x: loword(lparam),
                y: hiword(lparam),
            };
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    st.mouse_pos = pt;
                    match st.drag_mode {
                        DragMode::None => {
                            let new_hover = st.hit_test_toolbar(pt);
                            if !st.has_selection || new_hover != st.hover_btn {
                                st.hover_btn = new_hover;
                                InvalidateRect(hwnd, null_mut(), FALSE);
                            }
                        }
                        DragMode::Selecting => {
                            st.sel = normalize_rect(st.drag_start, pt);
                            st.clamp_sel();
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        }
                        DragMode::MovingSelection => {
                            let dx = pt.x - st.drag_start.x;
                            let dy = pt.y - st.drag_start.y;
                            let w = st.orig_sel.right - st.orig_sel.left;
                            let h = st.orig_sel.bottom - st.orig_sel.top;
                            let nx = (st.orig_sel.left + dx).clamp(0, st.capture.vw - w);
                            let ny = (st.orig_sel.top + dy).clamp(0, st.capture.vh - h);
                            st.sel = RECT {
                                left: nx,
                                top: ny,
                                right: nx + w,
                                bottom: ny + h,
                            };
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        }
                        DragMode::Resizing(h) => {
                            let mut r = st.orig_sel;
                            let dx = pt.x - st.drag_start.x;
                            let dy = pt.y - st.drag_start.y;
                            if matches!(h, 0 | 6 | 7) {
                                r.left += dx;
                            }
                            if matches!(h, 2 | 3 | 4) {
                                r.right += dx;
                            }
                            if matches!(h, 0 | 1 | 2) {
                                r.top += dy;
                            }
                            if matches!(h, 4 | 5 | 6) {
                                r.bottom += dy;
                            }
                            st.sel = r;
                            st.clamp_sel();
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        }
                        DragMode::Drawing => {
                            let clamped = POINT {
                                x: pt.x.clamp(st.sel.left, st.sel.right),
                                y: pt.y.clamp(st.sel.top, st.sel.bottom),
                            };
                            if let Some(ref mut ann) = st.active_ann {
                                match ann {
                                    Annotation::Pen { points, .. } => points.push(clamped),
                                    Annotation::Rect { rect, .. }
                                    | Annotation::Ellipse { rect, .. }
                                    | Annotation::Mosaic { rect, .. } => {
                                        *rect = normalize_rect(st.drag_start, clamped);
                                    }
                                    Annotation::Arrow { end, .. } => *end = clamped,
                                    Annotation::Text { .. } => {}
                                }
                                InvalidateRect(hwnd, null_mut(), FALSE);
                            }
                        }
                    }
                }
            });
            0
        }
        WM_LBUTTONUP => {
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    if st.drag_mode != DragMode::None {
                        ReleaseCapture();
                        if st.drag_mode == DragMode::Selecting {
                            if st.sel.right - st.sel.left < 4 || st.sel.bottom - st.sel.top < 4 {
                                st.has_selection = false;
                            }
                        } else if st.drag_mode == DragMode::Drawing {
                            if let Some(ann) = st.active_ann.take() {
                                st.annotations.push(ann);
                            }
                        }
                        st.drag_mode = DragMode::None;
                        InvalidateRect(hwnd, null_mut(), FALSE);
                    }
                }
            });
            0
        }
        WM_LBUTTONDBLCLK => {
            let pt = POINT {
                x: loword(lparam),
                y: hiword(lparam),
            };
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    if st.has_selection
                        && st.tool == ToolKind::Select
                        && OverlayState::point_in_rect(pt, st.sel)
                        && !OverlayState::point_in_rect(pt, st.toolbar_rect)
                    {
                        st.finish_copy();
                    }
                }
            });
            0
        }
        WM_RBUTTONUP => {
            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    if !st.text_hwnd.is_null() {
                        st.cancel_text_edit();
                        InvalidateRect(hwnd, null_mut(), FALSE);
                        return;
                    }
                    if st.has_selection {
                        st.has_selection = false;
                        st.annotations.clear();
                        st.active_ann = None;
                        st.tool = ToolKind::Select;
                        InvalidateRect(hwnd, null_mut(), FALSE);
                    } else {
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    }
                }
            });
            0
        }
        WM_KEYDOWN => {
            let vk = wparam as i32;
            let ctrl = (GetKeyState(VK_CONTROL) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(VK_SHIFT) as u16 & 0x8000) != 0;

            STATE.with(|s| {
                let mut s_borrow = s.borrow_mut();
                if let Some(ref mut st) = *s_borrow {
                    if vk == VK_ESCAPE {
                        if !st.text_hwnd.is_null() {
                            st.cancel_text_edit();
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        } else {
                            PostMessageW(hwnd, WM_CLOSE, 0, 0);
                        }
                        return;
                    }
                    if vk == VK_RETURN {
                        st.finish_copy();
                        return;
                    }
                    if ctrl && vk == 'S' as i32 {
                        let composed = st.prepare_save();
                        drop(s_borrow);
                        run_save_dialog(hwnd, composed);
                        return;
                    }
                    if ctrl && vk == 'Z' as i32 {
                        st.annotations.pop();
                        InvalidateRect(hwnd, null_mut(), FALSE);
                        return;
                    }
                    if st.has_selection && st.text_hwnd.is_null() {
                        let step = if shift { 10 } else { 1 };
                        let (dx, dy) = match vk {
                            VK_LEFT => (-step, 0),
                            VK_RIGHT => (step, 0),
                            VK_UP => (0, -step),
                            VK_DOWN => (0, step),
                            _ => (0, 0),
                        };
                        if dx != 0 || dy != 0 {
                            let w = st.sel.right - st.sel.left;
                            let h = st.sel.bottom - st.sel.top;
                            let nx = (st.sel.left + dx).clamp(0, st.capture.vw - w);
                            let ny = (st.sel.top + dy).clamp(0, st.capture.vh - h);
                            st.sel = RECT {
                                left: nx,
                                top: ny,
                                right: nx + w,
                                bottom: ny + h,
                            };
                            InvalidateRect(hwnd, null_mut(), FALSE);
                        }
                    }
                }
            });
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            STATE.with(|s| {
                *s.borrow_mut() = None;
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn run_save_dialog(hwnd: HWND, composed: Option<crate::export::ComposedBitmap>) {
    let composed = match composed {
        Some(c) => c,
        None => return,
    };
    ShowWindow(hwnd, SW_HIDE);
    let saved = save_to_file(null_mut(), &composed);
    if saved {
        DestroyWindow(hwnd);
    } else {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}
