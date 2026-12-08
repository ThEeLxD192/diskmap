//! The window: pick a place, then browse it as rings and a list, while it
//! is scanned and after. The list has tabs: what the folder holds, the
//! largest files under it, its file types, and what changed since the last
//! scan of the same place. Right click (on an arc or a row) opens the menu:
//! open in the file manager (Dolphin, Explorer), copy the path, move to the
//! trash, delete. Ctrl+click and Shift+click select several rows, to trash
//! or delete together. Removing asks first and runs in the background; the
//! sizes update without a new scan.
//!
//! Keys: Backspace / Alt+← / Esc go up a folder (Esc first clears the
//! selection), Ctrl+A selects every row, F5 / Ctrl+R scan the current
//! folder again, Ctrl+Q / Ctrl+W close.

use crate::history;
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
use crate::views;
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
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use std::time::Instant;

const TOP: f32 = 52.0;
const STATUS: f32 = 30.0;
const ROW: f32 = 30.0;
/// Files shown in the "Largest files" tab.
const LARGEST: usize = 500;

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

/// "1 file", "2,048 files".
pub fn counted(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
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
    /// A new tree, browsable while it is read.
    live: Option<Arc<Mutex<Option<tree::Live>>>>,
    /// Left for the places screen: throw the result away.
    discard: bool,
    /// The last summary of this place, for "Changes" once it is done.
    previous: Option<history::Summary>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Contents,
    Largest,
    Types,
    Changes,
}

/// A row clicked: its index in the list, id, modifiers, double click.
type Click = (usize, Id, egui::Modifiers, bool);

/// The figures of the current tab, for the tree as it was then.
struct Cache {
    key: Option<(Tab, Id, Option<Option<String>>)>,
    generation: u64,
    at: Instant,
    largest: Vec<Id>,
    types: Vec<views::TypeRow>,
    changes: Vec<views::Change>,
}

/// Several items being removed: one message when all are done.
struct Batch {
    op: Op,
    left: usize,
    done: usize,
    bytes: u64,
    failed: Vec<String>,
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
    Ask(Vec<Id>, Op),
    Tab(Tab),
    /// Largest files of one type (`Some(None)`: no extension), or all.
    Filter(Option<Option<String>>),
    /// Go to the folder of `id`, select it there.
    Reveal(Id),
    Select(Vec<Id>),
    /// Stop the scan running, keep what is read.
    Stop,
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
    confirm: Option<(Vec<Id>, Op)>,
    tab: Tab,
    /// The "Largest files" tab shows only this type.
    type_filter: Option<Option<String>>,
    selected: Vec<Id>,
    /// Where Shift+click selects from (a row index).
    anchor: Option<usize>,
    /// The rows of the current tab, as last drawn.
    rows: Vec<Id>,
    /// Scroll the list there next frame (to show a row).
    scroll_to: Option<f32>,
    /// The summary of this place's scan before this one.
    previous: Option<history::Summary>,
    /// Goes up whenever the tree changes.
    generation: u64,
    cache: Cache,
    batch: Option<Batch>,
    busy: Vec<(Id, Op)>,
    /// What is being removed and the folders holding it (to show them busy).
    busy_within: HashSet<Id>,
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
            tab: Tab::Contents,
            type_filter: None,
            selected: Vec::new(),
            anchor: None,
            rows: Vec::new(),
            scroll_to: None,
            previous: None,
            generation: 0,
            cache: Cache { key: None, generation: 0, at: Instant::now(), largest: Vec::new(), types: Vec::new(), changes: Vec::new() },
            batch: None,
            busy: Vec::new(),
            busy_within: HashSet::new(),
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

    #[cfg(unix)]
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// Already scanned (for `--snapshot` and the tests, which are Linux-only).
    #[cfg(unix)]
    pub fn with_tree(tree: Tree, view: Option<&std::path::Path>) -> Self {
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

    /// Asks GitHub for a newer release now and again every
    /// `update::RECHECK` while the app is open, in the background, so a
    /// release published after the start shows too. Offline or no release:
    /// nothing shows.
    pub fn check_for_updates(&self) {
        let (state, wake) = (self.update.clone(), self.wake.clone());
        std::thread::spawn(move || {
            loop {
                Self::check_once(&state, &wake);
                std::thread::sleep(update::RECHECK);
            }
        });
    }

    /// One check, unless an update is already downloading, installed or
    /// failed (the button waits for a click then). A newer release replaces
    /// one already offered.
    fn check_once(state: &Mutex<update::State>, wake: &Wake) {
        if !matches!(*state.lock().unwrap(), update::State::Idle | update::State::Available(_)) {
            return;
        }
        match update::check() {
            Ok(Some(release)) => {
                let mut current = state.lock().unwrap();
                let changed = match &*current {
                    update::State::Idle => true,
                    update::State::Available(offered) => offered.version != release.version,
                    _ => false,
                };
                if changed {
                    *current = update::State::Available(release);
                    drop(current);
                    wake();
                }
            }
            Ok(None) => {}
            Err(e) => {
                if !e.is_empty() {
                    log::info!("update check: {e}");
                }
            }
        }
    }

    /// Shows the update button as after a download (for `--snapshot`).
    #[cfg(unix)]
    pub fn preview_update(&self, version: String) {
        *self.update.lock().unwrap() = update::State::Installed(version);
    }

    /// For snapshots: open `tab` ("contents", "largest", "types",
    /// "changes"), largest files of type `filter`, the first `select` rows
    /// selected, `previous` as the last scan, and with `live`, as if the
    /// root's first two folders were still being read; with `removing`,
    /// as if that many rows (from the second) were being deleted, the
    /// first of a batch done. Nothing is removed.
    #[cfg(unix)]
    pub fn preview(&mut self, tab: &str, filter: Option<String>, select: usize, previous: Option<history::Summary>, live: bool, removing: usize) {
        self.tab = match tab {
            "largest" => Tab::Largest,
            "types" => Tab::Types,
            "changes" => Tab::Changes,
            _ => Tab::Contents,
        };
        if let Some(filter) = filter {
            self.tab = Tab::Largest;
            self.type_filter = Some(Some(filter).filter(|f| !f.is_empty()));
        }
        self.previous = previous;
        let Some(tree) = self.tree.as_ref() else { return };
        let rows = match self.tab {
            Tab::Largest => views::largest_files(tree, self.view, self.type_filter.as_ref(), LARGEST),
            _ => tree.children(self.view).to_vec(),
        };
        self.selected = rows.iter().copied().take(select).collect();
        self.busy = rows.iter().skip(1).take(removing).map(|id| (*id, Op::Delete)).collect();
        if removing > 1 {
            self.batch = Some(Batch { op: Op::Delete, left: removing, done: 1, bytes: 0, failed: Vec::new() });
        }
        if live {
            let tree = self.tree.take().unwrap();
            let path = tree.path(Tree::ROOT);
            let progress = Arc::new(Progress::default());
            progress.files.store(tree.node(Tree::ROOT).files as u64 * 2 / 3, Relaxed);
            progress.bytes.store(tree.node(Tree::ROOT).size * 2 / 3, Relaxed);
            let shared = Arc::new(Mutex::new(Some(tree::Live::preview(tree, 2))));
            let expected = Some(progress.bytes.load(Relaxed) * 3 / 2);
            self.job = Some(Job { path, progress, result: Arc::new(Mutex::new(None)), started: Instant::now(), expected, replace: None, live: Some(shared), discard: false, previous: None });
        }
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
                // Retry now; the periodic check keeps running on its own.
                *self.update.lock().unwrap() = update::State::Idle;
                let (state, wake) = (self.update.clone(), self.wake.clone());
                std::thread::spawn(move || Self::check_once(&state, &wake));
            }
            _ => {}
        }
    }

    /// A new scan of `path`, browsable while it runs; or, with `replace`,
    /// a scan of that folder of the tree again (with a progress screen).
    fn start_scan(&mut self, path: PathBuf, replace: Option<Id>) {
        let progress = Arc::new(Progress::default());
        let result = Arc::new(Mutex::new(None));
        let skip = sys::skip_under(&path);
        let fresh = replace.is_none();
        let live = fresh.then(|| Arc::new(Mutex::new(None)));
        let (p, r, w, root, l) = (progress.clone(), result.clone(), self.wake.clone(), path.clone(), live.clone());
        let spawned = std::thread::Builder::new().name("scan".into()).stack_size(64 << 20).spawn(move || match l {
            Some(live) => tree::scan_live(&root, &skip, &p, &live, &*w, |tree| *r.lock().unwrap() = Some(Scanned::Fresh(tree))),
            None => {
                let raw = tree::scan(&root, &skip, &p);
                *r.lock().unwrap() = Some(Scanned::Sub(raw));
                w();
            }
        });
        if let Err(e) = spawned {
            self.say(format!("Could not scan: {e}"), true);
            return;
        }
        let previous = if fresh { history::load(&path) } else { None };
        self.job = Some(Job { expected: sys::expected_bytes(&path), path, progress, result, started: Instant::now(), replace, live, discard: false, previous });
        if fresh {
            self.tree = None;
            self.view = Tree::ROOT;
            self.previous = None;
            self.tab = Tab::Contents;
            self.type_filter = None;
            self.selected.clear();
            self.generation += 1;
            self.screen = Screen::Browse;
        } else {
            self.screen = Screen::Scanning;
        }
    }

    fn scanning_live(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.live.is_some())
    }

    fn say(&mut self, text: String, error: bool) {
        self.message = Some((text, error, Instant::now()));
    }

    /// A finished scan goes in.
    fn finish_scan(&mut self) {
        let Some(job) = &self.job else { return };
        let Some(scanned) = job.result.lock().unwrap().take() else { return };
        let job = self.job.take().unwrap();
        if job.discard {
            return;
        }
        self.generation += 1;
        let cancelled = job.progress.cancel.load(Relaxed);
        if cancelled && job.live.is_none() {
            self.screen = if self.tree.is_some() { Screen::Browse } else { Screen::Places };
            return;
        }
        self.scan_time = job.started.elapsed();
        self.denied = job.progress.denied.load(Relaxed);
        match (scanned, job.replace) {
            (Scanned::Fresh(tree), _) => {
                // Same ids as while it was read: the view stays where it is.
                if cancelled {
                    self.say("Scan stopped: the sizes are incomplete".to_owned(), true);
                } else {
                    let summary = history::summarize(&tree);
                    let root = job.path.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = history::save(&root, &summary) {
                            log::warn!("could not keep the scan summary: {e}");
                        }
                    });
                    self.previous = job.previous;
                }
                if !tree.is_live(self.view) {
                    self.view = Tree::ROOT;
                }
                self.tree = Some(tree);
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
        if !done.is_empty() {
            self.generation += 1;
        }
        for d in done {
            self.busy.retain(|(id, _)| *id != d.id);
            let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(batch) = self.batch.as_mut() {
                batch.left = batch.left.saturating_sub(1);
                match &d.result {
                    Ok(()) => {
                        batch.done += 1;
                        batch.bytes += d.size;
                    }
                    Err(e) => batch.failed.push(format!("{name}: {e}")),
                }
            }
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
                    if self.batch.is_none() {
                        let verb = if d.op == Op::Trash { "Moved to the trash" } else { "Deleted" };
                        self.say(format!("{verb}: {name} ({})", human(d.size)), false);
                    }
                }
                Err(e) => {
                    if self.batch.is_none() {
                        let hint = if d.op == Op::Delete && d.path.exists() { " Some of it may be gone: F5 scans again." } else { "" };
                        self.say(format!("Could not {} {name}: {e}.{hint}", if d.op == Op::Trash { "trash" } else { "delete" }), true);
                    }
                }
            }
        }
        if let Some(batch) = self.batch.take_if(|b| b.left == 0) {
            let verb = if batch.op == Op::Trash { "Moved to the trash" } else { "Deleted" };
            match batch.failed.first() {
                None => self.say(format!("{verb}: {} items ({})", batch.done, human(batch.bytes)), false),
                Some(first) => self.say(format!("{verb}: {} of {} items. Could not remove {first}", batch.done, batch.done + batch.failed.len()), true),
            }
        }
    }

    /// Why it may not be trashed or deleted, if so.
    fn protected(&self, tree: &Tree, id: Id) -> Option<&'static str> {
        let path = tree.path(id);
        if self.scanning_live() {
            Some("Wait for the scan to finish")
        } else if id == Tree::ROOT || id == self.view {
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
            Action::Enter(id) => self.on_tree(|app, tree| {
                if tree.is_live(id) && tree.node(id).kind == Kind::Dir {
                    app.go(id);
                    if app.tab == Tab::Changes {
                        app.tab = Tab::Contents;
                    }
                }
            }),
            Action::Up => self.on_tree(|app, tree| {
                let parent = tree.node(app.view).parent;
                if parent != tree::NONE {
                    app.go(parent);
                }
            }),
            Action::Places => {
                if let Some(job) = self.job.as_mut().filter(|j| j.live.is_some()) {
                    job.progress.cancel.store(true, Relaxed);
                    job.discard = true;
                }
                self.places = sys::places();
                self.screen = Screen::Places;
            }
            Action::Rescan => {
                if self.scanning_live() {
                    return;
                }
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
            Action::Ask(ids, op) => self.confirm = Some((ids, op)),
            Action::Tab(tab) => {
                self.tab = tab;
                self.selected.clear();
                self.anchor = None;
            }
            Action::Filter(filter) => {
                self.type_filter = filter;
                self.tab = Tab::Largest;
                self.selected.clear();
                self.anchor = None;
            }
            Action::Reveal(id) => self.on_tree(|app, tree| {
                if !tree.is_live(id) {
                    return;
                }
                let parent = tree.node(id).parent;
                if parent != tree::NONE {
                    app.go(parent);
                    app.tab = Tab::Contents;
                    let index = tree.children(parent).iter().position(|k| *k == id).unwrap_or(0);
                    app.selected = vec![id];
                    app.anchor = Some(index);
                    // Its row a few rows from the top.
                    app.scroll_to = Some((index.saturating_sub(3)) as f32 * (ROW + 2.0));
                }
            }),
            Action::Select(ids) => {
                self.selected = ids;
                self.anchor = None;
            }
            Action::Stop => {
                if let Some(job) = &self.job {
                    job.progress.cancel.store(true, Relaxed);
                }
            }
        }
    }

    /// Runs `f` with the tree being browsed: the finished one, or the one
    /// being read.
    fn on_tree(&mut self, f: impl FnOnce(&mut App, &Tree)) {
        if let Some(tree) = self.tree.take() {
            f(self, &tree);
            self.tree = Some(tree);
        } else if let Some(shared) = self.job.as_ref().and_then(|j| j.live.clone())
            && let Some(live) = shared.lock().unwrap().as_ref()
        {
            f(self, &live.tree);
        }
    }

    /// Shows the folder `id` (the selection was in the one before).
    fn go(&mut self, id: Id) {
        if self.view != id {
            self.view = id;
            self.selected.clear();
            self.anchor = None;
        }
    }

    /// Trashes or deletes `ids` in the background (those not protected).
    fn remove(&mut self, ids: Vec<Id>, op: Op) {
        let Some(tree) = &self.tree else { return };
        let jobs: Vec<(Id, PathBuf, u64, bool)> = without_nested(tree, &ids)
            .into_iter()
            .filter(|id| self.protected(tree, *id).is_none())
            .map(|id| (id, tree.path(id), tree.node(id).size, tree.node(id).kind == Kind::Dir))
            .collect();
        if jobs.len() > 1 {
            self.batch = Some(Batch { op, left: jobs.len(), done: 0, bytes: 0, failed: Vec::new() });
        }
        self.selected.clear();
        for (id, path, size, dir) in jobs {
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
        if !self.busy.is_empty() {
            // The spinners turn.
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.message.is_some() {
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
                if !self.selected.is_empty() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
                    actions.push(Action::Select(Vec::new()));
                }
                let up = ctx.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, Key::Backspace)
                        || i.consume_key(egui::Modifiers::NONE, Key::Escape)
                        || i.consume_key(egui::Modifiers::ALT, Key::ArrowLeft)
                });
                if up {
                    actions.push(Action::Up);
                }
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::A)) {
                    actions.push(Action::Select(self.rows.clone()));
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
        let full = ui.max_rect();
        let width = (full.width() - 48.0).min(600.0);
        // The whole window scrolls (a small window, or many disks): the
        // wheel works anywhere and the bar is at its edge. The column is
        // centered in it.
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).id_salt("places").show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.add_space(((full.width() - width) / 2.0).floor());
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        self.places_list(ui, width, actions);
                    });
                });
            });
        });
    }

    fn places_list(&mut self, ui: &mut egui::Ui, width: f32, actions: &mut Vec<Action>) {
        let c = self.colors;
        let width = width.min(ui.available_width());
        {
            ui.add_space(48.0);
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
            ui.add_space(16.0);
        }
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
        // A scan still running: browse what is read so far.
        if let Some(shared) = self.job.as_ref().and_then(|j| j.live.clone()) {
            let mut guard = shared.lock().unwrap();
            if let Some(live) = guard.as_mut() {
                live.refresh();
                self.generation += 1;
                self.browse_tree(ui, actions, &live.tree, Some(live));
                return;
            }
            drop(guard);
            // Done just now, or the root not read yet.
            self.finish_scan();
            if self.tree.is_none() {
                self.starting_ui(ui);
                return;
            }
        }
        let Some(tree) = self.tree.take() else { return };
        self.browse_tree(ui, actions, &tree, None);
        self.tree = Some(tree);
    }

    /// Before the first folder list of a scan is there.
    fn starting_ui(&mut self, ui: &mut egui::Ui) {
        let c = self.colors;
        let Some(job) = &self.job else { return };
        ui.ctx().request_repaint_after(Duration::from_millis(50));
        let full = ui.max_rect();
        ui.painter().text(full.center(), Align2::CENTER_CENTER, format!("Reading {}…", job.path.display()), FontId::proportional(pt(10.0)), c.muted);
    }

    fn browse_tree(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>, tree: &Tree, live: Option<&tree::Live>) {
        let c = self.colors;
        let ctx = ui.ctx().clone();
        if !tree.is_live(self.view) {
            self.view = Tree::ROOT;
        }
        self.selected.retain(|id| tree.is_live(*id));
        self.busy_within = self.busy.iter().filter(|b| tree.is_live(b.0)).flat_map(|b| tree.ancestry(b.0)).collect();
        let time = ui.input(|i| i.time);
        let full = ui.max_rect();
        let top = Rect::from_min_size(full.min, vec2(full.width(), TOP));
        let status = Rect::from_min_max(pos2(full.left(), full.bottom() - STATUS), full.max);
        let body = Rect::from_min_max(pos2(full.left(), top.bottom()), pos2(full.right(), status.top()));
        let list_width = (body.width() * 0.4).clamp(360.0, 480.0);
        let list = Rect::from_min_max(pos2(body.right() - list_width, body.top()), body.max).shrink2(vec2(12.0, 4.0));
        let chart = Rect::from_min_max(body.min, pos2(list.left() - 8.0, body.bottom())).shrink(16.0);
        let painter = ui.painter().clone();

        self.top_bar(ui, &painter, top, tree, live.is_some(), actions);

        // Rings.
        let parent = tree.node(self.view).parent;
        let ring = Ring::layout(tree, self.view, chart);
        let response = ui.interact(ring.rect(), ui.scope_id().with("ring"), Sense::click());
        let hit = response.hover_pos().and_then(|p| ring.hit(p));
        let hovered = match hit {
            Some(Hit::Segment(i)) => Some(ring.segments[i].id),
            _ => None,
        };
        // What is being removed pulses, fading in and out.
        let fading: HashSet<Id> = if self.busy.is_empty() {
            HashSet::new()
        } else {
            ring.segments.iter().filter(|s| tree.ancestry(s.id).iter().any(|a| busy_with(&self.busy, *a))).map(|s| s.id).collect()
        };
        let fade = 0.45 + 0.25 * (time as f32 * 5.0).sin();
        ring.paint(&painter, hovered.or(self.list_hover), c.bg_popup, c.text, &fading, fade);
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
            Some(id) if tree.is_live(id) => self.menu(ui, tree, id, false, actions),
            _ => ui.close(),
        });
        if let (Some(id), Some(pointer)) = (hovered, response.hover_pos())
            && !response.context_menu_opened()
        {
            tooltip(&ctx, &c, tree, id, view_node.size, pointer);
        }

        // The list, under its tabs.
        let colors: HashMap<Id, Color32> = ring.segments.iter().filter(|s| s.depth == 0).map(|s| (s.id, s.color)).collect();
        let mut list_hover = None;
        let mut click = None;
        ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
            self.tabs_ui(ui, actions);
            ui.add_space(4.0);
            if !self.selected.is_empty() {
                self.selection_bar(ui, tree, live.is_some(), actions);
                ui.add_space(4.0);
            }
            ui.spacing_mut().item_spacing.y = 2.0;
            let rows = match self.tab {
                Tab::Contents => self.contents_ui(ui, tree, live, &colors, hovered, &mut list_hover, &mut click, actions),
                Tab::Largest => self.largest_ui(ui, tree, live.is_some(), hovered, &mut list_hover, &mut click, actions),
                Tab::Types => {
                    self.types_ui(ui, tree, live.is_some(), actions);
                    Vec::new()
                }
                Tab::Changes => self.changes_ui(ui, tree, live.is_some(), &mut list_hover, &mut click, actions),
            };
            self.rows = rows;
        });
        if let Some((index, id, modifiers, double)) = click {
            self.click_row(tree, index, id, modifiers, double, actions);
        }

        self.status_bar(&painter, full, status, tree, live);
        self.menu_target = menu_target;
        if list_hover != self.list_hover {
            self.list_hover = list_hover;
            ctx.request_repaint();
        }
        if live.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    /// Places, up, where we are, scan again.
    fn top_bar(&mut self, ui: &mut egui::Ui, painter: &egui::Painter, top: Rect, tree: &Tree, scanning: bool, actions: &mut Vec<Action>) {
        let c = self.colors;
        painter.line_segment([pos2(top.left(), top.bottom()), pos2(top.right(), top.bottom())], Stroke::new(1.0, c.border));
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
        let update_width = self.update_width(painter);
        let crumbs_end = top.right() - 80.0 - if update_width > 0.0 { update_width + 12.0 } else { 0.0 };
        if scanning {
            let stop = icon_button(ui, &c, pos2(top.right() - 26.0, top.center().y), "󰓛", "Stop scanning (keeps what is read)");
            if stop.clicked() {
                actions.push(Action::Stop);
            }
        } else {
            let rescan = icon_button(ui, &c, pos2(top.right() - 26.0, top.center().y), "󰑐", "Scan this folder again (F5)");
            if rescan.clicked() {
                actions.push(Action::Rescan);
            }
        }
        // The path: the scan root, then each folder down to this one. When it
        // does not fit, folders after the root become "…", from the top
        // down, so this folder (the last, in bold) is always seen.
        let crumb_font = |last: bool| if last { bold(pt(9.5)) } else { FontId::proportional(pt(9.0)) };
        let crumb_name = |id: Id| if id == Tree::ROOT { tree.path(id).display().to_string() } else { tree.name(id).into_owned() };
        let measure = |text: &str, font: FontId| one_line(painter, text, font, c.text, f32::INFINITY).size().x;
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
            let galley = one_line(painter, &crumb_name(id), crumb_font(last), if last { c.text } else { c.muted }, room.max(40.0));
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
    }

    fn tabs_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let c = self.colors;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // A narrow list (a small window): shorter names, so all fit.
            let largest = if ui.available_width() < 400.0 { "Largest" } else { "Largest files" };
            for (tab, label) in [(Tab::Contents, "Contents"), (Tab::Largest, largest), (Tab::Types, "Types"), (Tab::Changes, "Changes")] {
                let on = self.tab == tab;
                let text = egui::RichText::new(label).font(if on { bold(pt(8.5)) } else { FontId::proportional(pt(8.5)) }).color(if on { c.on_accent } else { c.muted });
                let button = egui::Button::new(text).fill(if on { c.accent_fill } else { Color32::TRANSPARENT }).corner_radius(12.0);
                if ui.add(button).clicked() && !on {
                    actions.push(Action::Tab(tab));
                }
            }
        });
    }

    /// "3 selected · 12 GiB", and what to do with them.
    fn selection_bar(&mut self, ui: &mut egui::Ui, tree: &Tree, scanning: bool, actions: &mut Vec<Action>) {
        let c = self.colors;
        let items = without_nested(tree, &self.selected);
        let bytes: u64 = items.iter().map(|id| tree.node(*id).size).sum();
        let blocked = self.why_not(tree, &items);
        // A narrow list: the buttons without their names.
        let compact = ui.available_width() < 360.0;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("󰅖").on_hover_text("Clear the selection (Esc)").clicked() {
                    actions.push(Action::Select(Vec::new()));
                }
                let enabled = blocked.is_none() && !scanning;
                let delete = ui.add_enabled(enabled, egui::Button::new(egui::RichText::new(if compact { "󰆴" } else { "󰆴  Delete" }).color(if enabled { c.red } else { c.disabled })));
                let trash = ui.add_enabled(enabled, egui::Button::new(if compact { "󰩺" } else { "󰩺  Trash" }));
                let (delete, trash) = if compact { (delete.on_hover_text("Delete permanently"), trash.on_hover_text("Move to the trash")) } else { (delete, trash) };
                let why = if scanning { Some("Wait for the scan to finish".to_owned()) } else { blocked.clone() };
                let (delete, trash) = match &why {
                    Some(why) => (delete.on_disabled_hover_text(why), trash.on_disabled_hover_text(why)),
                    None => (delete, trash),
                };
                if trash.clicked() {
                    actions.push(Action::Ask(items.clone(), Op::Trash));
                }
                if delete.clicked() {
                    actions.push(Action::Ask(items.clone(), Op::Delete));
                }
                // What is selected, in the room left of the buttons.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let text = format!("{} selected · {}", count(items.len() as u64), human(bytes));
                    let galley = one_line(ui.painter(), &text, bold(pt(8.5)), c.text, ui.available_width());
                    ui.label(galley);
                });
            });
        });
    }

    /// Draws one list row; its response.
    #[allow(clippy::too_many_arguments)]
    fn row(&self, ui: &mut egui::Ui, id: Option<Id>, glyph: (&str, Color32), name: &str, detail: Option<&str>, size: &str, note: (String, Color32), bar: Option<(f32, Color32)>, hot: bool) -> egui::Response {
        let c = self.colors;
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        let selected = id.is_some_and(|id| self.selected.contains(&id));
        let p = ui.painter();
        let fill = if selected {
            c.accent_fill.gamma_multiply(0.35)
        } else if hot || response.hovered() || response.context_menu_opened() {
            c.hover_strong
        } else {
            c.hover.gamma_multiply(0.5)
        };
        p.rect_filled(rect, 6.0, fill);
        if selected {
            p.rect_stroke(rect, 6.0, Stroke::new(1.0, c.accent_fill), StrokeKind::Inside);
        }
        // Being removed: a spinner for its icon, dimmed, "deleting…", and a
        // bar running along the bottom (in place of its share). A folder
        // holding something being removed gets the spinner only.
        let removing = id.and_then(|id| self.busy.iter().find(|b| b.0 == id).map(|b| b.1));
        if let Some((fraction, color)) = bar {
            // Its share, as a thin bar along the bottom, and a swatch.
            let track = Rect::from_min_max(pos2(rect.left() + 40.0, rect.bottom() - 5.0), pos2(rect.right() - 10.0, rect.bottom() - 3.0));
            if removing.is_none() {
                p.rect_filled(Rect::from_min_size(track.min, vec2((track.width() * fraction).max(2.0), track.height())), 1.0, color);
            }
            p.rect_filled(Rect::from_min_size(rect.min + vec2(6.0, 8.0), vec2(4.0, ROW - 16.0)), 2.0, color);
        }
        let time = ui.input(|i| i.time);
        let glyph_at = pos2(rect.left() + 26.0, rect.center().y);
        if id.is_some_and(|id| self.busy_within.contains(&id)) {
            spinner(p, glyph_at, 6.0, if removing.is_some() { c.red } else { c.muted }, time);
        } else {
            p.text(glyph_at, Align2::CENTER_CENTER, glyph.0, FontId::proportional(pt(10.0)), glyph.1);
        }
        let (text, note) = match removing {
            Some(op) => {
                let track = Rect::from_min_max(pos2(rect.left() + 40.0, rect.bottom() - 5.0), pos2(rect.right() - 10.0, rect.bottom() - 3.0));
                running_bar(p, track, if op == Op::Delete { c.red } else { c.accent }, time);
                (c.muted, (if op == Op::Delete { "deleting…" } else { "to the trash…" }.to_owned(), if op == Op::Delete { c.red } else { c.accent }))
            }
            None => (c.text, note),
        };
        let size = p.text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, size, FontId::proportional(pt(8.5)), text);
        let note = p.text(pos2(size.left() - 10.0, rect.center().y), Align2::RIGHT_CENTER, note.0, FontId::proportional(pt(7.5)), note.1);
        let room = note.left() - rect.left() - 52.0;
        let name = one_line(p, name, FontId::proportional(pt(9.0)), text, room);
        let name_width = name.size().x;
        p.galley(pos2(rect.left() + 40.0, rect.center().y - name.size().y / 2.0 - 1.0), name, c.text);
        if let Some(detail) = detail.filter(|_| room - name_width > 60.0) {
            let detail = one_line(p, detail, FontId::proportional(pt(7.5)), c.disabled, room - name_width - 10.0);
            p.galley(pos2(rect.left() + 50.0 + name_width, rect.center().y - detail.size().y / 2.0), detail, c.disabled);
        }
        response
    }

    #[allow(clippy::too_many_arguments)]
    fn contents_ui(
        &mut self,
        ui: &mut egui::Ui,
        tree: &Tree,
        live: Option<&tree::Live>,
        colors: &HashMap<Id, Color32>,
        hovered: Option<Id>,
        list_hover: &mut Option<Id>,
        click: &mut Option<Click>,
        actions: &mut Vec<Action>,
    ) -> Vec<Id> {
        let c = self.colors;
        let view_node = tree.node(self.view);
        let kids = tree.children(self.view).to_vec();
        let total = view_node.size.max(1);
        let reading = live.is_some_and(|l| l.is_pending(self.view));
        let mut header = format!("{} · {}", counted(kids.len() as u64, "item", "items"), counted(view_node.files as u64, "file", "files"));
        if reading {
            header += " · reading…";
        }
        ui.label(egui::RichText::new(header).font(FontId::proportional(pt(7.5))).color(c.muted));
        ui.add_space(2.0);
        if kids.is_empty() {
            let text = if reading {
                "Still being read…"
            } else if view_node.denied {
                "Could not read this folder"
            } else {
                "Empty folder"
            };
            ui.label(egui::RichText::new(text).color(c.disabled));
        }
        let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt(("contents", self.view));
        if let Some(offset) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(offset);
        }
        area.show_rows(ui, ROW, kids.len(), |ui, range| {
            for i in range {
                let id = kids[i];
                let node = tree.node(id);
                let pending = live.is_some_and(|l| l.is_pending(id));
                let color = colors.get(&id).copied().unwrap_or(c.disabled);
                let glyph = match (node.kind, node.denied, pending) {
                    (_, _, true) => ("󰔟", c.muted),
                    (Kind::Dir, true, _) => ("󰉐", c.accent),
                    (Kind::Dir, false, _) => ("󰉋", c.accent),
                    _ => ("󰈔", c.muted),
                };
                let fraction = node.size as f32 / total as f32;
                let note = match self.change_note(tree, id) {
                    Some(note) => note,
                    None => (format!("{:.1}%", 100.0 * fraction), c.disabled),
                };
                let detail = pending.then_some("reading…");
                let response = self.row(ui, Some(id), glyph, &tree.name(id), detail, &human(node.size), note, Some((fraction, color)), hovered == Some(id));
                if response.hovered() {
                    *list_hover = Some(id);
                }
                if response.clicked() || response.double_clicked() {
                    *click = Some((i, id, ui.input(|i| i.modifiers), response.double_clicked()));
                }
                response.context_menu(|ui| self.menu(ui, tree, id, false, actions));
            }
        });
        kids
    }

    /// "+1.2 GiB" or "new" since the last scan, for a folder that changed.
    fn change_note(&self, tree: &Tree, id: Id) -> Option<(String, Color32)> {
        let previous = self.previous.as_ref()?;
        if tree.node(id).kind != Kind::Dir {
            return None;
        }
        match views::delta(tree, previous, id) {
            Some(d) if d.unsigned_abs() >= views::NOTABLE => Some((signed(d), if d > 0 { self.colors.red } else { self.colors.blue })),
            Some(_) => None,
            None if tree.ancestry(id).len() - 1 <= history::DEPTH && tree.node(id).size >= views::NOTABLE => Some(("new".to_owned(), self.colors.red)),
            None => None,
        }
    }

    /// The tab's figures, worked out again when the tree or the folder
    /// changed (at most every second while a scan runs).
    fn refresh_cache(&mut self, tree: &Tree, scanning: bool) {
        let key = (self.tab, self.view, self.type_filter.clone());
        let fresh = self.cache.key.as_ref() == Some(&key)
            && (self.cache.generation == self.generation || (scanning && self.cache.at.elapsed() < Duration::from_secs(1)));
        if fresh {
            return;
        }
        match self.tab {
            Tab::Largest => self.cache.largest = views::largest_files(tree, self.view, self.type_filter.as_ref(), LARGEST),
            Tab::Types => self.cache.types = views::types(tree, self.view),
            Tab::Changes => self.cache.changes = self.previous.as_ref().map(|p| views::changes(tree, self.view, p)).unwrap_or_default(),
            Tab::Contents => {}
        }
        self.cache.key = Some(key);
        self.cache.generation = self.generation;
        self.cache.at = Instant::now();
    }

    #[allow(clippy::too_many_arguments)]
    fn largest_ui(
        &mut self,
        ui: &mut egui::Ui,
        tree: &Tree,
        scanning: bool,
        hovered: Option<Id>,
        list_hover: &mut Option<Id>,
        click: &mut Option<Click>,
        actions: &mut Vec<Action>,
    ) -> Vec<Id> {
        let c = self.colors;
        self.refresh_cache(tree, scanning);
        let files = self.cache.largest.clone();
        let total = tree.node(self.view).size.max(1);
        let base = views::key(tree, self.view);
        ui.horizontal(|ui| {
            let what = match &self.type_filter {
                Some(Some(ext)) => format!("Largest .{ext} files"),
                Some(None) => "Largest files without an extension".to_owned(),
                None => "Largest files".to_owned(),
            };
            ui.label(egui::RichText::new(what).font(FontId::proportional(pt(7.5))).color(c.muted));
            if self.type_filter.is_some() && ui.small_button("󰅖 all types").clicked() {
                actions.push(Action::Filter(None));
            }
        });
        ui.add_space(2.0);
        if files.is_empty() {
            ui.label(egui::RichText::new("No files here").color(c.disabled));
        }
        egui::ScrollArea::vertical().auto_shrink(false).id_salt(("largest", self.view, self.type_filter.clone())).show_rows(ui, ROW, files.len(), |ui, range| {
            for i in range {
                let id = files[i];
                let node = tree.node(id);
                let parent = views::key(tree, node.parent);
                let folder = parent.strip_prefix(&base).unwrap_or(&parent).trim_start_matches('/');
                let detail = if folder.is_empty() { String::new() } else { format!("in {folder}") };
                let fraction = node.size as f32 / total as f32;
                let glyph = ("󰈔", c.muted);
                let note = (format!("{:.1}%", 100.0 * fraction), c.disabled);
                let response = self.row(ui, Some(id), glyph, &tree.name(id), Some(&detail), &human(node.size), note, None, hovered == Some(id));
                if response.hovered() {
                    *list_hover = Some(id);
                }
                if response.clicked() || response.double_clicked() {
                    *click = Some((i, id, ui.input(|i| i.modifiers), response.double_clicked()));
                }
                response.context_menu(|ui| self.menu(ui, tree, id, true, actions));
            }
        });
        files
    }

    fn types_ui(&mut self, ui: &mut egui::Ui, tree: &Tree, scanning: bool, actions: &mut Vec<Action>) {
        let c = self.colors;
        self.refresh_cache(tree, scanning);
        let total: u64 = self.cache.types.iter().map(|t| t.bytes).sum::<u64>().max(1);
        let header = format!(
            "{} · {} · click one for its largest files",
            counted(self.cache.types.len() as u64, "type", "types"),
            counted(tree.node(self.view).files as u64, "file", "files")
        );
        ui.label(egui::RichText::new(header).font(FontId::proportional(pt(7.5))).color(c.muted));
        ui.add_space(2.0);
        let rows = self.cache.types.len();
        egui::ScrollArea::vertical().auto_shrink(false).id_salt(("types", self.view)).show_rows(ui, ROW, rows, |ui, range| {
            for i in range {
                let row = &self.cache.types[i];
                let fraction = row.bytes as f32 / total as f32;
                // Hue from the name: a type keeps its color from folder to folder.
                let hue = row.ext.as_deref().unwrap_or("").bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
                let color = crate::ring::color(hue as f32 / 360.0 * std::f32::consts::TAU, 0, false);
                let name = row.ext.as_ref().map_or("(no extension)".to_owned(), |e| format!(".{e}"));
                let detail = counted(row.files as u64, "file", "files");
                let note = (format!("{:.1}%", 100.0 * fraction), c.disabled);
                let response = self.row(ui, None, ("󰈔", c.muted), &name, Some(&detail), &human(row.bytes), note, Some((fraction, color)), false);
                if response.clicked() {
                    actions.push(Action::Filter(Some(row.ext.clone())));
                }
            }
        });
    }

    fn changes_ui(&mut self, ui: &mut egui::Ui, tree: &Tree, scanning: bool, list_hover: &mut Option<Id>, click: &mut Option<Click>, actions: &mut Vec<Action>) -> Vec<Id> {
        let c = self.colors;
        let Some(time) = self.previous.as_ref().map(|p| p.time) else {
            let text = if scanning {
                "Changes show once the scan is done."
            } else {
                "Nothing to compare yet: the next scan of this place will show what grew or shrank since this one."
            };
            ui.add(egui::Label::new(egui::RichText::new(text).color(c.disabled)).wrap());
            return Vec::new();
        };
        self.refresh_cache(tree, scanning);
        let changes = std::mem::take(&mut self.cache.changes);
        let header = match self.previous.as_ref().and_then(|p| views::delta(tree, p, self.view)) {
            Some(d) => format!("Since the scan {} · this folder {}", history::ago(time), signed(d)),
            None => format!("Since the scan {}", history::ago(time)),
        };
        ui.label(egui::RichText::new(header).font(FontId::proportional(pt(7.5))).color(c.muted));
        ui.add_space(2.0);
        let base = views::key(tree, self.view);
        let ids: Vec<Id> = changes.iter().filter_map(|ch| ch.id).collect();
        if changes.is_empty() {
            ui.label(egui::RichText::new("Nothing grew or shrank by 1 MiB or more").color(c.disabled));
        }
        egui::ScrollArea::vertical().auto_shrink(false).id_salt(("changes", self.view)).show_rows(ui, ROW, changes.len(), |ui, range| {
            for i in range {
                let change = &changes[i];
                let name = change.key.strip_prefix(&base).unwrap_or(&change.key).trim_start_matches('/');
                let delta = change.delta();
                let (glyph, detail) = match (change.before, change.after) {
                    (None, Some(_)) => (("󰉋", c.accent), "new".to_owned()),
                    (Some(before), None) => (("󰉒", c.disabled), format!("gone · was {}", human(before))),
                    (Some(before), Some(_)) => (("󰉋", c.accent), format!("was {}", human(before))),
                    (None, None) => (("󰉋", c.accent), String::new()),
                };
                let note = (signed(delta), if delta > 0 { c.red } else { c.blue });
                let size = change.after.map(human).unwrap_or_default();
                let response = self.row(ui, change.id, glyph, name, Some(&detail), &size, note, None, false);
                if let Some(id) = change.id {
                    if response.hovered() {
                        *list_hover = Some(id);
                    }
                    if response.clicked() || response.double_clicked() {
                        let index = ids.iter().position(|x| *x == id).unwrap_or(0);
                        *click = Some((index, id, ui.input(|i| i.modifiers), response.double_clicked()));
                    }
                    response.context_menu(|ui| self.menu(ui, tree, id, true, actions));
                }
            }
        });
        self.cache.changes = changes;
        ids
    }

    /// A click on a list row: Ctrl adds or takes it out of the selection,
    /// Shift selects from the last one clicked; a plain click opens a
    /// folder (Contents), goes to one (Changes) or selects a file; a double
    /// click on a file shows it in its folder.
    fn click_row(&mut self, tree: &Tree, index: usize, id: Id, modifiers: egui::Modifiers, double: bool, actions: &mut Vec<Action>) {
        let dir = tree.node(id).kind == Kind::Dir;
        if modifiers.command {
            if let Some(at) = self.selected.iter().position(|s| *s == id) {
                self.selected.remove(at);
            } else {
                self.selected.push(id);
            }
            self.anchor = Some(index);
        } else if modifiers.shift {
            let from = self.anchor.unwrap_or(index);
            let range = from.min(index)..=from.max(index);
            self.selected = self.rows.get(range).map(<[Id]>::to_vec).unwrap_or_default();
        } else if dir && self.tab != Tab::Largest {
            actions.push(Action::Enter(id));
        } else if double {
            actions.push(Action::Reveal(id));
        } else {
            self.selected = vec![id];
            self.anchor = Some(index);
        }
    }

    fn status_bar(&mut self, painter: &egui::Painter, full: Rect, status: Rect, tree: &Tree, live: Option<&tree::Live>) {
        let c = self.colors;
        painter.line_segment([pos2(full.left(), status.top()), pos2(full.right(), status.top())], Stroke::new(1.0, c.border));
        let root = tree.node(Tree::ROOT);
        let mut text = match (live, &self.job) {
            (Some(live), Some(job)) => {
                // How far, along the top of the status line.
                if let Some(expected) = job.expected.filter(|e| *e > 0) {
                    let fraction = (job.progress.bytes.load(Relaxed) as f32 / expected as f32).min(0.99);
                    painter.rect_filled(Rect::from_min_size(status.min, vec2(status.width() * fraction, 2.0)), 0.0, c.accent);
                }
                format!(
                    "Scanning… {} files · {} · {} of {} folders read",
                    count(job.progress.files.load(Relaxed)),
                    human(job.progress.bytes.load(Relaxed)),
                    count(live.done() as u64),
                    count(live.folders as u64)
                )
            }
            _ => format!("{} · {} · scanned in {:.1} s", human(root.size), counted(root.files as u64, "file", "files"), self.scan_time.as_secs_f32()),
        };
        if self.denied > 0 && live.is_none() {
            text += &format!(" · {} folders unreadable", count(self.denied as u64));
        }
        let mut left = status.left() + 12.0;
        if !self.busy.is_empty() {
            // Removing: a spinner and what, before the rest; a bar running
            // along the top of the status line.
            let delete = self.busy.iter().any(|b| b.1 == Op::Delete);
            let color = if delete { c.red } else { c.accent };
            let time = painter.ctx().input(|i| i.time);
            running_bar(painter, Rect::from_min_size(status.min, vec2(status.width(), 2.0)), color, time);
            spinner(painter, pos2(left + 6.0, status.center().y), 5.5, color, time);
            left += 20.0;
            let bytes: u64 = self.busy.iter().filter(|b| tree.is_live(b.0)).map(|b| tree.node(b.0).size).sum();
            let mut what = format!("{} {} · {}…", if delete { "Deleting" } else { "Moving to the trash" }, counted(self.busy.len() as u64, "item", "items"), human(bytes));
            if let Some(batch) = &self.batch {
                let total = batch.left + batch.done + batch.failed.len();
                what += &format!(" ({} of {total} done)", batch.done + batch.failed.len());
            }
            let r = painter.text(pos2(left, status.center().y), Align2::LEFT_CENTER, what, bold(pt(7.5)), color);
            left = r.right() + 12.0;
        }
        painter.text(pos2(left, status.center().y), Align2::LEFT_CENTER, text, FontId::proportional(pt(7.5)), c.muted);
        if let Some((message, error, since)) = &self.message
            && since.elapsed() < Duration::from_secs(8)
        {
            let galley = one_line(painter, message, FontId::proportional(pt(7.5)), if *error { c.red } else { c.pink }, status.width() * 0.55);
            painter.galley(pos2(status.right() - 12.0 - galley.size().x, status.center().y - galley.size().y / 2.0), galley, c.text);
        }
        if self.message.as_ref().is_some_and(|m| m.2.elapsed() >= Duration::from_secs(8)) {
            self.message = None;
        }
    }

    /// Why these may not be trashed or deleted, if so.
    fn why_not(&self, tree: &Tree, ids: &[Id]) -> Option<String> {
        ids.iter().find_map(|id| self.protected(tree, *id).map(|why| if ids.len() == 1 { why.to_owned() } else { format!("{}: {why}", tree.name(*id)) }))
    }

    /// The right-click menu of an arc or a row. On a row of a selection of
    /// several, it acts on all of them. `reveal`: offer "Show in folder".
    fn menu(&self, ui: &mut egui::Ui, tree: &Tree, id: Id, reveal: bool, actions: &mut Vec<Action>) {
        let c = self.colors;
        ui.set_min_width(220.0);
        let many = self.selected.len() > 1 && self.selected.contains(&id);
        let items = if many { without_nested(tree, &self.selected) } else { vec![id] };
        let title = if many { format!("{} selected · {}", items.len(), human(items.iter().map(|i| tree.node(*i).size).sum())) } else { elide_start(&tree.name(id), 40) };
        ui.label(egui::RichText::new(title).font(bold(pt(8.5))).color(c.muted));
        ui.separator();
        if !many {
            if ui.button(format!("󰉋  Open in {}", sys::FILE_MANAGER)).clicked() {
                actions.push(Action::Open(id));
                ui.close();
            }
            if reveal && ui.button("󰈞  Show in its folder").clicked() {
                actions.push(Action::Reveal(id));
                ui.close();
            }
            if ui.button("󰆏  Copy path").clicked() {
                actions.push(Action::Copy(id));
                ui.close();
            }
            ui.separator();
        }
        let protected = self.why_not(tree, &items);
        let enabled = protected.is_none();
        let trash = ui.add_enabled(enabled, egui::Button::new("󰩺  Move to trash…"));
        let delete = ui.add_enabled(enabled, egui::Button::new(egui::RichText::new("󰆴  Delete permanently…").color(if enabled { c.red } else { c.disabled })));
        if let Some(why) = protected {
            ui.label(egui::RichText::new(why).font(FontId::proportional(pt(7.5))).color(c.disabled));
        }
        if trash.clicked() {
            actions.push(Action::Ask(items.clone(), Op::Trash));
            ui.close();
        }
        if delete.clicked() {
            actions.push(Action::Ask(items, Op::Delete));
            ui.close();
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some((ids, op)) = self.confirm.clone() else { return };
        let c = self.colors;
        let Some(tree) = self.tree.as_ref() else {
            self.confirm = None;
            return;
        };
        let ids = without_nested(tree, &ids);
        if ids.is_empty() {
            self.confirm = None;
            return;
        }
        let bytes: u64 = ids.iter().map(|id| tree.node(*id).size).sum();
        let files: u64 = ids.iter().map(|id| tree.node(*id).files as u64).sum();
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(460.0);
            let what = if ids.len() == 1 { String::new() } else { format!(" {} items", count(ids.len() as u64)) };
            let title = match op {
                Op::Trash => format!("Move{what} to the trash?"),
                Op::Delete => format!("Delete{what} permanently?"),
            };
            ui.label(egui::RichText::new(title).font(bold(pt(11.0))).color(c.text));
            ui.add_space(4.0);
            const SHOWN: usize = 5;
            for id in ids.iter().take(SHOWN) {
                let path = tree.path(*id).display().to_string();
                ui.label(egui::RichText::new(elide_start(&path, 64)).color(c.text));
            }
            if ids.len() > SHOWN {
                ui.label(egui::RichText::new(format!("and {} more", ids.len() - SHOWN)).color(c.muted));
            }
            let dirs = ids.iter().any(|id| tree.node(*id).kind == Kind::Dir);
            let size = if dirs { format!("{} · {}", human(bytes), counted(files, "file", "files")) } else { human(bytes) };
            ui.label(egui::RichText::new(size).color(c.muted));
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
            self.remove(ids, op);
        } else if answer == Some(false) || modal.should_close() {
            self.confirm = None;
        }
    }
}

/// `ids` without those inside another of them (removing the folder removes
/// them too), nor any no longer in the tree.
fn without_nested(tree: &Tree, ids: &[Id]) -> Vec<Id> {
    let set: HashSet<Id> = ids.iter().copied().filter(|id| tree.is_live(*id)).collect();
    let mut out: Vec<Id> = ids.iter().copied().filter(|id| set.contains(id) && !tree.ancestry(*id).iter().rev().skip(1).any(|a| set.contains(a))).collect();
    let mut seen = HashSet::new();
    out.retain(|id| seen.insert(*id));
    out
}

/// "+1.2 GiB", "−300 MiB".
fn signed(delta: i64) -> String {
    format!("{}{}", if delta >= 0 { "+" } else { "−" }, human(delta.unsigned_abs()))
}

/// A turning arc, for work going on.
fn spinner(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: Color32, time: f64) {
    let start = (time * 6.0) as f32 % std::f32::consts::TAU;
    let points = (0..=20).map(|i| start + i as f32 / 20.0 * 4.4).map(|a| center + vec2(a.cos(), a.sin()) * radius).collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.0, color)));
}

/// A stretch of `color` running along `track` (how long it takes is not
/// known).
fn running_bar(painter: &egui::Painter, track: Rect, color: Color32, time: f64) {
    painter.rect_filled(track, 1.0, color.gamma_multiply(0.2));
    let width = track.width() * 0.3;
    let x = (time * 0.8).fract() as f32 * (track.width() + width) - width;
    let run = Rect::from_min_max(pos2(track.left() + x.max(0.0), track.top()), pos2(track.left() + (x + width).min(track.width()), track.bottom()));
    painter.rect_filled(run, 1.0, color);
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

fn tooltip(ctx: &egui::Context, c: &theme::Colors, tree: &Tree, id: Id, total: u64, pointer: egui::Pos2) {
    let node = tree.node(id);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("ring-tip")));
    let name = one_line(&painter, &tree.name(id), bold(pt(9.0)), c.text, 360.0);
    let mut detail = format!("{} · {:.1}%", human(node.size), 100.0 * node.size as f64 / total.max(1) as f64);
    if node.kind == Kind::Dir {
        detail += &format!(" · {}", counted(node.files as u64, "file", "files"));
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

    /// The row under the pointer after the wheel turns over the list.
    #[cfg(unix)]
    fn hovered_after_wheel(app: &mut App, at: egui::Pos2, wheel: f32) -> (Option<Id>, Option<Id>) {
        drive(app, (1100.0, 720.0), at, wheel, None)
    }

    /// Runs the window 30 frames with the pointer at `at`; the wheel turns
    /// at frame 10, and with `click` the pointer goes there and clicks at
    /// the end. The row under the pointer before the wheel and at the end.
    #[cfg(unix)]
    fn drive(app: &mut App, size: (f32, f32), at: egui::Pos2, wheel: f32, click: Option<egui::Pos2>) -> (Option<Id>, Option<Id>) {
        let ctx = egui::Context::default();
        let mut before = None;
        for frame in 0..30 {
            let pointer = if frame >= 25 { click.unwrap_or(at) } else { at };
            let mut events = vec![egui::Event::PointerMoved(pointer)];
            if frame == 10 {
                events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -wheel),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            if let Some(pos) = click.filter(|_| frame >= 28) {
                let pressed = frame == 28;
                events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            }
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(size.0, size.1))),
                time: Some(frame as f64 * 0.1),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.ui(ui));
            if frame == 9 {
                before = app.list_hover;
            }
        }
        (before, app.list_hover)
    }

    #[cfg(unix)]
    #[test]
    fn the_list_scrolls() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..60 {
            std::fs::write(dir.path().join(format!("f{i:02}")), vec![1u8; 1000 * (i + 1)]).unwrap();
        }
        for (tab, live) in [("contents", false), ("largest", false), ("contents", true), ("largest", true)] {
            let mut app = App::with_tree(Tree::new(tree::scan(dir.path(), &HashSet::new(), &Progress::default())), None);
            app.preview(tab, None, 0, None, live, 0);
            let (before, after) = hovered_after_wheel(&mut app, egui::pos2(880.0, 300.0), 300.0);
            assert!(before.is_some(), "{tab} live={live}: a row under the pointer");
            assert_ne!(before, after, "{tab} live={live}: the wheel moved the list");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_places_scroll_in_a_small_window() {
        let dir = tempfile::tempdir().unwrap();
        let places: Vec<Place> = (0..8)
            .map(|i| {
                let path = dir.path().join(format!("p{i}"));
                std::fs::create_dir(&path).unwrap();
                Place { path, label: format!("Place {i}"), detail: String::new(), total: 100, used: 50, free: 50 }
            })
            .collect();
        // What a click on the first place opens: before the wheel turns, after
        // it turns over the column, and after it turns over the margin.
        let clicked = |places: &[Place], size: (f32, f32), wheel_at: egui::Pos2, wheel: f32| {
            let mut app = App::new(Arc::new(|| {}), None);
            app.places = places.to_vec();
            drive(&mut app, size, wheel_at, wheel, Some(egui::pos2(size.0 / 2.0, 160.0)));
            let job = app.job.take().expect("a place was clicked");
            job.progress.cancel.store(true, Relaxed);
            job.path
        };
        let first = dir.path().join("p0");
        let small = (640.0, 420.0);
        assert_eq!(clicked(&places, small, egui::pos2(320.0, 160.0), 0.0), first);
        assert_ne!(clicked(&places, small, egui::pos2(320.0, 160.0), 300.0), first, "the wheel over the column");
        let wide = (1100.0, 420.0);
        assert_ne!(clicked(&places, wide, egui::pos2(60.0, 160.0), 300.0), first, "the wheel over the margin");
    }

    #[cfg(unix)]
    #[test]
    fn several_selected_are_removed_together() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/x.bin"), vec![1u8; 100_000]).unwrap();
        std::fs::write(dir.path().join("y.bin"), vec![1u8; 50_000]).unwrap();
        std::fs::write(dir.path().join("keep.bin"), vec![1u8; 10_000]).unwrap();
        let tree = Tree::new(tree::scan(dir.path(), &HashSet::new(), &Progress::default()));
        let mut app = App::with_tree(tree, None);
        let tree = app.tree.as_ref().unwrap();
        let find = |parent: Id, name: &str| *tree.children(parent).iter().find(|k| tree.name(**k) == name).unwrap();
        let (a, y) = (find(Tree::ROOT, "a"), find(Tree::ROOT, "y.bin"));
        let x = find(a, "x.bin");
        // x is inside a: removing a removes it, it is not asked about twice.
        assert_eq!(without_nested(tree, &[x, a, y, a]), [a, y]);
        app.selected = vec![x, a, y];
        app.remove(app.selected.clone(), Op::Delete);
        assert!(app.selected.is_empty());
        wait_for_ops(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(!dir.path().join("a").exists() && !dir.path().join("y.bin").exists());
        assert!(dir.path().join("keep.bin").exists());
        assert_eq!(tree.node(Tree::ROOT).files, 1);
        let message = app.message.as_ref().unwrap();
        assert!(!message.1 && message.0.starts_with("Deleted: 2 items"), "{}", message.0);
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
        app.remove(vec![a], Op::Delete);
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
        app.remove(vec![locked], Op::Delete);
        wait_for_ops(&mut app);
        std::fs::set_permissions(&inner, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(app.tree.as_ref().unwrap().is_live(locked));
        assert!(app.message.as_ref().is_some_and(|m| m.1 && m.0.contains("F5")), "{:?}", app.message);
    }
}
