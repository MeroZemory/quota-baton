//! Native frames of the size-specific SVGs, with a runtime status overlay.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Normal,
    Attention,
    Error,
}

#[derive(Clone, Debug)]
pub struct Pixels {
    pub size: u32,
    /// Top-down, premultiplied BGRA for a 32-bit Win32 DIB.
    pub bgra: Vec<u8>,
}

/// The master loses its lane gap at small sizes. Never downsample it for icons.
pub(crate) fn frame(size: u32, dark: bool) -> Option<&'static [u8]> {
    macro_rules! pair {
        ($n:literal) => {{
            const LIGHT: &[u8; $n * $n * 4] =
                include_bytes!(concat!("assets/icon-", stringify!($n), "-light.bgra"));
            const DARK: &[u8; $n * $n * 4] =
                include_bytes!(concat!("assets/icon-", stringify!($n), "-dark.bgra"));
            if dark { DARK } else { LIGHT }
        }};
    }
    Some(match size {
        16 => pair!(16),
        20 => pair!(20),
        24 => pair!(24),
        32 => pair!(32),
        40 => pair!(40),
        _ => return None,
    })
}

pub fn render(size: u32, dark: bool, badge: Badge) -> Option<Pixels> {
    if size == 40 {
        return None; // Header only. Do not add a fifth shell/PE size.
    }
    let mut bgra = frame(size, dark)?.to_vec();
    if badge != Badge::Normal {
        // Preserve the premultiplied base where the status disc has partial coverage.
        let scale = 32.0 / size as f32;
        for (i, pixel) in bgra.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as u32 % size, i as u32 / size);
            if x < size / 2 || y < size / 2 {
                continue;
            }
            let mut sum = [0_u32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = (x as f32 + (sx as f32 + 0.5) / 4.0) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) / 4.0) * scale;
                    let sample = match badge_at(px, py, dark, badge) {
                        Some([r, g, b]) => [b, g, r, 255],
                        None => [pixel[0], pixel[1], pixel[2], pixel[3]],
                    };
                    for (total, value) in sum.iter_mut().zip(sample) {
                        *total += u32::from(value);
                    }
                }
            }
            pixel.copy_from_slice(&sum.map(|value| ((value + 8) / 16) as u8));
        }
    }
    Some(Pixels { size, bgra })
}

fn badge_at(x: f32, y: f32, dark: bool, badge: Badge) -> Option<[u8; 3]> {
    let rim = if dark { [30, 30, 30] } else { [248, 249, 251] };
    let mut color = None;
    let distance = (x - 24.0).hypot(y - 24.0);
    if distance <= 7.0 {
        color = Some(if distance > 5.5 {
            rim
        } else {
            match (badge, dark) {
                (Badge::Attention, true) => [247, 194, 92],
                (Badge::Attention, false) => [174, 108, 0],
                (Badge::Error, true) => [255, 139, 139],
                _ => [190, 45, 45],
            }
        });
        // Error has a geometric cross, attention a solid disc; no hand font.
        if badge == Badge::Error
            && distance < 3.8
            && ((x - y).abs() < 1.0 || (x + y - 48.0).abs() < 1.0)
        {
            color = Some(rim);
        }
    }
    color
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_sizes_themes_and_states_have_premultiplied_pixels_and_clear_corners() {
        for size in [16, 20, 24, 32] {
            for dark in [false, true] {
                let states = [Badge::Normal, Badge::Attention, Badge::Error]
                    .map(|badge| render(size, dark, badge).unwrap());
                for image in &states {
                    assert_eq!(image.bgra.len(), (size * size * 4) as usize);
                    assert_eq!(&image.bgra[..4], &[0; 4]);
                    assert!(image.bgra.chunks_exact(4).any(|p| p[3] == 255));
                    assert!(image.bgra.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255));
                    assert!(
                        image
                            .bgra
                            .chunks_exact(4)
                            .all(|p| p[..3].iter().all(|v| *v <= p[3]))
                    );
                }
                assert_ne!(states[0].bgra, states[1].bgra);
                assert_ne!(states[1].bgra, states[2].bgra);
            }
        }
        assert!(render(0, false, Badge::Normal).is_none());
        assert!(render(40, false, Badge::Normal).is_none());
        assert!(render(u32::MAX, false, Badge::Normal).is_none());
    }

    #[test]
    fn every_physical_size_preserves_both_lanes_and_the_orange_baton() {
        for size in [16, 20, 24, 32] {
            for dark in [false, true] {
                let pixels = frame(size, dark).unwrap();
                // Sample away from the baton (upper right) and seam (lower left).
                let column = |y: u32| {
                    let x = if y < size / 2 { size / 3 } else { size * 2 / 3 };
                    pixels[((y * size + x) * 4 + 3) as usize]
                };
                let runs = (1..size)
                    .filter(|&y| column(y - 1) < 128 && column(y) >= 128)
                    .count();
                assert_eq!(runs, 4, "{size}px, dark={dark}");
                for badge in [Badge::Normal, Badge::Attention, Badge::Error] {
                    let image = render(size, dark, badge).unwrap();
                    let orange = image
                        .bgra
                        .chunks_exact(4)
                        .take((size * size / 2) as usize)
                        .filter(|p| p[2].saturating_sub(p[1]) > 70)
                        .count();
                    assert!(orange >= 6, "{size}px, dark={dark}, {badge:?}: {orange}");
                }
            }
        }
    }

    #[test]
    fn baton_body_contrasts_with_both_system_surfaces() {
        // Main monochrome body relative luminance: WCAG contrast > 7:1.
        fn luminance(rgb: [u8; 3]) -> f64 {
            rgb.into_iter()
                .zip([0.2126, 0.7152, 0.0722])
                .map(|(v, w)| {
                    let c = f64::from(v) / 255.0;
                    w * if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    }
                })
                .sum()
        }
        for (dark, background) in [(false, [248, 249, 251]), (true, [30, 30, 30])] {
            let row = frame(32, dark).unwrap();
            let offset = (7 * 32 + 16) * 4;
            assert_eq!(row[offset + 3], 255);
            let body = [row[offset + 2], row[offset + 1], row[offset]];
            let a = luminance(body);
            let b = luminance(background);
            assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) > 7.0);
        }
    }
}
