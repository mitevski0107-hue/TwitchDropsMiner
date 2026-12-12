//! The tray icon, drawn in code so the exe needs no image files: a purple
//! disc with a status dot in the corner.

use crate::status::IconState;

pub const SIZE: u32 = 32;

fn dot_color(state: IconState) -> [u8; 3] {
    match state {
        IconState::Mining => [26, 157, 85],
        IconState::Idle => [150, 150, 160],
        IconState::Paused => [90, 90, 100],
        IconState::NeedsAttention => [230, 150, 0],
        IconState::Error => [214, 51, 74],
    }
}

/// Coverage of a disc at pixel (x, y): 1 inside, 0 outside, soft edge.
fn disc(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    (r + 0.5 - d).clamp(0.0, 1.0)
}

fn blend(px: &mut [u8; 4], rgb: [u8; 3], coverage: f32) {
    if coverage <= 0.0 {
        return;
    }
    let a = f32::from(px[3]) / 255.0;
    let out_a = coverage + a * (1.0 - coverage);
    for (i, c) in rgb.iter().enumerate() {
        let mixed =
            (f32::from(*c) * coverage + f32::from(px[i]) * a * (1.0 - coverage)) / out_a.max(0.001);
        px[i] = mixed.round().clamp(0.0, 255.0) as u8;
    }
    px[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// RGBA pixels, `SIZE` x `SIZE`.
pub fn render(state: IconState) -> Vec<u8> {
    let mut out = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut px = [0u8; 4];
            blend(&mut px, [145, 70, 255], disc(fx, fy, 15.5, 15.5, 15.0));
            // a white "drop" mark
            blend(&mut px, [255, 255, 255], disc(fx, fy, 14.0, 17.0, 5.5));
            blend(
                &mut px,
                [255, 255, 255],
                disc(fx, fy, 14.0, 9.5, 2.2) * f32::from(fy < 12.0),
            );
            // status dot with a white ring so it reads on any taskbar colour
            blend(&mut px, [255, 255, 255], disc(fx, fy, 24.0, 24.0, 7.5));
            blend(&mut px, dot_color(state), disc(fx, fy, 24.0, 24.0, 6.0));
            out.extend_from_slice(&px);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], x: u32, y: u32) -> [u8; 4] {
        let i = ((y * SIZE + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn has_the_right_size_and_a_transparent_corner() {
        let icon = render(IconState::Idle);
        assert_eq!(icon.len(), (SIZE * SIZE * 4) as usize);
        assert_eq!(pixel(&icon, 0, 0)[3], 0, "corner is transparent");
        assert_eq!(pixel(&icon, 5, 16)[3], 255, "disc is opaque");
    }

    #[test]
    fn the_status_dot_changes_colour_with_the_state() {
        let states = [
            IconState::Mining,
            IconState::Idle,
            IconState::Paused,
            IconState::NeedsAttention,
            IconState::Error,
        ];
        let dots: Vec<[u8; 4]> = states.iter().map(|s| pixel(&render(*s), 24, 24)).collect();
        for (i, a) in dots.iter().enumerate() {
            assert_eq!(a[3], 255);
            for b in &dots[i + 1..] {
                assert_ne!(a, b, "every state looks different");
            }
        }
        assert_eq!(
            &pixel(&render(IconState::Mining), 24, 24)[..3],
            &[26, 157, 85]
        );
    }
}
