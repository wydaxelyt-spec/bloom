#![cfg_attr(windows, windows_subsystem = "windows")]

mod extra;

use bloom_core::settings::Settings;
use bloom_core::*;
use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

#[derive(Clone)]
struct Job {
    selection: Option<Vec<u32>>,
    destination: PathBuf,
    overwrite: Option<Overwrite>,
    accepted_warnings: bool,
}

/// What is waiting on an answer from the user.
enum Pending {
    Open(PathBuf),
    Extract(Job),
}

struct State {
    lib: Arc<Library>,
    settings: Settings,
    archive: Option<Arc<Mutex<Archive>>>,
    unpacked: Option<extra::Unpacked>,
    /// (safe display path, entry)
    entries: Vec<(String, Entry)>,
    title: PathBuf,
    folder: String,
    query: String,
    selected: BTreeSet<String>,
    pending: Option<Pending>,
    control: Arc<Control>,
    inputs: Vec<PathBuf>,
    dropped: Vec<PathBuf>,
    reveal: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(s.borrow_mut().as_mut().expect("state is set before the window runs")))
}

/// Removes the `\\?\` prefix Windows adds to canonical paths.
fn tidy(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

fn human(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

fn strings(items: impl Iterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.map(SharedString::from).collect::<Vec<_>>()))
}

// ---- Appearance ----

fn apply_settings(ui: &AppWindow) {
    let (choice, overwrite, recent) = with(|s| (s.settings.theme, s.settings.overwrite, s.settings.recent.clone()));
    let dark = choice == 2 || (choice == 0 && platform::prefers_dark());
    let p = theme::palette(platform::accent_color().unwrap_or(theme::DEFAULT_ACCENT), dark);
    let c = |(r, g, b): theme::Rgb| slint::Color::from_rgb_u8(r, g, b);
    let t = ui.global::<Theme>();
    t.set_primary(c(p.primary));
    t.set_on_primary(c(p.on_primary));
    t.set_container(c(p.container));
    t.set_on_container(c(p.on_container));
    t.set_surface(c(p.surface));
    t.set_card(c(p.card));
    t.set_card_high(c(p.card_high));
    t.set_text(c(p.text));
    t.set_muted(c(p.text_muted));
    t.set_outline(c(p.outline));
    t.set_error(c(p.error));
    t.set_motion(platform::animations_enabled());
    ui.set_dark(dark);
    ui.set_theme_choice(i32::from(choice));
    ui.set_overwrite_choice(match overwrite {
        None => 0,
        Some(Overwrite::KeepBoth) => 1,
        Some(Overwrite::Replace) => 2,
        Some(Overwrite::Skip) => 3,
    });
    ui.set_recent(strings(recent.iter().map(|p| p.display().to_string())));
}

fn save_settings() {
    with(|s| {
        if let Some(path) = Settings::location() {
            let _ = s.settings.save(&path);
        }
    });
}

// ---- Dialogs and background work ----

fn show_dialog(ui: &AppWindow, kind: i32, title: &str, body: &str) {
    ui.set_password(SharedString::new());
    ui.set_dialog_title(title.into());
    ui.set_dialog_body(body.into());
    ui.set_can_reveal(with(|s| s.reveal.is_some()));
    ui.set_dialog(kind);
}

fn message(ui: &AppWindow, title: &str, body: &str) {
    show_dialog(ui, 4, title, body);
}

/// Runs `work` off the UI thread with a progress screen, then `done` back on it.
fn background<T: Send + 'static>(
    ui: &AppWindow,
    title: &str,
    work: impl FnOnce(Arc<Control>) -> Result<T> + Send + 'static,
    done: impl FnOnce(&AppWindow, Result<T>) + Send + 'static,
) {
    let control = Arc::new(Control::default());
    with(|s| s.control = control.clone());
    ui.set_busy_title(title.into());
    ui.set_progress(0.0);
    ui.set_current_file(SharedString::new());
    ui.set_dialog(0);
    ui.set_busy(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = work(control);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_busy(false);
                done(&ui, result);
            }
        });
    });
}

// ---- Opening and browsing ----

enum Opened {
    Archive(Box<Archive>, Option<extra::Unpacked>),
    /// A lone LZ4 or Brotli file with no archive inside.
    Single(extra::Unpacked),
    /// Not an archive: offer to compress it.
    Plain,
}

fn open_path(ui: &AppWindow, path: PathBuf, password: Option<String>) {
    if ui.get_busy() {
        return;
    }
    let lib = with(|s| {
        s.reveal = None;
        s.lib.clone()
    });
    let source = path.clone();
    let tried_password = password.clone();
    background(
        ui,
        "Opening",
        move |control| {
            let (unpacked, file) = if extra::handles(&source) {
                let u = extra::unpack(&source, &control)?;
                let file = u.file.clone();
                (Some(u), file)
            } else {
                (None, source.clone())
            };
            match Archive::open(lib, &file, tried_password.as_deref(), &control) {
                Ok(a) => Ok(Opened::Archive(Box::new(a), unpacked)),
                Err(Error::Unsupported) => match unpacked {
                    Some(u) if !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("tar")) => Ok(Opened::Single(u)),
                    Some(_) => Err(Error::Unsupported),
                    None => Ok(Opened::Plain),
                },
                Err(e) => Err(e),
            }
        },
        move |ui, result| match result {
            Ok(Opened::Archive(archive, unpacked)) => show_archive(ui, *archive, unpacked, &path),
            Ok(Opened::Single(unpacked)) => save_single(ui, &path, unpacked),
            Ok(Opened::Plain) => compose(ui, vec![path]),
            Err(Error::PasswordRequired) => {
                with(|s| s.pending = Some(Pending::Open(path)));
                show_dialog(ui, 1, "Password needed", "The file list of this archive is encrypted.");
            }
            Err(Error::WrongPassword) => {
                with(|s| s.pending = Some(Pending::Open(path)));
                show_dialog(ui, 1, "Try again", "That password didn't work.");
            }
            Err(Error::Cancelled) => {}
            Err(e) => message(ui, "Couldn't open", &e.to_string()),
        },
    );
}

fn save_single(ui: &AppWindow, source: &Path, unpacked: extra::Unpacked) {
    let Some(folder) = rfd::FileDialog::new().set_title("Extract to").pick_folder() else { return };
    let target = safety::unique_path(&folder.join(name_of(&unpacked.file)));
    // Copy, not rename: the temporary folder may be on another drive.
    match std::fs::copy(&unpacked.file, &target) {
        Ok(_) => {
            extra::copy_zone(source, &target);
            with(|s| s.reveal = Some(folder));
            message(ui, "Extracted", &name_of(&target));
        }
        Err(e) => message(ui, "Couldn't extract", &e.to_string()),
    }
}

fn show_archive(ui: &AppWindow, archive: Archive, unpacked: Option<extra::Unpacked>, path: &Path) {
    let entries: Vec<(String, Entry)> = archive
        .entries()
        .iter()
        .map(|e| {
            let display = safety::sanitize(&e.path)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            (display, e.clone())
        })
        .collect();
    let files = entries.iter().filter(|(_, e)| !e.is_dir).count();
    let size: u64 = entries.iter().filter_map(|(_, e)| e.size).sum();
    ui.set_archive_title(name_of(path).into());
    ui.set_archive_info(format!("{}  ·  {files} files  ·  {}", archive.format, human(size)).into());
    ui.set_query(SharedString::new());
    with(|s| {
        s.settings.remember(path);
        s.entries = entries;
        s.title = path.to_path_buf();
        s.folder.clear();
        s.query.clear();
        s.selected.clear();
        s.archive = Some(Arc::new(Mutex::new(archive)));
        s.unpacked = unpacked;
    });
    save_settings();
    apply_settings(ui);
    refresh_rows(ui);
    ui.set_screen(1);
}

fn badge(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) if ext.len() <= 4 => ext.to_uppercase(),
        _ => "FILE".into(),
    }
}

fn refresh_rows(ui: &AppWindow) {
    let (rows, folder, count) = with(|s| {
        let mut rows = Vec::new();
        let row = |path: &str, name: &str, detail: String, is_dir: bool, selected: &BTreeSet<String>| Row {
            path: path.into(),
            name: name.into(),
            detail: detail.into(),
            badge: if is_dir { "DIR".into() } else { badge(name).into() },
            is_dir,
            selected: selected.contains(path),
        };
        if s.query.is_empty() {
            let prefix = if s.folder.is_empty() { String::new() } else { format!("{}/", s.folder) };
            let mut folders: BTreeMap<String, u64> = BTreeMap::new();
            let mut files = BTreeMap::new();
            for (path, e) in &s.entries {
                let Some(rest) = path.strip_prefix(&prefix).filter(|r| !r.is_empty()) else { continue };
                match rest.split_once('/') {
                    Some((dir, _)) => *folders.entry(dir.to_string()).or_default() += e.size.unwrap_or(0),
                    None if e.is_dir => {
                        folders.entry(rest.to_string()).or_default();
                    }
                    None => {
                        files.insert(rest.to_string(), e.size);
                    }
                }
            }
            for (name, size) in folders {
                rows.push(row(&format!("{prefix}{name}"), &name, human(size), true, &s.selected));
            }
            for (name, size) in files {
                let detail = size.map(human).unwrap_or_default();
                rows.push(row(&format!("{prefix}{name}"), &name, detail, false, &s.selected));
            }
        } else {
            let needle = s.query.to_lowercase();
            for (path, e) in &s.entries {
                if !e.is_dir && path.to_lowercase().contains(&needle) {
                    rows.push(row(path, path, e.size.map(human).unwrap_or_default(), false, &s.selected));
                }
            }
        }
        (rows, s.folder.clone(), s.selected.len())
    });
    ui.set_folder(folder.into());
    ui.set_selected_count(count as i32);
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
}

// ---- Extracting ----

fn overwrite_setting() -> Option<Overwrite> {
    with(|s| s.settings.overwrite)
}

/// A folder named after the archive, unless it already holds a single item.
fn tidy_destination(base: PathBuf) -> PathBuf {
    with(|s| {
        let tops: BTreeSet<&str> = s.entries.iter().filter_map(|(p, _)| p.split('/').next()).collect();
        if tops.len() <= 1 {
            return base;
        }
        let stem = s.title.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let stem = stem.strip_suffix(".tar").unwrap_or(&stem);
        base.join(safety::sanitize(stem).unwrap_or_else(|| "Extracted".into()))
    })
}

fn ask_destination(ui: &AppWindow, selection: Option<Vec<u32>>) {
    let start = with(|s| s.title.parent().map(Path::to_path_buf));
    let mut dialog = rfd::FileDialog::new().set_title("Extract to");
    if let Some(start) = start {
        dialog = dialog.set_directory(tidy(&start));
    }
    let Some(folder) = dialog.pick_folder() else { return };
    let destination = if selection.is_none() { tidy_destination(folder) } else { folder };
    run_job(ui, Job { selection, destination, overwrite: overwrite_setting(), accepted_warnings: false });
}

fn selected_indices() -> Vec<u32> {
    with(|s| {
        s.entries
            .iter()
            .filter(|(path, _)| {
                s.selected.iter().any(|sel| {
                    path == sel || path.strip_prefix(sel.as_str()).is_some_and(|r| r.starts_with('/'))
                })
            })
            .map(|(_, e)| e.index)
            .collect()
    })
}

/// Asks whatever must be asked, then extracts.
fn run_job(ui: &AppWindow, job: Job) {
    let Some(archive) = with(|s| s.archive.clone()) else { return };
    let options = ExtractOptions {
        destination: job.destination.clone(),
        selection: job.selection.clone(),
        overwrite: job.overwrite.unwrap_or(Overwrite::KeepBoth),
    };
    let (warnings, conflicts) = match archive.lock() {
        Ok(a) => (a.warnings(&options), a.conflicts(&options)),
        Err(_) => return,
    };
    if !job.accepted_warnings && !warnings.is_empty() {
        let text: Vec<String> = warnings
            .iter()
            .map(|w| match *w {
                safety::Warning::NotEnoughSpace { needed, free } => {
                    format!("This needs {} but only {} is free.", human(needed), human(free))
                }
                safety::Warning::SuspiciousRatio { packed, unpacked } => format!(
                    "{} expands to {}. Only continue if you trust where it came from.",
                    human(packed),
                    human(unpacked)
                ),
            })
            .collect();
        with(|s| s.pending = Some(Pending::Extract(job)));
        show_dialog(ui, 3, "Check before extracting", &text.join("\n"));
        return;
    }
    if job.overwrite.is_none() && conflicts > 0 {
        with(|s| s.pending = Some(Pending::Extract(job)));
        show_dialog(ui, 2, "Some files already exist", &format!("{conflicts} file(s) are already in that folder."));
        return;
    }
    let retry = job.clone();
    background(
        ui,
        "Extracting",
        move |control| {
            let mut a = archive.lock().map_err(|_| Error::Engine("The archive is busy.".into()))?;
            a.extract(&options, &control)
        },
        move |ui, result| match result {
            Ok(report) => {
                with(|s| s.reveal = Some(retry.destination.clone()));
                let mut body = format!("{} file(s) written.", report.files);
                if report.skipped > 0 {
                    body.push_str(&format!(" {} skipped.", report.skipped));
                }
                for (name, why) in report.failed.iter().take(5) {
                    body.push_str(&format!("\n{name}: {why}"));
                }
                if report.failed.len() > 5 {
                    body.push_str(&format!("\n…and {} more.", report.failed.len() - 5));
                }
                let title = if report.failed.is_empty() { "Extracted" } else { "Finished with problems" };
                message(ui, title, &body);
            }
            Err(e @ (Error::PasswordRequired | Error::WrongPassword)) => {
                with(|s| s.pending = Some(Pending::Extract(retry)));
                let title = if matches!(e, Error::WrongPassword) { "Try again" } else { "Password needed" };
                show_dialog(ui, 1, title, &e.to_string());
            }
            Err(Error::Cancelled) => {}
            Err(e) => message(ui, "Couldn't extract", &e.to_string()),
        },
    );
}

fn test_archive(ui: &AppWindow) {
    let Some(archive) = with(|s| {
        s.reveal = None;
        s.archive.clone()
    }) else {
        return;
    };
    background(
        ui,
        "Testing",
        move |control| {
            let mut a = archive.lock().map_err(|_| Error::Engine("The archive is busy.".into()))?;
            a.test(&control)
        },
        |ui, result| match result {
            Ok(r) if r.failed.is_empty() => message(ui, "All good", "No errors found."),
            Ok(r) => message(ui, "Problems found", &format!("{} item(s) are damaged.", r.failed.len())),
            Err(Error::Cancelled) => {}
            Err(e) => message(ui, "Test stopped", &e.to_string()),
        },
    );
}

// ---- Compressing ----

fn compose(ui: &AppWindow, inputs: Vec<PathBuf>) {
    ui.set_inputs(strings(inputs.iter().map(|p| tidy(p).display().to_string())));
    ui.set_new_password(SharedString::new());
    with(|s| s.inputs = inputs);
    ui.set_screen(2);
}

fn create_archive(ui: &AppWindow) {
    let (lib, inputs) = with(|s| {
        s.reveal = None;
        (s.lib.clone(), s.inputs.clone())
    });
    let Some(first) = inputs.first() else { return };
    let format = if ui.get_format() == 1 { CreateFormat::Zip } else { CreateFormat::SevenZ };
    let suggested = format!("{}.{}", first.file_stem().unwrap_or_default().to_string_lossy(), format.extension());
    let mut dialog = rfd::FileDialog::new().set_title("Save archive").set_file_name(suggested);
    if let Some(parent) = first.parent() {
        dialog = dialog.set_directory(tidy(parent));
    }
    let Some(output) = dialog.save_file() else { return };
    let level = match ui.get_level() {
        0 => 1,
        2 => 9,
        _ => 5,
    };
    let password = Some(ui.get_new_password().to_string()).filter(|p| !p.is_empty());
    let options = CreateOptions { output, inputs, format, level, password };
    background(
        ui,
        "Compressing",
        move |control| create(&lib, &options, &control),
        |ui, result| match result {
            Ok(path) => {
                ui.set_new_password(SharedString::new());
                with(|s| s.reveal = path.parent().map(tidy));
                message(ui, "Archive created", &name_of(&path));
            }
            Err(Error::Cancelled) => {}
            Err(e) => message(ui, "Couldn't create the archive", &e.to_string()),
        },
    );
}

/// Files dropped together arrive one event at a time.
fn flush_drop(ui: &AppWindow) {
    let mut files = with(|s| std::mem::take(&mut s.dropped));
    if files.is_empty() || ui.get_busy() || ui.get_dialog() != 0 {
        return;
    }
    if files.len() == 1 && files[0].is_file() {
        open_path(ui, files.remove(0), None);
    } else {
        compose(ui, files);
    }
}

// ---- Start-up ----

fn connect(ui: &AppWindow) {
    macro_rules! on {
        ($setter:ident, |$ui:ident $(, $arg:ident)*| $body:block) => {{
            let weak = ui.as_weak();
            ui.$setter(move |$($arg),*| {
                if let Some($ui) = weak.upgrade() $body
            });
        }};
    }
    on!(on_pick_archive, |ui| {
        if let Some(p) = rfd::FileDialog::new().set_title("Open archive").pick_file() {
            open_path(&ui, p, None);
        }
    });
    on!(on_pick_files, |ui| {
        if let Some(files) = rfd::FileDialog::new().set_title("Files to compress").pick_files() {
            compose(&ui, files);
        }
    });
    on!(on_pick_folder, |ui| {
        if let Some(folder) = rfd::FileDialog::new().set_title("Folder to compress").pick_folder() {
            compose(&ui, vec![folder]);
        }
    });
    on!(on_open_recent, |ui, i| {
        if let Some(p) = with(|s| s.settings.recent.get(i as usize).cloned()) {
            open_path(&ui, p, None);
        }
    });
    on!(on_go_home, |ui| {
        ui.set_screen(0);
    });
    on!(on_go_up, |ui| {
        with(|s| match s.folder.rfind('/') {
            Some(at) => s.folder.truncate(at),
            None => s.folder.clear(),
        });
        refresh_rows(&ui);
    });
    on!(on_open_row, |ui, path, is_dir| {
        with(|s| {
            if is_dir {
                s.folder = path.to_string();
            } else if !s.selected.remove(path.as_str()) {
                s.selected.insert(path.to_string());
            }
        });
        refresh_rows(&ui);
    });
    on!(on_toggle_row, |ui, path| {
        with(|s| {
            if !s.selected.remove(path.as_str()) {
                s.selected.insert(path.to_string());
            }
        });
        refresh_rows(&ui);
    });
    on!(on_search, |ui, text| {
        with(|s| s.query = text.to_string());
        refresh_rows(&ui);
    });
    on!(on_extract_all, |ui| {
        ask_destination(&ui, None);
    });
    on!(on_extract_selected, |ui| {
        let indices = selected_indices();
        if !indices.is_empty() {
            ask_destination(&ui, Some(indices));
        }
    });
    on!(on_test_archive, |ui| {
        test_archive(&ui);
    });
    on!(on_create_archive, |ui| {
        create_archive(&ui);
    });
    on!(on_settings_changed, |ui| {
        with(|s| {
            s.settings.theme = ui.get_theme_choice() as u8;
            s.settings.overwrite = match ui.get_overwrite_choice() {
                1 => Some(Overwrite::KeepBoth),
                2 => Some(Overwrite::Replace),
                3 => Some(Overwrite::Skip),
                _ => None,
            };
        });
        save_settings();
        apply_settings(&ui);
    });
    on!(on_cancel, |ui| {
        with(|s| s.control.cancel.store(true, Ordering::Relaxed));
        ui.set_busy_title("Cancelling".into());
    });
    on!(on_submit_password, |ui, password| {
        ui.set_dialog(0);
        match with(|s| s.pending.take()) {
            Some(Pending::Open(path)) => open_path(&ui, path, Some(password.to_string())),
            Some(Pending::Extract(job)) => {
                if let Some(a) = with(|s| s.archive.clone()) {
                    if let Ok(mut a) = a.lock() {
                        a.set_password(&password);
                    }
                }
                run_job(&ui, job);
            }
            None => {}
        }
    });
    on!(on_choose_conflict, |ui, choice| {
        ui.set_dialog(0);
        if let Some(Pending::Extract(mut job)) = with(|s| s.pending.take()) {
            job.overwrite = Some(match choice {
                2 => Overwrite::Replace,
                3 => Overwrite::Skip,
                _ => Overwrite::KeepBoth,
            });
            run_job(&ui, job);
        }
    });
    on!(on_accept_warning, |ui| {
        ui.set_dialog(0);
        if let Some(Pending::Extract(mut job)) = with(|s| s.pending.take()) {
            job.accepted_warnings = true;
            run_job(&ui, job);
        }
    });
    on!(on_dismiss, |ui| {
        with(|s| s.pending = None);
        ui.set_dialog(0);
    });
    on!(on_reveal, |ui| {
        if let Some(folder) = with(|s| s.reveal.clone()) {
            let _ = std::process::Command::new("explorer").arg(tidy(&folder)).spawn();
        }
        ui.set_dialog(0);
    });

    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        if let Some(ui) = weak.upgrade() {
            match event {
                WindowEvent::HoveredFile(_) => ui.set_drag_hover(true),
                WindowEvent::HoveredFileCancelled => ui.set_drag_hover(false),
                WindowEvent::DroppedFile(path) => {
                    ui.set_drag_hover(false);
                    with(|s| s.dropped.push(path.clone()));
                    let weak = ui.as_weak();
                    slint::Timer::single_shot(Duration::from_millis(60), move || {
                        if let Some(ui) = weak.upgrade() {
                            flush_drop(&ui);
                        }
                    });
                }
                _ => {}
            }
        }
        EventResult::Propagate
    });
}

/// `bloom [file]`, `--extract <file>`, `--extract-here <file>`, `--compress <paths...>`
fn run_arguments(ui: &AppWindow) {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let Some(first) = args.first() else { return };
    let rest = || args.iter().skip(1).map(PathBuf::from).collect::<Vec<_>>();
    match first.to_str() {
        Some("--compress") => compose(ui, rest()),
        Some(flag @ ("--extract" | "--extract-here")) => {
            let Some(path) = rest().into_iter().next() else { return };
            let here = flag == "--extract-here";
            open_path(ui, path, None);
            // Continue once the archive is open (and unlocked, if needed).
            let weak = ui.as_weak();
            let timer = std::rc::Rc::new(slint::Timer::default());
            let handle = timer.clone();
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
                let Some(ui) = weak.upgrade() else { return };
                if ui.get_busy() || ui.get_dialog() == 1 {
                    return;
                }
                handle.stop();
                if ui.get_screen() != 1 {
                    return;
                }
                if here {
                    let parent = with(|s| s.title.parent().map(Path::to_path_buf)).unwrap_or_default();
                    let parent = if parent.as_os_str().is_empty() { PathBuf::from(".") } else { parent };
                    let job = Job {
                        selection: None,
                        destination: tidy_destination(parent),
                        overwrite: overwrite_setting(),
                        accepted_warnings: false,
                    };
                    run_job(&ui, job);
                } else {
                    ask_destination(&ui, None);
                }
            });
        }
        _ => open_path(ui, PathBuf::from(first), None),
    }
}

fn library_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name(if cfg!(windows) { "7z.dll" } else { "7z.so" })
}

fn main() -> std::result::Result<(), slint::PlatformError> {
    // File drops come through winit.
    slint::BackendSelector::new().backend_name("winit".into()).select()?;
    let ui = AppWindow::new()?;
    let lib = match Library::load(&library_path()) {
        Ok(lib) => Arc::new(lib),
        Err(e) => {
            rfd::MessageDialog::new()
                .set_title("Bloom")
                .set_description(format!("{e}\n\nReinstalling Bloom should fix this."))
                .show();
            return Ok(());
        }
    };
    let settings = Settings::location().map(|p| Settings::load(&p)).unwrap_or_default();
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            lib,
            settings,
            archive: None,
            unpacked: None,
            entries: Vec::new(),
            title: PathBuf::new(),
            folder: String::new(),
            query: String::new(),
            selected: BTreeSet::new(),
            pending: None,
            control: Arc::new(Control::default()),
            inputs: Vec::new(),
            dropped: Vec::new(),
            reveal: None,
        });
    });
    apply_settings(&ui);
    connect(&ui);

    let progress = slint::Timer::default();
    let weak = ui.as_weak();
    progress.start(slint::TimerMode::Repeated, Duration::from_millis(80), move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_busy() {
                let control = with(|s| s.control.clone());
                ui.set_progress(control.fraction());
                ui.set_current_file(control.current().into());
            }
        }
    });

    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(0), move || {
        if let Some(ui) = weak.upgrade() {
            run_arguments(&ui);
        }
    });
    ui.run()?;
    // Drop state now so temporary folders are removed.
    STATE.with(|s| s.borrow_mut().take());
    Ok(())
}
