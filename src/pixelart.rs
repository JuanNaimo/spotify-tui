use image::imageops::FilterType;
use image::DynamicImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::widgets::Widget;

pub const MAX_GRID: u32 = 16;
const MIN_GRID: u32 = 6;
const LEVELS: u32 = 8;

pub struct PixelArt {
    source: DynamicImage,
    cache: Option<(u32, Vec<[u8; 3]>)>,
}

impl PixelArt {
    pub fn new(source: DynamicImage) -> Self {
        Self { source, cache: None }
    }

    pub fn grid(&mut self, n: u32) -> &[[u8; 3]] {
        if self.cache.as_ref().map(|(size, _)| *size) != Some(n) {
            self.cache = Some((n, pixelate(&self.source, n)));
        }
        &self.cache.as_ref().expect("cache recién cargada").1
    }
}

pub fn pixelate(img: &DynamicImage, n: u32) -> Vec<[u8; 3]> {
    let small = img.resize_exact(n, n, FilterType::Triangle).to_rgb8();
    small.pixels().map(|p| [posterize(p[0]), posterize(p[1]), posterize(p[2])]).collect()
}

fn posterize(v: u8) -> u8 {
    let step = 255.0 / (LEVELS - 1) as f32;
    ((v as f32 / step).round() * step).round().clamp(0.0, 255.0) as u8
}

pub fn layout(area: Rect) -> Option<(u32, u16)> {
    let fit = (area.width as u32 / 2).min(area.height as u32);
    if fit < MIN_GRID {
        return None;
    }
    let n = fit.min(MAX_GRID);
    let scale = ((area.width as u32 / (2 * n)).min(area.height as u32 / n)).max(1) as u16;
    Some((n, scale))
}

pub struct PixelArtWidget<'a> {
    pub pixels: &'a [[u8; 3]],
    pub n: u32,
    pub scale: u16,
    pub ascii: bool,
}

const RAMP: [char; 8] = [':', '-', '=', '+', '*', '#', '%', '@'];

fn ascii_cell(px: [u8; 3]) -> Option<(char, Color)> {
    let lum = 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32;
    if lum < 20.0 {
        return None;
    }
    let ch = RAMP[((lum / 32.0) as usize).min(RAMP.len() - 1)];
    let max = px.iter().copied().max().unwrap_or(1).max(1) as u32;
    let scale = |v: u8| (v as u32 * 255 / max) as u8;
    Some((ch, Color::Rgb(scale(px[0]), scale(px[1]), scale(px[2]))))
}

impl Widget for PixelArtWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let n = self.n as u16;
        let w = n * 2 * self.scale;
        let h = n * self.scale;
        let x0 = area.x + area.width.saturating_sub(w) / 2;
        let y0 = area.y + area.height.saturating_sub(h) / 2;
        for (i, px) in self.pixels.iter().enumerate() {
            let col = (i as u16 % n) * 2 * self.scale;
            let row = (i as u16 / n) * self.scale;
            let color = Color::Rgb(px[0], px[1], px[2]);
            let glyph = if self.ascii { ascii_cell(*px) } else { None };
            for dy in 0..self.scale {
                for dx in 0..2 * self.scale {
                    let (x, y) = (x0 + col + dx, y0 + row + dy);
                    if x < area.right() && y < area.bottom() {
                        match (self.ascii, glyph) {
                            (false, _) => {
                                buf[(x, y)].set_char(' ').set_bg(color);
                            }
                            (true, Some((ch, fg))) => {
                                buf[(x, y)].set_char(ch).set_fg(fg);
                            }
                            (true, None) => {
                                buf[(x, y)].set_char(' ');
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn pixelate_returns_flat_palette_grid() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(64, 64, |x, _| Rgb([(x * 4) as u8, 100, 200])));
        let px = pixelate(&img, 8);
        assert_eq!(px.len(), 64);
        let allowed = [0u8, 36, 73, 109, 146, 182, 219, 255];
        assert!(px.iter().flatten().all(|v| allowed.contains(v)));
    }

    #[test]
    fn layout_picks_grid_and_integer_scale() {
        assert_eq!(layout(Rect::new(0, 0, 32, 16)), Some((16, 1)));
        assert_eq!(layout(Rect::new(0, 0, 70, 34)), Some((16, 2)));
        assert_eq!(layout(Rect::new(0, 0, 20, 10)), Some((10, 1)));
        assert_eq!(layout(Rect::new(0, 0, 8, 4)), None);
    }

    #[test]
    fn widget_fills_cells_with_pixel_colors() {
        let pixels = vec![[255, 0, 0]; 36];
        let area = Rect::new(0, 0, 12, 6);
        let mut buf = Buffer::empty(area);
        PixelArtWidget { pixels: &pixels, n: 6, scale: 1, ascii: false }.render(area, &mut buf);
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(255, 0, 0));
        assert_eq!(buf[(11, 5)].bg, Color::Rgb(255, 0, 0));

        let mut buf = Buffer::empty(area);
        let mut mixed = vec![[255, 0, 0]; 36];
        mixed[1] = [5, 5, 5];
        PixelArtWidget { pixels: &mixed, n: 6, scale: 1, ascii: true }.render(area, &mut buf);
        assert_eq!(buf[(0, 0)].symbol(), "=");
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(255, 0, 0));
        assert_eq!(buf[(2, 0)].symbol(), " ");
    }
}
