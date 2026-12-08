//! Disk usage analyzer: what takes the space on a disk or in a folder, as
//! rings (like Filelight) with a sorted list beside them, in the colors of
//! the Quickshell bar.
//!
//! The same UI (`app`) on two shells: on Linux egui on Wayland (the engine
//! shared with launcher, stickynotes and notifications); on Windows eframe,
//! egui's own. What else differs is in `sys`.
//!
//!   diskmap [folder]                 open (and scan the folder right away);
//!                                    it offers newer GitHub releases (`update`;
//!                                    DISKMAP_NO_UPDATE=1: it does not ask)
//!   diskmap --snapshot <file.png> [folder [view] [--at x,y]]
//!                                    (Linux) draw it off screen: places, or
//!                                    the folder scanned; view: a folder
//!                                    inside; --at: the pointer there

// No console window behind it on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod history;
mod ring;
mod sys;
mod tree;
mod update;
mod views;

use std::path::PathBuf;
use std::sync::Arc;

#[cfg(unix)]
const USAGE: &str = "usage: diskmap [folder]
       diskmap --version
       diskmap --check-update
       diskmap --snapshot <file.png> [folder [view] [--at x,y]]";
#[cfg(windows)]
const USAGE: &str = "usage: diskmap [folder]
       diskmap --version
       diskmap --check-update";

#[cfg(unix)]
enum LoopEvent {
    Wayland(egui_wayland::DispatchToken),
    /// A scan or a deletion finished.
    Wake,
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,usvg=error")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("diskmap {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.first().map(String::as_str) == Some("--check-update") {
        match update::check() {
            Ok(Some(release)) => println!("{} available (this is {})", release.version, env!("CARGO_PKG_VERSION")),
            Ok(None) => println!("up to date ({})", env!("CARGO_PKG_VERSION")),
            Err(e) => {
                eprintln!("diskmap: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    #[cfg(unix)]
    if args.first().map(String::as_str) == Some("--snapshot") {
        snapshot(&mut args[1..].to_vec());
        return;
    }
    if args.len() > 1 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let start = args.first().map(|a| {
        let path = PathBuf::from(a);
        // Not canonicalize on Windows: it gives \\?\C:\... paths.
        if cfg!(windows) { std::path::absolute(&path).unwrap_or(path) } else { path.canonicalize().unwrap_or(path) }
    });
    run(start);
}

/// Linux: a Wayland window through egui-wayland.
#[cfg(unix)]
fn run(start: Option<PathBuf>) {
    use egui_wayland::Application;
    use egui_wayland::EguiSurfaceState;
    use egui_wayland::WaylandEvent;
    use smithay_client_toolkit::shell::WaylandSurface;
    use smithay_client_toolkit::shell::xdg::window::WindowDecorations;

    let (tx, rx) = std::sync::mpsc::channel();
    let wake_tx = std::sync::Mutex::new(tx.clone());
    let wake: app::Wake = Arc::new(move || {
        let _ = wake_tx.lock().unwrap().send(LoopEvent::Wake);
    });
    let mut app = Application::new(move |token| {
        let _ = tx.send(LoopEvent::Wayland(token));
    });
    app.run_dispatcher();

    let window = app.xdg_shell.create_window(app.compositor_state.create_surface(&app.qh), WindowDecorations::RequestServer, &app.qh);
    window.set_title("Disk Usage");
    window.set_app_id("diskmap");
    window.set_min_size(Some((640, 420)));
    window.commit();
    let mut surface = EguiSurfaceState::new(&app, window, 1100, 720);
    let mut view = app::App::new(wake, start);
    if std::env::var_os("DISKMAP_NO_UPDATE").is_none() {
        view.check_for_updates();
    }
    let mut configured = false;

    while let Ok(event) = rx.recv() {
        let events = match event {
            LoopEvent::Wayland(token) => app.dispatch_pending(token),
            LoopEvent::Wake => Vec::new(),
        };
        if app.is_disconnected() || events.iter().any(|e| matches!(e, WaylandEvent::WindowRequestClose(_))) {
            break;
        }
        configured |= events.iter().any(|e| matches!(e, WaylandEvent::WindowConfigure(..)));
        surface.handle_events(&mut app, &events, &mut |ui| view.ui(ui));
        if configured && events.is_empty() {
            surface.request_frame();
        }
        if view.quit {
            break;
        }
    }
}

/// Windows: eframe's window.
#[cfg(windows)]
fn run(start: Option<PathBuf>) {
    struct Shell(app::App);
    impl eframe::App for Shell {
        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            self.0.ui(ui);
            if self.0.quit {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Disk Usage")
            .with_app_id("diskmap")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([640.0, 420.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let result = eframe::run_native(
        "Disk Usage",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let wake: app::Wake = Arc::new(move || ctx.request_repaint());
            let view = app::App::new(wake, start);
            if std::env::var_os("DISKMAP_NO_UPDATE").is_none() {
                view.check_for_updates();
            }
            Ok(Box::new(Shell(view)))
        }),
    );
    if let Err(e) = result {
        log::error!("{e}");
    }
}

#[cfg(unix)]
fn snapshot(args: &mut Vec<String>) {
    let mut at = None;
    if let Some(i) = args.iter().position(|a| a == "--at") {
        at = args.get(i + 1).and_then(|v| v.split_once(',')).and_then(|(x, y)| Some(egui::pos2(x.parse().ok()?, y.parse().ok()?)));
        args.drain(i..(i + 2).min(args.len()));
    }
    let Some(file) = args.first().cloned() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let mut view = match args.get(1) {
        None => app::App::new(Arc::new(|| {}), None),
        Some(folder) => {
            let root = PathBuf::from(folder).canonicalize().unwrap_or_else(|_| PathBuf::from(folder));
            let skip = sys::skip_under(&root);
            let tree = tree::Tree::new(tree::scan(&root, &skip, &tree::Progress::default()));
            app::App::with_tree(tree, args.get(2).map(std::path::Path::new))
        }
    };
    if let Ok(version) = std::env::var("DISKMAP_SNAPSHOT_UPDATE") {
        view.preview_update(version);
    }
    // DISKMAP_SNAPSHOT_HISTORY=1: compare with the last snapshot of the
    // same folder (kept in $XDG_STATE_HOME/diskmap), then keep this one.
    let previous = match (std::env::var_os("DISKMAP_SNAPSHOT_HISTORY"), args.get(1)) {
        (Some(_), Some(folder)) => {
            let root = PathBuf::from(folder).canonicalize().unwrap_or_else(|_| PathBuf::from(folder));
            let previous = history::load(&root);
            if let Some(tree) = view.tree() {
                history::save(&root, &history::summarize(tree)).unwrap_or_else(|e| eprintln!("diskmap: {e}"));
            }
            previous
        }
        _ => None,
    };
    let env = |name: &str| std::env::var(name).ok();
    view.preview(
        &env("DISKMAP_SNAPSHOT_TAB").unwrap_or_default(),
        env("DISKMAP_SNAPSHOT_FILTER"),
        env("DISKMAP_SNAPSHOT_SELECT").and_then(|n| n.parse().ok()).unwrap_or(0),
        previous,
        env("DISKMAP_SNAPSHOT_LIVE").is_some(),
        env("DISKMAP_SNAPSHOT_REMOVING").and_then(|n| n.parse().ok()).unwrap_or(0),
    );
    // DISKMAP_SNAPSHOT_SIZE=640x420: another window size.
    let (width, height) = env("DISKMAP_SNAPSHOT_SIZE").and_then(|s| Some((s.split_once('x')?.0.parse().ok()?, s.split_once('x')?.1.parse().ok()?))).unwrap_or((1100, 720));
    if let Err(e) = egui_wayland::snapshot::save_with_pointer(std::path::Path::new(&file), width, height, true, at, |ui| view.ui(ui)) {
        eprintln!("diskmap: {e}");
        std::process::exit(1);
    }
}
