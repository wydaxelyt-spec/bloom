//! A tonal palette grown from one accent colour.
pub type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub primary: Rgb,
    pub on_primary: Rgb,
    pub container: Rgb,
    pub on_container: Rgb,
    pub surface: Rgb,
    pub card: Rgb,
    pub card_high: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub outline: Rgb,
    pub error: Rgb,
}

pub const DEFAULT_ACCENT: Rgb = (103, 80, 164);

pub fn palette(accent: Rgb, dark: bool) -> Palette {
    let (h, s) = hue_saturation(accent);
    let chroma = s.min(0.75);
    let tone = |sat: f32, light: f32| hsl(h, sat, light);
    let surface = tone(chroma * 0.18, if dark { 0.07 } else { 0.975 });
    let card = tone(chroma * 0.18, if dark { 0.11 } else { 0.945 });
    let card_high = tone(chroma * 0.20, if dark { 0.17 } else { 0.905 });
    let container = tone(chroma * 0.60, if dark { 0.24 } else { 0.90 });
    let (start, step) = if dark { (0.72, 0.02) } else { (0.45, -0.02) };
    // Walk lightness until the accent reads clearly on every background.
    let mut light = start;
    let mut primary = tone(chroma.max(0.35), light);
    while (contrast(primary, card_high) < 4.5) && (0.05..0.95).contains(&light) {
        light += step;
        primary = tone(chroma.max(0.35), light);
    }
    Palette {
        primary,
        on_primary: if dark { tone(chroma, 0.08) } else { (255, 255, 255) },
        container,
        on_container: tone(chroma * 0.5, if dark { 0.92 } else { 0.14 }),
        surface,
        card,
        card_high,
        text: tone(chroma * 0.12, if dark { 0.93 } else { 0.10 }),
        text_muted: tone(chroma * 0.10, if dark { 0.72 } else { 0.33 }),
        outline: tone(chroma * 0.15, if dark { 0.32 } else { 0.78 }),
        error: if dark { (255, 180, 171) } else { (179, 38, 30) },
    }
}

fn hue_saturation((r, g, b): Rgb) -> (f32, f32) {
    let (r, g, b) = (f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let delta = max - min;
    if delta == 0.0 {
        return (0.0, 0.0);
    }
    let light = (max + min) / 2.0;
    let sat = delta / (1.0 - (2.0 * light - 1.0).abs());
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    (hue * 60.0, sat.min(1.0))
}

fn hsl(h: f32, s: f32, l: f32) -> Rgb {
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let byte = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (byte(r), byte(g), byte(b))
}

/// WCAG contrast ratio.
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let lum = |(r, g, b): Rgb| {
        let f = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_readable_for_any_accent() {
        let mut checked = 0;
        for r in (0..=255).step_by(51) {
            for g in (0..=255).step_by(51) {
                for b in (0..=255).step_by(51) {
                    for dark in [false, true] {
                        let p = palette((r as u8, g as u8, b as u8), dark);
                        for (fg, bg, what) in [
                            (p.text, p.card_high, "text"),
                            (p.text_muted, p.card_high, "muted"),
                            (p.primary, p.card_high, "primary"),
                            (p.on_primary, p.primary, "on_primary"),
                            (p.on_container, p.container, "on_container"),
                        ] {
                            assert!(contrast(fg, bg) >= 4.5, "{what} {:?} dark={dark} {}", (r, g, b), contrast(fg, bg));
                        }
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 432);
    }
}
