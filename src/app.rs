//! The window: pick a place, watch it scan, then browse it as rings and a
//! list. Right click (on an arc or a row) opens the menu: open in the file
//! manager (Dolphin, Explorer), copy the path, move to the trash, delete.
//! The last two ask first and run in the background; the sizes update
//! without a new scan.
//!
//! Keys: Backspace / Alt+← / Esc go up a folder, F5 / Ctrl+R scan the
//! current folder again, Ctrl+Q / Ctrl+W close.

use crate::ring::Hit;
use crate::ring::Ring;
use crate::tree;
use crate::tree::Id;
use crate::tree::Kind;
use crate::tree::Progress;
use crate::tree::Tree;
use crate::sys;
use crate::sys::Place;
use crate::update;
use egui::Align2;
use egui::Color32;
use egui::FontFamily;
use egui::FontId;
use egui::Key;
use egui::Rect;
use egui::Sense;
use egui::Stroke;
use egui::StrokeKind;
use egui::UiBuilder;
use egui::pos2;
use egui::text::LayoutJob;
use egui::text::TextFormat;
use egui::text::TextWrapping;
use egui::vec2;
use egui_theme as theme;
use egui_theme::pt;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use std::time::Instant;

const TOP: f32 = 52.0;
const STATUS: f32 = 30.0;
const ROW: f32 = 30.0;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 { format!("{v:.0} {}", UNITS[i]) } else { format!("{v:.1} {}", UNITS[i]) }
}

pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Trash,
    Delete,
}

struct Done {
    id: Id,
    path: PathBuf,
    op: Op,
    size: u64,
    result: Result<(), String>,
}

enum Scanned {
    Fresh(Tree),
    Sub(tree::Raw),
}

struct Job {
    path: PathBuf,
    progress: Arc<Progress>,
    result: Arc<Mutex<Option<Scanned>>>,
    started: Instant,
    expected: Option<u64>,
    /// Scanning this folder of the tree again (else a new tree).
    replace: Option<Id>,
}

#[derive(PartialEq)]
enum Screen {
    Places,
    Scanning,
    Browse,
}

/// What the UI asked for, done once drawing is over.
enum Action {
    Enter(Id),
    Up,
    Places,
    Rescan,
    Scan(PathBuf),
    Open(Id),
    Copy(Id),
    Ask(Id, Op),
}

pub struct App {
    colors: theme::Colors,
    set_up: bool,
    /// Set by `theme::watch`: new accent, mode or wallpaper palette.
    theme_changed: Arc<std::sync::atomic::AtomicBool>,
    wake: Wake,
    screen: Screen,
    places: Vec<Place>,
    path_input: String,
    job: Option<Job>,
    tree: Option<Tree>,
    view: Id,
    scan_time: Duration,
    denied: u32,
    /// Row under the pointer last frame (lights its arc).
    list_hover: Option<Id>,
    menu_target: Option<Id>,
    confirm: Option<(Id, Op)>,
    busy: Vec<(Id, Op)>,
    done: Arc<Mutex<Vec<Done>>>,
    message: Option<(String, bool, Instant)>,
    mount_points: HashSet<PathBuf>,
    update: Arc<Mutex<update::State>>,
    /// Where this program was started from (to start the new one).
    exe: Option<PathBuf>,
    pub quit: bool,
}

impl App {
    pub fn new(wake: Wake, start: Option<PathBuf>) -> Self {
        let mut app = App {
            colors: theme::load(),
            set_up: false,
            theme_changed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            wake,
            screen: Screen::Places,
            places: sys::places(),
            path_input: String::new(),
            job: None,
            tree: None,
            view: Tree::ROOT,
            scan_time: Duration::ZERO,
            denied: 0,
            list_hover: None,
            menu_target: None,
            confirm: None,
            busy: Vec::new(),
            done: Arc::new(Mutex::new(Vec::new())),
            message: None,
            mount_points: sys::mount_points(),
            update: Arc::new(Mutex::new(update::State::Idle)),
            exe: std::env::current_exe().ok(),
            quit: false,
        };
        let (changed, wake) = (app.theme_changed.clone(), app.wake.clone());
        theme::watch(move || {
            changed.store(true, Relaxed);
            wake();
        });
        if let Some(path) = start {
            app.start_scan(path, None);
        }
        app
    }

    /// Already scanned (for `--snapshot` and the tests, which are Linux-only).
    #[cfg(unix)]
    pub fn with_tree(tree: Tree, view: Option<&Path>) -> Self {
        let mut app = App::new(Arc::new(|| {}), None);
        if let Some(view) = view {
            let mut at = Tree::ROOT;
            for part in view.strip_prefix(tree.path(Tree::ROOT)).unwrap_or(view).components() {
                let name = part.as_os_str().to_string_lossy();
                match tree.children(at).iter().find(|k| tree.name(**k) == name) {
                    Some(k) => at = *k,
                    None => break,
                }
            }
            app.view = at;
        }
        app.tree = Some(tree);
        app.screen = Screen::Browse;
        app
    }

    /// Asks GitHub for a newer release, in the background. Offline or no
    /// release: nothing shows.
    pub fn check_for_updates(&self) {
        let (state, wake) = (self.update.clone(), self.wake.clone());
        std::thread::spawn(move || match update::check() {
            Ok(Some(release)) => {
                *state.lock().unwrap() = update::State::Available(release);
                wake();
            }
            Ok(None) => {}
            Err(e) => {
                if !e.is_empty() {
                    log::info!("update check: {e}");
                }
            }
        });
    }

    /// Shows the update button as after a download (for `--snapshot`).
    #[cfg(unix)]
    pub fn preview_update(&self, version: String) {
        *self.update.lock().unwrap() = update::State::Installed(version);
    }

    /// The update button's text, whether it can be clicked, fill and text
    /// colors; `None` while there is nothing to show.
    fn update_label(&self, state: &update::State) -> Option<(String, bool, Color32, Color32)> {
        let c = self.colors;
        Some(match state {
            update::State::Idle => return None,
            update::State::Available(r) => (format!("󰚰  Update to {}", r.version), true, c.accent_fill, c.on_accent),
            update::State::Downloading(v) => (format!("󰇚  Downloading {v}…"), false, c.hover, c.muted),
            update::State::Installed(v) => (format!("󰑓  Restart for {v}"), true, c.accent_fill, c.on_accent),
            update::State::Failed(_) => ("󰀦  Update failed".to_owned(), true, c.hover, c.red),
        })
    }

    /// How wide the update button is (0 when hidden), so the path in the
    /// top bar stops before it.
    fn update_width(&self, painter: &egui::Painter) -> f32 {
        let state = self.update.lock().unwrap().clone();
        self.update_label(&state).map_or(0.0, |(label, ..)| one_line(painter, &label, FontId::proportional(pt(8.5)), Color32::WHITE, 300.0).size().x + 24.0)
    }

    /// The update button, its right edge centered on `at`.
    fn update_ui(&mut self, ui: &mut egui::Ui, at: egui::Pos2) {
        let state = self.update.lock().unwrap().clone();
        let Some((label, enabled, fill, text)) = self.update_label(&state) else { return };
        let painter = ui.painter().clone();
        let galley = one_line(&painter, &label, FontId::proportional(pt(8.5)), text, 300.0);
        let rect = Rect::from_min_size(pos2(at.x - galley.size().x - 24.0, at.y - 14.0), vec2(galley.size().x + 24.0, 28.0));
        let mut response = ui.interact(rect, ui.scope_id().with("update"), if enabled { Sense::click() } else { Sense::hover() });
        if let update::State::Failed(e) = &state {
            response = response.on_hover_text(format!("{e}\nClick to try again."));
        }
        let fill = if response.hovered() && enabled { crate::ring::lighten(fill) } else { fill };
        painter.rect_filled(rect, 14.0, fill);
        painter.galley(rect.center() - galley.size() / 2.0, galley, text);
        if matches!(state, update::State::Downloading(_)) {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if !response.clicked() {
            return;
        }
        match state {
            update::State::Available(release) => {
                *self.update.lock().unwrap() = update::State::Downloading(release.version.clone());
                let (shared, wake) = (self.update.clone(), self.wake.clone());
                std::thread::spawn(move || {
                    let next = match update::install(&release) {
                        Ok(()) => update::State::Installed(release.version),
                        Err(e) => update::State::Failed(e),
                    };
                    *shared.lock().unwrap() = next;
                    wake();
                });
            }
            update::State::Installed(_) => {
                if let Some(exe) = &self.exe {
                    update::restart(exe);
                }
                self.quit = true;
            }
            update::State::Failed(_) => {
                *self.update.lock().unwrap() = update::State::Idle;
                self.check_for_updates();
            }
            _ => {}
        }
    }

    fn start_scan(&mut self, path: PathBuf, replace: Option<Id>) {
        let progress = Arc::new(Progress::default());
        let result = Arc::new(Mutex::new(None));
        let skip = sys::skip_under(&path);
        let (p, r, w, root) = (progress.clone(), result.clone(), self.wake.clone(), path.clone());
        let fresh = replace.is_none();
        let spawned = std::thread::Builder::new().name("scan".into()).stack_size(64 << 20).spawn(move || {
            let raw = tree::scan(&root, &skip, &p);
            *r.lock().unwrap() = Some(if fresh { Scanned::Fresh(Tree::new(raw)) } else { Scanned::Sub(raw) });
            w();
        });
        if let Err(e) = spawned {
            self.say(format!("Could not scan: {e}"), true);
            return;
        }
        self.job = Some(Job { expected: sys::expected_bytes(&path), path, progress, result, started: Instant::now(), replace });
        self.screen = Screen::Scanning;
    }

    fn say(&mut self, text: String, error: bool) {
        self.message = Some((text, error, Instant::now()));
    }

    /// A finished scan goes in.
    fn finish_scan(&mut self) {
        let Some(job) = &self.job else { return };
        let Some(scanned) = job.result.lock().unwrap().take() else { return };
        let job = self.job.take().unwrap();
        let cancelled = job.progress.cancel.load(Relaxed);
        if cancelled {
            self.screen = if self.tree.is_some() && job.replace.is_some() { Screen::Browse } else { Screen::Places };
            return;
        }
        self.scan_time = job.started.elapsed();
        self.denied = job.progress.denied.load(Relaxed);
        match (scanned, job.replace) {
            (Scanned::Fresh(tree), _) => {
                self.tree = Some(tree);
                self.view = Tree::ROOT;
            }
            (Scanned::Sub(raw), Some(id)) => {
                if let Some(tree) = self.tree.as_mut()
                    && tree.is_live(id)
                {
                    let new = if id == Tree::ROOT { *tree = Tree::new(raw); Tree::ROOT } else { tree.replace(id, raw) };
                    if self.view == id {
                        self.view = new;
                    }
                }
            }
            (Scanned::Sub(_), None) => {}
        }
        self.screen = Screen::Browse;
    }

    fn finish_ops(&mut self) {
        let done: Vec<Done> = std::mem::take(&mut *self.done.lock().unwrap());
        for d in done {
            self.busy.retain(|(id, _)| *id != d.id);
            let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match d.result {
                Ok(()) => {
                    if let Some(tree) = self.tree.as_mut()
                        && tree.is_live(d.id)
                        && tree.path(d.id) == d.path
                    {
                        // Viewing it or something inside: back to where it was.
                        if tree.ancestry(self.view).contains(&d.id) {
                            self.view = tree.node(d.id).parent;
                        }
                        tree.remove(d.id);
                    }
                    let verb = if d.op == Op::Trash { "Moved to the trash" } else { "Deleted" };
                    self.say(format!("{verb}: {name} ({})", human(d.size)), false);
                }
                Err(e) => {
                    let hint = if d.op == Op::Delete && d.path.exists() { " Some of it may be gone: F5 scans again." } else { "" };
                    self.say(format!("Could not {} {name}: {e}.{hint}", if d.op == Op::Trash { "trash" } else { "delete" }), true);
                }
            }
        }
    }

    /// Why it may not be trashed or deleted, if so.
    fn protected(&self, tree: &Tree, id: Id) -> Option<&'static str> {
        let path = tree.path(id);
        if id == Tree::ROOT || id == self.view {
            Some("It is the folder being viewed")
        } else if path.parent().is_none() || sys::home().is_some_and(|h| path == h) {
            Some("Your home folder")
        } else if self.mount_points.contains(&path) {
            Some("A disk is mounted there")
        } else if self.busy.iter().any(|(b, _)| tree.ancestry(id).contains(b)) {
            Some("Already being removed")
        } else {
            None
        }
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Enter(id) => {
                if self.tree.as_ref().is_some_and(|t| t.is_live(id) && t.node(id).kind == Kind::Dir) {
                    self.view = id;
                }
            }
            Action::Up => {
                if let Some(tree) = &self.tree {
                    let parent = tree.node(self.view).parent;
                    if parent != tree::NONE {
                        self.view = parent;
                    }
                }
            }
            Action::Places => {
                self.places = sys::places();
                self.screen = Screen::Places;
            }
            Action::Rescan => {
                if let Some(tree) = &self.tree {
                    let path = tree.path(self.view);
                    let id = self.view;
                    self.start_scan(path, Some(id));
                }
            }
            Action::Scan(path) => self.start_scan(path, None),
            Action::Open(id) => {
                let Some(tree) = &self.tree else { return };
                sys::open_in_file_manager(&tree.path(id), tree.node(id).kind == Kind::File);
            }
            Action::Copy(id) => {
                let Some(tree) = &self.tree else { return };
                let path = tree.path(id).display().to_string();
                ctx.copy_text(path.clone());
                self.say(format!("Copied {path}"), false);
            }
            Action::Ask(id, op) => self.confirm = Some((id, op)),
        }
    }

    fn remove(&mut self, id: Id, op: Op) {
        let Some(tree) = &self.tree else { return };
        if self.protected(tree, id).is_some() {
            return;
        }
        let path = tree.path(id);
        let size = tree.node(id).size;
        let dir = tree.node(id).kind == Kind::Dir;
        self.busy.push((id, op));
        let (done, wake) = (self.done.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let result = match op {
                Op::Trash => sys::trash(&path),
                Op::Delete => if dir { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) }.map_err(|e| e.to_string()),
            };
            done.lock().unwrap().push(Done { id, path, op, size, result });
            wake();
        });
    }

    fn style(&self, ctx: &egui::Context) {
        let c = &self.colors;
        ctx.all_styles_mut(|style| {
            let v = &mut style.visuals;
            *v = if c.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
            v.panel_fill = c.bg_popup;
            v.window_fill = c.bg_popup;
            v.window_stroke = Stroke::new(1.0, c.border);
            v.window_corner_radius = 12.into();
            v.menu_corner_radius = 8.into();
            v.extreme_bg_color = c.hover;
            v.faint_bg_color = c.hover;
            v.selection.bg_fill = c.accent_fill.gamma_multiply(0.6);
            v.selection.stroke = Stroke::new(1.0, c.text);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, c.border);
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, c.text);
            for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
                w.corner_radius = 6.into();
                w.bg_stroke = Stroke::NONE;
                w.expansion = 0.0;
            }
            v.widgets.inactive.bg_fill = c.hover;
            v.widgets.inactive.weak_bg_fill = c.hover;
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, c.text);
            v.widgets.hovered.bg_fill = c.hover_strong;
            v.widgets.hovered.weak_bg_fill = c.hover_strong;
            v.widgets.hovered.fg_stroke = Stroke::new(1.0, c.text);
            v.widgets.active.bg_fill = c.accent_fill;
            v.widgets.active.weak_bg_fill = c.accent_fill;
            v.widgets.active.fg_stroke = Stroke::new(1.0, c.on_accent);
            v.widgets.open = v.widgets.hovered;
            style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(pt(9.0)));
            style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(pt(9.0)));
            style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(pt(7.5)));
            style.text_styles.insert(egui::TextStyle::Heading, bold(pt(12.0)));
            style.spacing.button_padding = vec2(10.0, 5.0);
            style.spacing.item_spacing = vec2(8.0, 6.0);
            style.spacing.menu_margin = egui::Margin::same(6);
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if !self.set_up {
            ctx.set_fonts(sys::fonts());
            self.style(&ctx);
            self.set_up = true;
        }
        if self.theme_changed.swap(false, Relaxed) {
            let colors = theme::load();
            if colors != self.colors {
                self.colors = colors;
                self.style(&ctx);
            }
        }
        self.finish_scan();
        self.finish_ops();
        ui.painter().rect_filled(ui.max_rect(), 0.0, self.colors.bg_popup);

        let mut actions = Vec::new();
        let full = ui.max_rect();
        match self.screen {
            Screen::Places => self.places_ui(ui, &mut actions),
            Screen::Scanning => self.scanning_ui(ui),
            Screen::Browse => self.browse_ui(ui, &mut actions),
        }
        // Top right: beside the scan-again button while browsing.
        let right = if self.screen == Screen::Browse { full.right() - 52.0 } else { full.right() - 16.0 };
        self.update_ui(ui, pos2(right, full.top() + TOP / 2.0));
        self.confirm_ui(&ctx);
        self.keys(&ctx, &mut actions);
        for action in actions {
            self.run(&ctx, action);
        }
        if !self.busy.is_empty() || self.message.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn keys(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::Q) || i.consume_key(egui::Modifiers::CTRL, Key::W)) {
            self.quit = true;
        }
        if self.confirm.is_some() || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        match self.screen {
            Screen::Browse => {
                let up = ctx.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, Key::Backspace)
                        || i.consume_key(egui::Modifiers::NONE, Key::Escape)
                        || i.consume_key(egui::Modifiers::ALT, Key::ArrowLeft)
                });
                if up {
                    actions.push(Action::Up);
                }
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::F5) || i.consume_key(egui::Modifiers::CTRL, Key::R)) {
                    actions.push(Action::Rescan);
                }
            }
            Screen::Scanning => {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                    && let Some(job) = &self.job
                {
                    job.progress.cancel.store(true, Relaxed);
                }
            }
            Screen::Places => {}
        }
    }

    // ---- Places -----------------------------------------------------------

    fn places_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let c = self.colors;
        let full = ui.max_rect();
        let width = (full.width() - 48.0).min(600.0);
        let column = Rect::from_min_size(pos2(full.center().x - width / 2.0, full.top() + 48.0), vec2(width, full.height() - 64.0));
        ui.scope_builder(UiBuilder::new().max_rect(column), |ui| {
            ui.label(egui::RichText::new("Disk usage").font(bold(pt(15.0))).color(c.text));
            ui.label(egui::RichText::new("Choose what to scan").color(c.muted));
            ui.add_space(12.0);
            for place in &self.places {
                let (rect, response) = ui.allocate_exact_size(vec2(width, 72.0), Sense::click());
                let hovered = response.hovered();
                ui.painter().rect(rect, 10.0, if hovered { c.hover_strong } else { c.hover }, Stroke::NONE, StrokeKind::Inside);
                let glyph = if place.label == "Home" { "󰋜" } else { "󰋊" };
                ui.painter().text(pos2(rect.left() + 28.0, rect.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(pt(18.0)), c.accent);
                let x = rect.left() + 56.0;
                ui.painter().text(pos2(x, rect.top() + 18.0), Align2::LEFT_CENTER, &place.label, bold(pt(10.0)), c.text);
                ui.painter().text(pos2(x, rect.top() + 36.0), Align2::LEFT_CENTER, &place.detail, FontId::proportional(pt(7.5)), c.muted);
                let free = format!("{} free of {}", human(place.free), human(place.total));
                ui.painter().text(pos2(rect.right() - 16.0, rect.top() + 18.0), Align2::RIGHT_CENTER, free, FontId::proportional(pt(8.0)), c.muted);
                let bar = Rect::from_min_max(pos2(x, rect.bottom() - 18.0), pos2(rect.right() - 16.0, rect.bottom() - 12.0));
                let fraction = if place.total > 0 { place.used as f32 / place.total as f32 } else { 0.0 };
                ui.painter().rect_filled(bar, 3.0, c.bg_popup);
                let fill = if fraction > 0.9 { c.red } else { c.accent };
                ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * fraction, bar.height())), 3.0, fill);
                if response.clicked() {
                    actions.push(Action::Scan(place.path.clone()));
                }
                ui.add_space(2.0);
            }
            ui.add_space(12.0);
            ui.label(egui::RichText::new("Or a folder").color(c.muted));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.path_input)
                    .hint_text(if cfg!(windows) { "C:\\path\\to\\folder, then Enter" } else { "/path/to/folder, then Enter" })
                    .desired_width(width)
                    .margin(vec2(10.0, 8.0)),
            );
            if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let typed = self.path_input.trim();
                let path = match typed.strip_prefix('~') {
                    Some(rest) => sys::home().unwrap_or_default().join(rest.trim_start_matches(['/', '\\'])),
                    None => PathBuf::from(typed),
                };
                if path.is_dir() {
                    actions.push(Action::Scan(path.canonicalize().unwrap_or(path)));
                } else {
                    self.message = Some((format!("Not a folder: {}", path.display()), true, Instant::now()));
                }
            }
            if let Some((text, error, _)) = &self.message {
                ui.label(egui::RichText::new(text).color(if *error { c.red } else { c.muted }));
            }
        });
    }

    // ---- Scanning ---------------------------------------------------------

    fn scanning_ui(&mut self, ui: &mut egui::Ui) {
        let c = self.colors;
        let Some(job) = &self.job else { return };
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(100));
        let full = ui.max_rect();
        let width = (full.width() - 64.0).min(520.0);
        let column = Rect::from_center_size(full.center(), vec2(width, 220.0));
        let files = job.progress.files.load(Relaxed);
        let bytes = job.progress.bytes.load(Relaxed);
        let current = job.progress.current.lock().unwrap().clone();
        let mut cancel = false;
        ui.scope_builder(UiBuilder::new().max_rect(column), |ui| {
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(36.0).color(c.accent));
                ui.add_space(8.0);
                ui.label(egui::RichText::new(format!("Scanning {}", job.path.display())).font(bold(pt(11.0))).color(c.text));
                ui.label(egui::RichText::new(format!("{} files · {}", count(files), human(bytes))).color(c.muted));
                if let Some(expected) = job.expected.filter(|e| *e > 0) {
                    let (bar, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
                    ui.painter().rect_filled(bar, 3.0, c.hover);
                    let fraction = (bytes as f32 / expected as f32).min(0.99);
                    ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * fraction, 6.0)), 3.0, c.accent);
                }
                let current = elide_start(&current.display().to_string(), 70);
                ui.label(egui::RichText::new(current).font(FontId::proportional(pt(7.5))).color(c.disabled));
                ui.add_space(8.0);
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel {
            job.progress.cancel.store(true, Relaxed);
        }
    }

    // ---- Browsing ---------------------------------------------------------

    fn browse_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let c = self.colors;
        let Some(tree) = self.tree.as_ref() else { return };
        let ctx = ui.ctx().clone();
        let full = ui.max_rect();
        let top = Rect::from_min_size(full.min, vec2(full.width(), TOP));
        let status = Rect::from_min_max(pos2(full.left(), full.bottom() - STATUS), full.max);
        let body = Rect::from_min_max(pos2(full.left(), top.bottom()), pos2(full.right(), status.top()));
        let list_width = (body.width() * 0.4).clamp(300.0, 480.0);
        let list = Rect::from_min_max(pos2(body.right() - list_width, body.top()), body.max).shrink2(vec2(12.0, 4.0));
        let chart = Rect::from_min_max(body.min, pos2(list.left() - 8.0, body.bottom())).shrink(16.0);
        let painter = ui.painter().clone();

        // Top: places, up, where we are, scan again.
        painter.line_segment([pos2(full.left(), top.bottom()), pos2(full.right(), top.bottom())], Stroke::new(1.0, c.border));
        let mut x = top.left() + 10.0;
        if icon_button(ui, &c, pos2(x, top.center().y), "󰋜", "Places").clicked() {
            actions.push(Action::Places);
        }
        x += 38.0;
        let parent = tree.node(self.view).parent;
        let up = icon_button(ui, &c, pos2(x, top.center().y), "󰁝", "Up (Backspace)");
        if up.clicked() && parent != tree::NONE {
            actions.push(Action::Up);
        }
        x += 44.0;
        // The path stops before the scan-again button and the update one.
        let update_width = self.update_width(&painter);
        let crumbs_end = top.right() - 80.0 - if update_width > 0.0 { update_width + 12.0 } else { 0.0 };
        let rescan = icon_button(ui, &c, pos2(top.right() - 26.0, top.center().y), "󰑐", "Scan this folder again (F5)");
        if rescan.clicked() {
            actions.push(Action::Rescan);
        }
        // The path: the scan root, then each folder down to this one. When it
        // does not fit, folders after the root become "…", from the top
        // down, so this folder (the last, in bold) is always seen.
        let crumb_font = |last: bool| if last { bold(pt(9.5)) } else { FontId::proportional(pt(9.0)) };
        let crumb_name = |id: Id| if id == Tree::ROOT { tree.path(id).display().to_string() } else { tree.name(id).into_owned() };
        let measure = |text: &str, font: FontId| one_line(&painter, text, font, c.text, f32::INFINITY).size().x;
        let separator = measure("›", FontId::proportional(pt(10.0))) + 6.0;
        let ellipsis = measure("…", FontId::proportional(pt(9.0))) + 6.0;
        let mut shown: Vec<(Option<Id>, f32)> =
            tree.ancestry(self.view).into_iter().map(|id| (Some(id), measure(&crumb_name(id), crumb_font(id == self.view)) + 10.0)).collect();
        let total = |shown: &[(Option<Id>, f32)]| shown.iter().map(|s| s.1).sum::<f32>() + separator * shown.len().saturating_sub(1) as f32;
        while total(&shown) > crumbs_end - x && shown.len() > 2 {
            if shown[1].0.is_some() {
                shown.insert(1, (None, ellipsis));
            }
            if shown.len() <= 3 {
                break;
            }
            shown.remove(2);
        }
        // What this folder needs, kept free while drawing the ones before it.
        let last_width = shown.last().map_or(0.0, |s| s.1.min(220.0));
        let crumb_count = shown.len();
        for (i, (crumb, _)) in shown.into_iter().enumerate() {
            if i > 0 {
                let r = painter.text(pos2(x, top.center().y), Align2::LEFT_CENTER, "›", FontId::proportional(pt(10.0)), c.disabled);
                x = r.right() + 6.0;
            }
            let Some(id) = crumb else {
                let r = painter.text(pos2(x, top.center().y), Align2::LEFT_CENTER, "…", FontId::proportional(pt(9.0)), c.muted);
                x = r.right() + 6.0;
                continue;
            };
            let last = i + 1 == crumb_count;
            let room = if last { crumbs_end - x } else { crumbs_end - x - separator - last_width - 10.0 };
            let galley = one_line(&painter, &crumb_name(id), crumb_font(last), if last { c.text } else { c.muted }, room.max(40.0));
            let rect = Rect::from_min_size(pos2(x - 4.0, top.center().y - 13.0), vec2(galley.size().x + 8.0, 26.0));
            let response = ui.interact(rect, ui.scope_id().with(("crumb", id)), Sense::click());
            if response.hovered() && !last {
                painter.rect_filled(rect, 6.0, c.hover);
            }
            painter.galley(pos2(x, top.center().y - galley.size().y / 2.0), galley, c.text);
            if response.clicked() && !last {
                actions.push(Action::Enter(id));
            }
            x = rect.right() + 6.0;
        }

        // Rings.
        let ring = Ring::layout(tree, self.view, chart);
        let response = ui.interact(ring.rect(), ui.scope_id().with("ring"), Sense::click());
        let hit = response.hover_pos().and_then(|p| ring.hit(p));
        let hovered = match hit {
            Some(Hit::Segment(i)) => Some(ring.segments[i].id),
            _ => None,
        };
        ring.paint(&painter, hovered.or(self.list_hover), c.bg_popup, c.text);
        let center_hot = matches!(hit, Some(Hit::Center));
        painter.circle_filled(ring.center, ring.hole, if center_hot && parent != tree::NONE { c.hover_strong } else { c.hover });
        let view_node = tree.node(self.view);
        let title = if self.view == Tree::ROOT { tree.path(self.view).display().to_string() } else { tree.name(self.view).into_owned() };
        let title = one_line(&painter, &title, bold(pt(9.0)), c.text, ring.hole * 1.7);
        painter.galley(ring.center - vec2(title.size().x / 2.0, title.size().y + 1.0), title, c.text);
        painter.text(ring.center + vec2(0.0, 2.0), Align2::CENTER_TOP, human(view_node.size), FontId::proportional(pt(9.0)), c.muted);
        if center_hot && parent != tree::NONE {
            painter.text(ring.center + vec2(0.0, ring.hole * 0.55), Align2::CENTER_CENTER, "󰁝", FontId::proportional(pt(10.0)), c.accent);
        }
        if response.clicked() {
            match hit {
                Some(Hit::Center) if parent != tree::NONE => actions.push(Action::Up),
                Some(Hit::Segment(i)) => actions.push(Action::Enter(ring.segments[i].id)),
                _ => {}
            }
        }
        let mut menu_target = self.menu_target;
        if response.secondary_clicked() {
            menu_target = hovered;
        }
        response.context_menu(|ui| match menu_target {
            Some(id) if tree.is_live(id) => menu(ui, &c, tree, id, self.protected(tree, id), actions),
            _ => ui.close(),
        });
        if let (Some(id), Some(pointer)) = (hovered, response.hover_pos())
            && !response.context_menu_opened()
        {
            tooltip(&ctx, &c, tree, id, view_node.size, pointer);
        }

        // List of what the folder holds.
        let colors: HashMap<Id, Color32> = ring.segments.iter().filter(|s| s.depth == 0).map(|s| (s.id, s.color)).collect();
        let kids = tree.children(self.view);
        let total = view_node.size.max(1);
        let mut list_hover = None;
        ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
            let header = format!("{} items · {} files", count(kids.len() as u64), count(view_node.files as u64));
            ui.label(egui::RichText::new(header).font(FontId::proportional(pt(7.5))).color(c.muted));
            ui.add_space(2.0);
            ui.spacing_mut().item_spacing.y = 2.0;
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, kids.len(), |ui, range| {
                for i in range {
                    let id = kids[i];
                    let node = tree.node(id);
                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                    let hot = response.hovered() || hovered == Some(id) || response.context_menu_opened();
                    if response.hovered() {
                        list_hover = Some(id);
                    }
                    let p = ui.painter();
                    let color = colors.get(&id).copied().unwrap_or(c.disabled);
                    p.rect_filled(rect, 6.0, if hot { c.hover_strong } else { c.hover.gamma_multiply(0.5) });
                    let fraction = node.size as f32 / total as f32;
                    // Its share, as a thin bar along the bottom.
                    let track = Rect::from_min_max(pos2(rect.left() + 40.0, rect.bottom() - 5.0), pos2(rect.right() - 10.0, rect.bottom() - 3.0));
                    p.rect_filled(Rect::from_min_size(track.min, vec2((track.width() * fraction).max(2.0), track.height())), 1.0, color);
                    p.rect_filled(Rect::from_min_size(rect.min + vec2(6.0, 8.0), vec2(4.0, ROW - 16.0)), 2.0, color);
                    let glyph = match (node.kind, node.denied) {
                        (Kind::Dir, true) => "󰉐",
                        (Kind::Dir, false) => "󰉋",
                        _ => "󰈔",
                    };
                    let glyph_color = if node.kind == Kind::Dir { c.accent } else { c.muted };
                    p.text(pos2(rect.left() + 26.0, rect.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(pt(10.0)), glyph_color);
                    let size = p.text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, human(node.size), FontId::proportional(pt(8.5)), c.text);
                    let pct = p.text(
                        pos2(size.left() - 10.0, rect.center().y),
                        Align2::RIGHT_CENTER,
                        format!("{:.1}%", 100.0 * fraction),
                        FontId::proportional(pt(7.5)),
                        c.disabled,
                    );
                    let name = tree.name(id);
                    let name = one_line(p, &name, FontId::proportional(pt(9.0)), c.text, pct.left() - rect.left() - 52.0);
                    p.galley(pos2(rect.left() + 40.0, rect.center().y - name.size().y / 2.0 - 1.0), name, c.text);
                    if busy_with(&self.busy, id) {
                        p.text(pos2(rect.left() + 26.0, rect.center().y), Align2::CENTER_CENTER, "󰔟", FontId::proportional(pt(10.0)), c.red);
                    }
                    if response.clicked() && node.kind == Kind::Dir {
                        actions.push(Action::Enter(id));
                    }
                    let why = self.protected(tree, id);
                    response.context_menu(|ui| menu(ui, &c, tree, id, why, actions));
                }
            });
            if kids.is_empty() {
                ui.label(egui::RichText::new(if view_node.denied { "Could not read this folder" } else { "Empty folder" }).color(c.disabled));
            }
        });

        // Status line.
        painter.line_segment([pos2(full.left(), status.top()), pos2(full.right(), status.top())], Stroke::new(1.0, c.border));
        let root = tree.node(Tree::ROOT);
        let mut text = format!("{} · {} files · scanned in {:.1} s", human(root.size), count(root.files as u64), self.scan_time.as_secs_f32());
        if self.denied > 0 {
            text += &format!(" · {} folders unreadable", count(self.denied as u64));
        }
        if !self.busy.is_empty() {
            text += if self.busy.iter().any(|b| b.1 == Op::Delete) { " · deleting…" } else { " · moving to the trash…" };
        }
        painter.text(pos2(status.left() + 12.0, status.center().y), Align2::LEFT_CENTER, text, FontId::proportional(pt(7.5)), c.muted);
        if let Some((message, error, since)) = &self.message
            && since.elapsed() < Duration::from_secs(8)
        {
            let galley = one_line(&painter, message, FontId::proportional(pt(7.5)), if *error { c.red } else { c.pink }, status.width() * 0.55);
            painter.galley(pos2(status.right() - 12.0 - galley.size().x, status.center().y - galley.size().y / 2.0), galley, c.text);
        }
        if self.message.as_ref().is_some_and(|m| m.2.elapsed() >= Duration::from_secs(8)) {
            self.message = None;
        }
        self.menu_target = menu_target;
        if list_hover != self.list_hover {
            self.list_hover = list_hover;
            ctx.request_repaint();
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some((id, op)) = self.confirm else { return };
        let c = self.colors;
        let Some(tree) = self.tree.as_ref().filter(|t| t.is_live(id)) else {
            self.confirm = None;
            return;
        };
        let node = *tree.node(id);
        let path = tree.path(id);
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(440.0);
            let title = match op {
                Op::Trash => "Move to the trash?",
                Op::Delete => "Delete permanently?",
            };
            ui.label(egui::RichText::new(title).font(bold(pt(11.0))).color(c.text));
            ui.add_space(4.0);
            ui.label(egui::RichText::new(path.display().to_string()).color(c.text));
            let what = if node.kind == Kind::Dir {
                format!("{} · {} files", human(node.size), count(node.files as u64))
            } else {
                human(node.size)
            };
            ui.label(egui::RichText::new(what).color(c.muted));
            if op == Op::Delete {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("This cannot be undone.").color(c.red));
            }
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, fill, text) = match op {
                    Op::Trash => ("Move to trash", c.accent_fill, c.on_accent),
                    Op::Delete => ("Delete", c.red, c.on_accent),
                };
                if ui.add(egui::Button::new(egui::RichText::new(label).color(text)).fill(fill)).clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if answer == Some(true) {
            self.confirm = None;
            self.remove(id, op);
        } else if answer == Some(false) || modal.should_close() {
            self.confirm = None;
        }
    }
}

fn busy_with(busy: &[(Id, Op)], id: Id) -> bool {
    busy.iter().any(|(b, _)| *b == id)
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(theme::BOLD.into()))
}

fn one_line(painter: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, color));
    job.wrap = TextWrapping { max_width: width.max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    painter.layout_job(job)
}

fn elide_start(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    format!("…{}", chars[chars.len() - max + 1..].iter().collect::<String>())
}

fn icon_button(ui: &mut egui::Ui, c: &theme::Colors, center: egui::Pos2, glyph: &str, hint: &str) -> egui::Response {
    let rect = Rect::from_center_size(center, vec2(32.0, 32.0));
    let response = ui.interact(rect, ui.scope_id().with(("button", glyph)), Sense::click()).on_hover_text(hint);
    if response.hovered() {
        ui.painter().rect_filled(rect, 8.0, c.hover_strong);
    }
    ui.painter().text(center, Align2::CENTER_CENTER, glyph, FontId::proportional(pt(12.0)), c.text);
    response
}

fn menu(ui: &mut egui::Ui, c: &theme::Colors, tree: &Tree, id: Id, protected: Option<&str>, actions: &mut Vec<Action>) {
    ui.set_min_width(220.0);
    let name = tree.name(id);
    ui.label(egui::RichText::new(elide_start(&name, 40)).font(bold(pt(8.5))).color(c.muted));
    ui.separator();
    if ui.button(format!("󰉋  Open in {}", sys::FILE_MANAGER)).clicked() {
        actions.push(Action::Open(id));
        ui.close();
    }
    if ui.button("󰆏  Copy path").clicked() {
        actions.push(Action::Copy(id));
        ui.close();
    }
    ui.separator();
    let enabled = protected.is_none();
    let trash = ui.add_enabled(enabled, egui::Button::new("󰩺  Move to trash…"));
    let delete = ui.add_enabled(enabled, egui::Button::new(egui::RichText::new("󰆴  Delete permanently…").color(if enabled { c.red } else { c.disabled })));
    if let Some(why) = protected {
        ui.label(egui::RichText::new(why).font(FontId::proportional(pt(7.5))).color(c.disabled));
    }
    if trash.clicked() {
        actions.push(Action::Ask(id, Op::Trash));
        ui.close();
    }
    if delete.clicked() {
        actions.push(Action::Ask(id, Op::Delete));
        ui.close();
    }
}

fn tooltip(ctx: &egui::Context, c: &theme::Colors, tree: &Tree, id: Id, total: u64, pointer: egui::Pos2) {
    let node = tree.node(id);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("ring-tip")));
    let name = one_line(&painter, &tree.name(id), bold(pt(9.0)), c.text, 360.0);
    let mut detail = format!("{} · {:.1}%", human(node.size), 100.0 * node.size as f64 / total.max(1) as f64);
    if node.kind == Kind::Dir {
        detail += &format!(" · {} files", count(node.files as u64));
    }
    let detail = one_line(&painter, &detail, FontId::proportional(pt(8.0)), c.muted, 360.0);
    let size = vec2(name.size().x.max(detail.size().x) + 20.0, name.size().y + detail.size().y + 16.0);
    let screen = ctx.content_rect();
    let mut at = pointer + vec2(16.0, 16.0);
    at.x = at.x.min(screen.right() - size.x - 4.0);
    at.y = at.y.min(screen.bottom() - size.y - 4.0);
    let rect = Rect::from_min_size(at, size);
    painter.rect(rect, 8.0, c.bg_popup, Stroke::new(1.0, c.border), StrokeKind::Inside);
    let name_h = name.size().y;
    painter.galley(rect.min + vec2(10.0, 8.0), name, c.text);
    painter.galley(rect.min + vec2(10.0, 8.0 + name_h), detail, c.muted);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_counts_read_well() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KiB");
        assert_eq!(human(215 * (1 << 30)), "215 GiB");
        assert_eq!(human(3 * (1 << 30) + (1 << 29)), "3.5 GiB");
        assert_eq!(count(1737672), "1,737,672");
        assert_eq!(count(999), "999");
        assert_eq!(elide_start("abcdef", 4), "…def");
    }

    #[cfg(unix)]
    fn wait_for_ops(app: &mut App) {
        for _ in 0..200 {
            if app.busy.is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            app.finish_ops();
        }
        panic!("operation did not finish");
    }

    #[cfg(unix)]
    #[test]
    fn deleting_removes_it_and_updates_sizes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/deep")).unwrap();
        std::fs::write(dir.path().join("a/deep/x.bin"), vec![1u8; 100_000]).unwrap();
        std::fs::write(dir.path().join("keep.bin"), vec![1u8; 50_000]).unwrap();
        let tree = Tree::new(tree::scan(dir.path(), &HashSet::new(), &Progress::default()));
        let mut app = App::with_tree(tree, Some(&dir.path().join("a/deep")));
        let tree = app.tree.as_ref().unwrap();
        let deep = app.view;
        let a = tree.node(deep).parent;
        assert_eq!(tree.name(deep), "deep");
        // The folder being viewed, and the scanned one, are not removable.
        assert!(app.protected(tree, deep).is_some());
        assert!(app.protected(tree, Tree::ROOT).is_some());
        assert!(app.protected(tree, a).is_none());
        let before = tree.node(Tree::ROOT).size;
        let a_size = tree.node(a).size;

        app.view = Tree::ROOT;
        app.remove(a, Op::Delete);
        wait_for_ops(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(!dir.path().join("a").exists());
        assert!(!tree.is_live(a));
        assert_eq!(tree.node(Tree::ROOT).size, before - a_size);
        assert_eq!(tree.node(Tree::ROOT).files, 1);
        assert!(app.message.as_ref().is_some_and(|m| !m.1 && m.0.starts_with("Deleted: a")));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_delete_is_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("locked/inner")).unwrap();
        std::fs::write(dir.path().join("locked/inner/f"), b"x").unwrap();
        let tree = Tree::new(tree::scan(dir.path(), &HashSet::new(), &Progress::default()));
        let mut app = App::with_tree(tree, None);
        let tree = app.tree.as_ref().unwrap();
        let locked = tree.children(Tree::ROOT)[0];
        let inner = dir.path().join("locked/inner");
        std::fs::set_permissions(&inner, std::os::unix::fs::PermissionsExt::from_mode(0o500)).unwrap();
        app.remove(locked, Op::Delete);
        wait_for_ops(&mut app);
        std::fs::set_permissions(&inner, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(app.tree.as_ref().unwrap().is_live(locked));
        assert!(app.message.as_ref().is_some_and(|m| m.1 && m.0.contains("F5")), "{:?}", app.message);
    }
}
