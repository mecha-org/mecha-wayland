//! Icons by name, per the Icon Theme Specification: the theme they come
//! from ([`IconTheme`]), and loading what it finds into the sprite atlas
//! ([`IconCache`]), symbolic icons in the theme's colours.
//!
//! [`IconsModule`] keeps both for the app. Which theme to use is the app's
//! to say ([`set_theme`]), as is when installed icons may have changed
//! ([`reload_if_changed`]).

use std::path::PathBuf;

use app::prelude::*;
use atlas::prelude::*;
use geometry::prelude::*;
use layout::prelude::*;
use theme::prelude::*;
use widgets::prelude::*;

mod cache;
mod load;
mod lookup;
mod recolor;

pub use load::IconCache;
pub use lookup::IconTheme;

use recolor::Palette;

impl Resource for IconTheme {}

/// Writes hicolor's `index.theme` under `data_dir/icons`, with its
/// `scalable/apps` directory alone, and returns that directory: for
/// fixtures that install icons (a theme's directories are only those its
/// index lists).
#[doc(hidden)]
pub fn fixture_hicolor(data_dir: &std::path::Path) -> PathBuf {
    let dir = data_dir.join("icons/hicolor");
    std::fs::create_dir_all(dir.join("scalable/apps")).expect("fixture icon dir");
    std::fs::write(
        dir.join("index.theme"),
        "[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps\n\n\
         [scalable/apps]\nSize=128\nMinSize=1\nMaxSize=256\nType=Scalable\n",
    )
    .expect("fixture index.theme");
    dir.join("scalable/apps")
}

/// Signalled when icons looked up before may differ now: the theme became
/// another or its files changed, or the palette changed (masks take the
/// tint they are shown in). Whatever shows icons looks them up again. (A rescale needs
/// nothing: the atlas rasterizes SVG sprites again itself.)
pub struct IconsChanged;
impl Signal for IconsChanged {}

/// Keeps the [`IconTheme`] icons come from and the [`IconCache`] that loads
/// them, with recoloured icons following [`ThemeChanged`]. Each part is
/// installed once, unless already in place; later installs do nothing.
/// Install after the `Atlas`.
pub struct IconsModule {
    /// The XDG data directories, highest priority first.
    pub data_dirs: Vec<PathBuf>,
    /// The theme to start with.
    pub theme: String,
    /// An SVG drawn, as a mask, for an icon that can't be found or drawn.
    pub fallback: &'static [u8],
}

/// Marks the icon systems as installed.
struct Installed;
impl Resource for Installed {}

impl Module for IconsModule {
    fn install(self, app: &mut App) {
        if app.has_resource::<Installed>() {
            return;
        }
        app.insert_resource(Installed);
        if !app.has_resource::<IconTheme>() {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let theme = IconTheme::for_data_dirs(&self.data_dirs, home.as_deref(), &self.theme);
            app.insert_resource(theme);
        }
        if !app.has_resource::<IconCache>() {
            let cache = IconCache::new(palette(app), self.fallback);
            app.insert_resource(cache);
        }
        app.system(|app: &mut App, _: &IconsChanged| refetch_views(app))
            .system(|app: &mut App, _: &ThemeChanged| {
                let palette = palette(app);
                if app.resource_mut::<IconCache>().set_palette(palette) {
                    app.signal(IconsChanged);
                }
            });
    }
}

/// Use the icon theme `name` from now on; whatever shows icons looks them
/// up again if it is another.
pub fn set_theme(app: &mut App, name: &str) {
    if name != app.resource::<IconTheme>().name() {
        eprintln!("icons: theme {name}");
        app.resource_mut::<IconTheme>().set_name(name);
        refresh(app);
    }
}

/// Read the theme again if its directories changed, as when icons were
/// installed; whatever shows icons then looks them up again.
pub fn reload_if_changed(app: &mut App) {
    if app.resource_mut::<IconTheme>().reload_if_changed() {
        refresh(app);
    }
}

/// The palette recoloured icons take: the theme's, else the dark one.
fn palette(app: &App) -> Palette {
    if app.has_resource::<MechanixTheme>() {
        Palette::of(app.resource::<MechanixTheme>())
    } else {
        Palette::of(&MechanixTheme::dark())
    }
}

/// Drop every loaded icon, for all to be looked up again.
fn refresh(app: &mut App) {
    app.resource_mut::<IconCache>().clear();
    app.signal(IconsChanged);
}

/// An icon's file, and how its colours follow ours.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IconFile {
    pub path: PathBuf,
    /// An SVG; else a PNG.
    pub svg: bool,
    pub recolor: Recolor,
}

/// How an icon's colours are made ours, if at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Recolor {
    /// Drawn as it is.
    None,
    /// A `-symbolic` SVG (`-symbolic-ltr` and `-symbolic-rtl` too): its
    /// shapes take our text colour, its `warning`, `error`, `success` and
    /// `accent` classes theirs.
    Symbolic,
    /// A pre-rendered `.symbolic.png`: its alpha is the shape, and its red,
    /// green and blue weigh our success, warning and error colours against
    /// the text colour.
    SymbolicPng,
    /// An SVG of a theme with `FollowsColorScheme=true`: its
    /// `current-color-scheme` stylesheet is replaced with our colours.
    ColorScheme,
}

/// The ends of the file names that make an SVG symbolic.
const SYMBOLIC_SVG: [&str; 3] = ["-symbolic.svg", "-symbolic-ltr.svg", "-symbolic-rtl.svg"];

impl IconFile {
    /// The icon at `path`, by its extension; `None` for one that can't be
    /// drawn (XPM, or no extension). A symbolic one, by its name, is
    /// recoloured.
    pub fn from_path(path: PathBuf) -> Option<IconFile> {
        let svg = match path.extension().and_then(|e| e.to_str()) {
            Some("svg") => true,
            Some("png") => false,
            _ => return None,
        };
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let recolor = if svg && SYMBOLIC_SVG.iter().any(|end| name.ends_with(end)) {
            Recolor::Symbolic
        } else if !svg && name.ends_with(".symbolic.png") {
            Recolor::SymbolicPng
        } else {
            Recolor::None
        };
        Some(IconFile { path, svg, recolor })
    }

    /// As found in a theme with `FollowsColorScheme=true`: an SVG takes its
    /// stylesheet rule.
    fn in_color_scheme_theme(mut self) -> IconFile {
        if self.svg {
            self.recolor = Recolor::ColorScheme;
        }
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowIcon {
    /// Drawn with `widgets::image`, untinted.
    Image(SpriteId),
    /// A one-colour icon (a recoloured one all in the text colour, or the
    /// fallback): a mask, drawn with `widgets::icon` in the foreground
    /// where it is shown, as a button's icon.
    Mask(SpriteId),
}

impl RowIcon {
    /// Draw it under `parent`, `size` logical px square.
    pub fn spawn<W: Widget>(self, s: &mut Spawner<'_, W>, parent: impl Into<NodeId>, size: f32) {
        let style = LayoutStyle::default().size(px(size), px(size)).shrink(0.0);
        match self {
            RowIcon::Image(sprite) => {
                s.spawn(parent, image(sprite).style(style));
            }
            RowIcon::Mask(sprite) => {
                let color = s.color(ColorRole::OnSurfaceVariant);
                s.spawn(
                    parent,
                    icon(sprite)
                        .size(Size::new(size, size))
                        .color(color)
                        .style(style),
                );
            }
        }
    }
}

/// An icon, `size` logical px square, kept current: looked up again
/// whenever [`IconsChanged`]. For a screen built once.
pub struct IconViewBuilder {
    /// A name or a path, as a desktop entry's `Icon=`.
    pub icon: Option<String>,
    pub size: f32,
}

impl Build for IconViewBuilder {
    type Widget = IconView;
}

pub struct IconView {
    icon: Option<String>,
    size: f32,
}

/// Emitted at each [`IconView`] when its icon may differ.
struct Refetch;
impl Event for Refetch {}

impl Widget for IconView {
    type Builder = IconViewBuilder;

    fn build(b: IconViewBuilder, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        *s.component_mut::<LayoutStyle>(me).unwrap() = LayoutStyle::default()
            .size(px(b.size), px(b.size))
            .shrink(0.0);
        let icon = {
            let (mut cache, mut atlas, mut theme) =
                s.fetch::<(ResMut<IconCache>, ResMut<Atlas>, ResMut<IconTheme>)>(me);
            cache.icon(&mut atlas, &mut theme, b.icon.as_deref(), b.size)
        };
        icon.spawn(s, me, b.size);
        s.on::<Refetch>(me, |ctx, _| {
            let (name, size) = (ctx.me().icon.clone(), ctx.me().size);
            let icon = {
                let (mut cache, mut atlas, mut theme) =
                    ctx.fetch::<(ResMut<IconCache>, ResMut<Atlas>, ResMut<IconTheme>)>();
                cache.icon(&mut atlas, &mut theme, name.as_deref(), size)
            };
            let me = ctx.handle().id();
            let children = ctx.tree().children(me).unwrap_or_default().to_vec();
            for child in children {
                ctx.remove(child);
            }
            let style = LayoutStyle::default().size(px(size), px(size)).shrink(0.0);
            match icon {
                RowIcon::Image(sprite) => {
                    ctx.spawn(me, image(sprite).style(style));
                }
                RowIcon::Mask(sprite) => {
                    let color = ctx.color(ColorRole::OnSurfaceVariant);
                    ctx.spawn(
                        me,
                        widgets::prelude::icon(sprite)
                            .size(Size::new(size, size))
                            .color(color)
                            .style(style),
                    );
                }
            }
        });
        IconView {
            icon: b.icon,
            size: b.size,
        }
    }
}

/// Have every [`IconView`] look its icon up again.
fn refetch_views(app: &mut App) {
    let views: Vec<NodeId> = app.widgets::<IconView>().map(|(id, _)| id).collect();
    if !views.is_empty() {
        app.emit(Refetch, views);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" fill="#f00"/></svg>"##;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("icons-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(root: &Path, rel: &str) -> PathBuf {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, SVG).unwrap();
        p
    }

    fn png_bytes(side: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, side, side);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&vec![200u8; (side * side * 4) as usize])
            .unwrap();
        w.finish().unwrap();
        out
    }

    fn file(path: &Path) -> IconFile {
        IconFile::from_path(path.to_path_buf()).unwrap()
    }

    fn cache_in(palette: Palette) -> IconCache {
        IconCache::new(palette, SVG.as_bytes())
    }

    fn cache() -> IconCache {
        cache_in(Palette::of(&MechanixTheme::dark()))
    }

    fn image(icon: RowIcon) -> SpriteId {
        match icon {
            RowIcon::Image(id) => id,
            RowIcon::Mask(_) => panic!("expected an image"),
        }
    }

    #[test]
    fn absolute_paths_and_pixmaps() {
        let r = tmp("abs");
        let abs = touch(&r, "elsewhere/bar.png");
        let mut theme = IconTheme::for_data_dirs(std::slice::from_ref(&r), None, "None");
        let found = theme.lookup(abs.to_str().unwrap(), 48, 3);
        assert_eq!(found.map(|f| f.path), Some(abs.clone()));
        let pix = touch(&r, "pixmaps/baz.png");
        assert_eq!(theme.lookup("baz", 48, 3).map(|f| f.path), Some(pix));
        assert_eq!(theme.lookup("nope", 48, 3), None);
    }

    #[test]
    fn symbolic_svgs_are_recoloured() {
        let r = tmp("symbolic");
        let svg = touch(&r, "a-symbolic.svg");
        assert_eq!(file(&svg).recolor, Recolor::Symbolic);
        assert_eq!(file(&touch(&r, "a.svg")).recolor, Recolor::None);
        let png = r.join("a-symbolic.png");
        fs::write(&png, png_bytes(4)).unwrap();
        assert_eq!(file(&png).recolor, Recolor::None);
        for name in ["go-next-symbolic-ltr.svg", "go-next-symbolic-rtl.svg"] {
            assert_eq!(file(&touch(&r, name)).recolor, Recolor::Symbolic, "{name}");
        }
        let pre_rendered = r.join("a-symbolic.symbolic.png");
        fs::write(&pre_rendered, png_bytes(4)).unwrap();
        assert_eq!(file(&pre_rendered).recolor, Recolor::SymbolicPng);
    }

    /// A `.symbolic.png` all in black is a mask; one weighing in another
    /// colour is drawn in ours, again when the palette changes.
    #[test]
    fn a_pre_rendered_symbolic_png_is_a_mask_or_drawn_in_our_colours() {
        let r = tmp("symbolic-png");
        let write = |name: &str, rgba: [u8; 4]| {
            let path = r.join(name);
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, 4, 4);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&rgba.repeat(16)).unwrap();
            w.finish().unwrap();
            fs::write(&path, out).unwrap();
            file(&path)
        };
        let black = write("a-symbolic.symbolic.png", [0, 0, 0, 255]);
        // All weight on the error channel: the negative colour.
        let error = write("b-symbolic.symbolic.png", [0, 0, 255, 255]);
        let mut atlas = Atlas::new();
        let mut cache = cache();
        assert!(matches!(
            cache.file(&mut atlas, black.clone(), 4),
            RowIcon::Mask(_)
        ));
        let before = image(cache.file(&mut atlas, error.clone(), 4));
        assert!(cache.set_palette(Palette::of(&MechanixTheme::light())));
        let after = image(cache.file(&mut atlas, error, 4));
        assert_ne!(after, before, "drawn again in the new palette");
        assert!(matches!(cache.file(&mut atlas, black, 4), RowIcon::Mask(_)));
    }

    #[test]
    fn each_size_is_its_own_sprite_loaded_once() {
        let r = tmp("sizes");
        let svg = touch(&r, "a.svg");
        let png = r.join("b.png");
        fs::write(&png, png_bytes(300)).unwrap();
        let mut atlas = Atlas::new();
        atlas.set_scale(2.0);
        let mut cache = cache();
        for f in [file(&svg), file(&png)] {
            let small = image(cache.file(&mut atlas, f.clone(), 24));
            let big = image(cache.file(&mut atlas, f.clone(), 96));
            assert_ne!(small, big);
            assert_eq!(image(cache.file(&mut atlas, f, 24)), small, "reused");
        }
        // The SVG at the atlas's scale; the PNG halved only, to no less
        // than its size at the sharp scale (3): 24 → 72, 96 → 288.
        let svg_small = image(cache.file(&mut atlas, file(&svg), 24));
        assert_eq!(atlas.sprite(svg_small).physical_width, 48);
        let png_small = image(cache.file(&mut atlas, file(&png), 24));
        assert_eq!(atlas.sprite(png_small).physical_width, 75);
        let png_big = image(cache.file(&mut atlas, file(&png), 96));
        assert_eq!(atlas.sprite(png_big).physical_width, 300);
        // Missing: the fallback, or nothing for a caller with another way.
        let missing = file(&r.join("gone.png"));
        assert_eq!(cache.try_file(&mut atlas, missing.clone(), 24), None);
        assert!(matches!(
            cache.file(&mut atlas, missing, 24),
            RowIcon::Mask(_)
        ));
    }

    #[test]
    fn a_one_colour_symbolic_is_a_mask_and_a_coloured_one_an_image() {
        let r = tmp("masks");
        let one = file(&touch(&r, "a-symbolic.svg"));
        let coloured = r.join("b-symbolic.svg");
        fs::write(
            &coloured,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="8" height="16"/><rect class="error" x="8" width="8" height="16"/></svg>"##,
        )
        .unwrap();
        let mut atlas = Atlas::new();
        let mut cache = cache();
        assert!(matches!(cache.file(&mut atlas, one, 24), RowIcon::Mask(_)));
        assert!(matches!(
            cache.file(&mut atlas, file(&coloured), 24),
            RowIcon::Image(_)
        ));
        // A plain SVG keeps its colours.
        assert!(matches!(
            cache.file(&mut atlas, file(&touch(&r, "c.svg")), 24),
            RowIcon::Image(_)
        ));
    }

    #[test]
    fn a_rescale_keeps_the_sprites_and_the_atlas_redraws_svgs() {
        let r = tmp("rescale");
        let svg = touch(&r, "a.svg");
        let png = r.join("b.png");
        fs::write(&png, png_bytes(300)).unwrap();
        let mut atlas = Atlas::new();
        let mut cache = cache();
        let s = image(cache.file(&mut atlas, file(&svg), 48));
        let p = image(cache.file(&mut atlas, file(&png), 48));
        let png_width = atlas.sprite(p).physical_width;
        atlas.set_scale(3.0);
        assert_eq!(
            image(cache.file(&mut atlas, file(&svg), 48)),
            s,
            "not loaded again"
        );
        assert_eq!(
            image(cache.file(&mut atlas, file(&png), 48)),
            p,
            "not loaded again"
        );
        assert_eq!(atlas.sprite(s).physical_width, 144, "the atlas redrew it");
        assert_eq!(atlas.sprite(p).physical_width, png_width, "kept as decoded");
    }

    #[test]
    fn a_new_palette_reloads_only_the_icons_drawn_in_it() {
        let r = tmp("palette");
        let mask = file(&touch(&r, "a-symbolic.svg"));
        let baked = r.join("b-symbolic.svg");
        fs::write(
            &baked,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect class="error" width="16" height="16"/></svg>"##,
        )
        .unwrap();
        let plain = file(&touch(&r, "c.svg"));
        let mut atlas = Atlas::new();
        let mut cache = cache();
        let mut load = |cache: &mut IconCache, f: &IconFile| cache.file(&mut atlas, f.clone(), 24);
        let before = [&mask, &file(&baked), &plain].map(|f| load(&mut cache, f));
        assert!(
            !cache.set_palette(Palette::of(&MechanixTheme::dark())),
            "unchanged"
        );
        assert!(cache.set_palette(Palette::of(&MechanixTheme::light())));
        let after = [&mask, &file(&baked), &plain].map(|f| load(&mut cache, f));
        assert_eq!(after[0], before[0], "the mask stays");
        assert_ne!(after[1], before[1], "the baked one is drawn again");
        assert_eq!(after[2], before[2], "the plain one stays");
        // With only masks and plain icons, a new palette is still news:
        // the masks are tinted where they are shown.
        let mut masks_only = cache_in(Palette::of(&MechanixTheme::dark()));
        load(&mut masks_only, &mask);
        load(&mut masks_only, &plain);
        assert!(masks_only.set_palette(Palette::of(&MechanixTheme::light())));
    }

    #[test]
    fn clearing_loads_them_again() {
        let r = tmp("clear");
        let svg = touch(&r, "a.svg");
        let mut atlas = Atlas::new();
        let mut cache = cache();
        let before = image(cache.file(&mut atlas, file(&svg), 48));
        cache.clear();
        let after = image(cache.file(&mut atlas, file(&svg), 48));
        assert_ne!(after, before);
    }
}
