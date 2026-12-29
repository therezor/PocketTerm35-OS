//! The shell's own icons, and an app's from the freedesktop icon theme.
//!
//! The shell's are Lucide's, the set Gh0st OS draws with, compiled in: one
//! look, and no search of the theme's folders before the first frame. An app
//! brings its own icon, from Papirus or wherever it installed one. A missing
//! theme is not an error: every caller has a drawn fallback.

use crate::canvas::Canvas;
use pt35_common::theme::Rgb;
use resvg::{tiny_skia, usvg};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where themes live, in the order a freedesktop lookup would search.
const ROOTS: &[&str] = &["/usr/share/icons", "/usr/local/share/icons"];

/// Sizes to try, nearest first: an SVG scales, but starting from the artwork
/// drawn for roughly the right size keeps the hinting Papirus puts in.
/// `scalable` is last: it is where an app that ships one SVG puts it.
const SIZES: &[&str] = &[
    "24x24", "32x32", "22x22", "48x48", "16x16", "64x64", "scalable",
];

/// The shell's icons by the freedesktop name the config and the code use. A
/// name that is not here comes from the theme.
const OURS: &[(&str, &str)] = &[
    ("network-wireless", include_str!("../icons/wifi.svg")),
    (
        "network-wireless-signal-excellent",
        include_str!("../icons/wifi.svg"),
    ),
    (
        "network-wireless-signal-good",
        include_str!("../icons/wifi.svg"),
    ),
    (
        "network-wireless-signal-ok",
        include_str!("../icons/wifi-2.svg"),
    ),
    (
        "network-wireless-signal-weak",
        include_str!("../icons/wifi-1.svg"),
    ),
    (
        "network-wireless-signal-none",
        include_str!("../icons/wifi-0.svg"),
    ),
    (
        "network-wireless-offline",
        include_str!("../icons/wifi-off.svg"),
    ),
    ("network-wired", include_str!("../icons/ethernet-port.svg")),
    ("bluetooth", include_str!("../icons/bluetooth.svg")),
    ("audio-volume-high", include_str!("../icons/volume-2.svg")),
    ("audio-volume-medium", include_str!("../icons/volume-1.svg")),
    ("audio-volume-low", include_str!("../icons/volume-0.svg")),
    ("audio-volume-muted", include_str!("../icons/volume-x.svg")),
    ("display-brightness", include_str!("../icons/sun.svg")),
    ("input-keyboard", include_str!("../icons/keyboard.svg")),
    ("input-mouse", include_str!("../icons/mouse.svg")),
    ("input-touchpad", include_str!("../icons/tablet.svg")),
    ("preferences-system", include_str!("../icons/settings.svg")),
    (
        "preferences-desktop-appearance",
        include_str!("../icons/palette.svg"),
    ),
    (
        "preferences-desktop-color",
        include_str!("../icons/palette.svg"),
    ),
    ("focus-top-bar", include_str!("../icons/panel-top.svg")),
    ("application-menu", include_str!("../icons/menu.svg")),
    ("cpu", include_str!("../icons/cpu.svg")),
    (
        "utilities-system-monitor",
        include_str!("../icons/activity.svg"),
    ),
    ("help-about", include_str!("../icons/info.svg")),
    ("camera-photo", include_str!("../icons/camera.svg")),
    ("view-refresh", include_str!("../icons/refresh-cw.svg")),
    (
        "power-profile-power-saver",
        include_str!("../icons/battery-full.svg"),
    ),
    (
        "power-profile-balanced",
        include_str!("../icons/sliders-horizontal.svg"),
    ),
    (
        "power-profile-performance",
        include_str!("../icons/plug-zap.svg"),
    ),
    ("video-display", include_str!("../icons/monitor.svg")),
    ("system-lock-screen", include_str!("../icons/lock.svg")),
    ("system-log-out", include_str!("../icons/log-out.svg")),
    ("system-reboot", include_str!("../icons/rotate-cw.svg")),
    ("system-shutdown", include_str!("../icons/power.svg")),
    ("multitasking-view", include_str!("../icons/copy.svg")),
    (
        "preferences-system-windows",
        include_str!("../icons/images.svg"),
    ),
    (
        "preferences-system-time",
        include_str!("../icons/clock.svg"),
    ),
    ("weather-clear-night", include_str!("../icons/moon.svg")),
    ("desktop-effects", include_str!("../icons/sparkles.svg")),
    ("view-app-grid", include_str!("../icons/layout-grid.svg")),
    ("view-list-ordered", include_str!("../icons/list.svg")),
    ("applications-all", include_str!("../icons/package.svg")),
    ("pt35-skull", include_str!("../icons/skull.svg")),
    ("memory", include_str!("../icons/memory-stick.svg")),
    ("drive-multidisk", include_str!("../icons/hard-drive.svg")),
    ("temp", include_str!("../icons/thermometer.svg")),
    ("clock", include_str!("../icons/timer.svg")),
    ("system-search", include_str!("../icons/search.svg")),
    ("view-conceal", include_str!("../icons/eye-off.svg")),
    ("view-reveal", include_str!("../icons/eye.svg")),
];

/// One rasterised icon, premultiplied RGBA, square.
pub struct Icon {
    pub size: u32,
    pixels: Vec<u8>,
}

impl Icon {
    /// Draw it as it is: for an application icon, whose colours are the point.
    pub fn draw(&self, canvas: &mut Canvas, x: i32, y: i32) {
        for row in 0..self.size {
            for col in 0..self.size {
                let i = ((row * self.size + col) * 4) as usize;
                let (r, g, b, a) = (
                    self.pixels[i],
                    self.pixels[i + 1],
                    self.pixels[i + 2],
                    self.pixels[i + 3],
                );
                if a == 0 {
                    continue;
                }
                // The pixmap is premultiplied; `blend` wants straight colour
                // plus coverage.
                let color = if a == 255 {
                    Rgb(r, g, b)
                } else {
                    let un = |c: u8| ((c as u32 * 255) / a as u32).min(255) as u8;
                    Rgb(un(r), un(g), un(b))
                };
                canvas.blend(x + col as i32, y + row as i32, a, color);
            }
        }
    }

    /// Draw the shape in one colour. Status icons belong to the theme, not to
    /// whoever drew them.
    pub fn draw_tinted(&self, canvas: &mut Canvas, x: i32, y: i32, color: Rgb) {
        for row in 0..self.size {
            for col in 0..self.size {
                let alpha = self.pixels[((row * self.size + col) * 4 + 3) as usize];
                canvas.blend(x + col as i32, y + row as i32, alpha, color);
            }
        }
    }
}

/// What an app with no icon of its own is drawn with.
pub const GENERIC_APP: &str = "application-x-executable";

/// An icon theme, with its inherited fallbacks, rasterising on first use.
pub struct Icons {
    themes: Vec<String>,
    /// The first of `themes` that is installed. Kept icons are filed under it,
    /// so installing Papirus later does not leave the stand-ins in use.
    installed: String,
    cache: HashMap<(String, u32), Option<Icon>>,
}

impl Icons {
    /// `theme` first, then the usual fallbacks. Pass the name from theme.toml.
    pub fn new(theme: &str) -> Self {
        let mut themes = vec![theme.to_string()];
        for fallback in ["Papirus-Dark", "Papirus", "hicolor"] {
            if !themes.iter().any(|t| t == fallback) {
                themes.push(fallback.to_string());
            }
        }
        let installed = themes.iter().find(|theme| is_installed(theme));
        Self {
            installed: installed.cloned().unwrap_or_default(),
            themes,
            cache: HashMap::new(),
        }
    }

    /// True when at least one of the themes is actually installed.
    pub fn available(&self) -> bool {
        !self.installed.is_empty()
    }

    /// One flat shape, made to be drawn in one colour: ours, else the theme's.
    /// Papirus keeps those under `<size>/symbolic/`, named `<name>-symbolic`,
    /// and the full-colour icon of the same name is a poor stand-in when
    /// tinted.
    pub fn get_symbolic(&mut self, name: &str, size: u32) -> Option<&Icon> {
        let symbolic = format!("{name}-symbolic");
        if let Some((_, svg)) = OURS.iter().find(|(ours, _)| *ours == name) {
            return self
                .cache
                .entry((symbolic, size))
                .or_insert_with(|| rasterise(svg.as_bytes(), size))
                .as_ref();
        }
        let key = if self.get(&symbolic, size).is_some() {
            symbolic
        } else {
            name.to_string()
        };
        self.get(&key, size)
    }

    /// The first of `names` the theme has, else the generic app icon. An app
    /// with no icon of its own still gets a picture rather than two letters.
    /// Returns the name found, so a caller can hold on to it.
    pub fn resolve(&mut self, names: &[&str], size: u32) -> Option<String> {
        names
            .iter()
            .copied()
            .filter(|name| !name.is_empty())
            .chain(std::iter::once(GENERIC_APP))
            .find(|name| self.get(name, size).is_some())
            .map(str::to_string)
    }

    pub fn get(&mut self, name: &str, size: u32) -> Option<&Icon> {
        let key = (name.to_string(), size);
        if !self.cache.contains_key(&key) {
            let kept = kept_path(&self.installed, name, size);
            let icon = kept
                .as_deref()
                .and_then(|k| read_kept(k, size))
                .or_else(|| {
                    let path = find(&self.themes, name)?;
                    let icon = render(&path, size)?;
                    if let Some(kept) = kept {
                        keep(&kept, &path, &icon);
                    }
                    Some(icon)
                });
            self.cache.insert(key.clone(), icon);
        }
        self.cache.get(&key)?.as_ref()
    }
}

fn is_installed(theme: &str) -> bool {
    ROOTS
        .iter()
        .any(|root| Path::new(root).join(theme).is_dir())
}

/// Where a drawn icon is kept between runs. The menu is a new process per
/// open: finding and drawing a screen of app icons took longer than the rest
/// of its first frame.
fn kept_path(theme: &str, name: &str, size: u32) -> Option<PathBuf> {
    // Not a file name of ours to make: one of the marks, or a path.
    if name.is_empty() || name.contains([':', '/']) || theme.contains('/') {
        return None;
    }
    let dir = pt35_common::paths::cache_dir().join("icons");
    Some(dir.join(format!("{theme}-{name}-{size}")))
}

/// When a file last changed, as the kept copy of it records.
fn stamp(path: &Path) -> Option<u128> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_nanos())
}

/// A kept icon: a line with its source's time and path, then its pixels. One
/// whose source has changed or gone is drawn again.
fn read_kept(kept: &Path, size: u32) -> Option<Icon> {
    let mut data = std::fs::read(kept).ok()?;
    let end = data.iter().position(|byte| *byte == b'\n')?;
    let (time, source) = std::str::from_utf8(&data[..end]).ok()?.split_once(' ')?;
    if stamp(Path::new(source))? != time.parse().ok()? {
        return None;
    }
    let pixels = data.split_off(end + 1);
    (pixels.len() == (size * size * 4) as usize).then_some(Icon { size, pixels })
}

/// Best effort: a full or read-only disk only costs the drawing next time.
fn keep(kept: &Path, source: &Path, icon: &Icon) {
    let (Some(time), Some(source), Some(dir)) = (stamp(source), source.to_str(), kept.parent())
    else {
        return;
    };
    let mut data = format!("{time} {source}\n").into_bytes();
    data.extend_from_slice(&icon.pixels);
    // The bar and the menu may both write it: each its own file, then a rename.
    let part = kept.with_extension(format!("{}.part", std::process::id()));
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&part, data))
        .and_then(|()| std::fs::rename(&part, kept));
    if let Err(e) = written {
        log::debug!("keeping {}: {e}", kept.display());
        let _ = std::fs::remove_file(&part);
    }
}

/// First `<root>/<theme>/<size>/<category>/<name>.svg` that exists.
fn find(themes: &[String], name: &str) -> Option<PathBuf> {
    // Not a theme name: one of ours (`pt35:skull`) or a path.
    if name.is_empty() || name.contains([':', '/']) {
        return None;
    }
    let file = format!("{name}.svg");
    for root in ROOTS {
        for theme in themes {
            for size in SIZES {
                let dir = PathBuf::from(root).join(theme).join(size);
                let Ok(categories) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for category in categories.flatten() {
                    let candidate = category.path().join(&file);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                    // Papirus nests its symbolic set one level deeper. Only
                    // that one: listing `apps` to look for folders reads 8000
                    // entries, and a miss did it for every size of every theme.
                    if category.file_name() != "symbolic" {
                        continue;
                    }
                    let Ok(nested) = std::fs::read_dir(category.path()) else {
                        continue;
                    };
                    for sub in nested.flatten() {
                        let candidate = sub.path().join(&file);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
    }
    None
}

fn render(path: &PathBuf, size: u32) -> Option<Icon> {
    rasterise(&std::fs::read(path).ok()?, size)
}

fn rasterise(svg: &[u8], size: u32) -> Option<Icon> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let source = tree.size();
    let scale = (size as f32 / source.width()).min(size as f32 / source.height());
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Some(Icon {
        size,
        pixels: pixmap.take(),
    })
}

/// The Papirus name for a volume level, so the icon follows the level the way
/// the old drawn meter did.
pub fn volume_icon(level: u8, muted: bool) -> &'static str {
    match (muted, level) {
        (true, _) | (_, 0) => "audio-volume-muted",
        (_, 1..=33) => "audio-volume-low",
        (_, 34..=66) => "audio-volume-medium",
        _ => "audio-volume-high",
    }
}

/// The Papirus name for a signal strength. `None` is "no network".
pub fn wifi_icon(signal: Option<u8>) -> &'static str {
    match signal {
        None => "network-wireless-offline",
        Some(0..=20) => "network-wireless-signal-none",
        Some(21..=40) => "network-wireless-signal-weak",
        Some(41..=60) => "network-wireless-signal-ok",
        Some(61..=80) => "network-wireless-signal-good",
        Some(_) => "network-wireless-signal-excellent",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_icon_follows_the_level() {
        assert_eq!(volume_icon(0, false), "audio-volume-muted");
        assert_eq!(volume_icon(80, true), "audio-volume-muted");
        assert_eq!(volume_icon(20, false), "audio-volume-low");
        assert_eq!(volume_icon(50, false), "audio-volume-medium");
        assert_eq!(volume_icon(90, false), "audio-volume-high");
    }

    #[test]
    fn the_wifi_icon_follows_the_signal() {
        assert_eq!(wifi_icon(None), "network-wireless-offline");
        assert_eq!(wifi_icon(Some(10)), "network-wireless-signal-none");
        assert_eq!(wifi_icon(Some(95)), "network-wireless-signal-excellent");
    }

    #[test]
    fn every_icon_of_ours_draws_with_no_theme_installed() {
        let mut icons = Icons::new("NoSuchTheme");
        for (name, _) in OURS {
            let icon = icons
                .get_symbolic(name, 20)
                .unwrap_or_else(|| panic!("{name}"));
            assert!(
                icon.pixels.chunks(4).any(|px| px[3] > 120),
                "{name} has ink"
            );
        }
    }

    #[test]
    fn a_kept_icon_reads_back_until_its_source_changes() {
        let dir = std::env::temp_dir().join(format!("pt35-icons-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (source, kept) = (dir.join("a.svg"), dir.join("Theme-org.a.App-2"));
        std::fs::write(&source, "one").unwrap();
        let icon = Icon {
            size: 2,
            pixels: (0..16).collect(),
        };
        keep(&kept, &source, &icon);
        assert_eq!(read_kept(&kept, 2).unwrap().pixels, icon.pixels);
        assert!(
            read_kept(&kept, 3).is_none(),
            "another size is not this one"
        );

        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let file = std::fs::File::options().write(true).open(&source).unwrap();
        file.set_modified(later).unwrap();
        assert!(read_kept(&kept, 2).is_none(), "the source changed");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_theme_is_not_an_error() {
        let mut icons = Icons::new("NoSuchTheme");
        assert!(icons.get("definitely-not-an-icon", 24).is_none());
    }
}
