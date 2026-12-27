//! A calendar's colour as the styles use it: the server may send any colour, also one that
//! cannot be seen on the theme's surfaces (white in the light theme, navy in the dark one), so
//! every colour comes with a variant for each theme that stands out there and keeps its hue.

use crate::calendar_time::safe_color;

/// The least contrast of a bar or dot to the surface behind it (WCAG 1.4.11).
const CONTRAST: f64 = 3.0;
/// The darkest surface of the light theme and the lightest of the dark one that a colour is
/// shown on (`--surface-sunken`; `--surface-raised` and today's column).
const LIGHT_SURFACE: [f64; 3] = [243.0, 239.0, 232.0];
const DARK_SURFACE: [f64; 3] = [33.0, 48.0, 74.0];

/// The custom properties for a colour from a calendar: the colour itself, and its variants for
/// the light and the dark theme (`--calendar-bar` in the stylesheet picks one).
pub(crate) fn color_style(color: Option<&str>) -> Option<String> {
    let hex = safe_color(color)?;
    let rgb = parse(&hex)?;
    Some(format!(
        "--calendar-color: {hex}; --calendar-on-light: {}; --calendar-on-dark: {}",
        write(visible_on(rgb, LIGHT_SURFACE, false)),
        write(visible_on(rgb, DARK_SURFACE, true)),
    ))
}

fn parse(hex: &str) -> Option<[f64; 3]> {
    let part = |at: usize| {
        let digits = hex.get(at..at + 2)?;
        u8::from_str_radix(digits, 16).ok().map(f64::from)
    };
    Some([part(1)?, part(3)?, part(5)?])
}

fn write([red, green, blue]: [f64; 3]) -> String {
    let [red, green, blue] = [red, green, blue].map(|part| part.round().clamp(0.0, 255.0));
    // `f64` writes whole numbers without a fraction.
    format!("rgb({red} {green} {blue})")
}

/// The relative luminance (WCAG).
fn luminance(rgb: [f64; 3]) -> f64 {
    let [red, green, blue] = rgb.map(|part| {
        let part = part / 255.0;
        if part <= 0.040_45 {
            part / 12.92
        } else {
            ((part + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// The colour itself if it stands out on `surface`, else the nearest lighter or darker one of
/// the same hue that does.
fn visible_on(rgb: [f64; 3], surface: [f64; 3], lighten: bool) -> [f64; 3] {
    let (hue, saturation, lightness) = to_hsl(rgb);
    (0..=100)
        .map(|step| {
            let part = f64::from(step) / 100.0;
            let goal = if lighten { 1.0 } else { 0.0 };
            lightness + (goal - lightness) * part
        })
        .map(|lightness| from_hsl(hue, saturation, lightness))
        .find(|&candidate| contrast(candidate, surface) >= CONTRAST + 0.1)
        .unwrap_or(rgb)
}

/// Hue (0 to 6), saturation and lightness (0 to 1).
fn to_hsl(rgb: [f64; 3]) -> (f64, f64, f64) {
    let [red, green, blue] = rgb.map(|part| part / 255.0);
    let (max, min) = (red.max(green).max(blue), red.min(green).min(blue));
    let (sum, range) = (max + min, max - min);
    if range < 1e-6 {
        return (0.0, 0.0, sum / 2.0);
    }
    let hue = if max <= red {
        ((green - blue) / range).rem_euclid(6.0)
    } else if max <= green {
        (blue - red) / range + 2.0
    } else {
        (red - green) / range + 4.0
    };
    (hue, range / (1.0 - (sum - 1.0).abs()), sum / 2.0)
}

fn from_hsl(hue: f64, saturation: f64, lightness: f64) -> [f64; 3] {
    let range = saturation * (1.0 - (2.0 * lightness - 1.0).abs());
    [0.0, 8.0, 4.0].map(|offset: f64| {
        let position = (offset + hue * 2.0).rem_euclid(12.0);
        let part = (position - 3.0).min(9.0 - position).clamp(-1.0, 1.0);
        (lightness - range / 2.0 * part) * 255.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLORS: [&str; 10] = [
        "#ffffff", "#fff59d", "#000000", "#0b1e5b", "#4a7aa6", "#ff0000", "#808080", "#2f6fbd",
        "#e9a23b", "#00ff00",
    ];

    #[test]
    fn every_colour_stands_out_in_both_themes() {
        for hex in COLORS {
            let rgb = parse(hex).unwrap();
            for (surface, lighten) in [(LIGHT_SURFACE, false), (DARK_SURFACE, true)] {
                let shown = visible_on(rgb, surface, lighten);
                assert!(contrast(shown, surface) >= CONTRAST, "{hex} {shown:?}");
                let (hue, saturation, _) = to_hsl(rgb);
                let (shown_hue, shown_saturation, _) = to_hsl(shown);
                if saturation > 0.0 {
                    assert!((hue - shown_hue).abs() < 0.01, "{hex} keeps its hue");
                    assert!((saturation - shown_saturation).abs() < 0.01, "{hex}");
                }
            }
        }
    }

    #[test]
    fn a_visible_colour_stays_as_it_is() {
        let style = color_style(Some("#2f6fbd")).unwrap();
        assert!(
            style.starts_with("--calendar-color: #2f6fbd; --calendar-on-light: rgb(47 111 189)")
        );
        assert!(
            !color_style(Some("#ffffff"))
                .unwrap()
                .contains("--calendar-on-light: rgb(255")
        );
        assert!(
            color_style(Some("#ffffff"))
                .unwrap()
                .ends_with("--calendar-on-dark: rgb(255 255 255)")
        );
    }

    #[test]
    fn only_plain_colours_get_a_style() {
        assert_eq!(color_style(Some("red;background:url(x)")), None);
        assert_eq!(color_style(None), None);
    }
}
