//! `Text`: one line of glyphs, shaped once at build and re-shaped by its
//! `Context` setters. Single-line only.

use std::borrow::Cow;
use std::ops::Range;

// TODO(revisions): `OnChanged` is imported only for the ComputedLayout handler in `build` ->
// import `Resized` instead in step "Resized".
#[allow(deprecated)]
use app::{Build, Context, Handle, OnChanged, Spawner, Widget};
use atlas::{Atlas, FontId, Rescaled};
use geometry::{Color, Point, Size};
use layout::{Available, ComputedLayout, LayoutStyle, Measure};
use paint::{MonochromeSprite, Paint, PaintContext};

const ELLIPSIS: &str = "\u{2026}";

const ELLIPSIS_FALLBACK: &str = "...";

/// How much of the line box a `Text`'s first and last lines keep above and
/// below the ink.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerticalTrim {
    /// The full line box: ascent above the first baseline, descent and gap
    /// below the last.
    #[default]
    Normal,
    /// The box's top is the first line's cap height and its bottom the
    /// last line's baseline, so it hugs capitals: one line is `cap` tall.
    /// Descenders and accents draw outside it. Lines between keep the full
    /// line height.
    CapHeight,
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextOverflow {
    #[default]
    Clip,
    Ellipsis,
    Visible,
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextDecoration {
    #[default]
    None,
    Underline,
    Strikethrough,
}

#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextWrap {
    #[default]
    NoWrap,
    Word,
    BreakAll, // or Char
}

/// The configurable properties of a native text widget.
#[derive(Debug, Clone, PartialEq)]
pub struct TextProps {
    pub font: FontId,
    pub px: u16,
    pub color: Color,
    pub string: String,
    pub line_height: Option<f32>,
    pub letter_spacing: Option<f32>,
    pub vertical_trim: VerticalTrim,
    pub align: TextAlign,
    pub overflow: TextOverflow,
    pub decoration: TextDecoration,
    pub wrap: TextWrap,
    pub max_lines: Option<usize>,
    pub opaque: bool,
}

impl TextProps {
    pub fn new(font: FontId, s: impl Into<String>) -> Self {
        Self {
            font,
            string: s.into(),
            px: 16,
            color: Color::WHITE,
            line_height: None,
            letter_spacing: None,
            vertical_trim: VerticalTrim::Normal,
            align: TextAlign::Left,
            overflow: TextOverflow::Clip,
            decoration: TextDecoration::None,
            wrap: TextWrap::NoWrap,
            max_lines: None,
            opaque: true,
        }
    }
}

pub struct Text {
    pub props: TextProps,
}

impl std::ops::Deref for Text {
    type Target = TextProps;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.props
    }
}

pub fn text(font: FontId, s: impl Into<String>) -> TextBuilder {
    TextBuilder {
        props: TextProps::new(font, s),
        style: LayoutStyle::default(),
    }
}

pub struct TextBuilder {
    pub props: TextProps,
    pub style: LayoutStyle,
}

impl std::ops::Deref for TextBuilder {
    type Target = TextProps;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.props
    }
}

impl From<TextProps> for TextBuilder {
    fn from(props: TextProps) -> Self {
        Self {
            props,
            style: LayoutStyle::default(),
        }
    }
}

impl TextBuilder {
    pub fn font(mut self, font: FontId) -> Self {
        self.props.font = font;
        self
    }

    pub fn style(mut self, style: LayoutStyle) -> Self {
        self.style = style;
        self
    }

    pub fn size(mut self, px: u16) -> Self {
        self.props.px = px;
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.props.color = color;
        self
    }

    /// See [`TextProps::opaque`]. Opaque by default.
    pub fn opaque(mut self, opaque: bool) -> Self {
        self.props.opaque = opaque;
        self
    }

    pub fn line_height(mut self, height: f32) -> Self {
        self.props.line_height = Some(height);
        self
    }

    pub fn letter_spacing(mut self, spacing: f32) -> Self {
        self.props.letter_spacing = Some(spacing);
        self
    }

    pub fn vertical_trim(mut self, trim: VerticalTrim) -> Self {
        self.props.vertical_trim = trim;
        self
    }

    pub fn align(mut self, align: TextAlign) -> Self {
        self.props.align = align;
        self
    }

    pub fn overflow(mut self, overflow: TextOverflow) -> Self {
        self.props.overflow = overflow;
        self
    }

    pub fn decoration(mut self, decoration: TextDecoration) -> Self {
        self.props.decoration = decoration;
        self
    }

    pub fn wrap(mut self, wrap: TextWrap) -> Self {
        self.props.wrap = wrap;
        self
    }

    pub fn max_lines(mut self, max_lines: usize) -> Self {
        self.props.max_lines = Some(max_lines);
        self
    }
}

impl Build for TextBuilder {
    type Widget = Text;
}

impl Widget for Text {
    type Builder = TextBuilder;
    // TODO(revisions): the OnChanged<ComputedLayout> handler waits for a width change to refit
    // wrapped/ellipsized text -> listen to `Resized` (step "Resized"); keep the last_width guard
    // or drop it if Resized carries the old/new content size.
    #[allow(deprecated)]
    fn build(b: TextBuilder, me: Handle<Text>, s: &mut Spawner<'_, Text>) -> Text {
        *s.component_mut::<LayoutStyle>(me).unwrap() = b.style;
        let (paint, m) = {
            let mut atlas = s.resource_mut::<Atlas>();
            // Do not paint anything for the first build.
            if b.props.wrap == TextWrap::Word {
                let m = text_measure(&atlas, &b.props, Size::new(0.0, 0.0));
                (Paint::None, m)
            } else {
                let (mut sprites, size) = shape(
                    &mut atlas,
                    b.props.font,
                    b.props.px,
                    &b.props.string,
                    b.props.color,
                    b.props.vertical_trim,
                );
                set_opaque(&mut sprites, b.props.opaque);
                let m = text_measure(&atlas, &b.props, size);
                (Paint::Monochrome(sprites), m)
            }
        };
        *s.component_mut::<Paint>(me).unwrap() = paint;
        *s.component_mut::<Measure>(me).unwrap() = m;

        s.on::<Rescaled>(me, |ctx: &mut Context<'_, Text>, _| reshape_text(ctx));

        let mut last_width = None;
        s.on::<OnChanged<ComputedLayout>>(me, move |ctx: &mut Context<'_, Text>, _| {
            let width = ctx
                .component::<ComputedLayout>()
                .map(|l| l.content().width());

            // whenever last computed width didn't change, do not perform
            // any computation
            if std::mem::replace(&mut last_width, width) == width {
                return;
            }
            match (ctx.me().wrap, ctx.me().overflow) {
                (TextWrap::Word, _) | (_, TextOverflow::Ellipsis) => refit_text(ctx, width),
                _ => {}
            }
        });

        Text { props: b.props }
    }
}

/// One laid-out glyph: its char's byte offset, font, glyph, pen origin
/// and advance.
struct Placed {
    byte: usize,
    font: FontId,
    glyph: u16,
    x: f32,
    advance: f32,
}

struct Fit {
    end: usize,
    marker: bool,
}

/// The single pen loop behind `measure`, `hit_position` and `shape`: a
/// `Placed` per character found in `font`, and the final pen as the
/// width. Kerns against the previous placed glyph when it is in the same
/// font. A character missing from the font's cmap is skipped entirely —
/// no width, no entry, as if it were never in the string. One present but
/// with no ink (such as a space) still advances the pen. Reads advances
/// and kerning without rasterizing.
fn layout(atlas: &Atlas, font: FontId, px: u16, text: &str) -> (Vec<Placed>, f32) {
    let mut placed: Vec<Placed> = Vec::new();
    let mut pen = 0.0f32;
    for (byte, ch) in text.char_indices() {
        let Some((f, id)) = atlas.lookup(&[font], ch) else {
            continue;
        };
        if let Some(prev) = placed.last().filter(|p| p.font == f) {
            pen += atlas.kern(f, prev.glyph, id, px);
        }
        let advance = atlas.advance(f, id, px);
        placed.push(Placed {
            byte,
            font: f,
            glyph: id,
            x: pen,
            advance,
        });
        pen += advance;
    }
    (placed, pen)
}

/// The byte offset of the glyph boundary closest to `x` pixels into
/// `text`: where a click at `x` lands the cursor. `0` for an empty
/// string or `x` at or before the first glyph's midpoint; `text.len()`
/// for `x` past the end. Boundaries come from `layout`, kerning
/// included, so they line up with a drawn glyph's edge.
pub fn hit_position(atlas: &Atlas, font: FontId, px: u16, text: &str, x: f32) -> usize {
    let (placed, _) = layout(atlas, font, px, text);
    let mut best = 0usize;
    let mut best_d = x.abs(); // distance from the boundary at pen = 0
    for p in &placed {
        let end = p.byte + text[p.byte..].chars().next().map_or(0, char::len_utf8);
        let d = (p.x + p.advance - x).abs();
        if d < best_d {
            best_d = d;
            best = end;
        }
    }
    best
}

/// The pen advance of `text` in `font` at `px`: how far the pen moves
/// left to right, which is the width a `Text` of it reports. The width
/// of `layout`, so it agrees with `shape` and `hit_position`.
pub fn measure(atlas: &Atlas, font: FontId, px: u16, text: &str) -> f32 {
    layout(atlas, font, px, text).1
}

fn ellipsis(atlas: &Atlas, font: FontId) -> &'static str {
    if atlas.lookup(&[font], '\u{2026}').is_some() {
        ELLIPSIS
    } else {
        ELLIPSIS_FALLBACK
    }
}

/// keeps its glyphs up to the first whose advance does not end within
/// `width` less `marker_w`, drops trailing whitespace, and takes the
/// marker; narrower than the marker, it keeps nothing but the marker.
/// `Clip` and `Visible` keep it whole. Pure: no atlas, no state.
fn fit_line(line: &[Placed], text: &str, width: f32, overflow: TextOverflow, marker_w: f32) -> Fit {
    let whole = Fit {
        end: text.len(),
        marker: false,
    };
    let Some(last) = line.last() else {
        return whole;
    };
    if last.x + last.advance <= width {
        return whole;
    }
    match overflow {
        TextOverflow::Ellipsis => {
            let end = line
                .iter()
                .find(|p| p.x + p.advance + marker_w > width)
                .map_or(text.len(), |p| p.byte);
            Fit {
                end: text[..end].trim_end().len(),
                marker: true,
            }
        }
        TextOverflow::Clip | TextOverflow::Visible => whole,
    }
}

fn x_at(placed: &[Placed], byte: usize) -> f32 {
    let i = placed.partition_point(|p| p.byte < byte);
    match placed.get(i) {
        Some(p) => p.x,
        None => placed.last().map_or(0.0, |p| p.x + p.advance),
    }
}

/// Splits text by word and check whether it fits the line. If not, then
/// append it to the next line
fn break_lines(placed: &[Placed], text: &str, width: f32) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut line: Option<Range<usize>> = None; // None: no word yet

    let mut at = 0;
    for word in text.split(' ') {
        let word_start = at;
        let word_end = at + word.len();
        at = word_end + 1;

        if word.is_empty() {
            continue;
        }

        match &mut line {
            Some(l) if x_at(placed, word_end) - x_at(placed, l.start) <= width => {
                l.end = word_end;
            }
            _ => lines.extend(line.replace(word_start..word_end)),
        }
    }

    lines.extend(line);
    if lines.is_empty() {
        lines.push(0..0);
    }
    lines
}

fn wrap_measure(placed: Vec<Placed>, text: String, block: Block) -> Measure {
    Measure::with(move |c| {
        let width = match (c.known_width, c.available_width) {
            (Some(w), _) | (None, Available::Definite(w)) => w,
            (None, Available::MinContent) => 0.0,
            (None, Available::MaxContent) => f32::MAX,
        };
        let lines = break_lines(&placed, &text, width);
        let widest = lines
            .iter()
            .map(|l| x_at(&placed, l.end) - x_at(&placed, l.start))
            .fold(0.0, f32::max);
        Size::new(
            c.known_width.unwrap_or(widest.ceil()),
            block.height(lines.len()),
        )
    })
}

fn text_measure(atlas: &Atlas, props: &TextProps, natural: Size) -> Measure {
    match props.wrap {
        TextWrap::Word => {
            let (placed, _) = layout(atlas, props.font, props.px, &props.string);
            let block = Block::new(atlas, props.font, props.px, props.vertical_trim);
            wrap_measure(placed, props.string.clone(), block)
        }
        TextWrap::NoWrap | TextWrap::BreakAll => {
            line_measure(atlas, props.font, props.px, natural, props.overflow)
        }
    }
}

/// The vertical metrics of a block of lines under a `VerticalTrim`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Block {
    /// Baseline to baseline.
    line_h: f32,
    /// The box's top to the first baseline.
    baseline: f32,
    /// The last baseline to the box's bottom.
    below: f32,
}

impl Block {
    fn new(atlas: &Atlas, font: FontId, px: u16, trim: VerticalTrim) -> Block {
        let line = atlas.line(font, px);
        let line_h = line.ascent - line.descent + line.gap;
        match trim {
            VerticalTrim::Normal => Block {
                line_h,
                baseline: line.ascent,
                below: line_h - line.ascent,
            },
            VerticalTrim::CapHeight => Block {
                line_h,
                baseline: line.cap,
                below: 0.0,
            },
        }
    }

    /// The height of `lines` lines, at least one.
    fn height(&self, lines: usize) -> f32 {
        lines.saturating_sub(1) as f32 * self.line_h + self.baseline + self.below
    }
}

/// A line's `Measure`. Under `Ellipsis`, its width is rounded up and it
/// may shrink to the ellipsis; otherwise it is `size`.
fn line_measure(
    atlas: &Atlas,
    font: FontId,
    px: u16,
    size: Size,
    overflow: TextOverflow,
) -> Measure {
    match overflow {
        TextOverflow::Ellipsis => {
            let marker_w = measure(atlas, font, px, ellipsis(atlas, font));
            let natural = Size::new(size.width.ceil(), size.height);
            let min = Size::new(marker_w.ceil().min(natural.width), size.height);
            Measure::with(move |c| match c.available_width {
                // TODO: If the box width is forced to have less width than ellipsis,
                // it will overflow
                Available::MinContent => min,
                Available::MaxContent | Available::Definite(_) => natural,
            })
        }
        TextOverflow::Clip | TextOverflow::Visible => Measure::fixed(size),
    }
}

/// One line of `text` in `font` at `px`, tinted `color`: a sprite per
/// glyph with ink, placed by `layout`, baselined per `trim`, and the
/// line's natural size (`pen` wide, one line of `Block::height` tall:
/// `ascent - descent + gap` untrimmed). Sprites are logical size; their
/// x is snapped to the device grid so a glyph rasterized at its device
/// size lands on whole pixels.
fn shape(
    atlas: &mut Atlas,
    font: FontId,
    px: u16,
    text: &str,
    color: Color,
    trim: VerticalTrim,
) -> (Vec<MonochromeSprite>, Size) {
    let block = Block::new(atlas, font, px, trim);
    let baseline = block.baseline;
    let s = atlas.scale();
    let snap = |v: f32| (v * s).round() / s;
    let (placed, width) = layout(atlas, font, px, text);
    let mut sprites = Vec::new();
    for p in &placed {
        let g = atlas.glyph(p.font, p.glyph, px);
        if g.tile.bounds.width() > 0.0 {
            sprites.push(MonochromeSprite::new(
                g.tile,
                Point::new(snap(p.x + g.left), baseline - g.top),
                g.size,
                color,
            ));
        }
    }

    (sprites, Size::new(width, block.height(1)))
}

fn shape_lines(
    atlas: &mut Atlas,
    font: FontId,
    px: u16,
    text: &str,
    width: f32,
    color: Color,
    trim: VerticalTrim,
) -> (Vec<MonochromeSprite>, Size) {
    let (placed, _) = layout(atlas, font, px, text);
    let lines = break_lines(&placed, text, width);
    let block = Block::new(atlas, font, px, trim);

    let mut sprites = Vec::new();
    let mut widest: f32 = 0.0;
    for (i, range) in lines.iter().enumerate() {
        let (line, size) = shape(atlas, font, px, &text[range.clone()], color, trim);
        let y = i as f32 * block.line_h;
        sprites.extend(line.into_iter().map(|mut sprite| {
            sprite.offset.y += y;
            sprite
        }));
        widest = widest.max(size.width);
    }
    (sprites, Size::new(widest, block.height(lines.len())))
}

/// Applies [`TextProps::opaque`] to shaped glyphs.
fn set_opaque(sprites: &mut [MonochromeSprite], opaque: bool) {
    for sprite in sprites {
        sprite.is_opaque = opaque;
    }
}

pub trait TextContext {
    fn set_text(&mut self, text: impl Into<String>);
    fn set_size(&mut self, px: u16);
    fn set_color(&mut self, color: Color);
    fn set_font(&mut self, font: FontId);
    fn set_line_height(&mut self, height: f32);
    fn set_letter_spacing(&mut self, spacing: f32);
    fn set_vertical_trim(&mut self, trim: VerticalTrim);
    fn set_align(&mut self, align: TextAlign);
    fn set_overflow(&mut self, overflow: TextOverflow);
    fn set_decoration(&mut self, decoration: TextDecoration);
    fn set_wrap(&mut self, wrap: TextWrap);
    fn set_max_lines(&mut self, max_lines: Option<usize>);
}

impl TextContext for Context<'_, Text> {
    fn set_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        if self.me().string == text {
            return;
        }
        self.me().props.string = text;
        reshape_text(self);
    }

    fn set_size(&mut self, px: u16) {
        if self.me().px == px {
            return;
        }
        self.me().props.px = px;
        reshape_text(self);
    }

    fn set_color(&mut self, color: Color) {
        if self.me().color == color {
            return;
        }
        self.me().props.color = color;
        let mut paint = self.paint().clone();
        if let Paint::Monochrome(sprites) = &mut paint {
            for sprite in sprites.iter_mut() {
                sprite.color = color;
            }
        }
        self.set_paint(paint);
    }

    // Placeholder
    fn set_font(&mut self, font: FontId) {
        if self.me().font == font {
            return;
        }
        self.me().props.font = font;
    }

    // Placeholder
    fn set_line_height(&mut self, height: f32) {
        if self.me().line_height == Some(height) {
            return;
        }
        self.me().props.line_height = Some(height);
    }

    // Placeholder
    fn set_letter_spacing(&mut self, spacing: f32) {
        if self.me().letter_spacing == Some(spacing) {
            return;
        }
        self.me().props.letter_spacing = Some(spacing);
    }

    fn set_vertical_trim(&mut self, trim: VerticalTrim) {
        if self.me().vertical_trim == trim {
            return;
        }
        self.me().props.vertical_trim = trim;
        reshape_text(self);
    }

    // Placeholder
    fn set_align(&mut self, align: TextAlign) {
        if self.me().align == align {
            return;
        }
        self.me().props.align = align;
    }

    fn set_overflow(&mut self, overflow: TextOverflow) {
        if self.me().overflow == overflow {
            return;
        }
        self.me().props.overflow = overflow;
        reshape_text(self);
    }

    // Placeholder
    fn set_decoration(&mut self, decoration: TextDecoration) {
        if self.me().decoration == decoration {
            return;
        }
        self.me().props.decoration = decoration;
    }

    fn set_wrap(&mut self, wrap: TextWrap) {
        if self.me().wrap == wrap {
            return;
        }
        self.me().props.wrap = wrap;
        reshape_text(self);
    }

    // Placeholder
    fn set_max_lines(&mut self, max_lines: Option<usize>) {
        if self.me().max_lines == max_lines {
            return;
        }
        self.me().props.max_lines = max_lines;
    }
}

/// The setters' path: repaint, then a new `Measure`.
fn reshape_text(ctx: &mut Context<'_, Text>) {
    let width = ctx
        .component::<ComputedLayout>()
        .map(|l| l.content().width());
    let natural = paint_line(ctx, width);
    let props = ctx.me().props.clone();
    let m = {
        let atlas = ctx.resource::<Atlas>();
        text_measure(&atlas, &props, natural)
    };
    *ctx.component_mut::<Measure>().unwrap() = m;
}

/// The layout-change path: repaint only, never `Measure`.
fn refit_text(ctx: &mut Context<'_, Text>, width: Option<f32>) {
    paint_line(ctx, width);
}

/// Shape and paint what the modifiers show; returns the natural size.
fn paint_line(ctx: &mut Context<'_, Text>, width: Option<f32>) -> Size {
    let string = std::mem::take(&mut ctx.me().props.string);
    let props = ctx.me().props.clone();
    let (mut sprites, natural) = if let (TextWrap::Word, Some(width)) = (props.wrap, width) {
        let mut atlas = ctx.resource_mut::<Atlas>();
        shape_lines(
            &mut atlas,
            props.font,
            props.px,
            &string,
            width,
            props.color,
            props.vertical_trim,
        )
    } else {
        let mut atlas = ctx.resource_mut::<Atlas>();
        let shown = modify(&atlas, &props, &string, width);
        let (sprites, drawn) = shape(
            &mut atlas,
            props.font,
            props.px,
            &shown.text,
            props.color,
            props.vertical_trim,
        );
        let natural = match &shown.fit {
            Some(f) if f.marker => {
                Size::new(measure(&atlas, props.font, props.px, &string), drawn.height)
            }
            _ => drawn,
        };
        (sprites, natural)
    };
    set_opaque(&mut sprites, props.opaque);
    ctx.me().props.string = string;
    ctx.set_paint(Paint::Monochrome(sprites));
    natural
}

/// The text a line draws, and its fit if cut.
struct Shown<'a> {
    text: Cow<'a, str>,
    fit: Option<Fit>,
}

/// The text modifiers, in order. Pure.
fn modify<'a>(atlas: &Atlas, props: &TextProps, text: &'a str, width: Option<f32>) -> Shown<'a> {
    apply_overflow(atlas, props, text, width)
}

/// What `props.overflow` shows of `text` in a box `width` wide.
fn apply_overflow<'a>(
    atlas: &Atlas,
    props: &TextProps,
    text: &'a str,
    width: Option<f32>,
) -> Shown<'a> {
    match (props.overflow, width) {
        (TextOverflow::Ellipsis, Some(width)) => {
            let marker = ellipsis(atlas, props.font);
            let marker_w = measure(atlas, props.font, props.px, marker);
            let (placed, _) = layout(atlas, props.font, props.px, text);
            let fit = fit_line(&placed, text, width, props.overflow, marker_w);
            let text = if fit.marker {
                Cow::Owned(format!("{}{marker}", &text[..fit.end]))
            } else {
                Cow::Borrowed(&text[..fit.end])
            };
            Shown {
                text,
                fit: Some(fit),
            }
        }
        (TextOverflow::Ellipsis, None) | (TextOverflow::Clip | TextOverflow::Visible, _) => Shown {
            text: Cow::Borrowed(text),
            fit: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use atlas::Atlas;
    use geometry::Color;

    use super::*;

    const INTER: &[u8] = include_bytes!("../../atlas/tests/fixtures/Inter-Regular.ttf");

    /// A line's natural height in `font` at `px`: `ascent - descent + gap`.
    fn line_height(atlas: &Atlas, font: FontId, px: u16) -> f32 {
        let line = atlas.line(font, px);
        line.ascent - line.descent + line.gap
    }

    fn inter() -> (Atlas, FontId) {
        let mut atlas = Atlas::new();
        let font = atlas.add_font(INTER).unwrap();
        (atlas, font)
    }

    #[test]
    fn shape_places_one_sprite_per_glyph_with_ink() {
        let (mut atlas, font) = inter();
        let (sprites, size) = shape(
            &mut atlas,
            font,
            14,
            "ab",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        assert_eq!(sprites.len(), 2);
        assert!(size.width > 0.0);
        assert!(size.height > 0.0);
        assert_eq!(sprites[0].color, Color::WHITE);
    }

    #[test]
    fn shape_skips_a_space_but_still_advances_the_pen() {
        let (mut atlas, font) = inter();
        let (with_space, wide) = shape(
            &mut atlas,
            font,
            14,
            "a b",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        let (without_space, narrow) = shape(
            &mut atlas,
            font,
            14,
            "ab",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        assert_eq!(with_space.len(), 2, "the space has no ink");
        assert_eq!(without_space.len(), 2);
        assert!(
            wide.width > narrow.width,
            "the space's advance still counts"
        );
    }

    #[test]
    fn shape_of_empty_text_is_a_zero_width_run_at_the_line_height() {
        let (mut atlas, font) = inter();
        let (sprites, size) = shape(&mut atlas, font, 14, "", Color::WHITE, VerticalTrim::Normal);
        assert!(sprites.is_empty());
        assert_eq!(size.width, 0.0);
        assert!(
            size.height > 0.0,
            "the line height does not depend on content"
        );
    }

    #[test]
    fn shape_skips_a_character_missing_from_the_cmap_and_contributes_no_width() {
        let (mut atlas, font) = inter();
        // U+4E2D ('中') is not in Inter-Regular's cmap.
        assert!(
            atlas.lookup(&[font], '\u{4e2d}').is_none(),
            "test assumes Inter-Regular has no glyph for U+4E2D"
        );
        let (with_missing, wider) = shape(
            &mut atlas,
            font,
            14,
            "a\u{4e2d}b",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        let (_, narrower) = shape(
            &mut atlas,
            font,
            14,
            "ab",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        assert_eq!(
            with_missing.len(),
            2,
            "the missing character paints no sprite"
        );
        assert_eq!(
            wider.width, narrower.width,
            "a character missing from the cmap contributes zero width, unlike a space"
        );
    }

    #[test]
    fn builder_verbs_set_the_right_fields() {
        let (_, font) = inter();
        let b = text(font, "hi")
            .size(24)
            .color(Color::BLACK)
            .line_height(32.0)
            .letter_spacing(1.5)
            .vertical_trim(VerticalTrim::CapHeight)
            .align(TextAlign::Center)
            .overflow(TextOverflow::Ellipsis)
            .decoration(TextDecoration::Underline)
            .wrap(TextWrap::Word)
            .max_lines(3);
        assert_eq!(b.string, "hi");
        assert_eq!(b.px, 24);
        assert_eq!(b.color, Color::BLACK);
        assert_eq!(b.font, font);
        assert_eq!(b.line_height, Some(32.0));
        assert_eq!(b.letter_spacing, Some(1.5));
        assert_eq!(b.vertical_trim, VerticalTrim::CapHeight);
        assert_eq!(b.align, TextAlign::Center);
        assert_eq!(b.overflow, TextOverflow::Ellipsis);
        assert_eq!(b.decoration, TextDecoration::Underline);
        assert_eq!(b.wrap, TextWrap::Word);
        assert_eq!(b.max_lines, Some(3));
    }

    #[test]
    fn measure_equals_the_shaped_width() {
        let (mut atlas, font) = inter();
        let text = "AV To Yay 0123";
        let m = measure(&atlas, font, 14, text);
        let (_, size) = shape(
            &mut atlas,
            font,
            14,
            text,
            Color::WHITE,
            VerticalTrim::Normal,
        );
        assert_eq!(m, size.width);
    }

    #[test]
    fn hit_boundaries_match_drawn_edges() {
        let (mut atlas, font) = inter();
        let text = "Hello";
        let (sprites, _) = shape(
            &mut atlas,
            font,
            14,
            text,
            Color::WHITE,
            VerticalTrim::Normal,
        );
        let (placed, _) = layout(&atlas, font, 14, text);
        assert_eq!(sprites.len(), placed.len());
        for (i, ch) in text.char_indices() {
            let end = i + ch.len_utf8();
            let x = measure(&atlas, font, 14, &text[..end]);
            assert_eq!(hit_position(&atlas, font, 14, text, x), end);
            if let Some(next) = placed.iter().position(|p| p.byte == end) {
                let g = atlas.glyph(placed[next].font, placed[next].glyph, 14);
                let origin = sprites[next].offset.x - g.left;
                assert!((origin - x).abs() < 0.5, "{origin} vs {x} at {end}");
            }
        }
    }

    #[test]
    fn missing_glyphs_do_not_shift_boundaries() {
        let (atlas, font) = inter();
        let text = "a\u{1F600}b";
        assert!(atlas.lookup(&[font], '\u{1F600}').is_none());
        assert_eq!(
            measure(&atlas, font, 14, text),
            measure(&atlas, font, 14, "ab")
        );
        assert_eq!(hit_position(&atlas, font, 14, text, 1000.0), text.len());
    }

    #[test]
    fn glyph_sprites_are_logical_size_at_scale_two() {
        let (mut atlas, font) = inter();
        atlas.set_scale(2.0);
        let (sprites, _) = shape(
            &mut atlas,
            font,
            14,
            "H",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        let (f, id) = atlas.lookup(&[font], 'H').unwrap();
        let g = atlas.glyph(f, id, 14);
        assert_eq!(sprites[0].size, g.size);
        assert!((sprites[0].tile.bounds.width() - 2.0 * g.size.width).abs() <= 1.0);
    }

    /// `text` laid out at 14 px and fitted to `width`.
    fn fit(atlas: &Atlas, font: FontId, text: &str, width: f32, overflow: TextOverflow) -> Fit {
        let marker_w = measure(atlas, font, 14, ELLIPSIS);
        let (placed, _) = layout(atlas, font, 14, text);
        fit_line(&placed, text, width, overflow, marker_w)
    }

    #[test]
    fn fit_line_keeps_a_line_that_fits_whole() {
        let (atlas, font) = inter();
        let text = "Hello";
        let f = fit(
            &atlas,
            font,
            text,
            measure(&atlas, font, 14, text),
            TextOverflow::Ellipsis,
        );
        assert_eq!(f.end, text.len());
        assert!(!f.marker);
    }

    #[test]
    fn fit_line_cuts_an_overflowing_line_and_takes_the_marker() {
        let (atlas, font) = inter();
        let marker_w = measure(&atlas, font, 14, ELLIPSIS);
        assert!(marker_w > 0.0, "test assumes Inter has U+2026");
        let text = "Hello world";
        let width = measure(&atlas, font, 14, "Hello") + marker_w;
        let f = fit(&atlas, font, text, width, TextOverflow::Ellipsis);
        assert_eq!(
            &text[..f.end],
            "Hello",
            "a glyph ending exactly at the edge is kept"
        );
        assert!(f.marker);
    }

    #[test]
    fn fit_line_drops_whitespace_before_the_marker() {
        let (atlas, font) = inter();
        let marker_w = measure(&atlas, font, 14, ELLIPSIS);
        let text = "Hello world";
        let width = measure(&atlas, font, 14, "Hello ") + marker_w;
        let f = fit(&atlas, font, text, width, TextOverflow::Ellipsis);
        assert_eq!(&text[..f.end], "Hello");
        assert!(f.marker);
    }

    #[test]
    fn fit_line_narrower_than_the_marker_keeps_only_the_marker() {
        let (atlas, font) = inter();
        let marker_w = measure(&atlas, font, 14, ELLIPSIS);
        let f = fit(
            &atlas,
            font,
            "Hello",
            marker_w / 2.0,
            TextOverflow::Ellipsis,
        );
        assert_eq!(f.end, 0);
        assert!(f.marker);
    }

    #[test]
    fn fit_line_cuts_on_a_char_boundary() {
        let (atlas, font) = inter();
        let marker_w = measure(&atlas, font, 14, ELLIPSIS);
        let text = "café au lait";
        let width = measure(&atlas, font, 14, "café") + marker_w;
        let f = fit(&atlas, font, text, width, TextOverflow::Ellipsis);
        assert_eq!(
            &text[..f.end],
            "café",
            "the two bytes of 'é' are kept together"
        );
    }

    #[test]
    fn fit_line_with_no_marker_width_cuts_at_the_edge() {
        let (atlas, font) = inter();
        let text = "Hello world";
        let (placed, _) = layout(&atlas, font, 14, text);
        let width = measure(&atlas, font, 14, "Hello");
        let f = fit_line(&placed, text, width, TextOverflow::Ellipsis, 0.0);
        assert_eq!(
            &text[..f.end],
            "Hello",
            "a zero-width marker cuts at the edge"
        );
        assert!(f.marker);
    }

    #[test]
    fn fit_line_leaves_clip_and_visible_whole() {
        let (atlas, font) = inter();
        let text = "Hello world";
        for overflow in [TextOverflow::Clip, TextOverflow::Visible] {
            let f = fit(&atlas, font, text, 10.0, overflow);
            assert_eq!(f.end, text.len(), "{overflow:?}");
            assert!(!f.marker, "{overflow:?}");
        }
    }

    #[test]
    fn ellipsis_is_u2026_in_a_font_that_has_it() {
        let (atlas, font) = inter();
        assert_eq!(ellipsis(&atlas, font), ELLIPSIS);
    }

    #[test]
    fn fit_line_of_an_empty_line_is_whole() {
        let (atlas, font) = inter();
        let f = fit(&atlas, font, "", 0.0, TextOverflow::Ellipsis);
        assert_eq!(f.end, 0);
        assert!(!f.marker);
    }

    fn wrap<'a>(atlas: &Atlas, font: FontId, text: &'a str, at: &str) -> Vec<&'a str> {
        let width = measure(atlas, font, 14, at) + 0.5;
        let (placed, _) = layout(atlas, font, 14, text);
        break_lines(&placed, text, width)
            .into_iter()
            .map(|r| &text[r])
            .collect()
    }

    #[test]
    fn break_lines_keeps_text_that_fits_on_one_line() {
        let (atlas, font) = inter();
        assert_eq!(wrap(&atlas, font, "aaa bbb", "aaa bbb"), ["aaa bbb"]);
    }

    #[test]
    fn break_lines_moves_the_overflowing_word_whole_to_the_next_line() {
        let (atlas, font) = inter();
        assert_eq!(wrap(&atlas, font, "aaa bbb", "aaa b"), ["aaa", "bbb"]);
    }

    #[test]
    fn break_lines_keeps_breaking_as_long_as_text_remains() {
        let (atlas, font) = inter();
        assert_eq!(
            wrap(&atlas, font, "aa bb cc dd", "aa bb c"),
            ["aa bb", "cc dd"]
        );
        assert_eq!(wrap(&atlas, font, "aa bb cc", "aa b"), ["aa", "bb", "cc"]);
    }

    #[test]
    fn break_lines_does_not_count_trailing_spaces() {
        let (atlas, font) = inter();
        assert_eq!(wrap(&atlas, font, "aaa bbb   ", "aaa bbb"), ["aaa bbb"]);
    }

    #[test]
    fn break_lines_drops_spaces_at_a_break_and_at_the_start() {
        let (atlas, font) = inter();
        assert_eq!(wrap(&atlas, font, "aaa   bbb", "aaa  "), ["aaa", "bbb"]);
        assert_eq!(wrap(&atlas, font, "  aaa", "aaa"), ["aaa"]);
    }

    #[test]
    fn break_lines_gives_a_too_wide_word_a_line_of_its_own() {
        let (atlas, font) = inter();
        assert_eq!(
            wrap(&atlas, font, "a bbbbbbbbbb c", "a bb"),
            ["a", "bbbbbbbbbb", "c"]
        );
    }

    #[test]
    fn break_lines_of_text_without_words_is_one_empty_line() {
        let (atlas, font) = inter();
        assert_eq!(wrap(&atlas, font, "", "aaa"), [""]);
        assert_eq!(wrap(&atlas, font, "   ", "aaa"), [""]);
    }

    fn wrapped(atlas: &Atlas, font: FontId, text: &str) -> Measure {
        let props = TextProps {
            px: 14,
            wrap: TextWrap::Word,
            ..TextProps::new(font, text)
        };
        text_measure(atlas, &props, Size::new(0.0, 0.0))
    }

    fn offered(known_width: Option<f32>, available_width: Available) -> layout::Constraints {
        layout::Constraints {
            known_width,
            known_height: None,
            available_width,
            available_height: Available::MaxContent,
        }
    }

    #[test]
    fn wrap_measure_is_one_line_tall_per_wrapped_line() {
        let (atlas, font) = inter();
        let m = wrapped(&atlas, font, "aaa bbb ccc");
        let line_h = line_height(&atlas, font, 14);

        let one = measure(&atlas, font, 14, "aaa bbb ccc") + 0.5;
        let two = measure(&atlas, font, 14, "aaa bbb") + 0.5;
        let three = measure(&atlas, font, 14, "aaa b") + 0.5;
        for (width, lines) in [(one, 1.0), (two, 2.0), (three, 3.0)] {
            let size = m.measure(offered(None, Available::Definite(width)));
            assert_eq!(size.height, lines * line_h, "at width {width}");
            assert!(size.width <= width.ceil(), "the widest line fits");
        }
    }

    #[test]
    fn wrap_measure_at_max_content_keeps_one_line() {
        let (atlas, font) = inter();
        let size =
            wrapped(&atlas, font, "aaa bbb ccc").measure(offered(None, Available::MaxContent));
        assert_eq!(size.height, line_height(&atlas, font, 14));
        assert_eq!(size.width, measure(&atlas, font, 14, "aaa bbb ccc").ceil());
    }

    #[test]
    fn wrap_measure_at_min_content_is_the_widest_word() {
        let (atlas, font) = inter();
        let size =
            wrapped(&atlas, font, "a bbbbb cc").measure(offered(None, Available::MinContent));
        assert_eq!(size.height, 3.0 * line_height(&atlas, font, 14));
        let widest = measure(&atlas, font, 14, "bbbbb").ceil();
        assert!(
            (size.width - widest).abs() <= 1.0,
            "{} vs {widest}",
            size.width
        );
    }

    #[test]
    fn wrap_measure_keeps_a_known_width() {
        let (atlas, font) = inter();
        let width = measure(&atlas, font, 14, "aaa bbb") + 0.5;
        let size = wrapped(&atlas, font, "aaa bbb ccc")
            .measure(offered(Some(width), Available::MaxContent));
        assert_eq!(size.width, width);
        assert_eq!(size.height, 2.0 * line_height(&atlas, font, 14));
    }

    fn trimmed(atlas: &Atlas, font: FontId, text: &str) -> Measure {
        let props = TextProps {
            px: 14,
            wrap: TextWrap::Word,
            vertical_trim: VerticalTrim::CapHeight,
            ..TextProps::new(font, text)
        };
        text_measure(atlas, &props, Size::new(0.0, 0.0))
    }

    #[test]
    fn cap_height_trim_makes_one_line_cap_height_tall() {
        let (mut atlas, font) = inter();
        let cap = atlas.line(font, 14).cap;
        let (_, normal) = shape(
            &mut atlas,
            font,
            14,
            "H",
            Color::WHITE,
            VerticalTrim::Normal,
        );
        let (_, trimmed) = shape(
            &mut atlas,
            font,
            14,
            "H",
            Color::WHITE,
            VerticalTrim::CapHeight,
        );
        assert_eq!(trimmed.width, normal.width);
        assert_eq!(trimmed.height, cap);
        assert!(trimmed.height < normal.height);
    }

    #[test]
    fn cap_height_trim_puts_the_cap_top_at_the_box_top() {
        let (mut atlas, font) = inter();
        let (sprites, size) = shape(
            &mut atlas,
            font,
            14,
            "H",
            Color::WHITE,
            VerticalTrim::CapHeight,
        );
        let h = &sprites[0];
        assert!(
            h.offset.y.abs() <= 1.0,
            "H's ink starts at the top: {}",
            h.offset.y
        );
        let bottom = h.offset.y + h.size.height;
        assert!(
            (bottom - size.height).abs() <= 1.0,
            "and sits on the bottom: {bottom} vs {}",
            size.height
        );
    }

    #[test]
    fn cap_height_trim_keeps_the_pitch_between_wrapped_lines() {
        let (atlas, font) = inter();
        let line_h = line_height(&atlas, font, 14);
        let cap = atlas.line(font, 14).cap;
        let m = trimmed(&atlas, font, "aaa bbb ccc");
        let one = measure(&atlas, font, 14, "aaa bbb ccc") + 0.5;
        let three = measure(&atlas, font, 14, "aaa b") + 0.5;
        let size = m.measure(offered(None, Available::Definite(one)));
        assert_eq!(size.height, cap);
        let size = m.measure(offered(None, Available::Definite(three)));
        assert_eq!(size.height, 2.0 * line_h + cap);
    }
}
