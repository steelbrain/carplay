//! Letterboxing: where the CarPlay screen sits inside the window, and how window coordinates
//! map back to screen pixels.

/// The largest rectangle with the content's aspect ratio that fits, centered, in an area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Letterbox {
    content_width: u32,
    content_height: u32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// An integer rectangle (for the renderer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl Letterbox {
    /// Fits `content` (the CarPlay screen size) into `area` (window or drawable size).
    /// Returns `None` if any dimension is zero.
    pub fn fit(
        content_width: u32,
        content_height: u32,
        area_width: u32,
        area_height: u32,
    ) -> Option<Self> {
        if content_width == 0 || content_height == 0 || area_width == 0 || area_height == 0 {
            return None;
        }
        let (cw, ch) = (f64::from(content_width), f64::from(content_height));
        let (aw, ah) = (f64::from(area_width), f64::from(area_height));
        let scale = (aw / cw).min(ah / ch);
        let width = (cw * scale).min(aw);
        let height = (ch * scale).min(ah);
        Some(Self {
            content_width,
            content_height,
            x: (aw - width) / 2.0,
            y: (ah - height) / 2.0,
            width,
            height,
        })
    }

    /// The content rectangle rounded to whole pixels.
    pub fn rect(&self) -> PixelRect {
        let x = self.x.round();
        let y = self.y.round();
        let right = (self.x + self.width).round();
        let bottom = (self.y + self.height).round();
        PixelRect {
            x: f64_to_i32(x),
            y: f64_to_i32(y),
            width: f64_to_u32(right - x),
            height: f64_to_u32(bottom - y),
        }
    }

    /// Maps an area point to content pixels, or `None` if it falls in the black bars.
    pub fn map(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        let u = (x - self.x) / self.width;
        let v = (y - self.y) / self.height;
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return None;
        }
        Some(self.content_point(u, v))
    }

    /// Maps an area point to content pixels, clamping points outside to the nearest edge.
    /// Used for moves and releases of a touch that started inside.
    pub fn map_clamped(&self, x: f64, y: f64) -> (u16, u16) {
        let u = ((x - self.x) / self.width).clamp(0.0, 1.0);
        let v = ((y - self.y) / self.height).clamp(0.0, 1.0);
        let u = if u.is_nan() { 0.0 } else { u };
        let v = if v.is_nan() { 0.0 } else { v };
        self.content_point(u, v)
    }

    /// `u`, `v` in `0.0..=1.0`.
    fn content_point(&self, u: f64, v: f64) -> (u16, u16) {
        let max_x = self.content_width.saturating_sub(1);
        let max_y = self.content_height.saturating_sub(1);
        let px = f64_to_u32((u * f64::from(self.content_width)).floor()).min(max_x);
        let py = f64_to_u32((v * f64::from(self.content_height)).floor()).min(max_y);
        (
            u16::try_from(px).unwrap_or(u16::MAX),
            u16::try_from(py).unwrap_or(u16::MAX),
        )
    }
}

/// Saturating float to `i32` (the `as` cast saturates and maps NaN to 0).
#[allow(clippy::cast_possible_truncation)]
fn f64_to_i32(value: f64) -> i32 {
    value as i32
}

/// Saturating float to `u32` (the `as` cast saturates and maps NaN and negatives to 0).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f64_to_u32(value: f64) -> u32 {
    value as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_aspect_fills_area() {
        let lb = Letterbox::fit(800, 480, 1600, 960).unwrap();
        assert_eq!(
            lb.rect(),
            PixelRect {
                x: 0,
                y: 0,
                width: 1600,
                height: 960
            }
        );
        assert_eq!(lb.map(0.0, 0.0), Some((0, 0)));
        assert_eq!(lb.map(1599.9, 959.9), Some((799, 479)));
        assert_eq!(lb.map(800.0, 480.0), Some((400, 240)));
    }

    #[test]
    fn pillarbox_wide_window() {
        // 800x480 (5:3) in 1920x1080 (16:9): scale 2.25, 1800x1080 at x = 60.
        let lb = Letterbox::fit(800, 480, 1920, 1080).unwrap();
        assert_eq!(
            lb.rect(),
            PixelRect {
                x: 60,
                y: 0,
                width: 1800,
                height: 1080
            }
        );
        assert_eq!(lb.map(59.0, 500.0), None);
        assert_eq!(lb.map(1860.0, 500.0), None);
        assert_eq!(lb.map(60.0, 0.0), Some((0, 0)));
        assert_eq!(lb.map(960.0, 540.0), Some((400, 240)));
        assert_eq!(lb.map_clamped(0.0, 2000.0), (0, 479));
        assert_eq!(lb.map_clamped(5000.0, -10.0), (799, 0));
    }

    #[test]
    fn letterbox_tall_window() {
        // 1920x720 (8:3) in 1024x768: scale 0.5333, 1024x384 at y = 192.
        let lb = Letterbox::fit(1920, 720, 1024, 768).unwrap();
        assert_eq!(
            lb.rect(),
            PixelRect {
                x: 0,
                y: 192,
                width: 1024,
                height: 384
            }
        );
        assert_eq!(lb.map(512.0, 191.0), None);
        assert_eq!(lb.map(512.0, 192.0), Some((960, 0)));
        assert_eq!(lb.map(1023.0, 575.0), Some((1918, 718)));
        assert_eq!(lb.map(512.0, 576.0), None);
    }

    #[test]
    fn downscaled_window_maps_to_full_resolution() {
        // 1280x720 shown in a 640x360 window: each window pixel covers 2x2 screen pixels.
        let lb = Letterbox::fit(1280, 720, 640, 360).unwrap();
        assert_eq!(lb.map(320.0, 180.0), Some((640, 360)));
        assert_eq!(lb.map(639.5, 359.5), Some((1279, 719)));
    }

    #[test]
    fn degenerate_sizes() {
        assert!(Letterbox::fit(0, 480, 100, 100).is_none());
        assert!(Letterbox::fit(800, 480, 100, 0).is_none());
        let lb = Letterbox::fit(800, 480, 1, 1).unwrap();
        assert_eq!(lb.map_clamped(f64::NAN, f64::NAN), (0, 0));
    }
}
