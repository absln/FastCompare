//! 明 / 暗两套主题。
//!
//! 界面里的颜色到处是硬编码的色号（`0x14161a` 这样的），逐个换成本太高，
//! 所以只在最后一步统一过一遍：暗色主题原样返回，明色把亮度整体翻过来
//! （近黑的底变近白、近白的字变近黑），色相和饱和度不动。
//! 这样界面上所有颜色——包括语法着色的色号——自动跟着换，不会出现「一块黑一块白」。

use std::sync::atomic::{AtomicBool, Ordering};

static LIGHT: AtomicBool = AtomicBool::new(false);

pub fn set_light(light: bool) {
    LIGHT.store(light, Ordering::Relaxed);
}

pub fn is_light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// 把一个 0xRRGGBB 色号按当前主题映射：暗色原样，明色亮度翻转。
pub fn map(hex: u32, light: bool) -> u32 {
    if !light {
        return hex;
    }
    let (h, s, l) = to_hsl(hex);
    from_hsl(h, s, 1.0 - l)
}

/// 当前主题下的色号（界面统一走这一条）。
pub fn color(hex: u32) -> u32 {
    map(hex, is_light())
}

fn to_hsl(hex: u32) -> (f32, f32, f32) {
    let r = ((hex >> 16) & 0xff) as f32 / 255.0;
    let g = ((hex >> 8) & 0xff) as f32 / 255.0;
    let b = (hex & 0xff) as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f32, s: f32, l: f32) -> u32 {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let px = |value: f32| -> u32 { ((value + m).clamp(0.0, 1.0) * 255.0).round() as u32 };
    (px(r1) << 16) | (px(g1) << 8) | px(b1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luma(hex: u32) -> f32 {
        let (_, _, l) = to_hsl(hex);
        l
    }

    #[test]
    fn dark_theme_passes_colors_through() {
        assert_eq!(map(0x14161a, false), 0x14161a);
        assert_eq!(map(0xffffff, false), 0xffffff);
    }

    #[test]
    fn light_theme_flips_lightness() {
        // 近黑的底色变近白，近白的字变近黑。
        assert!(luma(map(0x14161a, true)) > 0.85);
        assert!(luma(map(0xe6e8eb, true)) < 0.15);
        // 明暗层次不能丢：panels 仍比背景亮一点点。
        assert!(luma(map(0x1b1e24, true)) < luma(map(0x14161a, true)));
    }

    #[test]
    fn flipping_twice_returns_the_same_color() {
        for hex in [0x14161a, 0x3d7eff, 0xe0a55c, 0x2c313a, 0x8fc46a, 0x123456] {
            let back = map(map(hex, true), true);
            assert_eq!(back, hex, "{hex:06x} -> {back:06x}");
        }
    }

    #[test]
    fn accent_stays_blue_and_readable() {
        let accent = map(0x3d7eff, true);
        let (h, s, l) = to_hsl(accent);
        assert!((h - 219.0).abs() < 3.0, "色相基本不变，实际 {h}");
        assert!(s > 0.6, "饱和度还在，实际 {s}");
        assert!(l > 0.25 && l < 0.6, "亮度够深，白底上看得清，实际 {l}");
    }
}
