//! Icon theme lookup, per the Icon Theme Specification 0.13: the search
//! path, the theme chain (`Inherits`, hicolor last), each directory's
//! `Size`/`Scale`/`Type`, and unthemed icons last.
//!
//! What a theme directory holds comes from its `icon-theme.cache` while
//! that is fresh, else from one read of each directory. The directories'
//! mtimes are compared again at most every 5 seconds (the spec's rule).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::IconFile;
use super::cache::{self, IconCacheFile};

/// How long what was read is trusted before the mtimes are compared again.
const RECHECK: Duration = Duration::from_secs(5);

/// The fallback theme, last in every chain.
const HICOLOR: &str = "hicolor";

/// The group of `index.theme` holding the theme's own keys.
const THEME_GROUP: &str = "Icon Theme";

/// Finds icons by name in an icon theme.
pub struct IconTheme {
    /// Where themes and unthemed icons are looked for, in order.
    bases: Vec<PathBuf>,
    /// Searched for unthemed icons after `bases`.
    pixmaps: Vec<PathBuf>,
    name: String,
    /// Read on first use, dropped when a directory changes.
    loaded: Option<Loaded>,
    checked: Instant,
    found: HashMap<(String, u32, u32), Option<IconFile>>,
}

/// Everything a lookup reads.
struct Loaded {
    /// The theme, the themes it inherits, and hicolor.
    chain: Vec<Theme>,
    /// Icons directly in the bases and pixmaps: each name's first file,
    /// PNG before SVG.
    unthemed: HashMap<Box<str>, PathBuf>,
    /// Each directory read, present or not, and its mtime then.
    mtimes: Vec<(PathBuf, Option<SystemTime>)>,
}

impl Loaded {
    fn read(bases: &[PathBuf], pixmaps: &[PathBuf], name: &str) -> Loaded {
        let mut mtimes = Vec::new();
        let chain = load_chain(bases, name, &mut mtimes);
        let mut unthemed = HashMap::new();
        for dir in bases.iter().chain(pixmaps) {
            mtimes.push((dir.clone(), mtime(dir)));
            let mut here: Vec<_> = icon_files(dir)
                .filter(|(_, flag, _)| *flag != cache::XPM)
                .collect();
            // PNG first, as the spec's extension order has it.
            here.sort_by_key(|(_, flag, _)| *flag != cache::PNG);
            for (stem, _, path) in here {
                unthemed.entry(stem.into_boxed_str()).or_insert(path);
            }
        }
        Loaded {
            chain,
            unthemed,
            mtimes,
        }
    }

    fn changed(&self) -> bool {
        self.mtimes.iter().any(|(dir, m)| mtime(dir) != *m)
    }
}

impl IconTheme {
    /// The theme `name`, looked for in `bases` (in order), with unthemed
    /// icons also in `pixmaps`.
    pub fn new(bases: Vec<PathBuf>, pixmaps: Vec<PathBuf>, name: &str) -> IconTheme {
        IconTheme {
            bases,
            pixmaps,
            name: name.to_owned(),
            loaded: None,
            checked: Instant::now(),
            found: HashMap::new(),
        }
    }

    /// The theme `name`, on the usual search path for `data_dirs`
    /// (`$XDG_DATA_HOME` first): `$XDG_DATA_HOME/icons`, `~/.icons`, each
    /// other data dir's `icons`; then each data dir's `pixmaps`, and the
    /// spec's `/usr/share/pixmaps`.
    pub fn for_data_dirs(data_dirs: &[PathBuf], home: Option<&Path>, name: &str) -> IconTheme {
        let mut bases: Vec<PathBuf> = data_dirs.iter().map(|d| d.join("icons")).collect();
        if let Some(home) = home {
            bases.insert(bases.len().min(1), home.join(".icons"));
        }
        let mut pixmaps: Vec<PathBuf> = data_dirs.iter().map(|d| d.join("pixmaps")).collect();
        let system = PathBuf::from("/usr/share/pixmaps");
        if !pixmaps.contains(&system) {
            pixmaps.push(system);
        }
        IconTheme::new(bases, pixmaps, name)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Use the theme `name` from now on.
    pub fn set_name(&mut self, name: &str) {
        if name != self.name {
            self.name = name.to_owned();
            self.forget();
        }
    }

    /// The file for `icon` (a desktop entry's `Icon=`) drawn at `size`
    /// logical pixels on a `scale` output.
    ///
    /// An absolute path is used as it is. A name has a stray `.png`,
    /// `.svg` or `.xpm` dropped (some entries carry one), then is looked
    /// up through the chain, then among unthemed icons. A `-symbolic` name
    /// is a preference: where a theme has none, a pre-rendered
    /// `.symbolic.png` of it serves, else the name without it (each theme
    /// of the chain tries all three before the next).
    pub fn lookup(&mut self, icon: &str, size: u32, scale: u32) -> Option<IconFile> {
        let path = Path::new(icon);
        if path.is_absolute() {
            return IconFile::from_path(path.to_path_buf());
        }
        if icon.is_empty() || icon.contains('/') {
            return None;
        }
        let name = ["png", "svg", "xpm"]
            .iter()
            .find_map(|ext| icon.strip_suffix(ext)?.strip_suffix('.'))
            .unwrap_or(icon);
        let (size, scale) = (size.max(1), scale.max(1));
        if self.checked.elapsed() >= RECHECK {
            self.reload_if_changed();
        }
        let key = (name.to_owned(), size, scale);
        if let Some(found) = self.found.get(&key) {
            return found.clone();
        }
        let loaded = self
            .loaded
            .get_or_insert_with(|| Loaded::read(&self.bases, &self.pixmaps, &self.name));
        // A `name.symbolic.png` reads, from a directory or a cache, as the
        // icon `name.symbolic`.
        let symbolic = name.ends_with("-symbolic");
        let pre_rendered = symbolic.then(|| format!("{name}.symbolic"));
        let names = [
            Some(name),
            pre_rendered.as_deref(),
            name.strip_suffix("-symbolic"),
        ];
        let names = names.iter().flatten();
        let found = loaded
            .chain
            .iter()
            .find_map(|theme| names.clone().find_map(|n| theme.find(n, size, scale)))
            .or_else(|| {
                let path = names.clone().find_map(|n| loaded.unthemed.get(*n))?;
                IconFile::from_path(path.clone())
            });
        self.found.insert(key, found.clone());
        found
    }

    /// Reread everything, at the next lookup, if a directory read appeared,
    /// went or its mtime moved; whether one did.
    pub fn reload_if_changed(&mut self) -> bool {
        self.checked = Instant::now();
        let changed = self.loaded.as_ref().is_some_and(Loaded::changed);
        if changed {
            self.forget();
        }
        changed
    }

    fn forget(&mut self) {
        self.loaded = None;
        self.found.clear();
    }
}

/// `name`, the themes it inherits (depth first, each once) and hicolor;
/// each theme directory looked at goes in `mtimes`.
fn load_chain(
    bases: &[PathBuf],
    name: &str,
    mtimes: &mut Vec<(PathBuf, Option<SystemTime>)>,
) -> Vec<Theme> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = vec![name.to_owned()];
    while let Some(name) = stack.pop() {
        if name == HICOLOR || !seen.insert(name.clone()) {
            continue;
        }
        let Some(theme) = Theme::load(bases, &name, mtimes) else {
            continue;
        };
        stack.extend(theme.inherits.iter().rev().cloned());
        chain.push(theme);
    }
    chain.extend(Theme::load(bases, HICOLOR, mtimes));
    chain
}

/// A theme directory's `Type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fixed,
    Scalable,
    Threshold,
}

/// A directory of a theme, from `index.theme`.
#[derive(Debug, Clone)]
struct Subdir {
    path: String,
    scale: u32,
    kind: Kind,
    /// The pixels its icons fit, scale applied: `Size` for a fixed one,
    /// `MinSize`–`MaxSize` for a scalable one, `Size` ± `Threshold` else.
    lo: u32,
    hi: u32,
}

impl Subdir {
    /// How far its icons are from `target` pixels (the spec's
    /// `DirectorySizeDistance`, in pixels): 0 within its range.
    fn distance(&self, target: u32) -> u32 {
        if target < self.lo {
            self.lo - target
        } else {
            target.saturating_sub(self.hi)
        }
    }
}

/// One base dir's copy of a theme.
struct Root {
    path: PathBuf,
    icons: Icons,
}

/// Which icons a theme root's directories hold.
enum Icons {
    /// From `icon-theme.cache`, its directory indexes mapped to the
    /// theme's.
    Cache {
        cache: IconCacheFile,
        dirs: Vec<Option<usize>>,
    },
    /// From reading each directory: name → (directory, flags).
    Read(HashMap<Box<str>, Vec<(usize, u16)>>),
}

impl Icons {
    fn images(&self, name: &str) -> Vec<(usize, u16)> {
        match self {
            Icons::Cache { cache, dirs } => cache
                .images(name)
                .into_iter()
                .filter_map(|(dir, flags)| Some((dirs.get(usize::from(dir)).copied()??, flags)))
                .collect(),
            Icons::Read(names) => names.get(name).cloned().unwrap_or_default(),
        }
    }
}

struct Theme {
    inherits: Vec<String>,
    dirs: Vec<Subdir>,
    roots: Vec<Root>,
    /// `FollowsColorScheme=true`: its SVGs' stylesheets take our colours.
    follows_color_scheme: bool,
}

impl Theme {
    /// `name` from the first base holding its `index.theme`; its
    /// directories are looked for in every base. Every base's copy, there
    /// or not, goes in `mtimes`, so one appearing is noticed.
    fn load(
        bases: &[PathBuf],
        name: &str,
        mtimes: &mut Vec<(PathBuf, Option<SystemTime>)>,
    ) -> Option<Theme> {
        let copies: Vec<(PathBuf, Option<IconCacheFile>)> = bases
            .iter()
            .filter_map(|base| {
                let path = base.join(name);
                let modified = mtime(&path);
                mtimes.push((path.clone(), modified));
                let cache = IconCacheFile::open(&path, modified?);
                Some((path, cache))
            })
            .collect();
        let index = copies
            .iter()
            .find_map(|(path, _)| std::fs::read_to_string(path.join("index.theme")).ok())?;
        // With every copy cached, only the directories the caches name hold
        // icons: read just those groups of the index (hicolor has 700).
        let wanted: Option<HashSet<&str>> = copies.iter().all(|(_, c)| c.is_some()).then(|| {
            copies
                .iter()
                .filter_map(|(_, c)| c.as_ref())
                .flat_map(|c| c.dirs())
                .collect()
        });
        let Index {
            inherits,
            dirs,
            follows_color_scheme,
        } = parse_index(&index, wanted.as_ref());
        let roots = copies
            .into_iter()
            .map(|(path, cache)| {
                let icons = match cache {
                    Some(cache) => cached_icons(cache, &dirs),
                    None => read_icons(&path, &dirs),
                };
                Root { path, icons }
            })
            .collect();
        Some(Theme {
            inherits,
            dirs,
            roots,
            follows_color_scheme,
        })
    }

    /// The best file for `name` at `size` × `scale`: an
    /// exact fit, else the closest larger one (downscaling beats
    /// upscaling), else the closest smaller; ties go to a directory of
    /// the same scale, then to a fixed size over a scalable one. In a
    /// directory, PNG before SVG; XPM isn't drawn.
    fn find(&self, name: &str, size: u32, scale: u32) -> Option<IconFile> {
        /// How well a directory fits, best lowest: exact (0), larger (1)
        /// or smaller (2); the distance; another scale; scalable.
        type Fit = (u8, u32, bool, bool);
        let target = size * scale;
        let mut best: Option<(Fit, &Root, usize, u16)> = None;
        for root in &self.roots {
            for (dir, flags) in root.icons.images(name) {
                if flags & (cache::PNG | cache::SVG) == 0 {
                    continue;
                }
                let d = &self.dirs[dir];
                let distance = d.distance(target);
                let fit = if distance == 0 {
                    0
                } else if d.hi > target {
                    1
                } else {
                    2
                };
                let key = (fit, distance, d.scale != scale, d.kind == Kind::Scalable);
                if best.as_ref().is_none_or(|(k, ..)| key < *k) {
                    best = Some((key, root, dir, flags));
                }
            }
        }
        let (_, root, dir, flags) = best?;
        let ext = if flags & cache::PNG != 0 {
            "png"
        } else {
            "svg"
        };
        let file = root
            .path
            .join(&self.dirs[dir].path)
            .join(format!("{name}.{ext}"));
        let file = IconFile::from_path(file)?;
        Some(if self.follows_color_scheme {
            file.in_color_scheme_theme()
        } else {
            file
        })
    }
}

/// The icons a root's `cache` lists, its directories mapped to `dirs`.
fn cached_icons(cache: IconCacheFile, dirs: &[Subdir]) -> Icons {
    let index: HashMap<&str, usize> = dirs
        .iter()
        .enumerate()
        .map(|(i, d)| (d.path.as_str(), i))
        .collect();
    let map = cache.dirs().iter().map(|d| index.get(d).copied()).collect();
    Icons::Cache { cache, dirs: map }
}

/// The icons in `root`'s directories, read.
fn read_icons(root: &Path, dirs: &[Subdir]) -> Icons {
    // Only directories that exist: a theme's index can list hundreds.
    let top: HashSet<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let mut names: HashMap<Box<str>, Vec<(usize, u16)>> = HashMap::new();
    for (i, dir) in dirs.iter().enumerate() {
        let first = dir.path.split('/').next().unwrap_or_default();
        if !top.contains(first) {
            continue;
        }
        for (stem, flag, _) in icon_files(&root.join(&dir.path)) {
            let images = names.entry(stem.into_boxed_str()).or_default();
            match images.iter_mut().find(|(d, _)| *d == i) {
                Some((_, flags)) => *flags |= flag,
                None => images.push((i, flag)),
            }
        }
    }
    Icons::Read(names)
}

/// The icon files directly in `dir`: each one's name, kind (the cache's
/// flag for its extension) and path.
fn icon_files(dir: &Path) -> impl Iterator<Item = (String, u16, PathBuf)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().into_string().ok()?;
            let (stem, ext) = file.rsplit_once('.')?;
            let flag = match ext {
                "png" => cache::PNG,
                "svg" => cache::SVG,
                "xpm" => cache::XPM,
                _ => return None,
            };
            Some((stem.to_owned(), flag, e.path()))
        })
}

pub(super) fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// A directory group's keys, as read.
#[derive(Default)]
struct Keys<'a> {
    size: Option<u32>,
    scale: Option<u32>,
    kind: Option<&'a str>,
    min: Option<u32>,
    max: Option<u32>,
    threshold: Option<u32>,
}

/// What an `index.theme` says.
struct Index {
    inherits: Vec<String>,
    dirs: Vec<Subdir>,
    /// `FollowsColorScheme`: its SVGs take the colour scheme's stylesheet.
    follows_color_scheme: bool,
}

/// `Inherits`, `FollowsColorScheme` and the directories (`Directories`,
/// then `ScaledDirectories`) of an `index.theme`, with the spec's
/// defaults: `Scale` 1, `Type` Threshold, `MinSize`/`MaxSize` the `Size`,
/// `Threshold` 2. Directories without a group or `Size` are dropped; with
/// `only`, so is every other directory, its group not parsed.
fn parse_index(text: &str, only: Option<&HashSet<&str>>) -> Index {
    let (mut inherits, mut directories, mut scaled) = ("", "", "");
    let mut follows_color_scheme = false;
    let mut groups: HashMap<&str, Keys> = HashMap::new();
    // The group the lines belong to; `None` for one skipped.
    let mut group = None;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let wanted = name == THEME_GROUP || only.is_none_or(|o| o.contains(name));
            group = wanted.then_some(name);
            continue;
        }
        // Comments and blank lines match no key.
        let (Some(g), Some((key, value))) = (group, line.split_once('=')) else {
            continue;
        };
        let (key, value) = (key.trim_end(), value.trim());
        if g == THEME_GROUP {
            match key {
                "Inherits" => inherits = value,
                "Directories" => directories = value,
                "ScaledDirectories" => scaled = value,
                "FollowsColorScheme" => follows_color_scheme = value == "true",
                _ => {}
            }
            continue;
        }
        let keys = groups.entry(g).or_default();
        let number = value.parse().ok();
        match key {
            "Size" => keys.size = number,
            "Scale" => keys.scale = number,
            "Type" => keys.kind = Some(value),
            "MinSize" => keys.min = number,
            "MaxSize" => keys.max = number,
            "Threshold" => keys.threshold = number,
            _ => {}
        }
    }
    let list = |v: &'_ str| -> Vec<String> {
        v.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    };
    let dirs = list(directories)
        .into_iter()
        .chain(list(scaled))
        .filter_map(|path| {
            let keys = groups.get(path.as_str())?;
            let size = keys.size?;
            let kind = match keys.kind {
                Some("Fixed") => Kind::Fixed,
                Some("Scalable") => Kind::Scalable,
                _ => Kind::Threshold,
            };
            let scale = keys.scale.unwrap_or(1).max(1);
            let threshold = keys.threshold.unwrap_or(2);
            let (lo, hi) = match kind {
                Kind::Fixed => (size, size),
                Kind::Scalable => (keys.min.unwrap_or(size), keys.max.unwrap_or(size)),
                Kind::Threshold => (size.saturating_sub(threshold), size + threshold),
            };
            Some(Subdir {
                path,
                scale,
                kind,
                lo: lo * scale,
                hi: hi * scale,
            })
        })
        .collect();
    Index {
        inherits: list(inherits),
        dirs,
        follows_color_scheme,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Recolor;
    use std::fs;

    /// A fresh dir under the temp dir.
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("icon-theme-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"").unwrap();
    }

    /// An `index.theme` with `dirs` as (path, keys).
    fn index(inherits: &str, dirs: &[(&str, &str)]) -> String {
        let mut s = format!("[Icon Theme]\nName=T\nInherits={inherits}\nDirectories=");
        for (path, _) in dirs {
            s.push_str(path);
            s.push(',');
        }
        s.push('\n');
        for (path, keys) in dirs {
            s.push_str(&format!("\n[{path}]\n{keys}\n"));
        }
        s
    }

    fn theme(base: &Path, name: &str, inherits: &str, dirs: &[(&str, &str)]) {
        fs::create_dir_all(base.join(name)).unwrap();
        fs::write(base.join(name).join("index.theme"), index(inherits, dirs)).unwrap();
    }

    const HICOLOR_DIRS: &[(&str, &str)] = &[
        ("48x48/apps", "Size=48\nType=Threshold"),
        ("128x128/apps", "Size=128\nType=Threshold"),
        ("256x256/apps", "Size=256\nType=Threshold"),
        (
            "scalable/apps",
            "Size=128\nMinSize=1\nMaxSize=256\nType=Scalable",
        ),
    ];

    fn file(found: Option<IconFile>) -> String {
        match found {
            Some(found) => {
                // The theme, the directory and the file.
                let parts: Vec<_> = found.path.iter().rev().take(4).collect();
                parts
                    .iter()
                    .rev()
                    .map(|p| p.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            }
            None => "none".into(),
        }
    }

    #[test]
    fn only_the_named_directories_are_read() {
        let text = index(
            "",
            &[
                ("16x16/apps", "Size=16"),
                ("48x48/apps", "Size=48\nType=Fixed"),
                ("64x64/apps", "Size=64"),
            ],
        );
        let only = HashSet::from(["48x48/apps", "elsewhere"]);
        let dirs = parse_index(&text, Some(&only)).dirs;
        let d: Vec<_> = dirs.iter().map(|d| (d.path.as_str(), d.kind)).collect();
        assert_eq!(d, [("48x48/apps", Kind::Fixed)]);
    }

    #[test]
    fn index_defaults_follow_the_spec() {
        let Index { inherits, dirs, .. } = parse_index(
            &index(
                "A, B",
                &[
                    ("48x48/apps", "Size=48"),
                    ("48x48@2/apps", "Size=48\nScale=2\nType=Fixed"),
                    ("scalable/apps", "Size=16\nType=Scalable\nMaxSize=512"),
                    ("nosize", "Type=Fixed"),
                ],
            ),
            None,
        );
        assert_eq!(inherits, ["A", "B"]);
        let d: Vec<_> = dirs
            .iter()
            .map(|d| (d.path.as_str(), d.scale, d.kind, d.lo, d.hi))
            .collect();
        assert_eq!(
            d,
            [
                // Threshold 2 around 48.
                ("48x48/apps", 1, Kind::Threshold, 46, 50),
                // 48 at scale 2.
                ("48x48@2/apps", 2, Kind::Fixed, 96, 96),
                // MinSize the Size.
                ("scalable/apps", 1, Kind::Scalable, 16, 512),
            ]
        );
    }

    #[test]
    fn a_color_scheme_themes_svgs_are_recoloured_by_its_stylesheet() {
        let base = tmp("scheme");
        let dirs = &[("scalable/apps", "Size=48\nType=Scalable")];
        let text = index("", dirs).replace("Name=T\n", "Name=T\nFollowsColorScheme=true\n");
        fs::create_dir_all(base.join("breezy")).unwrap();
        fs::write(base.join("breezy/index.theme"), text).unwrap();
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        touch(&base, "breezy/scalable/apps/a.svg");
        touch(&base, "breezy/scalable/apps/b-symbolic.svg");
        touch(&base, "hicolor/scalable/apps/c-symbolic.svg");
        touch(&base, "hicolor/scalable/apps/d.svg");
        let mut t = IconTheme::new(vec![base.clone()], Vec::new(), "breezy");
        let recolor = |t: &mut IconTheme, name| t.lookup(name, 48, 1).unwrap().recolor;
        // The theme's own, `-symbolic` or not: its stylesheet first.
        assert_eq!(recolor(&mut t, "a"), Recolor::ColorScheme);
        assert_eq!(recolor(&mut t, "b-symbolic"), Recolor::ColorScheme);
        // Another theme's: by name.
        assert_eq!(recolor(&mut t, "c-symbolic"), Recolor::Symbolic);
        assert_eq!(recolor(&mut t, "d"), Recolor::None);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn exact_then_larger_then_smaller() {
        let base = tmp("sizes");
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        touch(&base, "hicolor/48x48/apps/a.png");
        touch(&base, "hicolor/256x256/apps/a.png");
        touch(&base, "hicolor/48x48/apps/b.png");
        touch(&base, "hicolor/128x128/apps/b.png");
        touch(&base, "hicolor/128x128/apps/c.png");
        touch(&base, "hicolor/scalable/apps/c.svg");
        let mut t = IconTheme::new(vec![base.clone()], Vec::new(), HICOLOR);
        // 48 at scale 1: the exact 48.
        assert_eq!(file(t.lookup("a", 48, 1)), "hicolor/48x48/apps/a.png");
        // 48 at scale 3 (144 px): the larger 256 over the closer 48.
        assert_eq!(file(t.lookup("a", 48, 3)), "hicolor/256x256/apps/a.png");
        // No larger one: the closest smaller.
        assert_eq!(file(t.lookup("b", 48, 3)), "hicolor/128x128/apps/b.png");
        // Scalable covers 1–256: exact, over a fixed 128.
        assert_eq!(file(t.lookup("c", 48, 3)), "hicolor/scalable/apps/c.svg");
        // A fixed exact fit beats a scalable one.
        assert_eq!(file(t.lookup("c", 128, 1)), "hicolor/128x128/apps/c.png");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_theme_then_what_it_inherits_then_hicolor_then_unthemed() {
        let base = tmp("chain");
        theme(
            &base,
            "Top",
            "Middle",
            &[("scalable/apps", "Size=16\nType=Scalable\nMaxSize=512")],
        );
        theme(&base, "Middle", "", &[("48x48/apps", "Size=48")]);
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        touch(&base, "Top/scalable/apps/one.svg");
        touch(&base, "Middle/48x48/apps/one.png");
        touch(&base, "Middle/48x48/apps/two.png");
        touch(&base, "hicolor/48x48/apps/two.png");
        touch(&base, "hicolor/48x48/apps/three.png");
        let pixmaps = tmp("chain-pixmaps");
        touch(&pixmaps, "four.png");
        let mut t = IconTheme::new(vec![base.clone()], vec![pixmaps.clone()], "Top");
        assert_eq!(file(t.lookup("one", 48, 1)), "Top/scalable/apps/one.svg");
        assert_eq!(file(t.lookup("two", 48, 1)), "Middle/48x48/apps/two.png");
        assert_eq!(
            file(t.lookup("three", 48, 1)),
            "hicolor/48x48/apps/three.png"
        );
        assert!(file(t.lookup("four", 48, 1)).ends_with("four.png"));
        assert_eq!(file(t.lookup("five", 48, 1)), "none");
        fs::remove_dir_all(&base).unwrap();
        fs::remove_dir_all(&pixmaps).unwrap();
    }

    #[test]
    fn a_symbolic_name_falls_back_to_the_plain_one_theme_by_theme() {
        let base = tmp("symbolic-fallback");
        theme(&base, "Top", "", &[("48x48/apps", "Size=48")]);
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        touch(&base, "Top/48x48/apps/both-symbolic.png");
        touch(&base, "Top/48x48/apps/both.png");
        touch(&base, "Top/48x48/apps/plain.png");
        touch(&base, "hicolor/48x48/apps/plain-symbolic.png");
        let pixmaps = tmp("symbolic-fallback-pixmaps");
        touch(&pixmaps, "loose.png");
        let mut t = IconTheme::new(vec![base.clone()], vec![pixmaps.clone()], "Top");
        // The symbolic one where there is one.
        assert_eq!(
            file(t.lookup("both-symbolic", 48, 1)),
            "Top/48x48/apps/both-symbolic.png"
        );
        // The theme's plain one before an inherited theme's symbolic one.
        assert_eq!(
            file(t.lookup("plain-symbolic", 48, 1)),
            "Top/48x48/apps/plain.png"
        );
        assert!(file(t.lookup("loose-symbolic", 48, 1)).ends_with("loose.png"));
        // A pre-rendered `.symbolic.png` before the plain one.
        touch(&base, "Top/48x48/apps/pre-symbolic.symbolic.png");
        touch(&base, "Top/48x48/apps/pre.png");
        // Another theme and back: the new files are read.
        t.set_name(HICOLOR);
        t.set_name("Top");
        let pre = t.lookup("pre-symbolic", 48, 1);
        assert_eq!(
            file(pre.clone()),
            "Top/48x48/apps/pre-symbolic.symbolic.png"
        );
        assert_eq!(pre.map(|f| f.recolor), Some(crate::Recolor::SymbolicPng));
        // Only that way round: a plain name never becomes a symbolic one.
        touch(&base, "hicolor/48x48/apps/only-symbolic.png");
        assert_eq!(file(t.lookup("only", 48, 1)), "none");
        fs::remove_dir_all(&base).unwrap();
        fs::remove_dir_all(&pixmaps).unwrap();
    }

    #[test]
    fn a_theme_is_merged_across_bases_and_its_index_comes_from_the_first() {
        let user = tmp("bases-user");
        let system = tmp("bases-system");
        // Only the system copy has an index; the user's copy adds icons.
        theme(&system, HICOLOR, "", HICOLOR_DIRS);
        touch(&user, "hicolor/scalable/apps/mine.svg");
        touch(&system, "hicolor/48x48/apps/mine.png");
        let mut t = IconTheme::new(vec![user.clone(), system.clone()], Vec::new(), HICOLOR);
        assert_eq!(
            file(t.lookup("mine", 48, 3)),
            "hicolor/scalable/apps/mine.svg"
        );
        fs::remove_dir_all(&user).unwrap();
        fs::remove_dir_all(&system).unwrap();
    }

    #[test]
    fn names_keep_their_dashes_and_lose_a_stray_extension() {
        let base = tmp("names");
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        touch(&base, "hicolor/48x48/apps/org.example.App.png");
        let mut t = IconTheme::new(vec![base.clone()], Vec::new(), HICOLOR);
        let want = "hicolor/48x48/apps/org.example.App.png";
        assert_eq!(file(t.lookup("org.example.App.png", 48, 1)), want);
        assert_eq!(file(t.lookup("org.example.App", 48, 1)), want);
        // No dash fallback for an entry's name: `org-example` isn't `org`.
        touch(&base, "hicolor/48x48/apps/org.png");
        assert_eq!(file(t.lookup("org-example", 48, 1)), "none");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_fresh_cache_is_used_and_a_stale_one_is_not() {
        let base = tmp("cache");
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        // The cache claims an icon the directories don't hold.
        let bytes = cache::tests::write(
            &["48x48/apps", "scalable/apps"],
            &[("cached", &[(1, cache::SVG)])],
            7,
        );
        fs::write(base.join("hicolor/icon-theme.cache"), bytes).unwrap();
        let mut t = IconTheme::new(vec![base.clone()], Vec::new(), HICOLOR);
        assert_eq!(
            file(t.lookup("cached", 48, 1)),
            "hicolor/scalable/apps/cached.svg"
        );
        // Older than its directory: read the directories instead.
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(base.join("hicolor/icon-theme.cache"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut t = IconTheme::new(vec![base.clone()], Vec::new(), HICOLOR);
        assert_eq!(file(t.lookup("cached", 48, 1)), "none");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_changed_theme_dir_is_reread() {
        let base = tmp("reread");
        theme(&base, HICOLOR, "", HICOLOR_DIRS);
        let mut t = IconTheme::new(vec![base.clone()], Vec::new(), HICOLOR);
        assert_eq!(file(t.lookup("late", 48, 1)), "none");
        // An install adds the icon and touches the theme dir (a new cache).
        touch(&base, "hicolor/48x48/apps/late.png");
        let later = SystemTime::now() + Duration::from_secs(2);
        fs::File::open(base.join(HICOLOR))
            .unwrap()
            .set_modified(later)
            .unwrap();
        // Remembered until the theme is checked again.
        assert_eq!(file(t.lookup("late", 48, 1)), "none");
        assert!(t.reload_if_changed());
        assert_eq!(file(t.lookup("late", 48, 1)), "hicolor/48x48/apps/late.png");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn real_caches_read_like_their_directories() {
        // The host's own themes, when it has them: every icon the cache
        // names is a file in the directory it names.
        let base = PathBuf::from("/usr/share/icons");
        let themes = fs::read_dir(&base).into_iter().flatten().flatten();
        for root in themes.map(|e| e.path()) {
            let name = root.display();
            let Some(mtime) = mtime(&root) else {
                continue;
            };
            let Ok(text) = fs::read_to_string(root.join("index.theme")) else {
                continue;
            };
            let dirs = parse_index(&text, None).dirs;
            let Some(cache) = IconCacheFile::open(&root, mtime) else {
                continue;
            };
            let cached = cached_icons(cache, &dirs);
            let Icons::Read(read) = read_icons(&root, &dirs) else {
                unreachable!();
            };
            // The files both see: the cache also flags `.icon` files and
            // names symbolic PNGs its own way.
            let files = |mut images: Vec<(usize, u16)>| {
                images.retain_mut(|(_, flags)| {
                    *flags &= cache::PNG | cache::SVG | cache::XPM;
                    *flags != 0
                });
                images.sort();
                images
            };
            for (icon, images) in read.iter().filter(|(i, _)| !i.contains('.')).take(300) {
                assert_eq!(
                    files(cached.images(icon)),
                    files(images.clone()),
                    "{name}: {icon}"
                );
            }
        }
    }
}
