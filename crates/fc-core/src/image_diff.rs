//! 图片叠加与差异热力图。
//!
//! `image_info` 只读头部元数据，这里真的把像素解出来：逐像素比，把差异按
//! 「蓝 → 黄 → 红」上色写成一张 PNG（非差异处压暗），交给界面显示。
//! 尺寸不一致时把小的一侧缩放到大的那一侧再叠，缩放本身也报回界面。

use std::path::{Path, PathBuf};

/// 一张热力图：写到磁盘上的 PNG、尺寸，以及有多少像素不一样。
#[derive(Debug, Clone)]
pub struct Heatmap {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub differing: u64,
    /// 两边尺寸不同时把右图缩到左图尺寸后才叠：原始尺寸留在这里，界面好讲清楚。
    pub scaled: Option<((u32, u32), (u32, u32))>,
}

fn lerp(from: (u8, u8, u8), to: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let mix = |a: u8, b: u8| -> u8 {
        let value = a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0);
        value.round().clamp(0.0, 255.0) as u8
    };
    (mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
}

/// 算两张图的差异并写成热力图 PNG，落在 `out_dir` 里。
pub fn heatmap(left: &Path, right: &Path, out_dir: &Path) -> Result<Heatmap, String> {
    let a = image::open(left)
        .map_err(|err| format!("读不了左图 {}：{err}", left.display()))?
        .to_rgba8();
    let mut b = image::open(right)
        .map_err(|err| format!("读不了右图 {}：{err}", right.display()))?
        .to_rgba8();
    let (mut scaled, right_size) = (None, b.dimensions());
    if a.dimensions() != b.dimensions() {
        b = image::imageops::resize(
            &b,
            a.width(),
            a.height(),
            image::imageops::FilterType::Lanczos3,
        );
        scaled = Some((a.dimensions(), right_size));
    }

    let (width, height) = a.dimensions();
    let mut out = image::RgbaImage::new(width, height);
    let mut differing = 0u64;
    for (x, y, pa) in a.enumerate_pixels() {
        let pb = b.get_pixel(x, y);
        let diff: u32 = (0..3)
            .map(|i| (pa[i] as i32 - pb[i] as i32).unsigned_abs())
            .sum();
        let pixel = if diff == 0 {
            image::Rgba([22, 25, 30, 255])
        } else {
            differing += 1;
            // 单通道最大 255，三个通道最多 765：先归一，再做成两段渐变。
            let t = (diff as f32 / 240.0).min(1.0);
            let (r, g, bl) = if t < 0.5 {
                lerp((60, 90, 255), (255, 214, 64), t * 2.0)
            } else {
                lerp((255, 214, 64), (255, 70, 48), (t - 0.5) * 2.0)
            };
            image::Rgba([r, g, bl, 255])
        };
        out.put_pixel(x, y, pixel);
    }

    std::fs::create_dir_all(out_dir).map_err(|err| format!("建不了输出目录：{err}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|dur| dur.as_millis())
        .unwrap_or(0);
    let path = out_dir.join(format!("fcmp-heat-{stamp}.png"));
    out.save(&path)
        .map_err(|err| format!("写不了热力图：{err}"))?;
    Ok(Heatmap {
        path,
        width,
        height,
        differing,
        scaled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(path: &Path, pixels: &[(u8, u8, u8)], w: u32, h: u32) {
        let mut img = image::RgbaImage::new(w, h);
        for (ix, (r, g, b)) in pixels.iter().enumerate() {
            let x = ix as u32 % w;
            let y = ix as u32 / w;
            img.put_pixel(x, y, image::Rgba([*r, *g, *b, 255]));
        }
        img.save(path).expect("save fixture");
    }

    #[test]
    fn counts_only_the_pixels_that_differ() {
        let dir = tempfile::tempdir().expect("temp dir");
        let left = dir.path().join("l.png");
        let right = dir.path().join("r.png");
        make(
            &left,
            &[(0, 0, 0), (255, 255, 255), (10, 10, 10), (0, 0, 0)],
            2,
            2,
        );
        make(
            &right,
            &[(0, 0, 0), (0, 0, 0), (10, 10, 10), (30, 40, 50)],
            2,
            2,
        );

        let map = heatmap(&left, &right, dir.path()).expect("heatmap");
        assert_eq!((map.width, map.height), (2, 2));
        assert_eq!(map.differing, 2);
        assert!(map.path.exists());
    }

    #[test]
    fn identical_images_report_zero_differences() {
        let dir = tempfile::tempdir().expect("temp dir");
        let left = dir.path().join("l.png");
        let right = dir.path().join("r.png");
        make(&left, &[(1, 2, 3), (4, 5, 6)], 2, 1);
        make(&right, &[(1, 2, 3), (4, 5, 6)], 2, 1);
        let map = heatmap(&left, &right, dir.path()).expect("heatmap");
        assert_eq!(map.differing, 0);
    }

    #[test]
    fn different_sizes_are_scaled_and_still_compared() {
        let dir = tempfile::tempdir().expect("temp dir");
        let left = dir.path().join("l.png");
        let right = dir.path().join("r.png");
        make(&left, &[(0, 0, 0); 4], 2, 2);
        make(&right, &[(0, 0, 0); 6], 3, 2);
        let map = heatmap(&left, &right, dir.path()).expect("heatmap");
        assert_eq!((map.width, map.height), (2, 2));
        assert_eq!(map.scaled, Some(((2, 2), (3, 2))));
        assert_eq!(map.differing, 0);
    }
}
