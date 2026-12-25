use crate::capture::ScreenCapture;
use crate::win32::*;
use std::ptr::null_mut;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolKind {
    Select,
    Pen,
    Rect,
    Ellipse,
    Arrow,
    Mosaic,
    Text,
}

#[derive(Clone, Debug)]
pub enum Annotation {
    Pen {
        points: Vec<POINT>,
        color: ARGB,
        width: f32,
    },
    Rect {
        rect: RECT,
        color: ARGB,
        width: f32,
    },
    Ellipse {
        rect: RECT,
        color: ARGB,
        width: f32,
    },
    Arrow {
        start: POINT,
        end: POINT,
        color: ARGB,
        width: f32,
    },
    Mosaic {
        rect: RECT,
        block_size: i32,
    },
    Text {
        pos: POINT,
        text: String,
        color: ARGB,
        font_size: f32,
    },
}

pub fn normalize_rect(a: POINT, b: POINT) -> RECT {
    RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x),
        bottom: a.y.max(b.y),
    }
}

/// Render all annotations onto `hdc` with coordinate offset `(offset_x, offset_y)`.
/// When drawing on the overlay, offset is `(0, 0)` and `clip_rect` is the selection rect.
/// When exporting to the final cropped bitmap, offset is `(-sel.left, -sel.top)` and `clip_rect` is `(0, 0, sel_w, sel_h)`.
pub fn render_annotations(
    hdc: HDC,
    annotations: &[Annotation],
    capture: &ScreenCapture,
    offset_x: i32,
    offset_y: i32,
    clip_rect: RECT,
) {
    if annotations.is_empty() {
        return;
    }

    unsafe {
        let mut g: GpGraphics = null_mut();
        if GdipCreateFromHDC(hdc, &mut g) != 0 || g.is_null() {
            return;
        }
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);

        let cw = (clip_rect.right - clip_rect.left).max(0) as f32;
        let ch = (clip_rect.bottom - clip_rect.top).max(0) as f32;
        GdipSetClipRect(g, clip_rect.left as f32, clip_rect.top as f32, cw, ch, 0);

        for ann in annotations {
            match ann {
                Annotation::Mosaic { rect, block_size } => {
                    draw_mosaic(g, capture, *rect, *block_size, offset_x, offset_y);
                }
                Annotation::Pen {
                    points,
                    color,
                    width,
                } => {
                    if points.len() >= 2 {
                        let mut pen: GpPen = null_mut();
                        GdipCreatePen1(*color, *width, UnitPixel, &mut pen);
                        if !pen.is_null() {
                            GdipSetPenStartCap(pen, LineCapRound);
                            GdipSetPenEndCap(pen, LineCapRound);
                            GdipSetPenLineJoin(pen, LineJoinRound);
                            let pts: Vec<GpPointF> = points
                                .iter()
                                .map(|p| GpPointF {
                                    X: (p.x + offset_x) as f32,
                                    Y: (p.y + offset_y) as f32,
                                })
                                .collect();
                            GdipDrawLines(g, pen, pts.as_ptr(), pts.len() as i32);
                            GdipDeletePen(pen);
                        }
                    } else if points.len() == 1 {
                        let mut brush: GpSolidFill = null_mut();
                        GdipCreateSolidFill(*color, &mut brush);
                        if !brush.is_null() {
                            let r = *width / 2.0;
                            GdipFillEllipse(
                                g,
                                brush,
                                (points[0].x + offset_x) as f32 - r,
                                (points[0].y + offset_y) as f32 - r,
                                *width,
                                *width,
                            );
                            GdipDeleteBrush(brush);
                        }
                    }
                }
                Annotation::Rect { rect, color, width } => {
                    let x = (rect.left + offset_x) as f32;
                    let y = (rect.top + offset_y) as f32;
                    let w = (rect.right - rect.left) as f32;
                    let h = (rect.bottom - rect.top) as f32;
                    if w > 0.5 && h > 0.5 {
                        let mut pen: GpPen = null_mut();
                        GdipCreatePen1(*color, *width, UnitPixel, &mut pen);
                        if !pen.is_null() {
                            GdipSetPenLineJoin(pen, LineJoinRound);
                            GdipDrawRectangle(g, pen, x, y, w, h);
                            GdipDeletePen(pen);
                        }
                    }
                }
                Annotation::Ellipse { rect, color, width } => {
                    let x = (rect.left + offset_x) as f32;
                    let y = (rect.top + offset_y) as f32;
                    let w = (rect.right - rect.left) as f32;
                    let h = (rect.bottom - rect.top) as f32;
                    if w > 0.5 && h > 0.5 {
                        let mut pen: GpPen = null_mut();
                        GdipCreatePen1(*color, *width, UnitPixel, &mut pen);
                        if !pen.is_null() {
                            GdipDrawEllipse(g, pen, x, y, w, h);
                            GdipDeletePen(pen);
                        }
                    }
                }
                Annotation::Arrow {
                    start,
                    end,
                    color,
                    width,
                } => {
                    draw_arrow(
                        g,
                        (start.x + offset_x) as f32,
                        (start.y + offset_y) as f32,
                        (end.x + offset_x) as f32,
                        (end.y + offset_y) as f32,
                        *color,
                        *width,
                    );
                }
                Annotation::Text {
                    pos,
                    text,
                    color,
                    font_size,
                } => {
                    if !text.is_empty() {
                        draw_text(
                            g,
                            text,
                            (pos.x + offset_x) as f32,
                            (pos.y + offset_y) as f32,
                            *color,
                            *font_size,
                        );
                    }
                }
            }
        }

        GdipResetClip(g);
        GdipDeleteGraphics(g);
    }
}

unsafe fn draw_mosaic(
    g: GpGraphics,
    capture: &ScreenCapture,
    rect: RECT,
    block_size: i32,
    offset_x: i32,
    offset_y: i32,
) {
    let bs = block_size.max(4);
    let x0 = rect.left.max(0);
    let y0 = rect.top.max(0);
    let x1 = rect.right.min(capture.vw);
    let y1 = rect.bottom.min(capture.vh);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    // Align blocks to grid so overlapping mosaic strokes blend seamlessly
    let start_bx = (x0 / bs) * bs;
    let start_by = (y0 / bs) * bs;

    let mut by = start_by;
    while by < y1 {
        let mut bx = start_bx;
        while bx < x1 {
            let rx0 = bx.max(x0);
            let ry0 = by.max(y0);
            let rx1 = (bx + bs).min(x1);
            let ry1 = (by + bs).min(y1);
            if rx1 > rx0 && ry1 > ry0 {
                let sample_x = (rx0 + rx1) / 2;
                let sample_y = (ry0 + ry1) / 2;
                let px = capture.get_pixel(sample_x, sample_y);
                let r = ((px >> 16) & 0xFF) as u8;
                let gr = ((px >> 8) & 0xFF) as u8;
                let b = (px & 0xFF) as u8;
                let mut brush: GpSolidFill = null_mut();
                GdipCreateSolidFill(argb(255, r, gr, b), &mut brush);
                if !brush.is_null() {
                    GdipFillRectangle(
                        g,
                        brush,
                        (rx0 + offset_x) as f32,
                        (ry0 + offset_y) as f32,
                        (rx1 - rx0) as f32,
                        (ry1 - ry0) as f32,
                    );
                    GdipDeleteBrush(brush);
                }
            }
            bx += bs;
        }
        by += bs;
    }
}

unsafe fn draw_arrow(
    g: GpGraphics,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    color: ARGB,
    width: f32,
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 2.0 {
        return;
    }

    let head_len = (width * 3.5).max(12.0).min(len * 0.6);
    let head_half_w = head_len * 0.45;
    let ux = dx / len;
    let uy = dy / len;

    // Shorten shaft so it doesn't poke past the arrow tip
    let shaft_end_x = x2 - ux * (head_len * 0.65);
    let shaft_end_y = y2 - uy * (head_len * 0.65);

    let mut pen: GpPen = null_mut();
    GdipCreatePen1(color, width, UnitPixel, &mut pen);
    if !pen.is_null() {
        GdipSetPenStartCap(pen, LineCapRound);
        GdipDrawLine(g, pen, x1, y1, shaft_end_x, shaft_end_y);
        GdipDeletePen(pen);
    }

    // Triangle arrowhead
    let base_x = x2 - ux * head_len;
    let base_y = y2 - uy * head_len;
    let px = -uy;
    let py = ux;

    let pts = [
        GpPointF { X: x2, Y: y2 },
        GpPointF {
            X: base_x + px * head_half_w,
            Y: base_y + py * head_half_w,
        },
        GpPointF {
            X: base_x - px * head_half_w,
            Y: base_y - py * head_half_w,
        },
    ];

    let mut brush: GpSolidFill = null_mut();
    GdipCreateSolidFill(color, &mut brush);
    if !brush.is_null() {
        GdipFillPolygon(g, brush, pts.as_ptr(), 3, 0);
        GdipDeleteBrush(brush);
    }
}

unsafe fn draw_text(
    g: GpGraphics,
    text: &str,
    x: f32,
    y: f32,
    color: ARGB,
    font_size: f32,
) {
    let family_name = to_wide("Microsoft YaHei UI");
    let mut family: GpFontFamily = null_mut();
    if GdipCreateFontFamilyFromName(family_name.as_ptr(), null_mut(), &mut family) != 0
        || family.is_null()
    {
        let fallback = to_wide("Arial");
        GdipCreateFontFamilyFromName(fallback.as_ptr(), null_mut(), &mut family);
    }
    if family.is_null() {
        return;
    }

    let mut font: GpFont = null_mut();
    GdipCreateFont(family, font_size, FontStyleBold, UnitPixel, &mut font);
    if !font.is_null() {
        let mut brush: GpSolidFill = null_mut();
        GdipCreateSolidFill(color, &mut brush);
        if !brush.is_null() {
            let wide = to_wide(text);
            let layout = GpRectF {
                X: x,
                Y: y,
                Width: 4000.0,
                Height: 4000.0,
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
