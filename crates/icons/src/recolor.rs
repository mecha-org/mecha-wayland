//! Making an icon's colours ours: the `-symbolic` rule (shapes in the text
//! colour, named classes in theirs), its pre-rendered `.symbolic.png` form
//! (colours weighed in by channel), and the stylesheet rule for themes with
//! `FollowsColorScheme=true`.
//!
//! An icon all in the one colour those rules give text is kept as a mask
//! ([`symbolic_is_one_colour`], [`color_scheme_is_one_colour`]): whatever
//! draws it tints it with its own foreground, as a button does its icon in
//! each state. One with more colours has its CSS rewritten with ours
//! before it is rasterized.

use geometry::prelude::*;
use theme::prelude::*;

/// The colours recoloured icons take, as CSS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Palette {
    text: String,
    background: String,
    accent: String,
    on_accent: String,
    positive: String,
    warning: String,
    negative: String,
}

impl Palette {
    pub(crate) fn of(theme: &MechanixTheme) -> Palette {
        let css = |role| {
            let c: Color = theme.color(role);
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
        };
        Palette {
            text: css(ColorRole::OnSurface),
            background: css(ColorRole::Surface),
            accent: css(ColorRole::Primary),
            on_accent: css(ColorRole::OnPrimary),
            positive: css(ColorRole::Success),
            warning: css(ColorRole::Warning),
            negative: css(ColorRole::Error),
        }
    }
}

/// The classes a `-symbolic` icon gives the shapes that aren't in the text
/// colour.
const SYMBOLIC_CLASSES: [&str; 4] = ["warning", "error", "success", "accent"];

/// Whether a `-symbolic` `svg` is all in the text colour: no shape has a
/// class of [`SYMBOLIC_CLASSES`]. Its own fills don't count, as the rule
/// replaces them.
pub(crate) fn symbolic_is_one_colour(svg: &str) -> bool {
    !class_values(svg)
        .flat_map(str::split_whitespace)
        .any(|class| SYMBOLIC_CLASSES.contains(&class))
}

/// Whether a `.symbolic.png`'s straight RGBA `pixels` are all in the text
/// colour: every one that shows is black, weighing no other colour in.
pub(crate) fn symbolic_png_is_one_colour(pixels: &[u8]) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[3] == 0 || p[..3] == [0, 0, 0])
}

/// A `.symbolic.png`'s straight RGBA `pixels` in our colours: its red,
/// green and blue weigh the positive, warning and negative colours in, and
/// what they leave is the text colour. Alpha, the shape, stays.
pub(crate) fn symbolic_png(pixels: &mut [u8], palette: &Palette) {
    let [text, positive, warning, negative] = [
        &palette.text,
        &palette.positive,
        &palette.warning,
        &palette.negative,
    ]
    .map(|css| rgb(css));
    for p in pixels.as_chunks_mut::<4>().0 {
        if p[3] == 0 {
            p[..3].fill(0);
            continue;
        }
        let [ok, warn, bad] = [p[0], p[1], p[2]].map(u32::from);
        let rest = 255u32.saturating_sub(ok + warn + bad);
        for c in 0..3 {
            let mixed = u32::from(text[c]) * rest
                + u32::from(positive[c]) * ok
                + u32::from(warning[c]) * warn
                + u32::from(negative[c]) * bad;
            p[c] = (mixed / 255).min(255) as u8;
        }
    }
}

/// The bytes of a `#rrggbb` colour; black for anything else.
fn rgb(css: &str) -> [u8; 3] {
    let hex = |i: usize| {
        css.get(1 + 2 * i..3 + 2 * i)
            .and_then(|h| u8::from_str_radix(h, 16).ok())
            .unwrap_or(0)
    };
    [hex(0), hex(1), hex(2)]
}

/// Whether `svg`, of a theme that follows the colour scheme, is all in the
/// text colour: its shapes' only scheme class is `ColorScheme-Text`, and
/// each paints in `currentColor` or nothing.
pub(crate) fn color_scheme_is_one_colour(svg: &str) -> bool {
    let rest = match scheme_style(svg) {
        Some((open, close)) => format!("{}{}", &svg[..open], &svg[close..]),
        None => svg.to_owned(),
    };
    let classes_ok = class_values(&rest)
        .flat_map(str::split_whitespace)
        .all(|class| !class.starts_with("ColorScheme-") || class == "ColorScheme-Text");
    let paints_ok = paint_values(&rest).all(|paint| {
        paint.eq_ignore_ascii_case("currentColor") || paint.eq_ignore_ascii_case("none")
    });
    classes_ok && paints_ok
}

/// `svg` recoloured as a `-symbolic` icon: every shape our text
/// colour, the `warning`, `error`, `success` and `accent` classes theirs.
/// A `fill="none"` stays unfilled. Inline `fill` declarations are dropped
/// first, as an injected rule can't override them here.
pub(crate) fn symbolic(svg: &str, palette: &Palette) -> String {
    let Palette {
        text,
        accent,
        positive,
        warning,
        negative,
        ..
    } = palette;
    let style = format!(
        "<style>rect,circle,ellipse,path,polygon,polyline,line,text\
         {{fill:{text} !important}}\
         .warning{{fill:{warning} !important}}\
         .error{{fill:{negative} !important}}\
         .success{{fill:{positive} !important}}\
         .accent{{fill:{accent} !important}}\
         [fill=\"none\"]{{fill:none !important}}</style>"
    );
    inject_after_root(&drop_inline_fills(svg), &style)
}

/// `svg` with its `current-color-scheme` stylesheet given our colours, for
/// a theme that follows the colour scheme; unchanged without one.
pub(crate) fn color_scheme(svg: &str, palette: &Palette) -> String {
    let Palette {
        text,
        background,
        accent,
        on_accent,
        positive,
        warning,
        negative,
    } = palette;
    let Some((open, close)) = scheme_style(svg) else {
        return svg.to_owned();
    };
    format!(
        "{}.ColorScheme-Text{{color:{text}}}\
         .ColorScheme-Background{{color:{background}}}\
         .ColorScheme-Highlight{{color:{accent}}}\
         .ColorScheme-HighlightedText{{color:{on_accent}}}\
         .ColorScheme-PositiveText{{color:{positive}}}\
         .ColorScheme-NeutralText{{color:{warning}}}\
         .ColorScheme-NegativeText{{color:{negative}}}\
         .ColorScheme-Accent{{color:{accent}}}{}",
        &svg[..open],
        &svg[close..]
    )
}

/// Where the contents of `svg`'s `current-color-scheme` stylesheet start
/// and end, if it has one.
fn scheme_style(svg: &str) -> Option<(usize, usize)> {
    let id = svg.find("id=\"current-color-scheme\"")?;
    let open = id + svg[id..].find('>')? + 1;
    let close = open + svg[open..].find("</style>")?;
    Some((open, close))
}

/// The values of `svg`'s `class` attributes.
fn class_values(svg: &str) -> impl Iterator<Item = &str> {
    property_values(svg, "class")
}

/// The paints `svg` sets: its `fill`, `stroke` and `stop-color`, as
/// attributes or declarations.
fn paint_values(svg: &str) -> impl Iterator<Item = &str> {
    ["fill", "stroke", "stop-color"]
        .into_iter()
        .flat_map(move |name| property_values(svg, name))
}

/// The values `svg` gives property `name`, as an attribute (`name="v"`) or
/// a declaration (`name:v`).
fn property_values<'a>(svg: &'a str, name: &'static str) -> impl Iterator<Item = &'a str> {
    let mut from = 0;
    std::iter::from_fn(move || {
        while let Some(i) = svg[from..].find(name) {
            let at = from + i;
            from = at + name.len();
            let joined = svg[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_');
            if joined {
                continue;
            }
            let rest = svg[from..].trim_start();
            let value = if let Some(r) = rest.strip_prefix('=') {
                let r = r.trim_start();
                let Some(quote) = r.chars().next().filter(|q| *q == '"' || *q == '\'') else {
                    continue;
                };
                let r = &r[1..];
                &r[..r.find(quote).unwrap_or(r.len())]
            } else if let Some(r) = rest.strip_prefix(':') {
                let r = r.trim_start();
                &r[..r.find([';', '"', '\'', '}']).unwrap_or(r.len())]
            } else {
                continue;
            };
            return Some(value.trim());
        }
        None
    })
}

/// `svg` with `insert` right after its root element's start tag.
fn inject_after_root(svg: &str, insert: &str) -> String {
    let Some(at) = svg
        .find("<svg")
        .and_then(|start| svg[start..].find('>').map(|end| start + end + 1))
    else {
        return svg.to_owned();
    };
    format!("{}{insert}{}", &svg[..at], &svg[at..])
}

/// `svg` with each `style` attribute's `fill` declarations dropped, but
/// `fill:none`.
fn drop_inline_fills(svg: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    while let Some(at) = rest.find("style=") {
        let quote_at = at + "style=".len();
        let Some(quote) = rest[quote_at..]
            .chars()
            .next()
            .filter(|q| *q == '"' || *q == '\'')
        else {
            out.push_str(&rest[..quote_at]);
            rest = &rest[quote_at..];
            continue;
        };
        let body = quote_at + 1;
        let Some(len) = rest[body..].find(quote) else {
            break;
        };
        out.push_str(&rest[..body]);
        let kept: Vec<&str> = rest[body..body + len]
            .split(';')
            .filter(|decl| match decl.split_once(':') {
                Some((property, value)) => property.trim() != "fill" || value.trim() == "none",
                None => true,
            })
            .collect();
        out.push_str(&kept.join(";"));
        rest = &rest[body + len..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas::prelude::*;

    fn palette() -> Palette {
        Palette {
            text: "#ff0000".into(),
            background: "#000000".into(),
            accent: "#0000ff".into(),
            on_accent: "#ffffff".into(),
            positive: "#00ff00".into(),
            warning: "#ffff00".into(),
            negative: "#ff00ff".into(),
        }
    }

    #[test]
    fn a_symbolic_png_weighs_our_colours_in_by_channel() {
        let mut px = vec![
            0, 0, 0, 255, // the text colour
            255, 0, 0, 255, // all positive
            0, 255, 0, 128, // all warning, alpha kept
            0, 0, 255, 255, // all negative
            0, 0, 128, 255, // half negative, half text
            9, 9, 9, 0, // shows nothing: cleared
        ];
        assert!(!symbolic_png_is_one_colour(&px));
        symbolic_png(&mut px, &palette());
        let px: Vec<[u8; 4]> = px.chunks(4).map(|p| p.try_into().unwrap()).collect();
        assert_eq!(
            px,
            [
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [255, 255, 0, 128],
                [255, 0, 255, 255],
                [255, 0, 128, 255],
                [0, 0, 0, 0],
            ]
        );
        assert!(symbolic_png_is_one_colour(&[0, 0, 0, 255, 7, 7, 7, 0]));
    }

    /// The colour at the SVG's centre, rendered at 16 px.
    fn center(svg: &str) -> [u8; 4] {
        let b = Bitmap::from_svg_rgba(svg.as_bytes(), 16).expect("parses");
        let i = ((8 * b.width + 8) * 4) as usize;
        b.pixels[i..i + 4].try_into().unwrap()
    }

    fn square(attrs: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path {attrs} d="M0 0h16v16H0z"/></svg>"##
        )
    }

    #[test]
    fn symbolic_shapes_take_the_text_colour_however_they_set_their_fill() {
        for attrs in [r##"fill="#2e3436""##, r##"style="fill:#2e3436""##, ""] {
            let svg = symbolic(&square(attrs), &palette());
            assert_eq!(center(&svg), [255, 0, 0, 255], "{attrs}");
        }
    }

    #[test]
    fn symbolic_classes_take_theirs_and_none_stays_none() {
        let p = palette();
        let error = symbolic(&square(r##"class="error" fill="#2e3436""##), &p);
        assert_eq!(center(&error), [255, 0, 255, 255]);
        let success = symbolic(&square(r##"class="success""##), &p);
        assert_eq!(center(&success), [0, 255, 0, 255]);
        let warning = symbolic(&square(r##"class="warning""##), &p);
        assert_eq!(center(&warning), [255, 255, 0, 255]);
        let accent = symbolic(&square(r##"class="accent""##), &p);
        assert_eq!(center(&accent), [0, 0, 255, 255]);
        let none = symbolic(&square(r##"fill="none""##), &p);
        assert_eq!(center(&none)[3], 0);
        let inline_none = symbolic(&square(r##"style="fill:none;stroke:none""##), &p);
        assert_eq!(center(&inline_none)[3], 0);
    }

    #[test]
    fn a_color_scheme_stylesheet_takes_our_colours() {
        let schemed = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style type="text/css" id="current-color-scheme">.ColorScheme-Text { color:#232629; }</style><path class="ColorScheme-Text" style="fill:currentColor" d="M0 0h16v16H0z"/></svg>"##;
        assert_eq!(center(schemed), [35, 38, 41, 255]);
        assert_eq!(center(&color_scheme(schemed, &palette())), [255, 0, 0, 255]);
        // Without the stylesheet, nothing changes.
        let plain = square(r##"fill="#123456""##);
        assert_eq!(color_scheme(&plain, &palette()), plain);
    }

    #[test]
    fn neutral_is_the_warning_colour() {
        let schemed = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style type="text/css" id="current-color-scheme">.ColorScheme-NeutralText { color:#f67400; }</style><path class="ColorScheme-NeutralText" style="fill:currentColor" d="M0 0h16v16H0z"/></svg>"##;
        assert_eq!(
            center(&color_scheme(schemed, &palette())),
            [255, 255, 0, 255]
        );
    }

    #[test]
    fn a_symbolic_icon_is_one_colour_without_the_other_classes() {
        // A theme's own fills don't count: the rule replaces them.
        assert!(symbolic_is_one_colour(&square(r##"fill="#2e3436""##)));
        assert!(symbolic_is_one_colour(&square(r##"class="big""##)));
        for class in ["warning", "error", "success", "accent", "big error"] {
            let svg = square(&format!(r##"class="{class}""##));
            assert!(!symbolic_is_one_colour(&svg), "{class}");
        }
    }

    #[test]
    fn a_color_scheme_icon_is_one_colour_in_text_and_current_color_alone() {
        let icon = |style: &str, body: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style type="text/css" id="current-color-scheme">{style}</style>{body}</svg>"##
            )
        };
        let sheet =
            ".ColorScheme-Text { color:#232629; } .ColorScheme-Highlight { color:#3daee9; }";
        let text =
            r##"<path class="ColorScheme-Text" style="fill:currentColor" d="M0 0h8v8H0z"/>"##;
        assert!(color_scheme_is_one_colour(&icon(sheet, text)));
        let stroked =
            r##"<path class="ColorScheme-Text" fill="none" stroke="currentColor" d="M0 0h8"/>"##;
        assert!(color_scheme_is_one_colour(&icon(sheet, stroked)));
        let highlight =
            r##"<path class="ColorScheme-Highlight" style="fill:currentColor" d="M0 0h8v8H0z"/>"##;
        assert!(!color_scheme_is_one_colour(&icon(
            sheet,
            &format!("{text}{highlight}")
        )));
        let literal = r##"<path style="fill:#da4453" d="M0 0h8v8H0z"/>"##;
        assert!(!color_scheme_is_one_colour(&icon(
            sheet,
            &format!("{text}{literal}")
        )));
        let gradient = r##"<path fill="url(#g)" d="M0 0h8v8H0z"/>"##;
        assert!(!color_scheme_is_one_colour(&icon(sheet, gradient)));
        // `fill-opacity` and `fill-rule` aren't paints.
        let ruled = r##"<path class="ColorScheme-Text" fill="currentColor" fill-rule="evenodd" fill-opacity=".5" d="M0 0h8v8H0z"/>"##;
        assert!(color_scheme_is_one_colour(&icon(sheet, ruled)));
    }
}
