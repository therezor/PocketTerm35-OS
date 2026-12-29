//! Session state and the actions that change it.

use anyhow::{bail, Result};
use pt35_common::apps::AppTable;
use pt35_common::ipc::{
    CpuProfile, Delta, InputMode, ModeRequest, PowerAction, Request, Response, Status, Toggle,
    WindowAction,
};
use pt35_common::menu::MenuTree;
use pt35_common::theme::Theme;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;

use pt35_common::sway::Sway;

use crate::{audio, hardware::Hardware, hooks};
use pt35_common::apps::{command_binary, on_path};

pub struct Session {
    pub theme: Theme,
    pub menu: MenuTree,
    pub apps: AppTable,
    pub hw: Hardware,
    pub audio: audio::Backend,
    pub status: Status,
    sway: Option<Sway>,
    menu_proc: Option<Child>,
    /// The menu.toml page the menu shows, as it last said.
    menu_page: Option<String>,
    /// Opened at startup: sway takes a moment to adopt a new keyboard, and the
    /// first press must not be the one that is lost.
    keyboard: Option<crate::vkbd::Keyboard>,
    /// Opened at startup for the same reason.
    wheel: Option<crate::vkbd::Wheel>,
    /// False until the mode binds have been sent once. Nothing changes
    /// workspace at startup, so waiting for a workspace change would leave the
    /// buttons doing nothing.
    mode_applied: bool,
    /// The mode to go back to when the menu closes.
    mode_before_menu: InputMode,
    /// Exactly what is bound right now, so it can be taken back exactly.
    bound: Vec<crate::modes::Bind>,
    /// The key repeat and cursor settings sway holds. It takes 70 ms to apply
    /// them, changed or not, so the same ones are not sent twice.
    settings_sent: String,
    /// swaylock, while it is up. It is a layer surface and not in the tree, so
    /// the desktop reads as empty under it.
    lock_proc: Option<Child>,
    /// swayidle, while Screen off waits for a key or a touch to wake it.
    wake_proc: Option<Child>,
    /// The backlight through the keyboard, when its firmware answers.
    serial_backlight: Option<crate::backlight::SerialBacklight>,
    /// A background look for the pt35 firmware: the keyboard reboots after a
    /// flash and is replugged now and then.
    backlight_probe: Option<std::sync::mpsc::Receiver<Probe>>,
    last_probe: std::time::Instant,
    /// The console the last probe asked, and how many times it went unanswered.
    probed: Option<crate::backlight::ConsoleId>,
    unanswered: u32,
    /// When `pt35-kbd` last changed the firmware, as its stamp file says.
    flashed: Option<std::time::SystemTime>,
    /// Bumped on every brightness change, so a probe that read the level
    /// before one cannot put the old level back after it.
    brightness_changes: u64,
    /// When the focused window was last captured for the switcher.
    last_preview: std::time::Instant,
    /// Counts the menu's screens. It reports one before it draws it, so a
    /// capture that spans a change may have the menu in it.
    menu_screens: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The window in front and since when, and a count of its changes.
    front: Option<i64>,
    front_since: std::time::Instant,
    front_changes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// True while the menu on screen is standing in for a desktop. It gets out
    /// of the way as soon as there is a window to get out of the way of.
    menu_is_desktop: bool,
    /// Notifications waiting to go out to the bar. Filled while a request is
    /// being handled, drained by whoever is holding the lock afterwards.
    pending: Vec<pt35_common::ipc::Event>,
    /// Set when something was asked to start and no window has appeared yet.
    /// Without it the menu reopens on top of every app you launch: the menu
    /// exits, the window has not mapped, the desktop reads as empty.
    launch_pending: Option<std::time::Instant>,
    /// Windows asked to close, and when.
    closing: Vec<(i64, std::time::Instant)>,
    /// The `assign` and `for_window` rules sway holds.
    sent_rules: Vec<String>,
    /// The last placement sent to sway, and when.
    last_placement: Option<(String, std::time::Instant)>,
}

/// How long a launch suppresses the empty-desktop menu. Long enough for a slow
/// GTK app on a Pi 4, short enough that a failed launch does not strand you on
/// a blank screen.
const LAUNCH_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a killed window stays out of the list while its client goes. One
/// still there after this is asking about unsaved work, and comes back.
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// How long an unchanged placement waits before it is sent again.
const PLACEMENT_RETRY: std::time::Duration = std::time::Duration::from_secs(2);

/// The Start button, by the keysym `KEY_PAUSE` produces. Bound by the daemon
/// rather than the sway config, because it changes hands when the menu opens.
const START: &str = "Pause";

/// Select, by both keysyms `KEY_SYSRQ` can arrive as. Handed to the menu with
/// Start, so Select on the switcher closes it instead of reopening it.
const SELECT: [&str; 2] = ["Print", "Sys_Req"];

/// Start and Select on the pt35 firmware: F21 and F22. Fn+Select is then the
/// real Print Screen, a screenshot, and Fn+Start the real Pause, left to apps.
const PT35_START: &str = "XF86TouchpadOn";
const PT35_SELECT: &str = "XF86TouchpadToggle";

impl Session {
    pub fn new() -> Self {
        let mut session = Self {
            theme: load_theme_or_default(),
            menu: load_or_default("pt35/menu.toml"),
            apps: load_or_default("pt35/apps.toml"),
            hw: Hardware::probe(),
            audio: audio::detect(),
            status: Status {
                workspace: 1,
                scale: 1.0,
                touch_enabled: true,
                ..Status::default()
            },
            sway: None,
            menu_proc: None,
            menu_page: None,
            keyboard: crate::vkbd::Keyboard::open()
                .map_err(|e| log::warn!("/dev/uinput: {e}; face buttons will use wtype"))
                .ok(),
            wheel: crate::vkbd::Wheel::open()
                .map_err(|e| log::warn!("/dev/uinput: {e}; X and Y will not scroll"))
                .ok(),
            mode_applied: false,
            mode_before_menu: InputMode::Buttons,
            bound: Vec::new(),
            settings_sent: String::new(),
            lock_proc: None,
            wake_proc: None,
            last_preview: std::time::Instant::now(),
            menu_screens: Default::default(),
            front: None,
            front_since: std::time::Instant::now(),
            front_changes: Default::default(),
            // Asked off the startup path, by the first poll: a stock keyboard
            // takes 0.4s to say nothing.
            serial_backlight: None,
            backlight_probe: None,
            last_probe: std::time::Instant::now()
                .checked_sub(PROBE_EVERY)
                .unwrap_or_else(std::time::Instant::now),
            probed: None,
            unanswered: 0,
            flashed: flash_stamp(),
            brightness_changes: 0,
            menu_is_desktop: false,
            pending: Vec::new(),
            launch_pending: Some(std::time::Instant::now()),
            closing: Vec::new(),
            sent_rules: Vec::new(),
            last_placement: None,
        };
        if let Err(e) = session.menu.validate() {
            log::error!("menu.toml is inconsistent ({e}); the menu key will show an error page");
        }
        if let Err(e) = session.apps.validate() {
            log::error!("apps.toml is inconsistent: {e}");
        }
        log::info!(
            "hardware: battery={} backlight={} audio={:?}",
            session.hw.battery.is_some(),
            session.hw.backlight.is_some(),
            session.audio
        );
        session.apply_assignments();
        session.status.cpu_profile = crate::hardware::current_cpu_profile();
        session.apply_wallpaper();
        apply_color_scheme(&session.theme);
        apply_animations(&session.theme);
        apply_cursor(&session.theme.pointer);
        session.kill_stray_menu();
        session
    }

    /// Save a small picture of the window in front, in the background.
    ///
    /// Only when nothing covers it: a shot with the menu in it is worse than
    /// an old one.
    fn capture_preview(&mut self) {
        self.last_preview = std::time::Instant::now();
        if !self.theme.menu.window_previews || self.menu_proc.is_some() || self.lock_proc.is_some()
        {
            return;
        }
        let Some(id) = front_window(&self.status) else {
            return;
        };
        // One that has only now come to the front may not have painted yet.
        if self.front != Some(id) || self.front_since.elapsed() < FRONT_SETTLES {
            return;
        }
        let dir = pt35_common::paths::previews_dir();
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join(format!("{id}.ppm"));
        let top = self.theme.bar.height;
        let area = format!("0,{top} 640x{}", 480 - top);
        let spawned = Command::new("grim")
            .args(["-t", "ppm", "-g", &area, "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(child) = spawned {
            let unchanged = |count: &std::sync::Arc<std::sync::atomic::AtomicU64>| {
                let (count, before) = (count.clone(), count.load(Ordering::SeqCst));
                move || count.load(Ordering::SeqCst) == before
            };
            let no_menu = unchanged(&self.menu_screens);
            let still_front = unchanged(&self.front_changes);
            std::thread::spawn(move || save_preview(child, &path, no_menu, still_front));
        }
    }

    /// Ask the keyboard for its firmware, off the poll thread.
    ///
    /// The pt35 firmware is asked every PROBE_EVERY: that keeps the level right
    /// after Fn - and =, and notices `pt35-kbd restore`. Stock firmware never
    /// reads what we send, and what piles up in it can keep `pt35-kbd` from
    /// getting through, so it is asked only a few times per keyboard: when the
    /// console appears, and when `pt35-kbd` says it changed the firmware.
    fn probe_firmware(&mut self) {
        if let Some(rx) = &self.backlight_probe {
            match rx.try_recv() {
                Ok(probe) => {
                    self.backlight_probe = None;
                    self.take_probe(probe);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.backlight_probe = None,
            }
        }
        if self.last_probe.elapsed() < PROBE_EVERY {
            return;
        }
        let console = crate::backlight::ConsoleId::now();
        let flashed = flash_stamp();
        let replugged = console != self.probed;
        if replugged || flashed != self.flashed {
            self.unanswered = 0;
            self.flashed = flashed;
        }
        let due = match (&self.serial_backlight, &console) {
            (_, None) => self.serial_backlight.is_some() || self.probed.is_some(),
            (Some(_), Some(_)) => true,
            (None, Some(_)) => self.unanswered < STOCK_PROBES,
        };
        if !due {
            return;
        }
        self.last_probe = std::time::Instant::now();
        let known = self.serial_backlight.clone();
        let changes = self.brightness_changes;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let probe = match known {
                // A replug can bring it back as another ttyACM: look it up anew.
                Some(mut backlight) if !replugged => {
                    let answer = backlight.read();
                    Probe {
                        console,
                        backlight: Some(backlight),
                        answer,
                        changes,
                    }
                }
                _ => {
                    let (backlight, answer) = crate::backlight::SerialBacklight::find();
                    Probe {
                        console,
                        backlight,
                        answer,
                        changes,
                    }
                }
            };
            let _ = tx.send(probe);
        });
        self.backlight_probe = Some(rx);
    }

    fn take_probe(&mut self, probe: Probe) {
        use crate::backlight::Answer;
        let was = self.serial_backlight.is_some();
        self.probed = probe.console;
        match probe.answer {
            Answer::Level(_) => {
                self.unanswered = 0;
                // A change landed while the probe was out: its level is older.
                let stale = probe.changes != self.brightness_changes;
                if !(stale && self.serial_backlight.is_some()) {
                    self.serial_backlight = probe.backlight;
                }
            }
            Answer::Busy => {}
            Answer::Silent => {
                self.unanswered += 1;
                if self.probed.is_none() || self.unanswered >= GONE_AFTER {
                    self.serial_backlight = None;
                }
            }
        }
        let now = self.serial_backlight.is_some();
        if was != now {
            log::info!(
                "pt35 keyboard firmware {}",
                if now { "found" } else { "gone" }
            );
            // Start and Select move to the other firmware's keys. With the menu
            // up they are the menu's, and its close binds them again.
            if self.menu_proc.is_none() {
                self.grab_start();
            }
        }
    }

    /// Whether the menu is up, for the bar. The switcher's hover goes with it.
    fn sync_menu_open(&mut self) {
        self.status.menu_open = self.menu_proc.is_some();
        if !self.status.menu_open {
            self.status.switcher_hover = None;
            self.status.launcher_active = false;
            self.menu_page = None;
        }
    }

    /// Send a key through the virtual keyboard, opened on first use and kept.
    /// `wtype` is the fallback for a machine without the udev rule.
    fn send_key(&mut self, key: crate::vkbd::Key) {
        if self.keyboard.is_none() {
            match crate::vkbd::Keyboard::open() {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(e) => log::warn!("/dev/uinput: {e}; sending keys with wtype"),
            }
        }
        let sent = self
            .keyboard
            .as_mut()
            .map(|keyboard| keyboard.tap(key).is_ok())
            .unwrap_or(false);
        if !sent {
            self.keyboard = None;
            let _ = Command::new("wtype")
                .args(["-k", key.keysym()])
                .stdin(Stdio::null())
                .spawn()
                .map(reap);
        }
    }

    /// The desktop behind the windows is the theme's background, so a palette
    /// changes the whole screen and not just the shell's own surfaces.
    fn apply_wallpaper(&mut self) {
        let pointer = &self.theme.pointer;
        let cursor = format!(
            "seat * xcursor_theme {} {}",
            pointer.cursor_theme, pointer.cursor_size
        );
        let cmd = format!("output * bg {} solid_color", self.theme.color.background);
        for cmd in [cmd, cursor] {
            if let Err(e) = self.sway_command(&cmd) {
                log::warn!("{cmd}: {e}");
            }
        }
    }

    /// Take down a menu left behind by a previous daemon.
    ///
    /// The menu is a full screen overlay holding the keyboard. A daemon that
    /// restarts under it has no child to wait on and no way to close it, so the
    /// screen stays covered and nothing is focused.
    fn kill_stray_menu(&mut self) {
        let killed = Command::new("pkill")
            .args(["-x", "pt35-menu"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if killed {
            log::info!("closed a menu left behind by a previous pt35d");
            self.ensure_focus();
        }
        // That menu held Start. Whether or not one was there, the key belongs
        // to the compositor again now.
        self.grab_start();
    }

    /// Tell sway where each app's window belongs, once, at startup.
    ///
    /// Switching workspace and then spawning is a race: a slow app maps after
    /// focus has moved on and lands on the wrong workspace. An assign rule is
    /// evaluated when the window appears, so timing stops mattering.
    fn apply_assignments(&mut self) {
        for rule in crate::placement::assign_rules(&self.apps) {
            self.send_rule(rule);
        }
    }

    /// Send an `assign` or `for_window` once. sway has no way to take one back,
    /// so a rule sent again on every reload or launch only piles up.
    fn send_rule(&mut self, rule: String) {
        if self.sent_rules.contains(&rule) {
            return;
        }
        match self.sway_command(&rule) {
            Ok(()) => self.sent_rules.push(rule),
            Err(e) => log::warn!("{rule}: {e}"),
        }
    }

    /// sway has re-read its config, which drops everything pt35d set at run
    /// time: the bindings, the assigns, the wallpaper, touch and the scale. Put
    /// it all back. `bound` describes nothing sway holds any more.
    pub fn after_sway_reload(&mut self) {
        log::info!("sway reloaded its config; binding again");
        self.bound.clear();
        self.settings_sent.clear();
        self.sent_rules.clear();
        self.apply_assignments();
        self.apply_wallpaper();
        if !self.status.touch_enabled {
            let _ = self.sway_command("input type:touch events disabled");
        }
        if self.status.scale != 1.0 {
            let _ = self.sway_command(&format!("output * scale {}", self.status.scale));
        }
        let result = if self.menu_proc.is_some() {
            self.set_menu_mode(self.status.input_mode)
        } else {
            self.grab_start();
            self.set_mode(self.status.input_mode)
        };
        if let Err(e) = result {
            log::warn!("input mode after a reload: {e}");
        }
    }

    /// Lazily (re)connect to sway; the socket dies when sway restarts.
    fn sway(&mut self) -> Result<&mut Sway> {
        if self.sway.is_none() {
            self.sway = Some(Sway::connect()?);
        }
        Ok(self.sway.as_mut().expect("just connected"))
    }

    fn sway_command(&mut self, cmd: &str) -> Result<()> {
        match self.sway().and_then(|s| s.command(cmd)) {
            Ok(()) => Ok(()),
            Err(first) => {
                // One retry with a fresh connection before giving up.
                log::debug!("sway command failed ({first}); reconnecting");
                self.sway = None;
                self.sway()?.command(cmd)
            }
        }
    }

    /// A query, with the same reconnect-once retry a command gets. A failed read
    /// can leave the reply unconsumed and every later reply misaligned, so the
    /// connection is thrown away rather than reused.
    fn sway_query(&mut self, kind: pt35_common::sway::MessageType) -> Result<String> {
        match self.sway().and_then(|s| s.request(kind, "")) {
            Ok(json) => Ok(json),
            Err(first) => {
                log::debug!("sway query failed ({first}); reconnecting");
                self.sway = None;
                self.sway()?.request(kind, "")
            }
        }
    }

    /// True once sway has gone. The daemon must not outlive it: a stale pt35d
    /// holds the socket and the next session cannot start.
    ///
    /// sway leaves its IPC socket file behind when it is killed, so the file
    /// existing proves nothing. Connecting to it does.
    pub fn compositor_gone(&self) -> bool {
        match Sway::socket_path() {
            Ok(path) => std::os::unix::net::UnixStream::connect(path).is_err(),
            Err(_) => true,
        }
    }

    /// Re-read the sampled hardware values into `status`.
    pub fn refresh(&mut self) {
        self.status.battery_percent = self.hw.battery_percent();
        self.status.charging = self.hw.charging();
        // First, so a keyboard just found brings its level in the same status.
        self.probe_firmware();
        self.status.brightness_percent = self
            .hw
            .brightness_percent()
            .or_else(|| self.serial_backlight.as_ref().and_then(|b| b.level));
        self.status.pt35_firmware = self.serial_backlight.is_some();
        let (volume, muted) = audio::state(self.audio);
        self.status.volume_percent = volume;
        self.status.muted = muted;
        self.status.network = self.hw.network();
        self.status.ethernet = self.hw.ethernet();
        self.status.network_signal = self.hw.network_signal();
        // Reap first. Both helpers exit on their own, and whether the menu is
        // still up decides whether an empty desktop needs one: noticing it
        // after the fact costs a whole extra tick of blank screen.
        if let Some(child) = self.menu_proc.as_mut() {
            if matches!(child.try_wait(), Ok(Some(_))) {
                self.menu_proc = None;
                self.restore_mode();
                self.ensure_focus();
            }
        }
        self.sync_menu_open();
        if let Some(child) = self.lock_proc.as_mut() {
            if matches!(child.try_wait(), Ok(Some(_))) {
                self.lock_proc = None;
            }
        }
        if let Some(child) = self.wake_proc.as_mut() {
            if matches!(child.try_wait(), Ok(Some(_))) {
                self.wake_proc = None;
            }
        }
        self.refresh_windows();
        // Keep the preview of the window in front fresh, slowly.
        // A window with none yet gets its first at once: the one taken as the
        // menu opens is dropped when the menu draws first.
        let missing = front_window(&self.status).is_some_and(|id| {
            let dir = pt35_common::paths::previews_dir();
            !dir.join(format!("{id}.ppm")).exists()
        });
        if missing || self.last_preview.elapsed() >= PREVIEW_EVERY {
            self.capture_preview();
        }
        prune_previews(&self.status.windows);
        if !self.mode_applied && self.menu_proc.is_none() {
            // Nothing changes workspace at startup, so the binds have to go
            // out on the first tick or the buttons do nothing until you move.
            match self.set_mode(self.status.input_mode) {
                Ok(()) => self.mode_applied = true,
                Err(e) => log::warn!("input mode: {e}"),
            }
        }
        self.low_battery_hook();
    }

    /// Everything that depends on the sway tree. Called on every sway window or
    /// workspace event, and once per poll as a safety net.
    ///
    /// Deliberately free of hardware reads: an event can arrive many times a
    /// second and `audio::state` spawns a subprocess.
    pub fn refresh_windows(&mut self) {
        let mut tree = self.tree();
        let mut front = self.sway().and_then(|s| s.focused_workspace());
        let moved = match (&tree, &front) {
            (Some(tree), Ok(front)) => self.place_windows(tree, *front),
            _ => false,
        };
        if moved {
            tree = self.tree().or(tree);
            front = self.sway().and_then(|s| s.focused_workspace());
        }
        if let Some(tree) = &tree {
            self.status.windows = self.windows_in(tree);
        }
        match front {
            Ok(workspace) => {
                self.status.workspace = workspace;
                if let Some(tree) = &tree {
                    self.status.app = pt35_common::sway::focused_window_name(tree);
                }
            }
            Err(_) => self.sway = None,
        }
        let front = front_window(&self.status);
        if front != self.front {
            self.front = front;
            self.front_since = std::time::Instant::now();
            self.front_changes.fetch_add(1, Ordering::SeqCst);
        }
        self.open_menu_on_empty_desktop();
    }

    /// The sway tree, or `None` when sway did not answer.
    fn tree(&mut self) -> Option<serde_json::Value> {
        match self.sway_query(pt35_common::sway::MessageType::GetTree) {
            Ok(json) => serde_json::from_str(&json).ok(),
            Err(e) => {
                log::debug!("window list: {e}");
                None
            }
        }
    }

    /// Open windows, for the dock in the bar.
    ///
    /// `None` means sway did not answer. The caller keeps whatever it had,
    /// rather than blanking the dock over one dropped reply.
    fn window_list(&mut self) -> Option<Vec<pt35_common::ipc::WindowInfo>> {
        let tree = self.tree()?;
        Some(self.windows_in(&tree))
    }

    fn windows_in(&mut self, tree: &serde_json::Value) -> Vec<pt35_common::ipc::WindowInfo> {
        let found = pt35_common::sway::windows(tree);
        // A killed window stays in the tree until its client lets go of it, which
        // for a browser is a second or more. Hidden until then, or until it has
        // clearly refused to go.
        self.closing
            .retain(|(id, at)| at.elapsed() < CLOSE_GRACE && found.iter().any(|w| w.id == *id));
        let apps = &self.apps;
        found
            .into_iter()
            .filter(|w| !self.closing.iter().any(|(id, _)| *id == w.id))
            .map(|w| pt35_common::ipc::WindowInfo {
                id: w.id,
                workspace: w.workspace,
                glyph: apps
                    .apps
                    .values()
                    .find(|app| app.matches_app(&w.app))
                    .map(|app| app.glyph.clone())
                    .unwrap_or_default(),
                icon: apps
                    .apps
                    .values()
                    .find(|app| app.matches_app(&w.app))
                    .map(|app| app.icon.clone())
                    .unwrap_or_default(),
                app: w.app,
                title: w.title,
                focused: w.focused,
                floating: w.floating,
            })
            .collect()
    }

    /// Give every tiled window its workspace (`placement`). A second window on
    /// one workspace would split the screen down the middle. True when sway
    /// was asked to move anything.
    fn place_windows(&mut self, tree: &serde_json::Value, front: u8) -> bool {
        // The whole tree: a window asked to close holds its workspace until
        // it has gone.
        let windows = pt35_common::sway::windows(tree);
        let closing = self.closing_ids();
        let plan = crate::placement::plan(&windows, &self.apps, front, &closing);
        let Some(cmd) = plan.command() else {
            return false;
        };
        // The same plan again means the last one did not take: sway put a
        // window somewhere else. Each move is an event of its own, so sending
        // it on every event would loop. It waits for a poll instead.
        if let Some((last, at)) = &self.last_placement {
            if *last == cmd && at.elapsed() < PLACEMENT_RETRY {
                return false;
            }
        }
        // Logged every time, so a plan that never settles shows in the journal.
        log::info!("placing windows: {cmd}");
        if let Err(e) = self.sway_command(&cmd) {
            log::warn!("placing windows: {e}");
        }
        self.last_placement = Some((cmd, std::time::Instant::now()));
        true
    }

    /// Windows asked to close that may still be in the tree.
    fn closing_ids(&self) -> Vec<i64> {
        self.closing
            .iter()
            .filter(|(_, at)| at.elapsed() < CLOSE_GRACE)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Go where a launched app's window will be put, before it maps, so it
    /// opens in front. `owns` is the workspace its profile owns. Only for a
    /// profile: an app profile always makes a window.
    ///
    /// Switching first is a race a slow app could lose, so it is not what
    /// places the window: an `assign` rule puts an owner's window home, and
    /// `place_windows` puts anything else where `launch_target` said.
    fn go_to_launch_workspace(&mut self, owns: Option<u8>) -> Result<()> {
        let Some(tree) = self.tree() else {
            return Ok(());
        };
        let windows = pt35_common::sway::windows(&tree);
        let front = self
            .sway()
            .and_then(|s| s.focused_workspace())
            .unwrap_or(self.status.workspace);
        let closing = self.closing_ids();
        let target = crate::placement::launch_target(&windows, &self.apps, owns, front, &closing);
        if target != front {
            self.sway_command(&format!("workspace number {target}"))?;
        }
        // Before sway's event says so: a menu closing first would read the
        // old workspace as current, and ensure_focus would switch back.
        self.status.workspace = target;
        Ok(())
    }

    fn low_battery_hook(&mut self) {
        if let (Some(percent), Some(false)) = (self.status.battery_percent, self.status.charging) {
            if percent <= 10 {
                hooks::fire("lowbattery", &[("PT35_BATTERY", percent.to_string())]);
            }
        }
    }

    /// Queue a line for the bar to show and then forget.
    ///
    /// The only feedback a key binding has. `pt35ctl volume +5` from a binding
    /// writes its error to a stderr nobody reads, so "no audio backend" looked
    /// exactly like a working volume key.
    pub fn notify(&mut self, summary: impl Into<String>, urgency: u8) {
        self.pending.push(pt35_common::ipc::Event::Notification {
            summary: summary.into(),
            body: String::new(),
            urgency,
        });
    }

    /// Take everything queued since the last call.
    pub fn take_notifications(&mut self) -> Vec<pt35_common::ipc::Event> {
        std::mem::take(&mut self.pending)
    }

    pub fn handle(&mut self, request: Request) -> Response {
        match self.dispatch(request) {
            Ok(response) => response,
            Err(e) => {
                let message = format!("{e:#}");
                self.notify(message.clone(), 2);
                Response::Error { message }
            }
        }
    }

    fn dispatch(&mut self, request: Request) -> Result<Response> {
        match request {
            // Read the tree rather than answering from the cache: the menu
            // builds its window picker from this and needs it current.
            Request::Status => {
                self.sync_windows();
                Ok(Response::Status(self.status.clone()))
            }
            Request::Subscribe => Ok(Response::Status(self.status.clone())),

            Request::Menu { action, page } => {
                self.toggle_menu(action, page)?;
                Ok(Response::Ok)
            }

            Request::Launch { app } => {
                self.launch(&app)?;
                Ok(Response::Ok)
            }

            Request::Exec { command } => {
                self.exec(&command)?;
                Ok(Response::Ok)
            }

            Request::Volume { change } => {
                if !audio::apply(self.audio, change) {
                    bail!("no audio backend on this system");
                }
                let (volume, muted) = audio::state(self.audio);
                self.status.volume_percent = volume;
                self.status.muted = muted;
                Ok(Response::Ok)
            }

            Request::Media { action } => {
                audio::media(action).map_err(anyhow::Error::msg)?;
                Ok(Response::Ok)
            }

            Request::Brightness { change } => {
                // A step is from where the panel is, and Fn - and = move it
                // without telling us.
                if matches!(change, Delta::Relative(_)) && self.hw.backlight.is_none() {
                    if let Some(backlight) = self.serial_backlight.as_mut() {
                        backlight.read();
                    }
                }
                let current = self
                    .hw
                    .brightness_percent()
                    .or_else(|| self.serial_backlight.as_ref().and_then(|b| b.level))
                    .ok_or_else(|| {
                        anyhow::anyhow!("brightness is Fn - and = until the keyboard is reflashed")
                    })?;
                let target = match change {
                    Delta::Absolute(v) => v.min(100) as u8,
                    Delta::Relative(v) => (current as i32 + v).clamp(1, 100) as u8,
                    Delta::Mute => bail!("brightness has no mute"),
                };
                let applied = if self.hw.backlight.is_some() {
                    self.hw.set_brightness_percent(target).then_some(target)
                } else {
                    self.serial_backlight.as_mut().and_then(|b| b.set(target))
                };
                self.status.pt35_firmware = self.serial_backlight.is_some();
                let Some(level) = applied else {
                    bail!("the keyboard did not take the brightness");
                };
                self.status.brightness_percent = Some(level);
                self.brightness_changes += 1;
                self.notify(format!("Brightness {level}%"), 0);
                Ok(Response::Ok)
            }

            Request::Mode { mode } => {
                let target = match mode {
                    ModeRequest::Buttons => InputMode::Buttons,
                    ModeRequest::Mouse => InputMode::Mouse,
                    ModeRequest::Toggle => match self.status.input_mode {
                        InputMode::Buttons => InputMode::Mouse,
                        InputMode::Mouse => InputMode::Buttons,
                    },
                };
                // While the menu is up the keys belong to it. Remember the
                // choice and let the close put it into effect.
                if self.menu_proc.is_some() {
                    // Switched live: the cursor appears or goes over the menu
                    // now, and the close keeps the choice.
                    self.mode_before_menu = target;
                    self.set_menu_mode(target)?;
                } else {
                    self.set_mode(target)?;
                }
                // R has no other answer: the bar icon is small, the toast is not.
                self.notify(
                    match target {
                        InputMode::Mouse => "Mouse mode: the D-pad moves the cursor",
                        InputMode::Buttons => "Buttons mode: the D-pad moves the selection",
                    },
                    0,
                );
                Ok(Response::Ok)
            }

            Request::Scale { value } => {
                let scale = value.unwrap_or_else(|| next_scale(self.status.scale));
                if !(0.5..=2.0).contains(&scale) {
                    bail!("scale {scale} is outside 0.5..=2.0");
                }
                self.sway_command(&format!("output * scale {scale}"))?;
                self.status.scale = scale;
                self.notify(format!("Scale {scale:.2}x"), 0);
                Ok(Response::Ok)
            }

            Request::SwitcherHover { id } => {
                self.status.switcher_hover = id;
                Ok(Response::Ok)
            }

            Request::MenuScreen {
                launcher_active,
                page,
            } => {
                self.menu_screens.fetch_add(1, Ordering::SeqCst);
                self.status.launcher_active = launcher_active && self.menu_proc.is_some();
                self.menu_page = page;
                Ok(Response::Ok)
            }

            Request::Key { key } => {
                let key = crate::vkbd::Key::parse(&key)
                    .ok_or_else(|| anyhow::anyhow!("no key {key:?}: enter, escape or tab"))?;
                self.send_key(key);
                Ok(Response::Ok)
            }

            Request::Wheel { down } => {
                if self.wheel.is_none() {
                    self.wheel = crate::vkbd::Wheel::open().ok();
                }
                let turned = self.wheel.as_mut().map(|w| w.turn(down).is_ok());
                if turned != Some(true) {
                    self.wheel = None;
                    bail!("no wheel: /dev/uinput is not writable");
                }
                Ok(Response::Ok)
            }

            Request::WindowFit => {
                // Drag a runaway window back inside the panel, leaving room for the bar.
                let height = 480 - self.theme.bar.height;
                self.sway_command(&format!(
                    "resize set width 640 px height {height} px, move position center"
                ))?;
                Ok(Response::Ok)
            }

            Request::Window { action } => {
                match action {
                    // `focus next` stays inside one workspace, and every app
                    // owns its own, so it does nothing here. Walk the same list
                    // the dock draws instead.
                    WindowAction::Next | WindowAction::Previous => {
                        let _ = self.toggle_menu(Toggle::Off, None);
                        self.sync_windows();
                        let forward = action == WindowAction::Next;
                        let workspace = self.status.workspace;
                        match next_window(&self.status.windows, workspace, forward) {
                            Some(id) => self.focus_window(id)?,
                            None => return Ok(Response::Ok),
                        }
                    }
                    // A dock slot is a window you switch to, launcher or not:
                    // the menu steps aside rather than stay over it.
                    WindowAction::Focus(id) => {
                        if self.menu_proc.is_some() {
                            let _ = self.toggle_menu(Toggle::Off, None);
                        }
                        self.focus_window(id)?
                    }
                    WindowAction::Close => {
                        // Named, not a bare `kill`: after the menu has been up
                        // nothing is focused, and a bare kill hits nothing.
                        self.sync_windows();
                        let Some(target) = self.current_window().map(|w| w.id) else {
                            self.notify("Nothing to close", 0);
                            return Ok(Response::Ok);
                        };
                        self.close_window(target)?;
                    }
                    WindowAction::CloseId(id) => self.close_window(id)?,
                    WindowAction::CloseAll => {
                        self.sync_windows();
                        let ids: Vec<i64> = self.status.windows.iter().map(|w| w.id).collect();
                        let count = ids.len();
                        for id in ids {
                            if let Err(e) = self.sway_command(&format!("[con_id={id}] kill")) {
                                log::warn!("closing {id}: {e}");
                            }
                            self.closing.push((id, std::time::Instant::now()));
                        }
                        // Drop them all at once. Anything that refuses to go
                        // comes back on its own `window::close` never arriving.
                        self.status.windows.clear();
                        self.notify(
                            match count {
                                1 => "Closed 1 window".to_string(),
                                n => format!("Closed {n} windows"),
                            },
                            0,
                        );
                        self.open_menu_on_empty_desktop();
                    }
                    WindowAction::Fullscreen => self.sway_command("fullscreen toggle")?,
                }
                Ok(Response::Ok)
            }

            Request::Screenshot => {
                let path = screenshot_path();
                let taken = pt35_common::proc::output_within(
                    Command::new("grim").arg(&path),
                    std::time::Duration::from_secs(5),
                );
                match taken {
                    Some(_) => {
                        hooks::fire("screenshot", &[("PT35_SCREENSHOT", path.clone())]);
                        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                        self.notify(format!("Saved {name}"), 0);
                        Ok(Response::Ok)
                    }
                    _ => bail!("grim failed (is it installed?)"),
                }
            }

            Request::Cpu { profile } => {
                self.set_cpu(profile)?;
                self.notify(format!("CPU: {}", profile.label()), 0);
                Ok(Response::Ok)
            }

            Request::Touch { action } => {
                // Resolved here rather than with sway's own `toggle`, so the
                // menu can say which way it is set.
                let on = match action {
                    Toggle::On => true,
                    Toggle::Off => false,
                    Toggle::Toggle => !self.status.touch_enabled,
                };
                let arg = if on { "enabled" } else { "disabled" };
                self.sway_command(&format!("input type:touch events {arg}"))?;
                self.status.touch_enabled = on;
                self.notify(if on { "Touch on" } else { "Touch off" }, 0);
                Ok(Response::Ok)
            }

            Request::Power { action } => {
                self.power(action)?;
                Ok(Response::Ok)
            }

            Request::Reload => {
                // Check the new files before taking them, so a reload that
                // fails leaves the running config as it was.
                let menu: MenuTree = load_or_default("pt35/menu.toml");
                let apps: AppTable = load_or_default("pt35/apps.toml");
                menu.validate()?;
                apps.validate()?;
                self.theme = load_theme_or_default();
                self.menu = menu;
                self.apps = apps;
                self.apply_assignments();
                self.apply_wallpaper();
                apply_color_scheme(&self.theme);
                apply_animations(&self.theme);
                apply_cursor(&self.theme.pointer);
                hooks::fire("reload", &[]);
                self.notify("Config reloaded", 0);
                Ok(Response::Ok)
            }
        }
    }

    fn toggle_menu(&mut self, action: Toggle, page: Option<String>) -> Result<()> {
        let running = matches!(
            self.menu_proc.as_mut().map(|c| c.try_wait()),
            Some(Ok(None))
        );
        let mut want_open = match action {
            Toggle::On => true,
            Toggle::Off => false,
            Toggle::Toggle => !running,
        };
        // With nothing on this workspace the menu is the desktop, so it cannot
        // be dismissed: closing it would leave a blank screen, and the next
        // sway event would reopen it anyway.
        if !want_open && self.status.workspace_empty() && self.launch_pending.is_none() {
            want_open = true;
        }
        if running && want_open && action != Toggle::On {
            // Already showing what was asked for.
            return Ok(());
        }
        if running {
            if let Some(mut child) = self.menu_proc.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.restore_mode();
            self.ensure_focus();
        }
        if want_open {
            // The menu reads the same keys itself, and a sway binding beats
            // any surface, so the compositor must let go while it is up.
            self.mode_before_menu = self.status.input_mode;
            // A page opened over an app is not the launcher until you go down
            // to it. The menu says so itself from its first frame; this is the
            // guess until then, so the bar does not flash.
            self.status.launcher_active = running || page.is_none();
            if !self.status.workspace_empty() {
                self.menu_is_desktop = false;
            }
            // The window you are leaving, as it looks now. Started before the
            // menu, and dropped if the menu draws before grim has the frame.
            if !running {
                // It may be dropped, so it does not put off the next one.
                let last = self.last_preview;
                self.capture_preview();
                self.last_preview = last;
                self.close_popups();
            }
            let mode = self.status.input_mode;
            if let Err(e) = self.set_menu_mode(mode) {
                log::warn!("menu bindings: {e}");
                let _ = self.unbind_all();
            }
            self.release_start();
            let mut cmd = Command::new("pt35-menu");
            if let Some(page) = &page {
                cmd.arg("--page").arg(page);
            }
            match cmd.stdin(Stdio::null()).spawn() {
                Ok(child) => self.menu_proc = Some(child),
                Err(e) => {
                    // No menu took the keys, so they must not stay handed over.
                    self.restore_mode();
                    self.sync_menu_open();
                    return Err(anyhow::anyhow!("pt35-menu: {e}"));
                }
            }
            // Until the menu says otherwise: a second press can beat its first
            // frame.
            self.menu_page = page;
        }
        self.sync_menu_open();
        Ok(())
    }

    /// Put the device in one mode or the other.
    ///
    /// The unbinds and the settings go in one message each; a `bindsym ... exec`
    /// cannot, because sway gives `exec` the rest of the line and would swallow
    /// every command after it into the binding.
    fn set_mode(&mut self, mode: InputMode) -> Result<()> {
        let wanted = crate::modes::binds(mode, &self.theme.pointer);
        self.bind_mode(mode, wanted)
    }

    /// The bindings for `mode` while the menu is up: in Mouse mode the cursor
    /// still moves and clicks over it.
    fn set_menu_mode(&mut self, mode: InputMode) -> Result<()> {
        let wanted = crate::modes::menu_binds(mode, &self.theme.pointer);
        self.bind_mode(mode, wanted)
    }

    fn bind_mode(&mut self, mode: InputMode, wanted: Vec<crate::modes::Bind>) -> Result<()> {
        let pointer = self.theme.pointer.clone();
        let buttons = self.theme.buttons.clone();
        // Only what changes. Mouse mode's A opens the menu from the bar and is
        // still down when the menu takes over: rebinding it frees the binding
        // sway runs on the release, and sway 1.10 segfaults.
        let gone: Vec<String> = self
            .bound
            .iter()
            .filter(|b| !wanted.contains(b))
            .map(|b| b.unbind())
            .collect();
        if !gone.is_empty() {
            // sway runs every command in a batch even when one fails, and the one
            // that fails is a binding it no longer has. Either way they are gone.
            if let Err(e) = self.sway_command(&gone.join(", ")) {
                log::debug!("unbinding: {e}");
            }
            self.bound.retain(|b| wanted.contains(b));
        }
        // Record each bind as it lands, not all of them at the end: a failure
        // halfway must still leave `bound` describing what sway actually holds,
        // or `unbind_all` returns early and the bindings are stuck.
        for bind in wanted {
            if self.bound.contains(&bind) {
                continue;
            }
            self.sway_command(&bind.bind())?;
            self.bound.push(bind);
        }
        let settings = crate::modes::settings(mode, &pointer, &buttons).join(", ");
        if settings != self.settings_sent {
            self.settings_sent.clear();
            self.sway_command(&settings)?;
            self.settings_sent = settings;
        }
        self.status.input_mode = mode;
        Ok(())
    }

    /// Re-read the window list, keeping the old one if sway does not answer.
    fn sync_windows(&mut self) {
        if let Some(windows) = self.window_list() {
            self.status.windows = windows;
        }
    }

    fn focus_window(&mut self, id: i64) -> Result<()> {
        self.sway_command(&format!("[con_id={id}] focus"))?;
        self.sync_windows();
        Ok(())
    }

    /// Ask one window to close, then take it out of the list at once.
    ///
    /// `kill` is a request, not a deletion: sway sends `xdg_toplevel.close` and
    /// answers success straight away, while the container lives until the client
    /// destroys its surface. Re-reading the tree here would return the window we
    /// just killed, which is the whole bug. So drop it locally, and keep it out
    /// of tree reads for CLOSE_GRACE. An app that refuses to close, say to ask
    /// about unsaved work, reappears after that, which is correct.
    fn close_window(&mut self, id: i64) -> Result<()> {
        // Closing the window you are in leaves you on an empty workspace
        // otherwise, because every app owns one. Closing one behind it from the
        // switcher must leave you where you are.
        let current = self.current_window().map(|w| w.id) == Some(id);
        let next =
            next_window(&self.status.windows, self.status.workspace, true).filter(|_| current);
        // A GTK app ignores a close while its menu bar is open, and Y opens it.
        // Only the focused window can have a menu open.
        if self.status.windows.iter().any(|w| w.id == id && w.focused) {
            self.close_popups();
        }
        self.sway_command(&format!("[con_id={id}] kill"))?;
        self.status.windows.retain(|w| w.id != id);
        self.closing.push((id, std::time::Instant::now()));
        if let Some(next) = next.filter(|next| *next != id) {
            let _ = self.sway_command(&format!("[con_id={next}] focus"));
            for window in &mut self.status.windows {
                window.focused = window.id == next;
                // Focus took us there: the workspace left behind is not the
                // one in front any more.
                if window.focused {
                    self.status.workspace = window.workspace;
                }
            }
        }
        self.open_menu_on_empty_desktop();
        Ok(())
    }

    /// With nothing on this workspace the menu is the desktop. Anything else
    /// is a charcoal rectangle: an app that exits leaves its workspace empty,
    /// and sway stays on it.
    fn open_menu_on_empty_desktop(&mut self) {
        // A window appearing is what ends the wait for one.
        if !self.status.workspace_empty() {
            self.launch_pending = None;
            // The menu was only there because nothing else was. Something else
            // is there now, and it is behind a full screen overlay.
            if self.menu_is_desktop {
                self.menu_is_desktop = false;
                if let Err(e) = self.toggle_menu(Toggle::Off, None) {
                    log::warn!("closing the desktop menu: {e}");
                }
            }
            return;
        }
        let pending = self
            .launch_pending
            .is_some_and(|at| at.elapsed() < LAUNCH_GRACE);
        if !should_open_menu(
            true,
            self.menu_proc.is_some(),
            self.lock_proc.is_some(),
            pending,
        ) {
            return;
        }
        self.launch_pending = None;
        match self.toggle_menu(Toggle::On, None) {
            Ok(()) => self.menu_is_desktop = true,
            Err(e) => log::warn!("opening the menu on an empty desktop: {e}"),
        }
    }

    /// The window a keypress means: the focused one, or the one on this
    /// workspace when the menu has just taken focus away from everything.
    ///
    /// No fall back to the first window in the list: close on an empty
    /// workspace must do nothing, not kill something on another one.
    fn current_window(&self) -> Option<&pt35_common::ipc::WindowInfo> {
        self.status.windows.iter().find(|w| w.focused).or_else(|| {
            self.status
                .windows
                .iter()
                .find(|w| w.workspace == self.status.workspace)
        })
    }

    /// Give focus back to a window. A layer surface that took the keyboard
    /// leaves sway with no focused view when it goes, and then every command
    /// that acts on "the focused window" does nothing.
    /// An app's context menu draws above the overlay layer and keeps the
    /// keyboard, so the menu would open under it and get no keys. sway closes
    /// a view's popups when focus leaves the view, not when a layer surface
    /// takes the keyboard. So focus steps off the window and straight back.
    fn close_popups(&mut self) {
        let Some(id) = self.status.windows.iter().find(|w| w.focused).map(|w| w.id) else {
            return;
        };
        if let Err(e) = self.sway_command(&format!("focus parent; [con_id={id}] focus")) {
            log::warn!("closing popups: {e}");
        }
    }

    fn ensure_focus(&mut self) {
        self.sync_windows();
        if self.status.windows.iter().any(|w| w.focused) {
            return;
        }
        // Anything is better than nothing here, so this one does fall back to
        // the first window in the list. `current_window` must not: it decides
        // what gets closed. Not while a launch is pending: the app is about to
        // map on this workspace, and the first window would switch away from it.
        let pending = self
            .launch_pending
            .is_some_and(|at| at.elapsed() < LAUNCH_GRACE);
        let id = self
            .current_window()
            .or_else(|| self.status.windows.first().filter(|_| !pending))
            .map(|w| w.id);
        if let Some(id) = id {
            let _ = self.sway_command(&format!("[con_id={id}] focus"));
        }
    }

    /// Hand every key back. The menu reads the same ones, and a sway binding
    /// beats any surface.
    fn unbind_all(&mut self) -> Result<()> {
        if self.bound.is_empty() {
            return Ok(());
        }
        let commands: Vec<String> = self.bound.iter().map(|b| b.unbind()).collect();
        let result = self.sway_command(&commands.join(", "));
        self.bound.clear();
        result
    }

    fn restore_mode(&mut self) {
        self.grab_start();
        let mode = self.mode_before_menu;
        if let Err(e) = self.set_mode(mode) {
            log::warn!("input mode: {e}");
        }
    }

    /// Hand Start to the menu while it is up.
    ///
    /// A sway binding beats any surface, so with `Pause` bound the menu never
    /// saw the key and could not decide what closing means on the screen you
    /// are actually looking at.
    /// Start's and Select's keysyms. The pt35 firmware's are always bound:
    /// stock never sends them, and a keyboard still booting when pt35d asked
    /// must not be left with dead buttons. Stock's Pause and Print are bound
    /// too until the pt35 firmware is known, then left to Fn.
    fn start_select(&self) -> (Vec<&'static str>, Vec<&'static str>) {
        if self.serial_backlight.is_some() {
            (vec![PT35_START], vec![PT35_SELECT])
        } else {
            (
                vec![PT35_START, START],
                [&[PT35_SELECT][..], &SELECT[..]].concat(),
            )
        }
    }

    fn release_start(&mut self) {
        let (start, select) = self.start_select();
        let keys: Vec<String> = start
            .into_iter()
            .chain(select)
            .map(|key| format!("unbindsym --no-repeat {key}"))
            .collect();
        if let Err(e) = self.sway_command(&keys.join(", ")) {
            log::warn!("releasing Start and Select: {e}");
        }
    }

    /// Take Start back. `$mod+space` stays bound in the sway config throughout,
    /// so the menu is still reachable if this ever fails.
    fn grab_start(&mut self) {
        // One message each: sway gives `exec` the rest of the line.
        //
        // `--no-repeat`, because Start is still down when `release_start` takes
        // it off: a repeating binding leaves sway's key-repeat timer holding
        // the freed binding, and sway 1.10 segfaults when it fires.
        let (start, select) = self.start_select();
        let mut binds: Vec<String> = start
            .iter()
            .map(|key| format!("bindsym --no-repeat {key} exec pt35ctl menu toggle"))
            .chain(
                select
                    .iter()
                    .map(|key| format!("bindsym --no-repeat {key} exec pt35ctl menu open windows")),
            )
            .collect();
        if self.serial_backlight.is_some() {
            // Fn+Select is Print Screen: a screenshot, as on any desktop. The
            // stock bindings on Print and Pause come off, so Fn+Start reaches
            // the app as a plain Pause.
            let _ = self.sway_command(&format!(
                "unbindsym --no-repeat {START}, unbindsym --no-repeat Sys_Req, \
                 unbindsym --no-repeat Print"
            ));
            binds.push("bindsym --no-repeat Print exec pt35ctl screenshot".into());
        }
        for bind in binds {
            if let Err(e) = self.sway_command(&bind) {
                log::warn!("{bind}: {e}");
            }
        }
    }

    fn launch(&mut self, id: &str) -> Result<()> {
        let app = self
            .apps
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("no app profile {id:?} in apps.toml"))?
            .clone();

        // Focus rather than start a second copy, unless the profile says a
        // second copy is the point. Four image viewers each holding a core is
        // what picking the same row twice costs otherwise.
        self.sync_windows();
        if !app.multiple {
            if let Some(open) = self.status.windows.iter().find(|w| app.matches_app(&w.app)) {
                let id = open.id;
                self.focus_window(id)?;
                return Ok(());
            }
        }

        // Say what is wrong rather than switching to an empty workspace and
        // leaving a blank screen.
        for program in pt35_common::apps::command_programs(&app.exec) {
            if !on_path(&program) {
                bail!("{program} is not installed");
            }
        }

        self.go_to_launch_workspace(app.owned_workspace())?;
        if app.fullscreen {
            for criteria in app.sway_criteria_list() {
                self.send_rule(format!("for_window {criteria} fullscreen enable"));
            }
        }

        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&app.exec).stdin(Stdio::null());
        for (key, value) in app.toolkit_env() {
            cmd.env(key, value);
        }
        for (key, value) in &app.env {
            cmd.env(key, value);
        }
        reap(cmd.spawn()?);
        // The window has not mapped yet, so the desktop still reads as empty.
        // Hold the menu off until it appears.
        self.launch_pending = Some(std::time::Instant::now());
        crate::recents::record(&format!("app:{id}"));

        hooks::fire("launch", &[("PT35_APP", id.to_string())]);
        Ok(())
    }

    /// Run a bare command line, with the checks a profiled app gets.
    fn exec(&mut self, command: &str) -> Result<()> {
        let binary = command_binary(command)
            .ok_or_else(|| anyhow::anyhow!("{command:?} is not a command"))?;

        // `sh -c` always succeeds, so this is the only thing that can tell a
        // missing program from a working one.
        if !on_path(&binary) {
            bail!("{binary} is not installed");
        }

        // The same no-second-copy rule an `apps.toml` entry gets, and the same
        // exception: a profile matching this binary decides.
        self.sync_windows();
        let leaf = binary.rsplit('/').next().unwrap_or(&binary).to_lowercase();
        let many = self
            .apps
            .apps
            .values()
            .any(|app| app.multiple && app.matches_app(&leaf));
        if !many {
            if let Some(open) = self
                .status
                .windows
                .iter()
                .find(|w| w.app.to_lowercase() == leaf)
            {
                let id = open.id;
                self.focus_window(id)?;
                return Ok(());
            }
        }

        // No switch to a launch workspace first. A command may make no window
        // (an app already open elsewhere, a viewer with nothing to show), or
        // one that is not the app its program name suggests, and you would
        // wait on an empty workspace for the whole launch grace. The window
        // maps where you are, and `place_windows` moves it if it must.
        reap(
            Command::new("sh")
                .arg("-c")
                .arg(command)
                .stdin(Stdio::null())
                .spawn()?,
        );
        self.launch_pending = Some(std::time::Instant::now());
        crate::recents::record(&format!("exec:{command}"));
        hooks::fire("launch", &[("PT35_APP", command.to_string())]);
        Ok(())
    }

    fn set_cpu(&mut self, profile: CpuProfile) -> Result<()> {
        if crate::hardware::apply_cpu_profile(profile) {
            self.status.cpu_profile = Some(profile);
            return Ok(());
        }
        // cpufreq is root-owned; the installer drops a NOPASSWD rule for this
        // one helper so the session user can still switch profiles.
        let name = match profile {
            CpuProfile::Powersave => "powersave",
            CpuProfile::Balanced => "balanced",
            CpuProfile::Performance => "performance",
        };
        let ok = pt35_common::proc::output_within(
            Command::new("sudo").args(["-n", "/usr/lib/pt35/pt35-cpu-profile", name]),
            std::time::Duration::from_secs(5),
        )
        .is_some();
        if !ok {
            bail!("cannot change the CPU profile (no cpufreq write access)");
        }
        self.status.cpu_profile = Some(profile);
        Ok(())
    }

    /// Blank the panel until the next key or touch. sway has no wake of its
    /// own, so a one-shot swayidle turns the output back on and then exits.
    fn screen_off(&mut self) -> Result<()> {
        if let Some(mut old) = self.wake_proc.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        let child = Command::new("sh")
            .args(["-c", SCREEN_OFF])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        self.wake_proc = Some(child);
        Ok(())
    }

    fn power(&mut self, action: PowerAction) -> Result<()> {
        match action {
            // Under swaylock the menu is out of sight, and it would still be
            // there after the unlock with Screen off selected.
            PowerAction::Menu if self.lock_proc.is_some() => Ok(()),
            // A second press closes it. Reopening it would only flash. With
            // nothing open, closing means the top screen, as Start does.
            PowerAction::Menu if self.menu_page.as_deref() == Some("power") => {
                if self.status.workspace_empty() {
                    self.toggle_menu(Toggle::On, None)
                } else {
                    self.toggle_menu(Toggle::Off, None)
                }
            }
            PowerAction::Menu => self.toggle_menu(Toggle::On, Some("power".into())),
            PowerAction::ScreenOff => self.screen_off(),
            PowerAction::Lock => {
                // The Pi cannot suspend; "lock" is a blank screen plus swaylock
                // when it is installed.
                let args = if swaylock_configured() {
                    Vec::new()
                } else {
                    swaylock_args(&self.theme)
                };
                match Command::new("swaylock").args(args).spawn() {
                    Ok(child) => {
                        self.lock_proc = Some(child);
                        Ok(())
                    }
                    Err(_) => self.screen_off(),
                }
            }
            PowerAction::Logout => self.sway_command("exit"),
            PowerAction::Reboot => {
                hooks::fire("shutdown", &[("PT35_ACTION", "reboot".into())]);
                run_or_fail(&["systemctl", "reboot"])
            }
            PowerAction::Poweroff => {
                hooks::fire("shutdown", &[("PT35_ACTION", "poweroff".into())]);
                run_or_fail(&["systemctl", "poweroff"])
            }
        }
    }
}

/// `$$` is the shell, which `exec` makes swayidle, so the resume ends it.
const SCREEN_OFF: &str = r#"command -v swayidle >/dev/null || exit 1
exec swayidle timeout 1 'swaymsg "output * power off"' resume "swaymsg 'output * power on'; kill $$""#;

/// Whether an empty desktop should bring the menu up.
///
/// Four ways it should not: something is open, the menu is already there,
/// swaylock is up (a layer surface, so the tree looks empty under it), or
/// something was asked to start and its window has not mapped yet.
pub fn should_open_menu(empty: bool, menu_up: bool, locked: bool, launch_pending: bool) -> bool {
    empty && !menu_up && !locked && !launch_pending
}

/// Whether the user has a swaylock config of their own. Flags beat the config
/// file, so the theme's flags would override it.
fn swaylock_configured() -> bool {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    [
        home.map(|h| h.join(".swaylock/config")),
        xdg.map(|x| x.join("swaylock/config")),
        Some("/etc/swaylock/config".into()),
    ]
    .into_iter()
    .flatten()
    .any(|p| p.exists())
}

/// swaylock in the theme's colours. With no config it paints the screen white,
/// and a white screen does not read as a lock.
pub fn swaylock_args(theme: &Theme) -> Vec<String> {
    let c = &theme.color;
    let hex = |rgb: pt35_common::theme::Rgb| format!("{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2);
    let clear = "00000000".to_string();
    let mut args = vec![
        "--ignore-empty-password".to_string(),
        "--show-failed-attempts".to_string(),
        "--indicator-idle-visible".to_string(),
        "--font".to_string(),
        theme.font.family.clone(),
    ];
    let colors = [
        ("--color", hex(c.background)),
        ("--inside-color", hex(c.background_alt)),
        ("--inside-clear-color", hex(c.background_alt)),
        ("--inside-ver-color", hex(c.background_alt)),
        ("--inside-wrong-color", hex(c.background_alt)),
        ("--ring-color", hex(c.border)),
        ("--ring-clear-color", hex(c.warning)),
        ("--ring-ver-color", hex(c.accent)),
        ("--ring-wrong-color", hex(c.critical)),
        ("--key-hl-color", hex(c.accent)),
        ("--bs-hl-color", hex(c.critical)),
        ("--caps-lock-key-hl-color", hex(c.warning)),
        ("--line-color", clear.clone()),
        ("--line-clear-color", clear.clone()),
        ("--line-ver-color", clear.clone()),
        ("--line-wrong-color", clear.clone()),
        ("--separator-color", clear),
        ("--text-color", hex(c.foreground)),
        ("--text-clear-color", hex(c.foreground)),
        ("--text-ver-color", hex(c.foreground)),
        ("--text-wrong-color", hex(c.critical)),
    ];
    for (flag, value) in colors {
        args.push(flag.to_string());
        args.push(value);
    }
    args
}

fn run_or_fail(argv: &[&str]) -> Result<()> {
    let status = Command::new(argv[0]).args(&argv[1..]).status()?;
    if !status.success() {
        bail!("{} failed", argv.join(" "));
    }
    Ok(())
}

/// The window to focus when the user asks for the next or previous app.
///
/// `windows` is the dock's order. Wraps. Nothing is focused while the keyboard
/// pointer holds the keyboard, so the current workspace is the fallback anchor.
pub fn next_window(
    windows: &[pt35_common::ipc::WindowInfo],
    workspace: u8,
    forward: bool,
) -> Option<i64> {
    if windows.is_empty() {
        return None;
    }
    let current = windows
        .iter()
        .position(|w| w.focused)
        .or_else(|| windows.iter().rposition(|w| w.workspace == workspace));
    let Some(current) = current else {
        return Some(windows[0].id);
    };
    if windows.len() == 1 {
        return None;
    }
    let len = windows.len();
    let next = if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    };
    Some(windows[next].id)
}

/// The scales worth cycling through on a 640x480 panel: native, then the two
/// that GUI apps need (853x640 and 1067x800 logical).
pub fn next_scale(current: f32) -> f32 {
    const STEPS: [f32; 3] = [1.0, 0.75, 0.6];
    let index = STEPS
        .iter()
        .position(|s| (s - current).abs() < 0.01)
        .map(|i| (i + 1) % STEPS.len())
        .unwrap_or(0);
    STEPS[index]
}

/// `~/Pictures`, where an image viewer and the file manager look first.
fn screenshot_path() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let dir = format!("{home}/Pictures");
    if std::fs::create_dir_all(&dir).is_err() {
        return format!("{home}/pt35-screenshot-{}.png", now_secs());
    }
    format!("{dir}/pt35-screenshot-{}.png", now_secs())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Put GTK, libadwaita and the portal's dialogs in the theme's scheme.
///
/// gsettings rather than GTK_THEME: the portal's file chooser is started by
/// dbus, not by us, and reads only these. Off the main thread, because a first
/// gsettings call can wait on dconf.
fn apply_color_scheme(theme: &pt35_common::theme::Theme) {
    let Some(settings) = color_scheme_settings(&theme.apps) else {
        return;
    };
    std::thread::spawn(move || {
        for (key, value) in settings {
            let status = Command::new("gsettings")
                .args(["set", "org.gnome.desktop.interface", key, &value])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if !matches!(status, Ok(s) if s.success()) {
                log::warn!("gsettings set {key} {value} failed");
                return;
            }
        }
    });
}

/// The `org.gnome.desktop.interface` keys for a scheme, or `None` for `keep`.
pub fn color_scheme_settings(
    apps: &pt35_common::theme::Apps,
) -> Option<Vec<(&'static str, String)>> {
    use pt35_common::theme::ColorScheme;
    let (scheme, gtk) = match apps.color_scheme {
        ColorScheme::Keep => return None,
        ColorScheme::Dark => ("prefer-dark", &apps.gtk_dark),
        ColorScheme::Light => ("prefer-light", &apps.gtk_light),
    };
    Some(vec![
        ("color-scheme", scheme.to_string()),
        ("gtk-theme", gtk.clone()),
    ])
}

/// The menu's animation speed covers GTK apps too, so one setting means all
/// motion. GTK has no speed: any speed but 0 is on. Left alone with
/// `color_scheme = "keep"`, like the rest of GTK.
fn apply_animations(theme: &pt35_common::theme::Theme) {
    if theme.apps.color_scheme == pt35_common::theme::ColorScheme::Keep {
        return;
    }
    let on = (theme.menu.animations > 0).to_string();
    std::thread::spawn(move || {
        let status = Command::new("gsettings")
            .args([
                "set",
                "org.gnome.desktop.interface",
                "enable-animations",
                &on,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            log::warn!("gsettings set enable-animations {on} failed");
        }
    });
}

/// GTK draws its own cursor over its windows, so it is told too.
fn apply_cursor(pointer: &pt35_common::theme::Pointer) {
    let settings = [
        ("cursor-theme", pointer.cursor_theme.clone()),
        ("cursor-size", pointer.cursor_size.to_string()),
    ];
    std::thread::spawn(move || {
        for (key, value) in settings {
            let _ = Command::new("gsettings")
                .args(["set", "org.gnome.desktop.interface", key, &value])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    });
}

/// How often the keyboard is asked: the pt35 firmware for as long as it answers,
/// a stock one up to STOCK_PROBES times.
const PROBE_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// How many times a stock keyboard is asked before it is left alone.
const STOCK_PROBES: u32 = 3;

/// Missed answers in a row before the pt35 firmware counts as gone.
const GONE_AFTER: u32 = 3;

/// Touched by `pt35-kbd` when it changes the firmware. A reload of code.py does
/// not replug the keyboard, so nothing else would say so.
const FLASH_STAMP: &str = "/run/pt35-kbd.flashed";

/// Wait for a child on a thread of its own. Nothing else would, and every app
/// started from the shell would stay a zombie until pt35d exits.
pub fn reap(mut child: Child) {
    std::thread::spawn(move || child.wait());
}

fn flash_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(FLASH_STAMP)
        .and_then(|m| m.modified())
        .ok()
}

/// What a background look at the keyboard found.
struct Probe {
    console: Option<crate::backlight::ConsoleId>,
    backlight: Option<crate::backlight::SerialBacklight>,
    answer: crate::backlight::Answer,
    /// `Session::brightness_changes` when the probe set out.
    changes: u64,
}

/// How often the window in front is captured while you use it.
const PREVIEW_EVERY: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a window is in front before a picture of the screen is one of it.
const FRONT_SETTLES: std::time::Duration = std::time::Duration::from_millis(300);

/// The window a capture of the screen shows: the focused one, or with the
/// menu holding focus, the tiled one on the current workspace.
pub fn front_window(status: &pt35_common::ipc::Status) -> Option<i64> {
    status
        .windows
        .iter()
        .find(|w| w.focused)
        .or_else(|| {
            status
                .windows
                .iter()
                .find(|w| w.workspace == status.workspace && !w.floating)
        })
        .map(|w| w.id)
}

/// Keep what grim prints, if the menu was not up when it had the frame and the
/// same window is in front after it. grim's first byte comes after the capture,
/// so nothing drawn later is in it. sway's news of a switch takes longer.
fn save_preview(
    mut grim: Child,
    path: &std::path::Path,
    no_menu: impl Fn() -> bool,
    still_front: impl Fn() -> bool,
) {
    use std::io::Read;
    let mut shot = vec![0];
    let mut keep = false;
    if let Some(mut out) = grim.stdout.take() {
        keep = out.read_exact(&mut shot).is_ok() && no_menu();
        keep &= out.read_to_end(&mut shot).is_ok();
    }
    if !grim.wait().is_ok_and(|status| status.success()) || !keep {
        return;
    }
    let Some(shot) = shrink(&shot) else {
        return;
    };
    std::thread::sleep(FRONT_SETTLES / 2);
    if !still_front() {
        return;
    }
    // Written aside and renamed, so the menu never reads half a picture.
    let part = path.with_extension("tmp");
    if std::fs::write(&part, shot).is_ok() {
        let _ = std::fs::rename(&part, path);
    }
}

/// A PPM at a third of its size, each pixel the mean of nine. grim can scale,
/// but it takes 50 ms before its first byte, and the menu is up by then.
fn shrink(ppm: &[u8]) -> Option<Vec<u8>> {
    const BY: usize = 3;
    let mut fields = ppm.splitn(5, u8::is_ascii_whitespace);
    if fields.next()? != b"P6" {
        return None;
    }
    let mut number = || std::str::from_utf8(fields.next()?).ok()?.parse().ok();
    let (width, height, _depth): (usize, usize, usize) = (number()?, number()?, number()?);
    let pixels = fields.next()?;
    if pixels.len() < width * height * 3 {
        return None;
    }
    let (w, h) = (width / BY, height / BY);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.reserve(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            for channel in 0..3 {
                let sum: usize = (0..BY * BY)
                    .map(|i| (x * BY + i % BY, y * BY + i / BY))
                    .map(|(px, py)| pixels[(py * width + px) * 3 + channel] as usize)
                    .sum();
                out.push((sum / (BY * BY)) as u8);
            }
        }
    }
    Some(out)
}

/// Drop the pictures of windows that have closed.
fn prune_previews(windows: &[pt35_common::ipc::WindowInfo]) {
    let Ok(entries) = std::fs::read_dir(pt35_common::paths::previews_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let id = name
            .to_str()
            .and_then(|n| n.strip_suffix(".ppm"))
            .and_then(|n| n.parse::<i64>().ok());
        if id.is_some_and(|id| !windows.iter().any(|w| w.id == id)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn load_theme_or_default() -> pt35_common::theme::Theme {
    pt35_common::load_theme()
}

fn load_or_default<T: serde::de::DeserializeOwned + Default>(relative: &str) -> T {
    pt35_common::load_config::<T>(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shot_shrinks_to_a_third_and_a_short_one_is_refused() {
        // Two blocks of nine, black then white, and a row left over.
        let mut ppm = b"P6\n6 4\n255\n".to_vec();
        for _ in 0..4 {
            ppm.extend([[0; 9], [255; 9]].concat());
        }
        let small = shrink(&ppm).unwrap();
        assert_eq!(small, b"P6\n2 1\n255\n\x00\x00\x00\xff\xff\xff");
        assert!(shrink(&ppm[..40]).is_none());
        assert!(shrink(b"").is_none());
    }

    #[test]
    fn the_desktop_menu_knows_when_to_stay_out_of_the_way() {
        assert!(should_open_menu(true, false, false, false));
        assert!(
            !should_open_menu(false, false, false, false),
            "a window is open"
        );
        assert!(!should_open_menu(true, true, false, false), "already up");
        assert!(!should_open_menu(true, false, true, false), "locked");
        assert!(
            !should_open_menu(true, false, false, true),
            "a launch is on its way; do not land on top of it"
        );
    }

    #[test]
    fn the_lock_screen_is_the_theme_background_not_white() {
        let theme = Theme::default();
        let args = swaylock_args(&theme);
        let color = args.iter().position(|a| a == "--color").unwrap();
        let bg = theme.color.background;
        assert_eq!(
            args[color + 1],
            format!("{:02x}{:02x}{:02x}", bg.0, bg.1, bg.2)
        );
        assert_ne!(args[color + 1], "ffffff");
    }

    #[test]
    fn scale_cycles_through_the_useful_values() {
        assert_eq!(next_scale(1.0), 0.75);
        assert_eq!(next_scale(0.75), 0.6);
        assert_eq!(next_scale(0.6), 1.0);
        assert_eq!(next_scale(1.37), 1.0, "an unknown scale returns to native");
    }

    fn window(id: i64, workspace: u8, focused: bool) -> pt35_common::ipc::WindowInfo {
        pt35_common::ipc::WindowInfo {
            id,
            workspace,
            glyph: String::new(),
            icon: String::new(),
            app: "app".into(),
            title: "title".into(),
            focused,
            floating: false,
        }
    }

    #[test]
    fn next_window_wraps_around_the_dock() {
        let list = [window(1, 1, false), window(2, 2, true), window(3, 3, false)];
        assert_eq!(next_window(&list, 2, true), Some(3));
        assert_eq!(next_window(&list, 2, false), Some(1));
        let last = [window(1, 1, false), window(2, 2, true)];
        assert_eq!(next_window(&last, 2, true), Some(1));
        assert_eq!(next_window(&[], 1, true), None);
        assert_eq!(next_window(&[window(9, 1, true)], 1, true), None);
    }

    #[test]
    fn the_workspace_anchors_the_cycle_when_nothing_is_focused() {
        // The keyboard pointer takes the keyboard, so no view is focused while
        // it is armed. Select must still walk the dock instead of snapping back.
        let list = [
            window(1, 1, false),
            window(2, 2, false),
            window(3, 3, false),
        ];
        assert_eq!(next_window(&list, 2, true), Some(3));
        assert_eq!(next_window(&list, 2, false), Some(1));
        assert_eq!(next_window(&list, 7, true), Some(1), "nothing to anchor on");
    }

    #[test]
    fn dark_apps_ask_gtk_for_dark_and_keep_asks_for_nothing() {
        let mut apps = pt35_common::theme::Apps::default();
        let dark = color_scheme_settings(&apps).unwrap();
        assert!(dark.contains(&("color-scheme", "prefer-dark".into())));
        assert!(dark.contains(&("gtk-theme", "Adwaita-dark".into())));
        apps.color_scheme = pt35_common::theme::ColorScheme::Keep;
        assert!(color_scheme_settings(&apps).is_none());
    }

    #[test]
    fn screenshots_land_somewhere_writable() {
        let path = screenshot_path();
        assert!(path.ends_with(".png"));
        assert!(path.contains("pt35-screenshot-"));
    }
}
