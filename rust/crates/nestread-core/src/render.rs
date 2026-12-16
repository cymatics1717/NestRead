//! Page rasterisation: draw a laid-out page (background, table rules, images,
//! shaped text) into an RGBA buffer at a caller-chosen pixel scale.

use cosmic_text::Color as CtColor;

use crate::layout::{DrawItem, ImageSource, PageLayout};
use crate::store::BookStore;
use crate::text::{RunStyle, TextEngine};

#[derive(Debug, Clone, Copy)]
pub struct PageColors {
    pub bg: [u8; 3],
    pub fg: [u8; 3],
    pub link: [u8; 3],
}

impl PageColors {
    pub fn light() -> PageColors {
        PageColors { bg: [247, 243, 236], fg: [42, 38, 34], link: [47, 107, 154] }
    }
    pub fn dark() -> PageColors {
        PageColors { bg: [22, 24, 27], fg: [230, 226, 218], link: [138, 180, 248] }
    }
}

pub struct RenderedPage {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

fn blend_px(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, rgb: [u8; 3], a: f32) {
    if x < 0 || y < 0 || x as u32 >= w || y as u32 >= h || a <= 0.0 {
        return;
    }
    let i = ((y as u32 * w + x as u32) * 4) as usize;
    let a = a.clamp(0.0, 1.0);
    for c in 0..3 {
        let dst = buf[i + c] as f32;
        buf[i + c] = (rgb[c] as f32 * a + dst * (1.0 - a)).round() as u8;
    }
    buf[i + 3] = 255;
}

fn fill_rect(
    buf: &mut [u8],
    w: u32,
    h: u32,
    x: f32,
    y: f32,
    rw: f32,
    rh: f32,
    rgb: [u8; 3],
) {
    let x0 = (x.round() as i32).max(0);
    let y0 = (y.round() as i32).max(0);
    let x1 = ((x + rw).round() as i32).min(w as i32);
    let y1 = ((y + rh).round() as i32).min(h as i32);
    for yy in y0..y1 {
        for xx in x0..x1 {
            let i = ((yy as u32 * w + xx as u32) * 4) as usize;
            buf[i] = rgb[0];
            buf[i + 1] = rgb[1];
            buf[i + 2] = rgb[2];
            buf[i + 3] = 255;
        }
    }
}

fn stroke_rect(buf: &mut [u8], w: u32, h: u32, x: f32, y: f32, rw: f32, rh: f32, rgb: [u8; 3]) {
    let t = 1.0f32;
    fill_rect(buf, w, h, x, y, rw, t.max(1.0).min(rh.max(1.0)), rgb);
    fill_rect(buf, w, h, x, y + rh - 1.0, rw, 1.0, rgb);
    fill_rect(buf, w, h, x, y, 1.0, rh, rgb);
    fill_rect(buf, w, h, x + rw - 1.0, y, 1.0, rh, rgb);
}

/// Render `page` at `scale` (physical/logical pixels). Logical page size is
/// taken from the layout; the output buffer is exactly that times scale.
pub fn render_page(
    page: &PageLayout,
    engine: &mut TextEngine,
    store: &BookStore,
    scale: f32,
    colors: PageColors,
) -> RenderedPage {
    let scale = scale.max(0.25);
    let w = ((page.width * scale).round() as u32).max(1);
    let h = ((page.height * scale).round() as u32).max(1);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for i in 0..(w * h) as usize {
        buf[i * 4] = colors.bg[0];
        buf[i * 4 + 1] = colors.bg[1];
        buf[i * 4 + 2] = colors.bg[2];
        buf[i * 4 + 3] = 255;
    }
    let s = scale;
    for item in &page.items {
        match item {
            DrawItem::Rect { x, y, w: rw, h: rh, fill, border } => {
                if let Some(f) = fill {
                    fill_rect(&mut buf, w, h, x * s, y * s, rw * s, rh * s, *f);
                }
                if let Some(b) = border {
                    stroke_rect(&mut buf, w, h, x * s, y * s, rw * s, rh * s, *b);
                }
            }
            DrawItem::Image { x, y, w: iw, h: ih, source } => {
                let img = match source {
                    ImageSource::Entry(rel) => store.image_entry(rel),
                    ImageSource::Bytes(bytes) => image::load_from_memory(bytes)
                        .ok()
                        .map(std::sync::Arc::new),
                };
                if let Some(img) = img {
                    let pw = ((iw * s).round() as u32).max(1);
                    let ph = ((ih * s).round() as u32).max(1);
                    let resized = img
                        .resize_exact(pw, ph, image::imageops::FilterType::Triangle)
                        .to_rgba8();
                    let ox = (x * s).round() as i32;
                    let oy = (y * s).round() as i32;
                    for py in 0..ph as i32 {
                        for px in 0..pw as i32 {
                            let src = resized.get_pixel(px as u32, py as u32);
                            let a = src[3] as f32 / 255.0;
                            blend_px(&mut buf, w, h, ox + px, oy + py, [src[0], src[1], src[2]], a);
                        }
                    }
                }
            }
            DrawItem::TextLine { x, y, width_box, base_size, line_height, align: _, fragments } => {
                // Tint link runs with the theme link colour when the chapter
                // didn't specify its own colour.
                let adjusted: Vec<(String, RunStyle)> = fragments
                    .iter()
                    .map(|(t, st)| {
                        let mut st = st.clone();
                        if st.link.is_some() && st.color.is_none() {
                            st.color = Some(colors.link);
                        }
                        (t.clone(), st)
                    })
                    .collect();
                let ox = (x * s).round() as i32;
                let oy = (y * s).round() as i32;
                engine.draw_line(
                    &adjusted,
                    width_box * s,
                    base_size * s,
                    line_height * s,
                    ox,
                    oy,
                    CtColor::rgb(colors.fg[0], colors.fg[1], colors.fg[2]),
                    |px, py, pw, ph, c| {
                        let a = c.a() as f32 / 255.0;
                        let rgb = if c.r() == 0 && c.g() == 0 && c.b() == 0 && {
                            // cosmic encodes coverage in alpha with the
                            // glyph colour's rgb preserved; black is a legit
                            // colour too, so just use rgb as-is.
                            true
                        } { [c.r(), c.g(), c.b()] } else { [c.r(), c.g(), c.b()] };
                        for yy in 0..ph as i32 {
                            for xx in 0..pw as i32 {
                                blend_px(&mut buf, w, h, px + xx, py + yy, rgb, a);
                            }
                        }
                    },
                );
            }
        }
    }
    // Link underlines from the layout's link rects (baseline approx).
    for link in &page.links {
        let ly = link.y + link.h * 0.82;
        fill_rect(&mut buf, w, h, link.x * s, ly * s, link.w * s, (1.0 * s).max(1.0), colors.link);
    }
    RenderedPage { rgba: buf, width: w, height: h }
}
