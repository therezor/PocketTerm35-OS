//! The fullscreen menu surface.
//!
//! Three bands: a header with the screen title, a list of thumb-sized rows, and
//! a hint bar that says what the twelve physical buttons do *here*. The hint bar
//! exists because six of those buttons are letters — without a legend on screen
//! there is nothing to tell you that X searches and Y goes home.

use anyhow::Result;
use pt35_common::menu::Layout;
use pt35_common::theme::{Rgb, Theme};
use pt35_ui::canvas::Canvas;
use pt35_ui::font::Font;
use pt35_ui::keys::{Key, Mode};
use pt35_ui::layer::{self, App, SurfaceSpec};
use pt35_ui::widgets::{self, Rect};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use crate::model::{Model, Row, Step};
use crate::{exec, providers};

/// One entry in the bottom legend. The pill is coloured like the physical
/// button so the legend can be read at a glance instead of word by word.
/// The launcher's side buttons: not apps, so not in the app list.
#[derive(Clone, Copy)]
enum Side {
    Screen(pt35_common::menu::Builtin),
    Page(&'static str),
}

/// Label, what it opens, icon, and the colour that marks it. Three of them, so
/// the colour is what you actually navigate by.
struct SideButton {
    label: &'static str,
    target: Side,
    icon: &'static str,
    tint: fn(&pt35_common::theme::Colors) -> Rgb,
}

/// How often the menu wakes up.
const TICK: Duration = Duration::from_millis(250);
/// A right-click menu: its rows, as a label and the button each one stands
/// for, and where they were drawn.
struct Popup {
    x: i32,
    y: i32,
    items: Vec<(&'static str, &'static str)>,
    hot: usize,
    rects: Vec<(i32, i32, i32, i32)>,
}

/// Height of one row of the right-click menu.
const POPUP_ROW: i32 = 40;

/// How far left of the drawn scrollbar still counts as on it.
const SCROLLBAR_SLOP: i32 = 16;
/// The tinted square behind a row's icon, and the icon in it.
const ROW_BADGE: i32 = 36;
const ROW_ICON: u32 = 22;
/// The launcher's side column.
const DOCK_W: i32 = 104;
/// From the end of one name in the header's path to the start of the next.
const CRUMB_GAP: i32 = 24;
/// Between a key in the legend and what it does.
const HINT_GAP: i32 = 8;
/// The header's search field.
const SEARCH_W: i32 = 260;
/// How many of those ticks go by between reads of the daemon.
const POLL_TICKS: u8 = 4;

const SIDE: &[SideButton] = &[
    SideButton {
        label: "Windows",
        target: Side::Screen(pt35_common::menu::Builtin::Windows),
        icon: "multitasking-view",
        tint: |c| c.button_x,
    },
    SideButton {
        label: "Settings",
        target: Side::Screen(pt35_common::menu::Builtin::Quick),
        icon: "preferences-system",
        tint: |c| c.accent,
    },
    SideButton {
        label: "Power",
        target: Side::Page("power"),
        icon: "system-shutdown",
        tint: |c| c.critical,
    },
];

#[derive(Clone, Copy)]
struct Hint {
    button: &'static str,
    action: &'static str,
}

// No Start anywhere but the search legend. B goes back and, at the top screen,
// back means out: two keys for one job is one key wasted on a device with
// twelve of them.
const NAV_HINTS: &[Hint] = &[
    Hint {
        button: "A",
        action: "Open",
    },
    Hint {
        button: "B",
        action: "Back",
    },
    Hint {
        button: "X",
        action: "Find",
    },
    Hint {
        button: "Y",
        action: "Home",
    },
];

const WINDOW_HINTS: &[Hint] = &[
    Hint {
        button: "←→",
        action: "Move",
    },
    Hint {
        button: "A",
        action: "Focus",
    },
    Hint {
        button: "B",
        action: "Back",
    },
    // Searching three tiles you can see is not worth a key. Closing all of
    // them is, and it asks first.
    Hint {
        button: "X",
        action: "Close all",
    },
    Hint {
        button: "Y",
        action: "Close",
    },
];

const MOUSE_HINTS: &[Hint] = &[
    Hint {
        button: "A",
        action: "Click",
    },
    Hint {
        button: "B",
        action: "Options",
    },
    Hint {
        button: "X/Y",
        action: "Scroll",
    },
    Hint {
        button: "R",
        action: "Buttons mode",
    },
];

const QUICK_HINTS: &[Hint] = &[
    Hint {
        button: "←→",
        action: "Adjust",
    },
    Hint {
        button: "B",
        action: "Back",
    },
    Hint {
        button: "Y",
        action: "Home",
    },
];

// Start here clears the search rather than closing the menu: the list decides
// that before the model ever sees the key.
// Start earns its place here: it drops the whole filter at once, which
// Backspace only does one character at a time.
const FILTER_HINTS: &[Hint] = &[
    Hint {
        button: "Enter",
        action: "Open",
    },
    Hint {
        button: "↑↓",
        action: "Move",
    },
    Hint {
        button: "Start",
        action: "Clear",
    },
    Hint {
        button: "Bksp",
        action: "Exit",
    },
];

/// The Wi-Fi popup's legend. Enter, Esc and Tab where the face buttons are
/// not keys of their own: on stock firmware they type, in Mouse mode they
/// click.
fn prompt_hints(prompt: &crate::wifi::Prompt, keys: bool) -> Vec<Hint> {
    let (ok, cancel, show) = if keys {
        ("Enter", "Esc", "Tab")
    } else {
        ("A", "B", "X")
    };
    let mut hints = Vec::new();
    if !prompt.connecting {
        hints.push(Hint {
            button: ok,
            action: "Connect",
        });
    }
    hints.push(Hint {
        button: cancel,
        action: "Cancel",
    });
    if prompt.has_field() && !prompt.connecting {
        hints.push(Hint {
            button: show,
            action: if prompt.reveal { "Hide" } else { "Show" },
        });
    }
    hints
}

pub struct Menu {
    theme: Theme,
    font: Font,
    mono: Font,
    /// For the things you press. Regular text at 16px on this panel is thin.
    bold: Font,
    model: Model,
    status: Option<pt35_common::ipc::Status>,
    icons: pt35_ui::icon::Icons,
    /// Which of the launcher's side buttons has the cursor, if any. The apps
    /// are a list and these three are not, so they are tracked apart.
    side: Option<usize>,
    windows: usize,
    /// Nothing is open on the workspace behind the menu.
    desktop: bool,
    /// Hit boxes recorded by the last draw, so touch never has to re-derive
    /// the layout and drift from it.
    /// `(left, top, right, bottom, row index)`. The index is carried rather
    /// than inferred from the hit box's position in this list.
    row_hits: Vec<(i32, i32, i32, i32, usize)>,
    /// Where the switcher's strip is held while the pointer drives it. `None`
    /// off the switcher.
    strip_scroll: Option<i32>,
    /// The last thing that moved the selection was the pointer, not a key.
    pointer_driven: bool,
    /// The right-click menu, while it is up.
    popup: Option<Popup>,
    /// The header's breadcrumbs: `(left, right, depth)`.
    crumb_hits: Vec<(i32, i32, usize)>,
    /// The scrollbar as last drawn: `(left, right, top, bottom, thumb height)`,
    /// hit box included. `None` when everything fits.
    scrollbar: Option<(i32, i32, i32, i32, i32)>,
    /// The launcher's side column, same idea. Touch is the way back in when the
    /// RP2040 that owns the keyboard drops off the USB bus, and Windows,
    /// Settings and Power were unreachable that way.
    side_hits: Vec<(i32, i32, i32, i32, usize)>,
    hint_hits: Vec<(i32, i32, i32, &'static str)>,
    error: Option<String>,
    /// A slow provider still running on a worker thread, and the screen it
    /// belongs to. The menu draws a placeholder until it lands.
    loading: Option<(pt35_common::menu::Builtin, Receiver<providers::Items>)>,
    /// Ticks since the daemon was last asked. See [`Menu::tick`].
    since_poll: u8,
    /// App profiles, for matching a launcher row to an open window.
    apps: pt35_common::apps::AppTable,
    motion: Motion,
    /// Depth of the last theme pick. A settings screen under it reads out a
    /// value the pick may have changed.
    theme_picked_at: Option<usize>,
    /// The window last reported to pt35d as under the switcher's cursor.
    hover_sent: Option<i64>,
    /// Whether pt35d was last told the launcher is in front.
    launcher_sent: Option<(bool, Option<String>)>,
    /// A Bluetooth scan is running until then; the list is re-read meanwhile.
    scan_until: Option<std::time::Instant>,
    /// Switcher previews read so far, by window id, with the file's mtime so
    /// a fresher capture replaces them.
    previews: std::collections::HashMap<i64, Preview>,
    /// Captures that would not decode, by the mtime they had, so a bad file is
    /// read once and not on every frame.
    bad_previews: std::collections::HashMap<i64, std::time::SystemTime>,
    /// The cards the last frame drew. Only those are waiting for a picture.
    cards_drawn: Vec<i64>,
    /// A drag that began on the scrollbar, until the button or finger lifts.
    scrolling: bool,
    /// The Wi-Fi password popup, while it is up. It takes every key and tap.
    wifi: Option<crate::wifi::Prompt>,
    /// A join running on a worker thread, and the network it is for. It
    /// outlives a cancelled popup, so the list still shows the network once it
    /// connects.
    joining: Option<(String, Receiver<Result<(), crate::wifi::Failure>>)>,
    /// The popup's show/hide button as last drawn: `(left, top, right, bottom)`.
    reveal_hit: Option<(i32, i32, i32, i32)>,
}

/// One window's picture, as pt35d captured it.
struct Preview {
    modified: std::time::SystemTime,
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

fn preview_path(id: i64) -> std::path::PathBuf {
    pt35_common::paths::previews_dir().join(format!("{id}.ppm"))
}

fn preview_modified(id: i64) -> Option<std::time::SystemTime> {
    std::fs::metadata(preview_path(id)).ok()?.modified().ok()
}

fn read_preview(id: i64) -> Option<Preview> {
    let path = preview_path(id);
    let modified = preview_modified(id)?;
    let (width, height, rgb) = pt35_ui::pixel::parse_ppm(&std::fs::read(&path).ok()?)?;
    Some(Preview {
        modified,
        width,
        height,
        rgb,
    })
}

/// The two movements the menu has: the selection gliding to its new row, and
/// a new screen settling in from a few pixels down. At the default speed both
/// are over in about a tenth of a second, and nothing is drawn for them once
/// they are.
struct Motion {
    /// How long the glide and the settle take. `None` is no motion.
    spans: Option<(Duration, Duration)>,
    screen: (usize, String),
    entered: std::time::Instant,
    from: Option<(i32, i32)>,
    to: Option<(i32, i32)>,
    moved: std::time::Instant,
}

/// How far a new screen rises as it settles.
const ENTER_RISE: f32 = 12.0;

/// Ease-out: quick to start, soft to land.
fn ease(elapsed: Duration, span: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

impl Motion {
    fn new(speed: u8) -> Self {
        let long_ago = std::time::Instant::now() - Duration::from_secs(1);
        Self {
            spans: pt35_common::theme::animation_spans(speed),
            screen: (0, String::new()),
            entered: long_ago,
            from: None,
            to: None,
            moved: long_ago,
        }
    }

    /// Note which screen is up. A new one starts its rise and forgets the old
    /// selection, so nothing glides across from a different list.
    fn screen(&mut self, id: (usize, String)) {
        if id != self.screen {
            self.screen = id;
            self.entered = std::time::Instant::now();
            self.from = None;
            self.to = None;
        }
    }

    fn set_speed(&mut self, speed: u8) {
        self.spans = pt35_common::theme::animation_spans(speed);
    }

    /// Pixels to push the body down while the screen settles.
    fn rise(&self) -> i32 {
        let Some((_, settle)) = self.spans else {
            return 0;
        };
        ((1.0 - ease(self.entered.elapsed(), settle)) * ENTER_RISE) as i32
    }

    /// Where to draw the selection on its way to `target`, down a list or
    /// along a strip.
    fn glide(&mut self, target: i32) -> i32 {
        self.glide_to((0, target)).1
    }

    /// The same across a grid.
    fn glide_to(&mut self, target: (i32, i32)) -> (i32, i32) {
        if self.spans.is_none() {
            return target;
        }
        if self.to != Some(target) {
            self.from = Some(self.current().unwrap_or(target));
            self.to = Some(target);
            self.moved = std::time::Instant::now();
        }
        self.current().unwrap_or(target)
    }

    fn current(&self) -> Option<(i32, i32)> {
        let (from, to) = (self.from?, self.to?);
        let (glide, _) = self.spans?;
        let k = ease(self.moved.elapsed(), glide);
        let step = |from: i32, to: i32| from + ((to - from) as f32 * k) as i32;
        Some((step(from.0, to.0), step(from.1, to.1)))
    }

    fn busy(&self) -> bool {
        self.spans.is_some_and(|(glide, settle)| {
            self.moved.elapsed() < glide || self.entered.elapsed() < settle
        })
    }
}

impl Menu {
    pub fn new(theme: Theme, font: Font, mono: Font, bold: Font, model: Model) -> Self {
        let status = crate::live::status();
        // With the pt35 firmware the face buttons are F-keys, so a letter is
        // a letter: typing never presses a button.
        let pt35_firmware = status.as_ref().is_some_and(|s| s.pt35_firmware);
        pt35_ui::keys::set_letters_are_buttons(!pt35_firmware);
        let icons = pt35_ui::icon::Icons::new(&theme.icons.theme);
        let theme_animations = theme.menu.animations;
        Self {
            icons,
            side: None,
            theme,
            font,
            mono,
            bold,
            model,
            windows: status.as_ref().map(|s| s.windows.len()).unwrap_or(0),
            // No daemon is no desktop: the menu has to be closable then, or it
            // covers everything with nothing able to take it down.
            desktop: status.as_ref().is_some_and(|s| s.workspace_empty()),
            status,
            row_hits: Vec::new(),
            strip_scroll: None,
            pointer_driven: false,
            popup: None,
            crumb_hits: Vec::new(),
            scrollbar: None,
            side_hits: Vec::new(),
            hint_hits: Vec::new(),
            error: None,
            loading: None,
            since_poll: 0,
            apps: pt35_common::load_config("pt35/apps.toml"),
            motion: Motion::new(theme_animations),
            theme_picked_at: None,
            hover_sent: None,
            launcher_sent: None,
            scan_until: None,
            previews: std::collections::HashMap::new(),
            bad_previews: std::collections::HashMap::new(),
            cards_drawn: Vec::new(),
            scrolling: false,
            wifi: None,
            joining: None,
            reveal_hit: None,
        }
    }

    /// A card with no picture yet whose capture is there to be read.
    fn preview_wanted(&self, id: i64) -> bool {
        !self.previews.contains_key(&id)
            && preview_modified(id).is_some_and(|m| self.bad_previews.get(&id) != Some(&m))
    }

    /// Whether a launcher row already has a window open.
    ///
    /// The daemon focuses rather than duplicating when you pick one of these,
    /// so the row says so before you press it.
    fn is_running(&self, payload: &str) -> bool {
        let Some(status) = self.status.as_ref() else {
            return false;
        };
        let Some(binary) = payload
            .strip_prefix("exec:")
            .and_then(pt35_common::apps::command_binary)
            .map(|b| b.rsplit('/').next().unwrap_or(&b).to_lowercase())
        else {
            return match payload.strip_prefix("app:") {
                Some(id) => self
                    .apps
                    .get(id)
                    .is_some_and(|app| status.windows.iter().any(|w| app.matches_app(&w.app))),
                None => false,
            };
        };
        status
            .windows
            .iter()
            .any(|w| w.app.to_lowercase() == binary)
    }

    /// True when this menu is standing in for a desktop, because nothing is
    /// open behind it. It cannot be closed then: there would be nothing there.
    fn is_desktop(&self) -> bool {
        self.desktop && self.model.depth() == 1
    }

    /// A screen you read and do not press: System, About.
    fn readonly(&self) -> bool {
        self.model
            .dynamic_builtin()
            .is_some_and(|builtin| providers::screen(builtin).readonly)
    }

    /// The launcher row Y would pin: an app, on the top screen, with no search
    /// open.
    fn pin_target(&self) -> Option<String> {
        let filtering = self.model.screen().list.mode() == Mode::Filter;
        if !self.on_launcher() || self.model.depth() != 1 || filtering || self.side.is_some() {
            return None;
        }
        self.model
            .selected_payload()
            .filter(|p| p.starts_with("app:") || p.starts_with("exec:"))
            .map(str::to_string)
    }

    /// What a right click on the selected row offers, as a label and the
    /// button that does it. Empty when a plain click is all the row has.
    fn row_options(&self) -> Vec<(&'static str, &'static str)> {
        if let Some(payload) = self.pin_target() {
            let pinned = crate::providers::pins().contains(&payload);
            return vec![("Open", "A"), (if pinned { "Unpin" } else { "Pin" }, "Y")];
        }
        if self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::Windows) {
            return match self.model.selected_payload() {
                Some(p) if p != providers::HOME => {
                    vec![("Switch to", "A"), ("Close", "Y"), ("Close all", "X")]
                }
                _ => Vec::new(),
            };
        }
        Vec::new()
    }

    /// The right-click menu, drawn last so it sits over everything. It opens
    /// at the pointer and moves in to stay on screen.
    fn draw_popup(&mut self, canvas: &mut Canvas) {
        let Some(mut popup) = self.popup.take() else {
            return;
        };
        let c = self.theme.color.clone();
        let radius = self.theme.menu.radius;
        let size = self.theme.font.size_hint;
        let pad = 14;
        let mut widest = 0;
        for (label, _) in &popup.items {
            widest = widest.max(self.bold.measure(label, size) as i32);
        }
        let width = (widest + pad * 2 + 8).max(150);
        let height = POPUP_ROW * popup.items.len() as i32 + 8 + widgets::LIFT;
        let x = popup.x.min(canvas.width as i32 - width - 2).max(2);
        let y = popup.y.min(canvas.height as i32 - height - 2).max(2);
        let card = Rect::new(x, y, width, height);
        widgets::card(canvas, card, radius, c.background_alt, c.edge());
        popup.rects.clear();
        for (i, (label, _)) in popup.items.iter().enumerate() {
            let row = Rect::new(x + 4, y + 4 + i as i32 * POPUP_ROW, width - 8, POPUP_ROW);
            let (face, ink) = if i == popup.hot {
                widgets::fill(canvas, row, radius - radius.min(2), c.border);
                (&mut self.bold, c.foreground)
            } else {
                (&mut self.font, c.soft())
            };
            let baseline = widgets::baseline(row.centre().1, size);
            face.draw(canvas, label, x + pad, baseline, size, ink);
            popup
                .rects
                .push((row.x, row.y, row.x + row.w, row.y + row.h));
        }
        self.popup = Some(popup);
    }

    fn on_launcher(&self) -> bool {
        matches!(
            self.model.screen().source,
            crate::model::Source::Dynamic {
                builtin: pt35_common::menu::Builtin::Launcher,
                ..
            }
        )
    }

    /// Push a builtin screen, reading its rows off the Wayland thread when they
    /// are slow to come by.
    fn open(&mut self, builtin: pt35_common::menu::Builtin) {
        let screen = providers::screen(builtin);
        let Some(scanning) = screen.scanning else {
            self.model
                .push_dynamic(builtin, screen.title, (screen.rows)());
            return;
        };
        self.model
            .push_dynamic(builtin, screen.title, providers::placeholder(scanning));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send((screen.rows)());
        });
        self.loading = Some((builtin, rx));
    }

    /// Open a screen from inside the menu. The switcher then starts on the
    /// Launcher card: the launcher is the "window" you were in.
    fn open_here(&mut self, builtin: pt35_common::menu::Builtin) {
        self.open(builtin);
        if builtin == pt35_common::menu::Builtin::Windows {
            self.model.screen_mut().list.select_item(0);
        }
    }

    fn open_side(&mut self, index: usize) -> bool {
        self.side = None;
        match SIDE.get(index).map(|button| button.target) {
            Some(Side::Screen(builtin)) => {
                self.open_here(builtin);
                true
            }
            Some(Side::Page(page)) => {
                self.model.open_page(page);
                true
            }
            None => true,
        }
    }

    /// Feed a tap to the model as if the matching button had been pressed.
    ///
    /// Every pill that is drawn is hit-tested and every one that is
    /// hit-tested does something.
    fn press(&mut self, button: &str) -> bool {
        let key = match button {
            // In Mouse mode B is the right button, and its pill says Options.
            "B" if self.mouse_mode() => return self.options_here(),
            "←→" => Key::new(pt35_ui::keys::sym::RIGHT),
            "Bksp" => Key::new(pt35_ui::keys::sym::BACKSPACE),
            "↑↓" => Key::new(pt35_ui::keys::sym::DOWN),
            // The button's own keysym, not its letter: with the pt35
            // firmware a letter is only a letter.
            "A" => Key::new(pt35_ui::keys::sym::BUTTON_A),
            "B" => Key::new(pt35_ui::keys::sym::BUTTON_B),
            "X" => Key::new(pt35_ui::keys::sym::BUTTON_X),
            "Y" => Key::new(pt35_ui::keys::sym::BUTTON_Y),
            "R" => Key::new(pt35_ui::keys::sym::BUTTON_R),
            "X/Y" => Key::new(pt35_ui::keys::sym::DOWN),
            "Start" => Key::new(pt35_ui::keys::sym::PAUSE),
            "Enter" => Key::new(pt35_ui::keys::sym::RETURN),
            "Esc" => Key::new(pt35_ui::keys::sym::ESCAPE),
            "Tab" => Key::new(pt35_ui::keys::sym::TAB),
            _ => return true,
        };
        // Through `key`, so a pill does what its button does: R, L and Select
        // are handled there, before the list sees them.
        App::key(self, key)
    }

    fn mouse_mode(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.input_mode == pt35_common::ipc::InputMode::Mouse)
    }

    /// The right-click menu of the row under the cursor, as if clicked there.
    fn options_here(&mut self) -> bool {
        let cursor = self.model.screen().list.cursor_index();
        match self.row_hits.iter().find(|hit| hit.4 == cursor).copied() {
            Some((left, top, right, bottom, _)) => {
                self.back_click(f64::from((left + right) / 2), f64::from((top + bottom) / 2))
            }
            None => true,
        }
    }

    /// Ask the daemon to do something and wait for the reply. Waiting is the
    /// point: the daemon has applied the change by the time it answers, so the
    /// value on screen can be re-read with no sleep.
    fn ctl(&mut self, args: &[&str]) -> Result<(), String> {
        let request = pt35_common::ipc::Request::from_ctl(args)?;
        match crate::live::request(&request) {
            Ok(pt35_common::ipc::Response::Error { message }) => Err(message),
            Ok(_) => Ok(()),
            Err(message) => Err(message),
        }
    }

    /// Re-read the daemon and rebuild the current screen from it.
    ///
    /// Both halves matter. The rows of a page screen read `self.status` as they
    /// draw, but a builtin screen's rows were built by its provider and are
    /// frozen: without the rebuild, toggling Wi-Fi or Touch leaves the pill on
    /// its old value, which is the opposite of watching it flip.
    fn resync(&mut self) {
        self.status = crate::live::status();
        self.windows = self.status.as_ref().map_or(0, |s| s.windows.len());
        self.desktop = self.status.as_ref().is_some_and(|s| s.workspace_empty());
        let Some(builtin) = self.model.dynamic_builtin() else {
            return;
        };
        let screen = providers::screen(builtin);
        if screen.scanning.is_none() {
            self.model.replace_dynamic((screen.rows)());
            return;
        }
        // A slow screen reads off the Wayland thread, as when it opened. The
        // old rows stay up meanwhile: a radio that has just been switched on
        // has news worth the wait.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if matches!(builtin, pt35_common::menu::Builtin::Bluetooth) {
                // `power on` returns before the adapter says so.
                std::thread::sleep(Duration::from_millis(800));
            }
            let _ = tx.send((screen.rows)());
        });
        self.loading = Some((builtin, rx));
    }

    fn apply(&mut self, step: Step) -> bool {
        let keep = self.apply_step(step);
        self.reread_after_pick();
        keep
    }

    /// Back from Palette, Appearance has to read out the palette you picked.
    /// Only a settings screen is read again: the launcher's rows walk every
    /// .desktop folder.
    fn reread_after_pick(&mut self) {
        let depth = self.model.depth();
        if self.theme_picked_at.is_none_or(|picked| depth >= picked) {
            return;
        }
        self.theme_picked_at = Some(depth);
        if let Some(builtin) = self
            .model
            .dynamic_builtin()
            .filter(|builtin| providers::screen(*builtin).theme)
        {
            self.model.replace_dynamic(providers::items(builtin));
        }
    }

    fn apply_step(&mut self, step: Step) -> bool {
        self.error = None;
        match step {
            Step::Close(payload) => {
                match payload.strip_prefix("con:").and_then(|id| id.parse().ok()) {
                    Some(id) => {
                        let request = pt35_common::ipc::Request::Window {
                            action: pt35_common::ipc::WindowAction::CloseId(id),
                        };
                        // Counted now, not at the next poll: closing the last
                        // window here makes this menu the desktop, and B must
                        // not leave it.
                        if let Some(status) = self.status.as_mut() {
                            status.windows.retain(|w| w.id != id);
                            self.desktop = status.workspace_empty();
                        }
                        match crate::live::request(&request) {
                            Ok(pt35_common::ipc::Response::Error { message }) => {
                                self.error = Some(message)
                            }
                            Err(message) => self.error = Some(message),
                            Ok(_) => {}
                        }
                    }
                    None => self.error = Some("that row is not a window".into()),
                }
                // Take the row out now. sway answers `kill` before the client
                // has actually gone, so re-reading would show it still open. The
                // The tick puts it back if the app refuses to close.
                self.model.drop_dynamic(&payload);
                // Counted now, not at the next poll: closing the last window
                // makes this menu the desktop, and B must not leave it.
                self.windows = self.windows.saturating_sub(1);
                true
            }
            Step::Adjust(adjust, up) => {
                let args = adjust.step(up);
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if let Err(message) = self.ctl(&args) {
                    self.error = Some(message);
                }
                let quick = self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::Quick);
                match self.model.dynamic_items().filter(|_| quick) {
                    Some(items) => {
                        let mut items = items.to_vec();
                        self.status = crate::live::status();
                        if let Some(status) = &self.status {
                            providers::patch_levels(&mut items, status);
                        }
                        self.model.replace_dynamic(items);
                    }
                    None => self.resync(),
                }
                true
            }
            Step::RunStay(command) => {
                if let Err(message) = exec::perform(&command) {
                    self.error = Some(message);
                }
                // Results land over the next seconds: Bluetooth's discovery
                // runs 12, a Wi-Fi scan about 4.
                if let crate::model::Command::Helper(c) = &command {
                    let scan = if c.contains("bluetooth scan") {
                        Some(13)
                    } else if c.contains("wifi scan") {
                        Some(6)
                    } else {
                        None
                    };
                    if let Some(seconds) = scan {
                        self.scan_until =
                            Some(std::time::Instant::now() + Duration::from_secs(seconds));
                    }
                }
                if matches!(command, crate::model::Command::Theme(_)) {
                    self.theme_picked_at = Some(self.model.depth());
                    self.theme = pt35_common::load_theme();
                    // So a new speed takes effect on this menu too.
                    self.motion.set_speed(self.theme.menu.animations);
                    self.model.set_launcher_grid(launcher_grid(&self.theme));
                }
                // A shell payload is a detached script, so its effect lands after
                // it has been spawned. Everything else went through the daemon,
                // which had already applied it when it replied.
                if matches!(
                    exec::plan(&command),
                    exec::Plan::Shell(_) | exec::Plan::Spawn(_)
                ) {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
                self.resync();
                true
            }
            // The menu is the desktop, so closing it means going back to the
            // top screen. There is nothing behind it to close onto.
            Step::Quit if self.desktop => {
                let step = self.model.go_home();
                self.apply(step)
            }
            Step::Quit => {
                // Tell the daemon on the way out rather than leaving it to
                // notice on its next poll, which left every button dead for up
                // to two seconds after the menu had gone.
                let _ = crate::live::request(&pt35_common::ipc::Request::Menu {
                    action: pt35_common::ipc::Toggle::Off,
                    page: None,
                });
                false
            }
            Step::Run(command) => {
                // A launch that fails must not close the menu: the screen would
                // go back to an empty workspace with no word of what happened.
                if let Err(message) = exec::perform(&command) {
                    self.error = Some(message);
                    return true;
                }
                // Tell pt35d now, as Quit does: otherwise it holds the menu's
                // bindings and the bar's state until its next poll.
                let _ = crate::live::request(&pt35_common::ipc::Request::Menu {
                    action: pt35_common::ipc::Toggle::Off,
                    page: None,
                });
                false
            }
            Step::Open(builtin) => {
                self.open_here(builtin);
                true
            }
            Step::TogglePin(payload) => {
                match providers::toggle_pin(&payload) {
                    Ok(pinned) => {
                        self.model.replace_dynamic(providers::items(
                            pt35_common::menu::Builtin::Launcher,
                        ));
                        // It just moved: keep the cursor on it.
                        self.model.focus_payload(&payload);
                        let _ = pinned;
                    }
                    Err(e) => self.error = Some(format!("pinning: {e}")),
                }
                true
            }
            Step::Join(network) => {
                if network.asks_first() {
                    self.wifi = Some(crate::wifi::Prompt::new(network));
                } else {
                    let rx = crate::wifi::connect(&network, None);
                    self.joining = Some((network.ssid.clone(), rx));
                    self.wifi = Some(crate::wifi::Prompt::connecting(network));
                }
                true
            }
            Step::Redraw | Step::Nothing => true,
        }
    }

    /// Where you are: the path, its last name the screen in front and every
    /// one before it a link. A search takes the right-hand side.
    fn draw_header(&mut self, canvas: &mut Canvas) -> i32 {
        let theme = self.theme.clone();
        let c = &theme.color;
        let height = theme.menu.header_height as i32;
        let pad = theme.menu.padding_x as i32;
        let centre = height / 2 + 1;
        let size = theme.font.size_title;
        let small = theme.font.size_hint;
        let baseline = widgets::baseline(centre, size);
        self.crumb_hits.clear();

        let trail: Vec<String> = self.model.trail().iter().map(|t| t.to_string()).collect();
        let current = trail.last().cloned().unwrap_or_default();
        let mut parents: Vec<(usize, String, i32)> = Vec::new();
        for (i, title) in trail.iter().enumerate().take(trail.len().saturating_sub(1)) {
            let width = self.font.measure(title, size) as i32 + CRUMB_GAP;
            parents.push((i + 1, title.clone(), width));
        }
        // The names nearest the top go first when the header runs out of room.
        // The very top stays: it is the way home.
        let room = canvas.width as i32 * 2 / 3 - pad;
        let tail = self.bold.measure(&current, size) as i32;
        let mut elided = false;
        while parents.len() > 1 && parents.iter().map(|p| p.2).sum::<i32>() + tail > room {
            parents.remove(1);
            elided = true;
        }
        let mut x = pad;
        for (i, (depth, title, width)) in parents.into_iter().enumerate() {
            self.font.draw(canvas, &title, x, baseline, size, c.muted);
            self.crumb_hits.push((x - 6, x + width - 6, depth));
            x += width;
            widgets::chevron(canvas, x - CRUMB_GAP / 2, centre, 9, c.muted);
            if i == 0 && elided {
                x = self.font.draw(canvas, "…", x, baseline, size, c.muted) + CRUMB_GAP;
                widgets::chevron(canvas, x - CRUMB_GAP / 2, centre, 9, c.muted);
            }
        }
        let title_end = self
            .bold
            .draw(canvas, &current, x, baseline, size, c.foreground);

        let right = canvas.width as i32 - pad;
        let list = &self.model.screen().list;
        let runs_on = list.len() > list.rows() * list.columns() && !self.readonly();
        let count = format!("{}/{}", list.selected_position() + 1, list.len());
        // Where what is on the right begins.
        let mut taken = right;
        if list.mode() == Mode::Filter {
            taken = right - SEARCH_W - 16;
            let filter = list.filter().to_string();
            let field = Rect::new(right - SEARCH_W, 2, SEARCH_W, height - 4);
            widgets::fill(canvas, field, theme.menu.radius, c.accent);
            let inner = Rect::new(field.x + 1, field.y + 1, field.w - 2, field.h - 2);
            widgets::fill(
                canvas,
                inner,
                theme.menu.radius.saturating_sub(1),
                c.background_alt,
            );
            let icon = 16;
            if let Some(icon) = self.icons.get_symbolic("system-search", icon) {
                let y = centre - icon.size as i32 / 2;
                icon.draw_tinted(canvas, field.x + 10, y, c.accent);
            }
            let text_x = field.x + 34;
            let baseline = widgets::baseline(centre, small);
            let caret = if filter.is_empty() {
                let hint = &theme.menu.filter_hint;
                self.font
                    .draw(canvas, hint, text_x + 5, baseline, small, c.muted);
                text_x
            } else {
                // The end of a long search: that is where the typing is.
                let room = (field.x + field.w - 14 - text_x) as u32;
                let mut shown = filter.as_str();
                while self.font.measure(shown, small) > room {
                    shown = &shown[shown.chars().next().map_or(0, char::len_utf8)..];
                }
                self.font
                    .draw(canvas, shown, text_x, baseline, small, c.foreground)
                    + 1
            };
            canvas.rect(caret, centre - 9, 2, 18, c.accent);
        } else if runs_on {
            // The legend already says X searches. What the header can add is
            // where you are in a list that runs off the screen.
            let count_w = self.mono.measure(&count, small) as i32;
            let baseline = widgets::baseline(centre, small);
            self.mono
                .draw(canvas, &count, right - count_w, baseline, small, c.muted);
            taken = right - count_w - 16;
        }
        // A tile cuts a long name short. The selected one is whole here.
        if let Some(name) = self.cut_name(canvas) {
            let room = (taken - title_end - 16).max(0) as u32;
            let name = self.font.elide(&name, small, room);
            let x = taken - self.font.measure(&name, small) as i32;
            let baseline = widgets::baseline(centre, small);
            self.font.draw(canvas, &name, x, baseline, small, c.soft());
        }
        height
    }

    /// What leads a row: its icon on a tinted square, a colour swatch, or the
    /// app's own icon as it is.
    fn draw_lead(&mut self, canvas: &mut Canvas, row: &Row, x: i32, centre: i32, size: i32) {
        let c = &self.theme.color;
        let radius = self.theme.menu.radius;
        let square = Rect::new(x, centre - size / 2, size, size);
        if let Some(swatch) = row.tint {
            widgets::raised(canvas, square, radius, swatch);
            return;
        }
        if self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::DesktopEntries) {
            self.draw_app_icon(canvas, row, square.centre(), 28);
            return;
        }
        if row.icon.is_empty() {
            return;
        }
        let tint = if row.confirm {
            c.critical
        } else {
            c.icon_tint(&row.icon)
        };
        widgets::raised(canvas, square, radius, tint);
        let (cx, cy) = (square.centre().0, square.centre().1 - widgets::LIFT / 2);
        let icon_size = ROW_ICON.min(size as u32 - 10);
        if let Some(icon) = self.icons.get_symbolic(&row.icon, icon_size) {
            let half = icon_size as i32 / 2;
            icon.draw_tinted(canvas, cx - half, cy - half, tint.ink());
        } else {
            // No such icon in the theme, or no theme: the letter stands in.
            let letter = row.label.chars().next().unwrap_or('?').to_string();
            let text = self.theme.font.size_hint;
            let w = self.bold.measure(&letter, text) as i32;
            let baseline = widgets::baseline(cy, text);
            self.bold
                .draw(canvas, &letter, cx - w / 2, baseline, text, tint.ink());
        }
    }

    /// An app's own icon in its own colours, or its letter.
    fn draw_app_icon(&mut self, canvas: &mut Canvas, row: &Row, (cx, cy): (i32, i32), size: u32) {
        let half = size as i32 / 2;
        let name = self.icons.resolve(&[&row.icon], size);
        if let Some(icon) = name.and_then(|name| self.icons.get(&name, size)) {
            icon.draw(canvas, cx - half, cy - half);
            return;
        }
        let glyph = if row.glyph.is_empty() {
            row.label.chars().next().unwrap_or('?').to_string()
        } else {
            row.glyph.clone()
        };
        let text = size as f32 * 0.6;
        let w = self.bold.measure(&glyph, text) as i32;
        let ink = self.theme.color.accent;
        let baseline = widgets::baseline(cy, text);
        self.bold
            .draw(canvas, &glyph, cx - w / 2, baseline, text, ink);
    }

    /// Where a full-width row stops: short of the scrollbar when there is one.
    fn row_right(&self, canvas: &Canvas) -> i32 {
        let pad = self.theme.menu.padding_x as i32;
        let scrolls = self.model.screen().list.scroll_progress().is_some();
        let bar = self.theme.menu.scrollbar_width as i32 + 4;
        canvas.width as i32 - if scrolls { bar + 4 } else { pad / 2 }
    }

    fn draw_rows(&mut self, canvas: &mut Canvas, top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let c = &theme.color;
        let left = theme.menu.padding_x as i32 / 2;
        let row_h = theme.menu.row_height as i32;
        let size = theme.font.size_menu;
        let small = theme.font.size_hint;

        self.row_hits.clear();
        let rows = self.model.visible_rows();
        if rows.is_empty() {
            self.draw_nothing_here(canvas, top, canvas.width as i32);
            return;
        }

        let cursor = self.model.screen().list.cursor_row() as i32;
        let numbers = theme.menu.show_numbers && !self.model.is_confirm();
        let has_icons = rows
            .iter()
            .any(|row| !row.icon.is_empty() || row.tint.is_some());
        let right = self.row_right(canvas);
        // Drawn first and on its own, so it can be between rows.
        let glide = self.motion.glide(top + cursor * row_h);
        let card = Rect::new(left, glide + 1, right - left, row_h - 2);
        widgets::cursor(canvas, card, theme.menu.radius, c);

        for (index, row) in rows.iter().enumerate() {
            let y = top + index as i32 * row_h;
            if y + row_h > bottom {
                break;
            }
            self.row_hits
                .push((0, y, canvas.width as i32, y + row_h, index));
            // The row under the card is the lit one, even mid-glide.
            let selected = (glide - y).abs() < row_h / 2;
            let centre = y + row_h / 2 - 1;
            let mut x = left + 11;
            if numbers && index < 9 {
                let number = format!("{}", index + 1);
                let baseline = widgets::baseline(centre, small);
                self.mono.draw(canvas, &number, x, baseline, small, c.muted);
                x += 20;
            }
            // Indented on every row or none, so labels stay in one column.
            if has_icons {
                self.draw_lead(canvas, row, x, centre, ROW_BADGE);
                x += ROW_BADGE + 12;
            }
            let end = self.draw_value(canvas, row, right - 12, centre, selected);
            let label_room = (end - 8 - x).max(0) as u32;
            // Red for a row that ends the session, so it reads as one before
            // the confirmation does.
            let ink = match (row.confirm, selected) {
                (true, _) => c.critical,
                (false, true) => c.foreground,
                (false, false) => c.soft(),
            };
            let face = if selected {
                &mut self.bold
            } else {
                &mut self.font
            };
            let label = face.elide(&row.label, size, label_room);
            face.draw(
                canvas,
                &label,
                x,
                widgets::baseline(centre, size),
                size,
                ink,
            );
        }
        self.draw_scrollbar(canvas, canvas.width as i32, top, bottom);
    }

    /// The right of a row, which says what the row is: a chevron opens a
    /// screen, a switch flips, a tick marks the one in use, text is a value.
    /// Returns where it starts.
    fn draw_value(
        &mut self,
        canvas: &mut Canvas,
        row: &Row,
        right: i32,
        centre: i32,
        selected: bool,
    ) -> i32 {
        use pt35_common::menu::StateField;
        let c = self.theme.color.clone();
        let status = self.status.as_ref();
        let pick = row.payload.starts_with("theme:");
        let switch = match (row.state, row.note.as_str()) {
            (Some(StateField::Touch), _) => status.map(|s| s.touch_enabled),
            (None, "on") if pick => Some(true),
            (None, "off") if pick => Some(false),
            _ => None,
        };
        if let Some(on) = switch {
            widgets::toggle(canvas, right, centre, on, &c);
            return right - widgets::TOGGLE_W;
        }
        let text = match (row.adjust, row.state) {
            (Some(adjust), _) => crate::live::value(adjust, status),
            (None, Some(field)) => crate::live::state_value(field, status),
            (None, None) => row.note.clone(),
        };
        // A tick for the one row that is current, left of its readout.
        let current_cpu = status
            .and_then(|s| s.cpu_profile)
            .is_some_and(|p| row.payload == format!("action:cpu {}", p.label()));

        let mark = if selected { c.accent } else { c.muted };
        let mut x = right;
        if row.submenu || row.adjust.is_some() {
            widgets::chevron(canvas, x - 4, centre, 11, mark);
            x -= 18;
        }
        if !text.is_empty() {
            let size = self.theme.font.size_hint;
            let text = self.mono.elide(&text, size, canvas.width / 2);
            x -= self.mono.measure(&text, size) as i32;
            let ink = if selected { c.soft() } else { c.muted };
            let baseline = widgets::baseline(centre, size);
            self.mono.draw(canvas, &text, x, baseline, size, ink);
            x -= 10;
        }
        if row.active || current_cpu {
            widgets::check(canvas, x - 8, centre, 15, c.accent);
            x -= 26;
        }
        x
    }

    /// What an empty screen says. Drawing nothing at all reads as broken
    /// rather than empty.
    fn draw_nothing_here(&mut self, canvas: &mut Canvas, top: i32, right: i32) {
        let filtering = self.model.screen().list.mode() == Mode::Filter;
        let text = if filtering {
            "no matches"
        } else if self.status.is_none() {
            // Not the same thing as nothing being there. A dead daemon returns
            // an empty list from every screen that asks it.
            "pt35d is not answering"
        } else {
            "nothing here"
        };
        let size = self.theme.font.size_menu;
        let pad = self.theme.menu.padding_x as i32;
        let colour = if self.status.is_none() && !filtering {
            self.theme.color.critical
        } else {
            self.theme.color.muted
        };
        let text = self.font.elide(text, size, (right - 2 * pad).max(0) as u32);
        let x = (right - self.font.measure(&text, size) as i32) / 2;
        self.font.draw(canvas, &text, x, top + 120, size, colour);
    }

    /// The only thing that says a list goes on past the bottom of the screen.
    ///
    /// `edge` is the right-hand boundary of the list, which is the panel edge on
    /// most screens and the split on the launcher.
    fn draw_scrollbar(&mut self, canvas: &mut Canvas, edge: i32, top: i32, bottom: i32) {
        let Some(progress) = self.model.screen().list.scroll_progress() else {
            return;
        };
        let theme = &self.theme;
        let total = self.model.screen().list.len().max(1);
        let visible = self.model.screen().list.rows() * self.model.screen().list.columns();
        let track_h = (bottom - top).max(1) as u32;
        let thumb_h = ((visible as f32 / total as f32) * track_h as f32)
            .max(24.0)
            .min(track_h as f32) as u32;
        let thumb_y = top + (progress.clamp(0.0, 1.0) * (track_h - thumb_h) as f32) as i32;
        let bar = theme.menu.scrollbar_width as i32;
        let left = edge - bar - 2;
        let radius = bar as u32 / 2;
        canvas.rounded_rect(left, top, bar as u32, track_h, radius, theme.color.border);
        canvas.rounded_rect(
            left,
            thumb_y,
            bar as u32,
            thumb_h,
            radius,
            theme.color.muted,
        );
        // Wider than it is drawn: a bar a thumb can hit would crowd the rows.
        self.scrollbar = Some((left - SCROLLBAR_SLOP, edge, top, bottom, thumb_h as i32));
    }

    /// Put the list where the pointer is on the scrollbar, the thumb centred
    /// under it. The cursor comes along into view.
    fn scroll_to(&mut self, y: i32) -> bool {
        let Some((_, _, top, bottom, thumb)) = self.scrollbar else {
            return false;
        };
        let room = (bottom - top - thumb).max(1);
        let fraction = (y - top - thumb / 2) as f32 / room as f32;
        self.model.screen_mut().list.scroll_to(fraction)
    }

    fn on_scrollbar(&self, x: i32, y: i32) -> bool {
        self.scrollbar
            .is_some_and(|(l, r, t, b, _)| x >= l && x < r && y >= t && y < b)
    }

    /// Pill colour and text colour for a legend entry.
    fn button_colors(&self, button: &str) -> (Rgb, Rgb) {
        let c = &self.theme.color;
        match button {
            "A" => (c.button_a, c.accent_fg),
            "B" => (c.button_b, c.accent_fg),
            "X" => (c.button_x, c.background),
            "Y" => (c.button_y, c.background),
            "Start" => (c.ok, c.background),
            _ => (c.button_neutral, c.foreground),
        }
    }

    /// A page from menu.toml with `layout = "grid"`.
    fn draw_tiles(&mut self, canvas: &mut Canvas, top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let pad = theme.menu.padding_x as i32;
        let gap = theme.menu.gap as i32;
        let columns = theme.menu.columns.max(1) as i32;
        let tile_w = (canvas.width as i32 - pad * 2 - gap * (columns - 1)) / columns;

        self.row_hits.clear();
        let rows = self.model.visible_rows();
        if rows.is_empty() {
            self.draw_nothing_here(canvas, top, canvas.width as i32);
            return;
        }
        // Grow the tiles to fill the body rather than leaving a dead band under
        // a short grid, but only so far: two of them must not become two
        // half-screen slabs.
        let lines = ((rows.len() as i32 + columns - 1) / columns).max(1);
        let least = theme.menu.tile_height as i32;
        let tile_h = ((bottom - top - gap * (lines - 1)) / lines).clamp(least, least * 3 / 2);
        let cursor = self.model.screen().list.cursor_index();
        for (index, row) in rows.iter().enumerate() {
            let (column, line) = (index as i32 % columns, index as i32 / columns);
            let x = pad + column * (tile_w + gap);
            let y = top + line * (tile_h + gap);
            if y + tile_h > bottom {
                break;
            }
            self.row_hits.push((x, y, x + tile_w, y + tile_h, index));
            let tile = Rect::new(x, y, tile_w, tile_h);
            let focused = index == cursor;
            if focused {
                let c = &theme.color;
                widgets::card(canvas, tile, theme.menu.radius_large(), c.lit(), c.edge());
            }
            let note = row
                .builtin
                .and_then(|b| crate::live::note(b, self.status.as_ref(), self.windows))
                .unwrap_or_else(|| row.note.clone());
            self.draw_tile(canvas, tile, row, &note, focused);
        }
    }

    /// What is on a tile: a badge, the name under it, and a note under that.
    /// Returns the badge's box.
    fn draw_tile(
        &mut self,
        canvas: &mut Canvas,
        tile: Rect,
        row: &Row,
        note: &str,
        focused: bool,
    ) -> Rect {
        let c = self.theme.color.clone();
        let size = self.theme.font.size_tile;
        let icon_size = self.theme.icons.size_tile;
        let badge = icon_size as i32 + 18;
        let note_h = if note.is_empty() { 0 } else { 18 };
        let block = badge + 8 + size as i32 + note_h;
        let (cx, _) = tile.centre();
        let y = tile.y + (tile.h - widgets::LIFT - block).max(0) / 2;
        let face = match (row.tint, focused) {
            (Some(tint), _) => tint,
            (None, true) => c.background_alt.mix(c.foreground, 40),
            (None, false) => c.background_alt,
        };
        let square = Rect::new(cx - badge / 2, y, badge, badge);
        widgets::raised(canvas, square, self.theme.menu.radius_large(), face);
        let middle = (cx, square.centre().1 - widgets::LIFT / 2);
        if row.icon == providers::SKULL_ICON {
            let ink = row.tint.map_or(c.accent, Rgb::ink);
            pt35_ui::pixel::draw_centred(canvas, pt35_ui::pixel::SKULL, cx, middle.1, 2, ink);
        } else {
            self.draw_app_icon(canvas, row, middle, icon_size);
        }

        let room = (tile.w - 10).max(8) as u32;
        let (text, ink) = if focused {
            (&mut self.bold, c.foreground)
        } else {
            (&mut self.font, c.soft())
        };
        let label = text.elide(&row.label, size, room);
        let w = text.measure(&label, size) as i32;
        let baseline = y + badge + 6 + size as i32;
        text.draw(canvas, &label, cx - w / 2, baseline, size, ink);
        if !note.is_empty() {
            let size = self.theme.font.size_hint * 0.85;
            let note = self.mono.elide(note, size, room);
            let w = self.mono.measure(&note, size) as i32;
            self.mono
                .draw(canvas, &note, cx - w / 2, baseline + 17, size, c.muted);
        }
        square
    }

    /// The launcher: apps on the left, the three screens that are not apps in
    /// a dock on the right.
    fn draw_launcher(&mut self, canvas: &mut Canvas, top: i32, bottom: i32) {
        let split = canvas.width as i32 - DOCK_W;
        let rows = self.model.visible_rows();
        self.row_hits.clear();
        if rows.is_empty() {
            self.draw_nothing_here(canvas, top, split);
        } else if self.model.screen().list.columns() > 1 {
            self.draw_app_grid(canvas, &rows, top, bottom);
        } else {
            self.draw_app_list(canvas, &rows, top, bottom);
        }
        self.draw_scrollbar(canvas, split, top, bottom);
        self.draw_dock(canvas, split, top, bottom);
    }

    /// Where the launcher's apps stop, short of the scrollbar.
    fn apps_right(&self, canvas: &Canvas) -> i32 {
        canvas.width as i32 - DOCK_W - self.theme.menu.scrollbar_width as i32 - 6
    }

    fn app_tile_width(&self, canvas: &Canvas) -> i32 {
        let left = self.theme.menu.padding_x as i32 / 2;
        let columns = self.model.screen().list.columns().max(1) as i32;
        (self.apps_right(canvas) - left) / columns
    }

    /// The selected app's name, when its tile has no room for all of it.
    fn cut_name(&mut self, canvas: &Canvas) -> Option<String> {
        if !self.on_launcher() || self.side.is_some() || self.model.screen().list.columns() < 2 {
            return None;
        }
        let cursor = self.model.screen().list.cursor_index();
        let name = self.model.visible_rows().get(cursor)?.label.clone();
        let room = self.app_tile_width(canvas) - 14;
        let width = self.bold.measure(&name, self.theme.font.size_tile) as i32;
        (width > room).then_some(name)
    }

    fn draw_app_grid(&mut self, canvas: &mut Canvas, rows: &[Row], top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let c = &theme.color;
        let left = theme.menu.padding_x as i32 / 2;
        let list = &self.model.screen().list;
        let columns = list.columns() as i32;
        let cursor = list.cursor_index() as i32;
        let tile_h = (bottom - top) / list.rows().max(1) as i32;
        let tile_w = self.app_tile_width(canvas);
        let at = |index: i32| {
            (
                left + index % columns * tile_w,
                top + index / columns * tile_h,
            )
        };
        if self.side.is_none() {
            let (x, y) = self.motion.glide_to(at(cursor));
            let card = Rect::new(x + 2, y + 1, tile_w - 4, tile_h - 2);
            widgets::card(canvas, card, theme.menu.radius_large(), c.lit(), c.edge());
        }
        for (index, row) in rows.iter().enumerate() {
            let (x, y) = at(index as i32);
            // A new screen settles in from below, and the last line with it.
            if y >= bottom {
                break;
            }
            self.row_hits.push((x, y, x + tile_w, y + tile_h, index));
            let focused = index as i32 == cursor && self.side.is_none();
            let tile = Rect::new(x + 2, y + 1, tile_w - 4, tile_h - 2);
            let badge = self.draw_tile(canvas, tile, row, "", focused);
            // A dot for an app that already has a window. The daemon focuses
            // rather than starting a second copy, and this is the only warning
            // you get before you press.
            if self.is_running(&row.payload) {
                let (dx, dy) = (badge.x + badge.w - 4, badge.y + badge.h - 6);
                let ground = if focused { c.lit() } else { c.background };
                canvas.circle(dx, dy, 7, ground);
                canvas.circle(dx, dy, 4, c.accent);
            }
            if row.active {
                let ink = if focused { c.accent } else { c.muted };
                let (px, py) = (tile.x + tile.w - 14, tile.y + 16);
                pt35_ui::pixel::draw_centred(canvas, pt35_ui::pixel::PIN, px, py, 2, ink);
            }
        }
    }

    fn draw_app_list(&mut self, canvas: &mut Canvas, rows: &[Row], top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let c = &theme.color;
        let left = theme.menu.padding_x as i32 / 2;
        let right = self.apps_right(canvas);
        let row_h = theme.menu.row_height as i32;
        let size = theme.font.size_menu;
        let cursor = self.model.screen().list.cursor_index() as i32;
        if self.side.is_none() {
            let y = self.motion.glide(top + cursor * row_h);
            let card = Rect::new(left, y + 1, right - left, row_h - 2);
            widgets::cursor(canvas, card, theme.menu.radius, c);
        }
        for (index, row) in rows.iter().enumerate() {
            let y = top + index as i32 * row_h;
            if y + row_h > bottom {
                break;
            }
            self.row_hits.push((0, y, right, y + row_h, index));
            let focused = index as i32 == cursor && self.side.is_none();
            let centre = y + row_h / 2 - 1;
            self.draw_app_icon(canvas, row, (left + 29, centre), 28);
            let mut end = right - 14;
            if self.is_running(&row.payload) {
                canvas.circle(end, centre, 4, c.accent);
                end -= 16;
            }
            if row.active {
                let ink = if focused { c.accent } else { c.muted };
                pt35_ui::pixel::draw_centred(canvas, pt35_ui::pixel::PIN, end, centre, 2, ink);
                end -= 16;
            }
            let x = left + 55;
            let (face, ink) = if focused {
                (&mut self.bold, c.foreground)
            } else {
                (&mut self.font, c.soft())
            };
            let label = face.elide(&row.label, size, (end - x).max(0) as u32);
            face.draw(
                canvas,
                &label,
                x,
                widgets::baseline(centre, size),
                size,
                ink,
            );
        }
    }

    /// Windows, Settings and Power, on a pane of their own.
    fn draw_dock(&mut self, canvas: &mut Canvas, split: i32, top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let c = &theme.color;
        let radius = theme.menu.radius_large();
        let pane = Rect::new(split + 2, top, DOCK_W - 9, bottom - top);
        widgets::fill(canvas, pane, radius, c.background_alt);
        let height = pane.h / SIDE.len() as i32;
        let badge = 48;
        let icon_size = 26;
        let size = theme.font.size_tile * 0.95;
        self.side_hits.clear();
        for (index, button) in SIDE.iter().enumerate() {
            let y = top + index as i32 * height;
            // The whole strip is the target, not just what is drawn: a thumb
            // on a 3.5" panel is wider than the margin.
            self.side_hits
                .push((split, y, canvas.width as i32, y + height, index));
            let focused = self.side == Some(index);
            if focused {
                let cell = Rect::new(pane.x, y, pane.w, height).inset(4);
                widgets::card(canvas, cell, radius - radius.min(2), c.lit(), c.edge());
            }
            let tint = (button.tint)(c);
            let (cx, _) = pane.centre();
            let by = y + (height - badge - 8 - size as i32) / 2;
            let square = Rect::new(cx - badge / 2, by, badge, badge);
            widgets::raised(canvas, square, radius, tint);
            if let Some(icon) = self.icons.get_symbolic(button.icon, icon_size) {
                let half = icon_size as i32 / 2;
                let cy = square.centre().1 - widgets::LIFT / 2;
                icon.draw_tinted(canvas, cx - half, cy - half, tint.ink());
            }
            let (face, ink) = if focused {
                (&mut self.bold, c.foreground)
            } else {
                (&mut self.font, c.soft())
            };
            let w = face.measure(button.label, size) as i32;
            let baseline = by + badge + 6 + size as i32;
            face.draw(canvas, button.label, cx - w / 2, baseline, size, ink);
        }
    }

    /// The window switcher: one card per window, left to right in the same
    /// order as the taskbar, Launcher first where the skull button is. The
    /// strip scrolls to keep the selected card near the middle.
    fn draw_windows(&mut self, canvas: &mut Canvas, top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let pad = theme.menu.padding_x as i32;
        let gap = theme.menu.gap as i32;
        let rows = self.model.visible_rows();
        let cursor = self.model.screen().list.cursor_index() as i32;
        self.row_hits.clear();
        self.cards_drawn.clear();
        if rows.is_empty() {
            self.draw_nothing_here(canvas, top, canvas.width as i32);
            return;
        }
        let width = canvas.width as i32;
        // Three across, so the cards either side say there is more.
        let card_w = (width - 2 * pad - 2 * gap) / 3;
        let dots = 18;
        let card_h = (bottom - top - dots - gap).min(card_w * 5 / 4);
        let card_y = top + (bottom - top - dots - card_h) / 2;
        let count = rows.len() as i32;
        let centre_of = |index: i32| pad + index * (card_w + gap) + card_w / 2;
        // The selected card is always in the middle, even at the ends of the
        // strip: where you are never depends on how many windows are open.
        //
        // Not while the pointer drives it: centring the card you point at
        // slides another one under the pointer, and that one is selected
        // next. Then the strip holds still until the selected card would
        // leave it.
        let target = match (self.pointer_driven, self.strip_scroll) {
            (true, Some(held)) => {
                let left = pad + cursor * (card_w + gap);
                held.clamp(left + card_w + pad - width, left - pad)
            }
            _ => centre_of(cursor) - width / 2,
        };
        self.strip_scroll = Some(target);
        let scroll = self.motion.glide(target);

        // Tell the bar which window the cursor is on, once per change.
        let hover = self.model.selected_payload().and_then(|p| {
            if p == providers::HOME {
                return Some(0);
            }
            p.strip_prefix("con:")?.parse().ok()
        });
        if hover != self.hover_sent {
            self.hover_sent = hover;
            let _ = crate::live::request(&pt35_common::ipc::Request::SwitcherHover { id: hover });
        }

        let icon_size = 48;
        let name_size = theme.font.size_menu * 0.85;
        let note_size = theme.font.size_hint * 0.85;
        for (index, row) in rows.iter().enumerate() {
            let x = pad + index as i32 * (card_w + gap) - scroll;
            if x + card_w < 0 || x > width {
                continue;
            }
            self.row_hits
                .push((x, card_y, x + card_w, card_y + card_h, index));
            let focused = index as i32 == cursor;
            // Only the selected card stands: the rest lie flat on the page.
            let card = Rect::new(x, card_y, card_w, card_h);
            if focused {
                let c = &theme.color;
                widgets::card(canvas, card, theme.menu.radius_large(), c.lit(), c.edge());
            }

            let middle = x + card_w / 2;
            let icon_y = card_y + card_h / 3;
            let id = row
                .payload
                .strip_prefix("con:")
                .and_then(|id| id.parse::<i64>().ok());
            if let Some(id) = id.filter(|_| theme.menu.window_previews) {
                self.cards_drawn.push(id);
                if self.preview_wanted(id) {
                    match read_preview(id) {
                        Some(preview) => {
                            self.previews.insert(id, preview);
                        }
                        None => {
                            if let Some(modified) = preview_modified(id) {
                                self.bad_previews.insert(id, modified);
                            }
                        }
                    }
                }
            }
            let preview = id
                .filter(|_| theme.menu.window_previews)
                .and_then(|id| self.previews.get(&id));
            if let Some(preview) = preview {
                // The picture fills the top of the card at the panel's shape,
                // with the app's icon in its corner so it still reads at a
                // glance.
                let pw = card_w - 16;
                let ph =
                    (pw * preview.height as i32 / preview.width.max(1) as i32).min(card_h * 3 / 5);
                let (px, py) = (x + 8, card_y + 8);
                canvas.rect(
                    px - 1,
                    py - 1,
                    (pw + 2) as u32,
                    (ph + 2) as u32,
                    theme.color.border,
                );
                canvas.blit_rgb(
                    px,
                    py,
                    pw as u32,
                    ph as u32,
                    &preview.rgb,
                    preview.width,
                    preview.height,
                );
                let small = theme.icons.size_bar.max(20);
                let name = self.icons.resolve(&[&row.icon], small);
                if let Some(icon) = name.and_then(|name| self.icons.get(&name, small)) {
                    let (ix, iy) = (px + 4, py + ph - small as i32 - 4);
                    canvas.rect(
                        ix - 2,
                        iy - 2,
                        small + 4,
                        small + 4,
                        theme.color.background_alt,
                    );
                    icon.draw(canvas, ix, iy);
                }
            } else if row.icon == providers::SKULL_ICON {
                pt35_ui::pixel::draw_centred(
                    canvas,
                    pt35_ui::pixel::SKULL,
                    middle,
                    icon_y,
                    3,
                    theme.color.accent,
                );
            } else {
                let name = self.icons.resolve(&[&row.icon], icon_size);
                if let Some(icon) = name.and_then(|name| self.icons.get(&name, icon_size)) {
                    icon.draw(
                        canvas,
                        middle - icon_size as i32 / 2,
                        icon_y - icon_size as i32 / 2,
                    );
                }
            }

            let room = (card_w - 16).max(0) as u32;
            let name_y = card_y + card_h * 2 / 3;
            let (face, ink) = if focused {
                (&mut self.bold, theme.color.foreground)
            } else {
                (&mut self.font, theme.color.soft())
            };
            let label = face.elide(&row.label, name_size, room);
            let label_w = face.measure(&label, name_size) as i32;
            face.draw(canvas, &label, middle - label_w / 2, name_y, name_size, ink);
            if !row.note.is_empty() {
                let note = self.mono.elide(&row.note, note_size, room);
                let note_w = self.mono.measure(&note, note_size) as i32;
                self.mono.draw(
                    canvas,
                    &note,
                    middle - note_w / 2,
                    name_y + (note_size * 1.5) as i32,
                    note_size,
                    theme.color.muted,
                );
            }
        }

        // One dot per card: where you are when the strip runs off the edges.
        let dot = 6;
        let spacing = 14;
        let dots_x = (width - (count - 1) * spacing) / 2;
        let dots_y = card_y + card_h + gap;
        for index in 0..count {
            let x = dots_x + index * spacing;
            let (w, ink) = if index == cursor {
                (dot * 2, theme.color.accent)
            } else {
                (dot, theme.color.border)
            };
            widgets::fill(canvas, Rect::new(x - w / 2, dots_y, w, dot), 3, ink);
        }
    }

    /// The quick panel: a switch, a slider or a readout per row, and the ways
    /// out as ordinary rows: one column, one thing per line.
    fn draw_quick(&mut self, canvas: &mut Canvas, top: i32, bottom: i32) {
        let theme = self.theme.clone();
        let c = &theme.color;
        let left = theme.menu.padding_x as i32 / 2;
        let rows = self.model.visible_rows();
        let cursor = self.model.screen().list.cursor_index();
        self.row_hits.clear();
        if rows.is_empty() {
            self.draw_nothing_here(canvas, top, canvas.width as i32);
            return;
        }

        let row_h = ((bottom - top) / rows.len().max(1) as i32).min(54);
        let lead = ROW_BADGE.min(row_h - 8);
        let size = theme.font.size_menu;
        let small = theme.font.size_hint;
        let card_right = self.row_right(canvas);
        let right = card_right - 12;
        let readonly = self.readonly();
        if !readonly {
            let y = self.motion.glide(top + cursor as i32 * row_h);
            let card = Rect::new(left, y + 1, card_right - left, row_h - 2);
            widgets::cursor(canvas, card, theme.menu.radius, c);
        }

        for (index, row) in rows.iter().enumerate() {
            let y = top + index as i32 * row_h;
            let focused = index == cursor && !readonly;
            self.row_hits
                .push((0, y, canvas.width as i32, y + row_h, index));
            let centre = y + row_h / 2 - 1;
            let x = left + 11;
            self.draw_lead(canvas, row, x, centre, lead);
            let label_x = x + ROW_BADGE + 12;
            let (face, ink) = if focused {
                (&mut self.bold, c.foreground)
            } else {
                (&mut self.font, c.soft())
            };
            let baseline = widgets::baseline(centre, size);
            face.draw(canvas, &row.label, label_x, baseline, size, ink);

            let mut parts = row.glyph.split(':');
            let kind = parts.next().unwrap_or("");
            let value: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            match kind {
                "switch" => {
                    widgets::toggle(canvas, right, centre, row.glyph.ends_with("on"), c);
                    self.note(canvas, &row.note, right - widgets::TOGGLE_W - 12, centre);
                }
                "bar" | "slide" => {
                    let slide = kind == "slide";
                    let note_w = self.mono.measure(&row.note, small) as i32;
                    // A slider's readouts share a column, so its track does
                    // not change length as the number does.
                    let column = if slide {
                        note_w.max(self.mono.measure("muted", small) as i32)
                    } else {
                        note_w
                    };
                    let track_x = label_x + 124;
                    let track_w = right - column - 14 - track_x;
                    let lit = match value {
                        85..=100 if !slide => c.critical,
                        60..=84 if !slide => c.warning,
                        _ => c.accent,
                    };
                    let track = Rect::new(track_x, centre - 3, track_w, 6);
                    widgets::level(canvas, track, value, slide, lit, c.border);
                    let baseline = widgets::baseline(centre, small);
                    self.mono
                        .draw(canvas, &row.note, right - note_w, baseline, small, c.soft());
                }
                // A row that leads somewhere says so, the same way a submenu
                // row in a plain list does.
                "nav" => {
                    let ink = if focused { c.accent } else { c.muted };
                    widgets::chevron(canvas, right - 4, centre, 11, ink);
                }
                _ => self.note(canvas, &row.note, right, centre),
            }
        }
        self.draw_scrollbar(canvas, canvas.width as i32, top, bottom);
    }

    /// Right-aligned readout next to a switch.
    fn note(&mut self, canvas: &mut Canvas, note: &str, right: i32, centre: i32) {
        if note.is_empty() {
            return;
        }
        let size = self.theme.font.size_hint;
        let width = self.mono.measure(note, size) as i32;
        let ink = self.theme.color.muted;
        let baseline = widgets::baseline(centre, size);
        self.mono
            .draw(canvas, note, right - width, baseline, size, ink);
    }

    fn toggle_mode(&mut self) -> bool {
        if let Err(message) = self.ctl(&["mode", "toggle"]) {
            self.error = Some(message);
        }
        // Rebuilding the rows would drop a search in progress, or scan for
        // networks under the Wi-Fi popup. Only the quick panel shows the mode.
        if self.model.screen().list.mode() == Mode::Nav && self.wifi.is_none() {
            self.resync();
        } else {
            self.status = crate::live::status();
        }
        true
    }

    fn prompt_key(&mut self, key: &Key) -> bool {
        use crate::wifi::Action;
        let Some(prompt) = self.wifi.as_mut() else {
            return true;
        };
        match prompt.key(key) {
            Action::Connect => {
                let rx = crate::wifi::connect(&prompt.network, prompt.password());
                self.joining = Some((prompt.network.ssid.clone(), rx));
                true
            }
            Action::Cancel => {
                self.wifi = None;
                true
            }
            Action::Quit => {
                self.wifi = None;
                self.apply(Step::Quit)
            }
            Action::Pass => self.toggle_mode(),
            Action::Redraw | Action::Nothing => true,
        }
    }

    /// The Wi-Fi popup over the dimmed screen: the network, the password
    /// field with its show/hide button, and a line for what is happening.
    /// The legend under it shows the popup's own keys.
    fn draw_wifi(&mut self, canvas: &mut Canvas, hint_top: i32) {
        self.reveal_hit = None;
        let Some(prompt) = self.wifi.as_ref() else {
            return;
        };
        let ssid = prompt.network.ssid.clone();
        let shown = prompt.shown();
        let has_field = prompt.has_field();
        let reveal = prompt.reveal;
        let connecting = prompt.connecting;
        let message = prompt.message.clone();
        let theme = self.theme.clone();
        let c = &theme.color;
        let pad = theme.menu.padding_x as i32;
        let radius = theme.menu.radius;
        let title = theme.font.size_menu;
        let small = theme.font.size_hint;
        let field_h = theme.menu.row_height as i32 - 4;
        let width = canvas.width as i32 - 2 * pad;
        let inner = width - 2 * pad;
        let field_block = if has_field { field_h + 12 } else { 0 };
        let height = pad + title as i32 + 14 + field_block + small as i32 + 6 + pad;
        let header = theme.menu.header_height as i32;
        let x = pad;
        let y = header + (hint_top - header - height).max(0) / 2;

        canvas.rect_alpha(
            0,
            0,
            canvas.width,
            hint_top.max(0) as u32,
            c.background,
            170,
        );
        let card = Rect::new(x - 1, y - 1, width + 2, height + 2 + widgets::LIFT);
        let large = theme.menu.radius_large();
        widgets::card(canvas, card, large, c.background_alt, c.edge());

        let mut line = y + pad + title as i32;
        let lead = "Join ";
        let lead_w = self.font.measure(lead, title) as i32;
        self.font.draw(canvas, lead, x + pad, line, title, c.muted);
        let name = self
            .bold
            .elide(&ssid, title, (inner - lead_w).max(0) as u32);
        self.bold
            .draw(canvas, &name, x + pad + lead_w, line, title, c.foreground);
        line += 14;

        if has_field {
            let (fx, fy) = (x + pad, line);
            let button_w = field_h;
            let fw = inner - button_w - 8;
            let edge = if connecting { c.border } else { c.accent };
            canvas.rounded_rect(
                fx - 1,
                fy - 1,
                (fw + 2) as u32,
                (field_h + 2) as u32,
                radius,
                edge,
            );
            canvas.rounded_rect(fx, fy, fw as u32, field_h as u32, radius, c.background);
            // Mono, so the tail that fits is a count of characters.
            let char_w = self.mono.measure("M", title).max(1) as i32;
            let room = ((fw - 24) / char_w).max(1) as usize;
            let count = shown.chars().count();
            let tail: String = shown.chars().skip(count.saturating_sub(room)).collect();
            let baseline = widgets::baseline(fy + field_h / 2, title);
            let end = self
                .mono
                .draw(canvas, &tail, fx + 10, baseline, title, c.foreground);
            if !connecting {
                canvas.rect(end + 1, fy + 10, 2, (field_h - 20).max(1) as u32, c.accent);
            }

            let bx = fx + fw + 8;
            let key = Rect::new(bx, fy, button_w, field_h);
            widgets::raised(canvas, key, radius, c.border);
            let ink = if reveal { c.accent } else { c.soft() };
            let icon = if reveal {
                "view-conceal"
            } else {
                "view-reveal"
            };
            let size = 24;
            if let Some(icon) = self.icons.get_symbolic(icon, size) {
                let offset = (button_w - size as i32) / 2;
                icon.draw_tinted(canvas, bx + offset, fy + (field_h - size as i32) / 2, ink);
            } else {
                let word = if reveal { "Hide" } else { "Show" };
                let w = self.font.measure(word, small) as i32;
                let baseline = fy + field_h / 2 + (small / 3.0) as i32;
                self.font
                    .draw(canvas, word, bx + (button_w - w) / 2, baseline, small, ink);
            }
            self.reveal_hit = Some((bx, fy, bx + button_w, fy + field_h));
            line = fy + field_h + 12;
        }

        if let Some((text, error)) = message {
            let ink = if error { c.critical } else { c.muted };
            let text = self.font.elide(&text, small, inner as u32);
            self.font
                .draw(canvas, &text, x + pad, line + small as i32, small, ink);
        }
    }

    fn draw_hints(&mut self, canvas: &mut Canvas, top: i32) {
        let theme = &self.theme;
        let height = theme.menu.hint_height;
        let filtering = self.model.screen().list.mode() == Mode::Filter;
        let on_switcher = matches!(
            self.model.screen().source,
            crate::model::Source::Dynamic {
                builtin: pt35_common::menu::Builtin::Windows,
                ..
            }
        );
        let on_quick_setting = self.model.focused_adjust().is_some();
        let readonly = self.readonly();
        let empty = self.model.screen().list.is_empty();
        let mouse = self.mouse_mode();
        let hints: &[Hint] = match (filtering, on_switcher, on_quick_setting) {
            (true, _, _) => FILTER_HINTS,
            // In Mouse mode the face buttons are the mouse, here as anywhere.
            _ if mouse => MOUSE_HINTS,
            (false, true, _) => WINDOW_HINTS,
            (false, false, true) => QUICK_HINTS,
            (false, false, false) => NAV_HINTS,
        };
        let rooted = self.model.depth() == 1;
        let back_closes = self.model.back_closes();
        // The launcher is never closed from inside it, desktop or not.
        let pinned = self.is_desktop() || (rooted && self.model.launcher_is_root());
        let on_home_tile = self.model.selected_payload() == Some(providers::HOME);
        let hints: Vec<Hint> = hints
            .iter()
            // At the top screen there is nowhere to go home to, and on the
            // desktop there is nothing to close the menu onto. A legend that
            // names a key which does nothing is worse than a shorter legend.
            .filter(|hint| !(rooted && hint.button == "Y"))
            // B as Back, that is. In Mouse mode it is the right button.
            .filter(|hint| !(pinned && hint.button == "B" && !mouse))
            .filter(|hint| !(on_switcher && on_home_tile && hint.action == "Close"))
            .map(|hint| {
                if on_switcher && on_home_tile && hint.button == "A" {
                    Hint {
                        button: "A",
                        action: "Open",
                    }
                } else {
                    *hint
                }
            })
            .filter(|hint| !self.model.is_confirm() || hint.button != "X")
            // Nothing to open on a dashboard or an empty list, nothing to find
            // on a dashboard.
            .filter(|hint| !((readonly || empty) && !filtering && hint.button == "A"))
            .filter(|hint| !(readonly && hint.button == "X"))
            .map(|hint| {
                // At the top screen back means out. On the screen the menu was
                // opened on it is still "Back": back to your app.
                if rooted && !back_closes && hint.button == "B" && !mouse {
                    Hint {
                        button: "B",
                        action: "Close",
                    }
                } else {
                    hint
                }
            })
            .collect();
        let mut hints = hints;
        // Y on a launcher row pins it: the one thing Y is free for at the top.
        // In Mouse mode Y is the wheel: a right click pins, from its menu.
        if !mouse && self.pin_target().is_some() {
            let pinned = self
                .model
                .visible_rows()
                .get(self.model.screen().list.cursor_index())
                .is_some_and(|row| row.active);
            hints.push(Hint {
                button: "Y",
                action: if pinned { "Unpin" } else { "Pin" },
            });
        }
        if let Some(prompt) = &self.wifi {
            hints = prompt_hints(prompt, mouse || pt35_ui::keys::letters_are_buttons());
        }
        let size = theme.font.size_hint;
        let centre = top + height as i32 / 2;
        let baseline = widgets::baseline(centre - widgets::LIFT / 2, size);
        let radius = theme.menu.radius_small();

        // Each chip takes the width it needs and the slack is shared out
        // between them: even slots cut the last word off when the legend is
        // long, and "Clos..." is worse than a tighter gap.
        let widths: Vec<i32> = hints
            .iter()
            .map(|hint| {
                widgets::keycap_width(&mut self.bold, hint.button, size)
                    + HINT_GAP
                    + self.font.measure(hint.action, size) as i32
            })
            .collect();
        let total: i32 = widths.iter().sum();
        let count = hints.len().max(1) as i32;
        let gap = ((canvas.width as i32 - total) / (count + 1)).max(4);
        let tight = total + gap * (count + 1) > canvas.width as i32;

        self.hint_hits.clear();
        let mut x = gap;
        for (index, hint) in hints.iter().enumerate() {
            let start = x;
            let colors = self.button_colors(hint.button);
            let bold = &mut self.bold;
            x += widgets::keycap(canvas, bold, hint.button, x, centre, size, radius, colors);
            x += HINT_GAP;

            // Only when it cannot fit: elide the words, never the pill.
            let room = if tight {
                (canvas.width as i32 - x - 4).max(0) as u32
            } else {
                widths[index] as u32
            };
            let action = self.font.elide(hint.action, size, room);
            self.font
                .draw(canvas, &action, x, baseline, size, self.theme.color.soft());
            x += self.font.measure(&action, size) as i32;
            self.hint_hits.push((start, top, x + gap / 2, hint.button));
            x += gap;
        }
    }
}

impl App for Menu {
    fn background(&self) -> Rgb {
        self.theme.color.background
    }

    fn animating(&self) -> bool {
        self.motion.busy()
    }

    fn tick_interval(&self) -> Option<Duration> {
        // Fast enough that a finished Wi-Fi scan appears the moment it lands.
        // The daemon is only asked every fourth tick: a status read costs it a
        // sway tree walk, and four a second of that is not free on a Pi.
        Some(TICK)
    }

    fn tick(&mut self) -> bool {
        let mut drawn = false;
        // A slow provider finishing is worth a frame on its own.
        if let Some((builtin, rx)) = &self.loading {
            match rx.try_recv() {
                Ok(items) => {
                    if self.model.dynamic_builtin() == Some(*builtin) {
                        self.model.replace_dynamic(items);
                    }
                    self.loading = None;
                    drawn = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.loading = None;
                    self.error = Some("that screen could not be read".into());
                    drawn = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((ssid, rx)) = &self.joining {
            let ssid = ssid.clone();
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(crate::wifi::Failure::Other("nmcli stopped".into())))
                }
            };
            if let Some(result) = result {
                self.joining = None;
                drawn = true;
                match result {
                    Ok(()) => {
                        if self.wifi.as_ref().is_some_and(|p| p.network.ssid == ssid) {
                            self.wifi = None;
                        }
                        if self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::Wifi) {
                            self.resync();
                        }
                    }
                    // A join cancelled and then left behind by another
                    // network's popup is not that popup's news.
                    Err(failure) => match self.wifi.as_mut() {
                        Some(prompt) if prompt.network.ssid == ssid => prompt.failed(failure),
                        Some(_) => {}
                        None => self.error = Some(format!("could not join {ssid}")),
                    },
                }
            }
        }
        // Re-read the daemon, so a window closing behind the menu or a toggle
        // flipping shows without reopening it.
        // A capture pt35d took as the menu opened lands a moment after the
        // first frame. Drop pictures whose file has changed, so the next draw
        // reads the new one.
        if self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::Windows) {
            let stale: Vec<i64> = self
                .previews
                .iter()
                .filter(|(id, p)| {
                    std::fs::metadata(preview_path(**id))
                        .and_then(|m| m.modified())
                        .map_or(true, |m| m != p.modified)
                })
                .map(|(id, _)| *id)
                .collect();
            if !stale.is_empty() {
                for id in stale {
                    self.previews.remove(&id);
                }
                drawn = true;
            }
            // And a first capture, for a card on screen that had none. Cards
            // out of sight do not count: they would keep this redrawing for as
            // long as the switcher is open.
            let missing = self
                .cards_drawn
                .clone()
                .into_iter()
                .any(|id| self.preview_wanted(id));
            if missing && self.theme.menu.window_previews {
                drawn = true;
            }
        }
        self.since_poll += 1;
        if self.since_poll < POLL_TICKS {
            return drawn;
        }
        self.since_poll = 0;
        // Devices turn up one by one during a scan: re-read the list each poll
        // until it ends, then once more for the last of them.
        if let Some(until) = self.scan_until {
            use pt35_common::menu::Builtin;
            let scanning_here = matches!(
                self.model.dynamic_builtin(),
                Some(Builtin::Bluetooth | Builtin::Wifi)
            );
            if !scanning_here || std::time::Instant::now() > until {
                self.scan_until = None;
            }
            if scanning_here && self.loading.is_none() {
                self.resync();
            }
        }
        let status = crate::live::status();
        if status == self.status {
            return drawn;
        }
        self.status = status;
        self.windows = self.status.as_ref().map_or(0, |s| s.windows.len());
        self.desktop = self.status.as_ref().is_some_and(|s| s.workspace_empty());
        // pt35d finds the firmware a moment after login, and the desktop menu
        // may have been up since before that.
        if let Some(status) = &self.status {
            pt35_ui::keys::set_letters_are_buttons(!status.pt35_firmware);
        }
        // A dynamic screen's rows were built by its provider and are frozen, so
        // a fresh Status is not enough on its own.
        if let Some(builtin) = self.model.dynamic_builtin() {
            if matches!(builtin, pt35_common::menu::Builtin::Windows) {
                self.model.replace_dynamic(providers::items(builtin));
            }
        }
        true
    }

    fn key(&mut self, key: Key) -> bool {
        use pt35_ui::keys::{navigate, Navigation};
        self.pointer_driven = false;
        if self.wifi.is_some() {
            return self.prompt_key(&key);
        }
        if let Some(popup) = self.popup.as_mut() {
            let count = popup.items.len();
            match navigate(&key, Mode::Nav) {
                Navigation::Up => popup.hot = (popup.hot + count - 1) % count,
                Navigation::Down => popup.hot = (popup.hot + 1) % count,
                Navigation::Activate => {
                    let button = popup.items[popup.hot].1;
                    self.popup = None;
                    return self.press(button);
                }
                Navigation::Back | Navigation::Cancel => self.popup = None,
                // Anything else closes it and then does what it does.
                _ => {
                    self.popup = None;
                    return self.key(key);
                }
            }
            return true;
        }
        // Typing on the launcher is a search: the first letter opens it.
        if self.on_launcher()
            && self.side.is_none()
            && self.theme.menu.type_to_search
            && !pt35_ui::keys::letters_are_buttons()
            && self.model.screen().list.mode() == Mode::Nav
            && key.text.is_some_and(|c| c.is_alphanumeric())
            && pt35_ui::keys::button(&key, Mode::Filter).is_none()
        {
            self.model.handle(&Key::new(pt35_ui::keys::sym::BUTTON_X));
            let step = self.model.handle(&key);
            return self.apply(step);
        }
        // The shoulders keep their meaning with the menu up: sway hands them
        // over while it is open, so the menu does what the binding would.
        let mode = self.model.screen().list.mode();
        match pt35_ui::keys::button(&key, mode) {
            // Select is the switcher's key: it opens it, and on it, closes it.
            // A search keeps Select for clearing itself.
            Some(pt35_ui::keys::Button::Select) if mode == Mode::Nav => {
                let on_switcher =
                    self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::Windows);
                if !on_switcher {
                    self.open_here(pt35_common::menu::Builtin::Windows);
                    return true;
                }
                let step = self.model.handle(&Key::new(pt35_ui::keys::sym::BACKSPACE));
                return self.apply(step);
            }
            Some(pt35_ui::keys::Button::R) => return self.toggle_mode(),
            // On the switcher, the card under the cursor. Anywhere else the
            // window is hidden behind the menu: closing it unseen is a trap.
            Some(pt35_ui::keys::Button::L) => {
                return match self.model.selected_payload() {
                    Some(payload)
                        if self.model.dynamic_builtin()
                            == Some(pt35_common::menu::Builtin::Windows)
                            && payload.starts_with("con:") =>
                    {
                        let payload = payload.to_string();
                        self.apply(Step::Close(payload))
                    }
                    _ => true,
                };
            }
            _ => {}
        }
        if self.on_launcher() {
            let list = &self.model.screen().list;
            let mode = list.mode();
            let columns = list.columns();
            let at = list.cursor_index();
            // The end of a line of tiles. A list is one tile wide.
            let at_edge = at % columns + 1 == columns || list.selected_position() + 1 >= list.len();
            match (self.side, navigate(&key, mode)) {
                // Right leaves the apps for the dock, left comes back, on the
                // same line of the grid both ways.
                (None, Navigation::Right) if at_edge => {
                    let line = if columns > 1 { at / columns } else { 0 };
                    self.side = Some(line.min(SIDE.len() - 1));
                    return true;
                }
                (Some(line), Navigation::Left) => {
                    self.side = None;
                    if columns > 1 {
                        // A short last line ends early.
                        let list = &mut self.model.screen_mut().list;
                        let start = line.min(list.rows() - 1) * columns;
                        let mut tiles = (start..start + columns).rev();
                        tiles.any(|tile| list.focus_window(tile));
                    }
                    return true;
                }
                (Some(_), Navigation::Back) => {
                    self.side = None;
                    return true;
                }
                (Some(index), Navigation::Down) => {
                    self.side = Some((index + 1) % SIDE.len());
                    return true;
                }
                (Some(index), Navigation::Up) => {
                    self.side = Some((index + SIDE.len() - 1) % SIDE.len());
                    return true;
                }
                (Some(index), Navigation::Activate) => return self.open_side(index),
                // A search is of the apps: the cursor goes back to them.
                (Some(_), Navigation::StartFilter) => self.side = None,
                _ => {}
            }
        }
        let step = self.model.handle(&key);
        self.apply(step)
    }

    fn hover(&mut self, x: f64, y: f64) -> bool {
        // Pointing at a row selects it, the way a mouse does anywhere else, in
        // either mode: an external mouse is a mouse in Buttons mode too. Only
        // motion comes here, so a menu opening under a resting cursor keeps
        // its selection.
        let (x, y) = (x as i32, y as i32);
        if self.wifi.is_some() {
            return false;
        }
        if let Some(popup) = self.popup.as_mut() {
            let hot = popup
                .rects
                .iter()
                .position(|&(l, t, r, b)| x >= l && x < r && y >= t && y < b);
            return match hot {
                Some(hot) if hot != popup.hot => {
                    popup.hot = hot;
                    true
                }
                _ => false,
            };
        }
        self.pointer_driven = true;
        let hit = self
            .row_hits
            .iter()
            .find(|(l, t, r, b, _)| x >= *l && x < *r && y >= *t && y < *b)
            .map(|hit| hit.4);
        match hit {
            Some(index) if index != self.model.screen().list.cursor_index() => {
                self.side = None;
                self.model.screen_mut().list.focus_window(index)
            }
            _ => false,
        }
    }

    /// A drag on the scrollbar moves the list. Anywhere else it is a pointer
    /// moving with a button held, which selects like any other.
    fn drag(&mut self, x: f64, y: f64) -> bool {
        // Once it has the scrollbar the drag keeps it, wherever it wanders.
        if self.wifi.is_none() && (self.scrolling || self.on_scrollbar(x as i32, y as i32)) {
            self.scrolling = true;
            return self.scroll_to(y as i32);
        }
        self.hover(x, y)
    }

    fn touch_end(&mut self) {
        self.scrolling = false;
    }

    /// A right click opens the row's menu, the way it does on any desktop.
    /// Back is the breadcrumbs, B, or Backspace.
    fn back_click(&mut self, x: f64, y: f64) -> bool {
        let (x, y) = (x as i32, y as i32);
        if self.wifi.is_some() {
            return true;
        }
        self.popup = None;
        let Some(index) = self
            .row_hits
            .iter()
            .find(|(l, t, r, b, _)| x >= *l && x < *r && y >= *t && y < *b)
            .map(|hit| hit.4)
        else {
            return true;
        };
        self.side = None;
        self.model.screen_mut().list.focus_window(index);
        let items = self.row_options();
        if !items.is_empty() {
            self.popup = Some(Popup {
                x,
                y,
                items,
                hot: 0,
                rects: Vec::new(),
            });
        }
        true
    }

    fn scroll(&mut self, down: bool) -> bool {
        if self.wifi.is_some() {
            return true;
        }
        self.popup = None;
        // The D-pad wraps from the last row to the first. A wheel stops at the
        // end, as a wheel does anywhere else.
        let list = &self.model.screen().list;
        let at_end = if down {
            list.selected_position() + 1 >= list.len()
        } else {
            list.selected_position() == 0
        };
        // `true`: to the layer, false from here means quit.
        if at_end && self.side.is_none() {
            return true;
        }
        let sym = if down {
            pt35_ui::keys::sym::DOWN
        } else {
            pt35_ui::keys::sym::UP
        };
        self.key(Key::new(sym))
    }

    fn touch(&mut self, x: f64, y: f64) -> bool {
        // The release that ends a scrollbar drag. Whatever is under it now
        // was not what the drag was for.
        if std::mem::take(&mut self.scrolling) {
            return true;
        }
        let (x, y) = (x as i32, y as i32);
        // Over the Wi-Fi popup only its own button and the legend answer: a
        // stray tap must not throw away a half-typed password.
        if self.wifi.is_some() {
            if let Some((left, top, right, bottom)) = self.reveal_hit {
                if x >= left && x < right && y >= top && y < bottom {
                    return self.prompt_key(&Key::new(pt35_ui::keys::sym::TAB));
                }
            }
            for (left, top, right, button) in self.hint_hits.clone() {
                if y >= top && x >= left && x < right {
                    return self.press(button);
                }
            }
            return true;
        }
        // A click with the right-click menu up is for the menu: on a row it
        // does that row, anywhere else it only closes the menu.
        if let Some(popup) = self.popup.take() {
            let hit = popup
                .rects
                .iter()
                .position(|&(l, t, r, b)| x >= l && x < r && y >= t && y < b);
            return match hit {
                Some(i) => self.press(popup.items[i].1),
                None => true,
            };
        }
        for (left, right, depth) in self.crumb_hits.clone() {
            if y < self.theme.menu.header_height as i32 && x >= left && x < right {
                let step = self.model.back_to(depth);
                return self.apply(step);
            }
        }
        if self.on_scrollbar(x, y) {
            self.scroll_to(y);
            return true;
        }
        for (left, top, right, button) in self.hint_hits.clone() {
            if y >= top && x >= left && x < right {
                return self.press(button);
            }
        }
        for (left, top, right, bottom, index) in self.side_hits.clone() {
            if x >= left && x < right && y >= top && y < bottom {
                return self.open_side(index);
            }
        }
        for (left, top, right, bottom, index) in self.row_hits.clone() {
            if x < left || x >= right || y < top || y >= bottom {
                continue;
            }
            // A slider is dragged with the D-pad, so a tap on one has to mean
            // something too: the left half turns it down and the right half up.
            let item = self.model.screen().list.item_in_window(index);
            if let Some(adjust) = item.and_then(|item| self.model.adjust_at(item)) {
                let up = x > (left + right) / 2;
                return self.apply(Step::Adjust(adjust, up));
            }
            let step = self.model.activate_window(index);
            return self.apply(step);
        }
        true
    }

    fn draw(&mut self, canvas: &mut Canvas) {
        self.scrollbar = None;
        let hint_top = canvas.height as i32 - self.theme.menu.hint_height as i32;
        // Where the screen's own content stops: above the hints, and above an
        // error when there is one. The hints stay where they are, or they
        // would be drawn over the error.
        let mut body_bottom = hint_top;
        if let Some(message) = self.error.clone() {
            let c = self.theme.color.clone();
            let size = self.theme.font.size_hint;
            let height = 38;
            let y = hint_top - height;
            let card = Rect::new(8, y, canvas.width as i32 - 16, height);
            let wash = c.background_alt.mix(c.critical, 50);
            widgets::card(canvas, card, self.theme.menu.radius, wash, c.critical);
            let centre = card.centre().1 - widgets::LIFT / 2;
            widgets::cross(canvas, card.x + 18, centre, 9, c.critical);
            let text = self.bold.elide(&message, size, (card.w - 46).max(0) as u32);
            let baseline = widgets::baseline(centre, size);
            self.bold
                .draw(canvas, &text, card.x + 34, baseline, size, c.foreground);
            body_bottom = y;
        }
        let screen = (self.model.depth(), self.model.screen().title.clone());
        self.motion.screen(screen);
        let body_top = self.draw_header(canvas) + 8 + self.motion.rise();
        let quick = matches!(
            self.model.screen().source,
            crate::model::Source::Dynamic {
                builtin: pt35_common::menu::Builtin::Quick
                    | pt35_common::menu::Builtin::System
                    | pt35_common::menu::Builtin::About,
                ..
            }
        );
        if !self.on_launcher() {
            self.side_hits.clear();
        }
        let picker = self.model.dynamic_builtin() == Some(pt35_common::menu::Builtin::Windows);
        let launcher_active = !self.model.over_app();
        let page = self.model.page_name().map(str::to_string);
        let screen = (launcher_active, page.clone());
        if self.launcher_sent.as_ref() != Some(&screen) {
            self.launcher_sent = Some(screen);
            let _ = crate::live::request(&pt35_common::ipc::Request::MenuScreen {
                launcher_active,
                page,
            });
        }
        if !picker {
            self.strip_scroll = None;
        }
        if !picker && self.hover_sent.is_some() {
            self.hover_sent = None;
            let _ = crate::live::request(&pt35_common::ipc::Request::SwitcherHover { id: None });
        }
        if quick {
            self.draw_quick(canvas, body_top, body_bottom - 4);
        } else if picker {
            self.draw_windows(canvas, body_top, body_bottom - 4);
        } else if self.on_launcher() {
            self.draw_launcher(canvas, body_top, body_bottom - 4);
        } else {
            match self.model.layout() {
                Layout::Grid => self.draw_tiles(canvas, body_top, body_bottom - 4),
                Layout::List => self.draw_rows(canvas, body_top, body_bottom),
            }
        }
        self.draw_hints(canvas, hint_top);
        self.draw_wifi(canvas, hint_top);
        self.draw_popup(canvas);
    }
}

/// Rows and columns of the launcher's grid, or `None` for a list.
fn launcher_grid(theme: &Theme) -> Option<(usize, usize)> {
    if theme.menu.launcher == pt35_common::theme::LauncherLayout::List {
        return None;
    }
    let bands = theme.bar.height + theme.menu.header_height + theme.menu.hint_height;
    let body = 480u32.saturating_sub(bands + 12);
    let rows = (body / theme.menu.launcher_tile_height.max(1)).max(1);
    Some((rows as usize, theme.menu.launcher_columns.max(2) as usize))
}

pub fn run(page: Option<String>) -> Result<()> {
    let (theme, theme_problems) = pt35_common::load_theme_report();
    let tree = pt35_common::load_config("pt35/menu.toml");
    let f = &theme.font;
    let font = Font::load_first(&[&f.family])?;
    let mono = Font::load_first(&[&f.family_mono, "DejaVu Sans Mono", &f.family])?;
    let bold = Font::load_first(&[&f.family_bold, "DejaVu Sans Bold", &f.family])?;
    let body = 480u32
        .saturating_sub(theme.bar.height)
        .saturating_sub(theme.menu.header_height)
        .saturating_sub(theme.menu.hint_height);
    // How many rows actually fit, not how many the theme asks for: a list that
    // hands out one row more than the body can draw hides the cursor on it.
    let rows = (body.saturating_sub(12) / theme.menu.row_height.max(1))
        .clamp(1, theme.menu.rows_visible.max(1)) as usize;
    let grid_rows = (body / (theme.menu.tile_height + theme.menu.gap).max(1)).max(1) as usize;
    let launcher = launcher_grid(&theme);
    // A screen name may be a builtin rather than a page in menu.toml, and that
    // includes the root: the launcher is assembled, not written down.
    let tree: pt35_common::menu::MenuTree = tree;
    let root = pt35_common::menu::Builtin::from_name(&tree.root);
    let mut model = Model::sized(tree, None, rows, grid_rows, theme.menu.columns as usize);
    model.set_launcher_grid(launcher);
    if let Some(builtin) = root {
        model.set_root_dynamic(
            builtin,
            providers::title(builtin),
            providers::items(builtin),
        );
    }
    let start = page
        .as_deref()
        .map(|name| (name, pt35_common::menu::Builtin::from_name(name)));
    if let Some((name, None)) = start {
        model.open_page(name);
        model.mark_entry();
    }
    let mut menu = Menu::new(theme, font, mono, bold, model);
    // The banner is the only place a broken theme file can say so.
    if let Some(problem) = theme_problems.first() {
        menu.error = Some(format!("Left out {problem}"));
    }
    // Through `open`, so a slow screen shows its placeholder at once instead of
    // holding the whole menu back until nmcli answers.
    if let Some((_, Some(builtin))) = start.filter(|(_, b)| b.is_some() && *b != root) {
        menu.open(builtin);
        menu.model.mark_entry();
    }
    layer::run(menu, SurfaceSpec::overlay("pt35-menu"))
}
