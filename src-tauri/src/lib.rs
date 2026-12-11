//! 2DO — native backend.
//!
//! A programme/task tracker: many small, subject-contained boards, each holding
//! sections of tasks. It replaces a browser-artifact board whose state lived in
//! `window.storage` and did not survive — so the whole point here is a real,
//! durable, on-disk store with the content cleanly separated from the progress.
//!
//! Two files, both pretty-printed JSON:
//!
//!   tasks.json   the master content — boards -> sections -> tasks
//!   state.json   the progress — done + notes, keyed by stable task id
//!
//! They default to the OS app-data folder but can be pointed anywhere — at a
//! folder that gets backed up, typically. That choice lives in config.json,
//! which stays in the app-data folder: the pointer to the store must not move
//! with the store. See `set_store_dir`.
//!
//! Why JSON and not SQLite: this is one user, one writer, ~90 tasks, and no
//! query load at all. SQLite would buy nothing and cost the property the
//! rebuild exists for — a store you can open, read, diff and back up by hand.
//! Splitting content from progress means rewriting the content can never
//! strand the ticks, and the file worth backing up is a few KB.
//!
//! Every write is atomic (temp file + fsync + rename) and takes a timestamped
//! backup of what it replaced. Nothing is ever hard-deleted: boards, sections
//! and tasks are archived, so a mis-click is always recoverable.

mod update;

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

// The Win32 pieces behind `pid_alive` — the only place the backend needs an OS
// API that std does not wrap. See the comment there for why.
#[cfg(windows)]
use windows_sys::Win32::Foundation::CloseHandle;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// What a new store starts as: one empty board, and no progress.
///
/// This is compiled into the binary and written to every fresh install, so it
/// must never carry real content. It used to hold the legacy PU boards that
/// `scripts/import-legacy.py` produced — which meant every copy of the app
/// shipped one person's incident numbers and client names to whoever installed
/// it. That import is a one-off migration, not a default; the original is kept
/// outside the build in `BACKUP/legacy-seed/`.
const SEED_TASKS: &str = include_str!("../seed/tasks.json");
const SEED_STATE: &str = include_str!("../seed/state.json");

/// The skeletons a new project is built from. Shipped in the binary so the
/// store can always be repaired back to a working template, and written into
/// `<store>/_templates/` so they can be edited by hand — or by a Claude
/// session — without rebuilding the app.
const TEMPLATE_TASKS: &str = include_str!("../templates/tasks.json");
const TEMPLATE_STATE: &str = include_str!("../templates/state.json");

/// Where the editable copies live inside the store.
const TEMPLATES_DIR: &str = "_templates";

/// The themes 2DO ships with. Written into `<store>/_themes/` on first run,
/// where they are editable by hand and double as worked examples for anyone
/// writing a third one. `fascia` is the palette compiled into the stylesheet,
/// so a store with no themes at all still looks right.
const THEME_FASCIA: &str = include_str!("../themes/fascia.json");
/// The palette themes that came over from Fathom. Compiled in and offered
/// alongside the files in `_themes/` rather than written there, so twenty
/// themes don't clutter a folder meant for the user's own. A file in
/// `_themes/` with the same id wins, which is how one is customised.
const THEMES_BUILTIN: &str = include_str!("../themes/builtin.json");
const THEME_GRUVBOX_DARK: &str = include_str!("../themes/gruvbox-dark.json");

/// Where theme files live inside the store.
const THEMES_DIR: &str = "_themes";

/// Used when config.json names no theme, or names one that has since been
/// deleted or broken.
const DEFAULT_THEME: &str = "fascia";

/// How many timestamped backups of each file to keep before pruning.
const KEEP_BACKUPS: usize = 20;

// ---------------------------------------------------------------------------
// Shared shapes
// ---------------------------------------------------------------------------

/// An ISO-clause chip: `{ scheme: "27001", clause: "A.5.24 / A.5.25" }`.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Std {
    scheme: String,
    clause: String,
}

/// A link on a task. `kind` drives the icon: "chat", "doc", or "task" for a
/// cross-board link, whose url is `2do://task/<id>` and is followed in-app.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Link {
    kind: String,
    label: String,
    url: String,
}

fn default_status() -> String {
    "ready".to_string()
}

/// One task. `id` is a stable string, never a display number — the display
/// number is derived from the board's `no` plus position, so reordering a
/// board never strands its progress.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Task {
    id: String,
    /// An explicit display number, when the task carries its own (a board
    /// numbered X.0–X.10, say). Otherwise derived on render.
    #[serde(default)]
    no: Option<String>,
    title: String,
    #[serde(default)]
    detail: String,
    #[serde(default = "default_status")]
    status: String,
    #[serde(default)]
    std: Vec<Std>,
    #[serde(default)]
    links: Vec<Link>,
    /// Action deadline, `YYYY-MM-DD`. Absent when the task has none, so a
    /// board with no dates reads exactly as it did before dates existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    due: Option<String>,
    #[serde(default)]
    order: usize,
    #[serde(default)]
    archived: bool,
}

/// A dated thing on the calendar that is not a task: an audit, a review
/// meeting, an external deadline. Lives at project level beside the boards.
/// `end` makes it span several days (an audit week); `time` is free text
/// ("10:00", "am") because nothing here schedules to the minute.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Event {
    id: String,
    title: String,
    date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    time: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    archived: bool,
}

/// `YYYY-MM-DD` and a real calendar day — the only date shape the store holds.
fn valid_date(s: &str) -> bool {
    s.len() == 10 && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// An optional date from the UI: blank clears it, anything else must be valid.
fn clean_date(v: &str, what: &str) -> Result<Option<String>, String> {
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    if !valid_date(v) {
        return Err(format!("{what} “{v}” is not a date (YYYY-MM-DD)"));
    }
    Ok(Some(v.to_string()))
}

/// A group of tasks within a board. A section with an empty title renders
/// flat — no header, no collapse control — which is how every migrated board
/// starts. Naming a second section lights the collapsible UI up.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Section {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    order: usize,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    tasks: Vec<Task>,
}

/// One subject-contained board.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Board {
    id: String,
    /// Short display prefix ("1".."11", "X"), so section.item references
    /// written elsewhere keep matching.
    #[serde(default)]
    no: Option<String>,
    title: String,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    order: usize,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    sections: Vec<Section>,
}

/// One project's content file — `projects/<id>/tasks.json`.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Workspace {
    #[serde(default = "one")]
    schema: u32,
    #[serde(default)]
    generated: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    boards: Vec<Board>,
    /// Calendar events that are not tasks. Left out of the file when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    events: Vec<Event>,
}

fn one() -> u32 {
    1
}

fn two() -> u32 {
    2
}

/// A project: the level above boards. Each one owns a folder under
/// `projects/`, holding its own content and its own progress — so a project
/// can be handed to someone else by copying a folder, and a file going bad
/// costs one project rather than the lot.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Project {
    id: String,
    title: String,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    order: usize,
    #[serde(default)]
    archived: bool,
}

/// `index.json` — the list of projects and which one was last open. Small on
/// purpose: it is the one file that must always be readable.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Index {
    #[serde(default = "two")]
    schema: u32,
    #[serde(default)]
    generated: String,
    /// Which project the UI had open. Store-level view state, so it lives
    /// here rather than in config.json — it should travel with the store.
    #[serde(default)]
    current: String,
    #[serde(default)]
    projects: Vec<Project>,
}

impl Default for Index {
    fn default() -> Self {
        Index {
            schema: 2,
            generated: String::new(),
            current: String::new(),
            projects: Vec::new(),
        }
    }
}

/// One project's files, held in memory with the mtimes they were read at.
struct ProjectData {
    content: Workspace,
    state: State,
    tasks_seen: Option<std::time::SystemTime>,
    state_seen: Option<std::time::SystemTime>,
}

/// What the UI needs to draw the project switcher.
#[derive(Serialize)]
struct ProjectList {
    projects: Vec<ProjectSummary>,
    current: String,
}

/// A project plus its rollup, so the switcher can show progress without the
/// frontend loading every project's tasks.
#[derive(Serialize)]
struct ProjectSummary {
    id: String,
    title: String,
    desc: String,
    order: usize,
    archived: bool,
    boards: usize,
    tasks: usize,
    done: usize,
}

/// A shareable copy of one project. Content always; progress only if asked.
#[derive(Serialize, Deserialize)]
struct Bundle {
    #[serde(default = "two")]
    schema: u32,
    #[serde(default)]
    exported: String,
    project: Project,
    boards: Vec<Board>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    events: Vec<Event>,
    /// Ticks and notes, when the export included them.
    #[serde(default)]
    state: Option<HashMap<String, TaskState>>,
}

/// Progress for a single task. Keyed by task id in `State::tasks`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct TaskState {
    #[serde(default)]
    done: bool,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    updated: String,
}

/// Where the user was last looking. View state, deliberately kept beside the
/// progress rather than in the content file.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct View {
    #[serde(default)]
    board: String,
    #[serde(default)]
    collapsed: HashMap<String, bool>,
    #[serde(default)]
    filter: String,
}

/// The progress file.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct State {
    #[serde(default = "one")]
    schema: u32,
    #[serde(default)]
    updated: String,
    #[serde(default)]
    tasks: HashMap<String, TaskState>,
    #[serde(default)]
    view: View,
}

/// Absolute paths the UI can show or reveal in Finder.
#[derive(Serialize)]
struct Paths {
    dir: String,
    tasks: String,
    state: String,
    backups: String,
    exports: String,
    /// Where config.json lives — always the OS app-data folder.
    config: String,
    /// The editable project skeletons, inside the store.
    templates: String,
    /// The theme files, inside the store.
    themes: String,
    /// True when the store has been pointed somewhere other than the default.
    custom: bool,
    /// "macos" | "windows" | "linux". The UI reads this to name the file
    /// manager ("Finder" / "Explorer" / "Files") and the app-data folder,
    /// rather than hard-coding macOS wording into shared copy.
    platform: String,
    /// Anything that went wrong opening the store. Surfaced as a banner,
    /// because a silent recovery is indistinguishable from data loss.
    notices: Vec<Notice>,
}

/// Something the user needs told about the store — a recovered file, an
/// unreachable folder, another instance holding the lock. Never fatal: 2DO
/// always finishes launching and reports, rather than refusing to start.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Notice {
    /// "error" | "warn" | "info" — drives the banner colour.
    level: String,
    title: String,
    detail: String,
}

impl Notice {
    fn new(level: &str, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Notice {
            level: level.to_string(),
            title: title.into(),
            detail: detail.into(),
        }
    }
}

/// The contents of `2do.lock` — a cooperative "2DO has this store open" marker
/// for external editors and scripts. Deliberately JSON, so it greps like
/// everything else in the store.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Lock {
    pid: u32,
    started: String,
    app: String,
}

/// One line of the integrity report.
#[derive(Serialize)]
struct Check {
    name: String,
    /// "pass" | "warn" | "fail"
    level: String,
    detail: String,
}

/// The result of a validate run. `ok` is false only when something would stop
/// the store loading cleanly — warnings (orphans) don't fail the run.
#[derive(Serialize)]
struct Validation {
    ok: bool,
    dir: String,
    checks: Vec<Check>,
}

/// 2DO's own settings. Deliberately tiny, and deliberately kept in the OS
/// app-data folder rather than in the store — otherwise moving the store would
/// move the pointer that says where the store is.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Config {
    /// Absolute path to the store folder. `None` means "use the default".
    #[serde(default)]
    store_dir: Option<String>,

    /// Appearance, all optional. `None` means "the built-in default", which is
    /// also what a config.json written by an older 2DO looks like — so an
    /// upgrade needs no migration. Skipped when serializing so the file stays
    /// as small as what the user has actually chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    /// "dark" | "light".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    /// Webview zoom, 1.0 = 100%. This is what "font size" actually adjusts:
    /// the stylesheet is in px, so scaling the whole webview keeps every
    /// proportion intact where scaling a font token alone would not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zoom: Option<f64>,
    /// Font overrides. Each one wins over the theme file's own choice; unset
    /// means "whatever the theme says".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    font_ui: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    font_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    font_mono: Option<String>,

    /// Set once the welcome panel has been through. Absent means "never shown",
    /// which is what a brand-new install looks like.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    welcomed: Option<bool>,
}

/// What a folder looks like before we point the store at it.
#[derive(Serialize)]
struct Peek {
    /// A tasks.json already exists here — 2DO would adopt it, not overwrite it.
    has_store: bool,
    /// The folder is writable.
    writable: bool,
    /// This is already the current store folder.
    current: bool,
    /// Task count, when there's a store here to count.
    tasks: Option<usize>,
}

/// What actually happened when the store folder changed.
#[derive(Serialize)]
struct StoreMove {
    dir: String,
    /// A store already existed at the destination and is now in use as-is.
    adopted: bool,
    /// The current store was copied to the destination.
    copied: bool,
    /// The old files, left exactly where they were.
    left_behind: String,
}

/// The result of an export: the text produced and where it was written.
#[derive(Serialize)]
struct Export {
    text: String,
    path: String,
}

// ---------------------------------------------------------------------------
// Durable, atomic file handling
// ---------------------------------------------------------------------------

fn now_stamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Write `contents` to `path` so that a crash or a full disk can never leave a
/// half-written store: write a sibling temp file, flush it to disk, then rename
/// over the target (atomic on the same filesystem) and fsync the directory.
fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "store".into());
    let tmp = dir.join(format!(".{name}.tmp"));

    {
        let mut f = fs::File::create(&tmp)
            .map_err(|e| format!("could not open {}: {e}", tmp.display()))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("could not flush {}: {e}", tmp.display()))?;
    }

    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })?;

    // Best effort — the rename is already durable on macOS; this just makes the
    // directory entry durable too.
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Copy the current contents of `path` into `backups/` under a timestamped
/// name, then prune to the newest `KEEP_BACKUPS`. Called before every write, so
/// the previous good version of the store is always recoverable.
fn back_up(path: &Path, backups: &Path) {
    if !path.exists() {
        return;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "store".into());
    if fs::create_dir_all(backups).is_err() {
        return;
    }
    let stamp = Utc::now().format("%Y%m%dT%H%M%S");
    let target = backups.join(format!("{stem}.{stamp}.json"));
    if fs::copy(path, &target).is_err() {
        return;
    }

    // Prune oldest first. The timestamp format sorts lexicographically.
    let prefix = format!("{stem}.");
    let mut mine: Vec<PathBuf> = match fs::read_dir(backups) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => return,
    };
    if mine.len() <= KEEP_BACKUPS {
        return;
    }
    mine.sort();
    for old in &mine[..mine.len() - KEEP_BACKUPS] {
        let _ = fs::remove_file(old);
    }
}

// ---------------------------------------------------------------------------
// The store
// ---------------------------------------------------------------------------

/// Read the store's location from disk. A missing or unreadable config is not
/// an error — it just means "use the default".
fn read_config(config_dir: &Path) -> Config {
    fs::read_to_string(config_dir.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_config(config_dir: &Path, cfg: &Config) -> Result<(), String> {
    let text = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("could not encode settings: {e}"))?;
    write_atomic(&config_dir.join("config.json"), &(text + "\n"))
}

/// Serialize pretty and write atomically. Used by recovery, which must not
/// take a backup — the backups are what it is recovering from.
fn save_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| format!("could not encode {}: {e}", path.display()))?;
    write_atomic(path, &(text + "\n"))
}

/// Move an unparseable file aside under an obvious name, so a hand-edit that
/// didn't quite parse is never destroyed by the recovery that follows it.
fn quarantine(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let aside = path.with_file_name(format!(
        "{stem}.broken.{}.json",
        Utc::now().format("%Y%m%dT%H%M%S")
    ));
    fs::rename(path, &aside).ok().map(|_| aside)
}

/// Backups for one file, newest first. The timestamp format sorts
/// lexicographically, so a reverse sort is a chronological one.
fn backups_for(backups: &Path, stem: &str) -> Vec<PathBuf> {
    let prefix = format!("{stem}.");
    let mut found: Vec<PathBuf> = match fs::read_dir(backups) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => return Vec::new(),
    };
    found.sort();
    found.reverse();
    found
}

/// Read and parse one store file, recovering rather than failing.
///
/// A malformed store must never stop 2DO launching — the parse error would go
/// to stderr, which is invisible when the app is opened from Finder, and the
/// user would just see an app that doesn't start. So on a parse failure we
/// move the bad file aside, walk `backups/` newest-first for something that
/// does parse, write that back into place, and report what happened. If
/// nothing parses we fall back to `fallback` — empty but valid — and say so.
fn load_recoverable<T>(
    path: &Path,
    backups: &Path,
    label: &str,
    fallback: impl FnOnce() -> T,
    notices: &mut Vec<Notice>,
) -> T
where
    T: serde::de::DeserializeOwned + Serialize,
{
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) => {
            notices.push(Notice::new(
                "error",
                format!("Couldn't read {label}"),
                format!("{}: {e}. Starting from an empty {label}.", path.display()),
            ));
            let value = fallback();
            let _ = save_pretty(path, &value);
            return value;
        }
    };

    let parse_error = match serde_json::from_str::<T>(&raw) {
        Ok(v) => return v,
        Err(e) => format!("{e}"),
    };

    // Keep the user's version — a typo in a hand-edit is still their work.
    let aside = quarantine(path);
    let kept = aside
        .as_ref()
        .map(|p| format!(" Your copy was kept as {}.", p.display()))
        .unwrap_or_default();

    let stem = path
        .file_stem()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_else(|| label.to_string());

    for candidate in backups_for(backups, &stem) {
        let Ok(text) = fs::read_to_string(&candidate) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<T>(&text) else {
            continue;
        };
        let _ = save_pretty(path, &value);
        notices.push(Notice::new(
            "warn",
            format!("Recovered {label} from a backup"),
            format!(
                "{} wouldn't parse — {parse_error}. 2DO loaded the most recent good backup instead ({}).{kept}",
                path.display(),
                candidate
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
        ));
        return value;
    }

    let value = fallback();
    let _ = save_pretty(path, &value);
    notices.push(Notice::new(
        "error",
        format!("Started with an empty {label}"),
        format!(
            "{} wouldn't parse — {parse_error} — and no backup could be read either. \
             2DO started with an empty {label} so you can carry on.{kept}",
            path.display()
        ),
    ));
    value
}

fn empty_workspace() -> Workspace {
    Workspace {
        schema: 2,
        generated: now_stamp(),
        source: "started empty after an unreadable store".into(),
        boards: Vec::new(),
        events: Vec::new(),
    }
}

fn empty_state() -> State {
    State {
        schema: 1,
        updated: now_stamp(),
        ..Default::default()
    }
}

/// True if a folder can be written to, tested rather than guessed — a path can
/// exist and still be read-only (an unmounted share, a locked volume).
fn writable(dir: &Path) -> bool {
    let probe = dir.join(".2do-write-test");
    match fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Copy a whole store tree, skipping the lock and any temp files. Used when
/// the store folder moves — the store is now a directory, not two files.
fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let as_str = name.to_string_lossy();
        if as_str == "2do.lock" || as_str.starts_with('.') {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Themes — files in the store, not code
// ---------------------------------------------------------------------------
//
// A theme is one JSON file in `<store>/_themes/`. It carries a `dark` and a
// `light` map of design tokens, which the frontend turns into CSS custom
// properties on :root. Anything it leaves out falls back to the palette
// compiled into index.html, so a theme can be three tokens long and still
// work, and a half-finished one can never render the app unusable.
//
// Theme files are meant to be shared, which makes a downloaded one untrusted
// input on its way into a stylesheet. Every name and value is therefore
// filtered here, in the backend, rather than trusted at the point of use:
// see `clean_token` and `clean_value`.

/// The typography a theme asks for. Each is a CSS font stack.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct ThemeFonts {
    /// Logo, board titles, modal headings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<String>,
    /// Everything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui: Option<String>,
    /// Ids, numbers, paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mono: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Theme {
    /// Stable id, and the one the config file records. Defaults to the
    /// filename stem, so a hand-written theme need not repeat itself.
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    fonts: ThemeFonts,
    #[serde(default)]
    dark: HashMap<String, String>,
    #[serde(default)]
    light: HashMap<String, String>,
    /// Filled in by the loader — never read from the file.
    #[serde(default, skip_deserializing)]
    file: String,
    /// True for what 2DO ships: Fascia and Gruvbox Dark (files, rewritten if
    /// deleted) and the compiled-in palettes from Fathom.
    #[serde(default, skip_deserializing)]
    built_in: bool,
}

/// Every theme in the store, plus whatever could not be read. A broken theme
/// is reported rather than skipped silently: the alternative is editing a file
/// and having no idea why nothing changed.
#[derive(Serialize, Debug, Default)]
struct ThemeList {
    themes: Vec<Theme>,
    problems: Vec<String>,
    dir: String,
}

/// A token name is only ever `[a-z0-9-]`, starting with a letter, matching the
/// CSS custom properties the stylesheet declares. Rejecting the rest is what
/// stops a crafted name from closing the declaration it is written into.
///
/// A leading `--` is accepted and stripped: someone writing a theme by hand is
/// copying from CSS, where the name carries the prefix, and the frontend adds
/// it back. Without this, `"--panel-1"` would parse, pass, and then quietly
/// declare `----panel-1` — a token that exists and is never read.
fn clean_token(name: &str) -> Option<String> {
    let n = name.strip_prefix("--").unwrap_or(name);
    let ok = !n.is_empty()
        && n.len() <= 40
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ok.then(|| n.to_string())
}

/// A token value has to be safe to drop into a CSS declaration verbatim.
///
/// The allowed set covers what the palette actually uses — hex colours,
/// rgb()/rgba()/hsl(), linear-gradient(), lengths, and bare keywords — and
/// excludes everything that could break out of the declaration or reach the
/// network: `;` and `}` end it, `{` and `@` start new rules, `url(` and
/// `image-set(` fetch, and a backslash could smuggle any of them back in as
/// an escape.
fn clean_value(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() || v.len() > 200 {
        return None;
    }
    let lower = v.to_ascii_lowercase();
    for bad in ["url(", "image-set(", "expression", "javascript:", "/*", "*/", "\\"] {
        if lower.contains(bad) {
            return None;
        }
    }
    let charset_ok = v.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '#' | '(' | ')' | ',' | '.' | '%' | ' ' | '-' | '+' | '/' | '"' | '\'' | '_')
    });
    // Parens must balance, or a value could leave one open for the next
    // declaration to close.
    let mut depth = 0i32;
    for c in v.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    (charset_ok && depth == 0).then(|| v.to_string())
}

/// Filter a token map, dropping anything that fails the checks above and
/// saying which — a silently ignored token is the worst outcome for someone
/// hand-editing a theme.
fn clean_tokens(
    raw: &HashMap<String, String>,
    which: &str,
    file: &str,
    problems: &mut Vec<String>,
) -> HashMap<String, String> {
    let mut out = HashMap::with_capacity(raw.len());
    let mut rejected: Vec<String> = Vec::new();
    for (name, value) in raw {
        // `_`-prefixed keys are notes, not tokens — the same convention
        // `_templates/` uses. Skipped in silence, since annotating a palette
        // is a thing someone editing by hand will reasonably want to do.
        if name.starts_with('_') {
            continue;
        }
        match (clean_token(name), clean_value(value)) {
            (Some(n), Some(v)) => {
                out.insert(n, v);
            }
            _ => rejected.push(name.clone()),
        }
    }
    if !rejected.is_empty() {
        rejected.sort();
        problems.push(format!(
            "{file}: {which} token(s) ignored — {}. Names must be lower-case letters, digits \
             and hyphens; values are limited to colours, gradients and lengths (no url(), no \
             semicolons or braces).",
            rejected.join(", ")
        ));
    }
    out
}

/// A font stack goes into the same declaration as everything else, so it gets
/// the same treatment.
fn clean_font(stack: &Option<String>) -> Option<String> {
    stack.as_deref().and_then(clean_value)
}

/// The compiled-in palette themes (from Fathom). Same filter as a file.
fn builtin_themes() -> Vec<Theme> {
    let raw: Vec<Theme> = serde_json::from_str(THEMES_BUILTIN).unwrap_or_default();
    raw.into_iter()
        .map(|mut t| {
            let mut sink = Vec::new();
            t.dark = clean_tokens(&t.dark, "dark", "built-in", &mut sink);
            t.light = clean_tokens(&t.light, "light", "built-in", &mut sink);
            t
        })
        .collect()
}

/// A theme as file text: everything but the loader's own bookkeeping.
fn theme_file_text(theme: &Theme) -> Result<String, String> {
    let mut v = serde_json::to_value(theme).map_err(|e| format!("could not encode the theme: {e}"))?;
    if let Some(o) = v.as_object_mut() {
        o.remove("file");
        o.remove("built_in");
        for k in ["author", "description"] {
            if o.get(k).and_then(|x| x.as_str()).is_some_and(str::is_empty) {
                o.remove(k);
            }
        }
        for k in ["dark", "light"] {
            if o.get(k).and_then(|x| x.as_object()).is_some_and(|m| m.is_empty()) {
                o.remove(k);
            }
        }
    }
    serde_json::to_string_pretty(&v)
        .map(|t| t + "\n")
        .map_err(|e| format!("could not encode the theme: {e}"))
}

/// Give a token-only theme mode the short palette Fathom reads, taken from
/// the tokens it already has. Plain hex values only; a mode that already has
/// a palette, or no tokens, is left alone.
fn add_palette(mode: &mut HashMap<String, String>) {
    if mode.is_empty() || (mode.contains_key("background") && mode.contains_key("text")) {
        return;
    }
    let hex = |v: &str| v.starts_with('#') && matches!(v.len(), 4 | 7) && v[1..].chars().all(|c| c.is_ascii_hexdigit());
    for (key, token) in [
        ("background", "panel-1"),
        ("window", "panel-2"),
        ("text", "ink"),
        ("text2", "ink-2"),
        ("text3", "ink-3"),
        ("folder", "info"),
        ("success", "ok"),
        ("warning", "amber"),
        ("danger", "warn"),
    ] {
        if let Some(v) = mode.get(token).filter(|v| hex(v)).cloned() {
            mode.entry(key.to_string()).or_insert(v);
        }
    }
}

/// Turn a theme name into an id / filename stem.
fn theme_id_for(label: &str) -> Option<String> {
    let id: String = label
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let mut id = id.trim_matches('-').to_string();
    while id.contains("--") {
        id = id.replace("--", "-");
    }
    clean_token(&id)
}

/// Lay the shipped themes down inside the store. Written only when missing,
/// so an edited theme is never clobbered — delete one to get it back.
fn ensure_themes(dir: &Path, notices: &mut Vec<Notice>) {
    let tdir = dir.join(THEMES_DIR);
    if fs::create_dir_all(&tdir).is_err() {
        return;
    }
    let mut wrote = Vec::new();
    let shipped = [
        ("fascia.json", THEME_FASCIA),
        ("gruvbox-dark.json", THEME_GRUVBOX_DARK),
    ];
    for (name, body) in shipped {
        let path = tdir.join(name);
        if !path.exists() && write_atomic(&path, body).is_ok() {
            wrote.push(name);
        }
    }
    // Only announce a first run — a single theme reappearing after a delete is
    // the documented way to restore it, and needs no banner.
    if wrote.len() == shipped.len() {
        notices.push(Notice::new(
            "info",
            "Themes added",
            format!(
                "{}/ now holds {}. Copy one, change the colours and it appears in \
                 Preferences — a theme is just a file. Delete one and 2DO writes the \
                 built-in version back on next launch.",
                tdir.display(),
                wrote.join(", ")
            ),
        ));
    }
}

/// Read every `*.json` in `_themes/`, cleaned and sorted by name.
fn load_themes(dir: &Path) -> ThemeList {
    let tdir = dir.join(THEMES_DIR);
    let mut out = ThemeList {
        dir: tdir.to_string_lossy().into_owned(),
        ..Default::default()
    };

    // A missing folder just means no files — the built-ins are still offered.
    let mut files: Vec<PathBuf> = fs::read_dir(&tdir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .collect();
    files.sort();

    for path in files {
        let stem = path
            .file_stem()
            .map(|x| x.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();

        let raw = match fs::read_to_string(&path) {
            Ok(r) => r,
            Err(e) => {
                out.problems.push(format!("{THEMES_DIR}/{name}: {e}"));
                continue;
            }
        };
        let mut theme: Theme = match serde_json::from_str(&raw) {
            Ok(t) => t,
            Err(e) => {
                out.problems.push(format!(
                    "{THEMES_DIR}/{name}: line {}, column {}: {e}",
                    e.line(),
                    e.column()
                ));
                continue;
            }
        };

        // The filename is the fallback for both id and name, so the shortest
        // usable theme file is `{ "dark": { "accent": "#0f0" } }`.
        if clean_token(&theme.id).is_none() {
            theme.id = stem.to_ascii_lowercase().replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        }
        if theme.name.trim().is_empty() {
            theme.name = stem.clone();
        }
        theme.file = path.to_string_lossy().into_owned();
        theme.built_in = matches!(theme.id.as_str(), "fascia" | "gruvbox-dark");
        theme.dark = clean_tokens(&theme.dark, "dark", &format!("{THEMES_DIR}/{name}"), &mut out.problems);
        theme.light = clean_tokens(&theme.light, "light", &format!("{THEMES_DIR}/{name}"), &mut out.problems);
        theme.fonts = ThemeFonts {
            display: clean_font(&theme.fonts.display),
            ui: clean_font(&theme.fonts.ui),
            mono: clean_font(&theme.fonts.mono),
        };

        if theme.dark.is_empty() && theme.light.is_empty() {
            out.problems.push(format!(
                "{THEMES_DIR}/{name}: no usable tokens, so it isn't offered. A theme needs a \
                 \"dark\" or \"light\" object of token names to colours."
            ));
            continue;
        }
        out.themes.push(theme);
    }

    // Duplicate ids would make the config's theme setting ambiguous. Keep the
    // first (files are sorted, so this is stable) and say so.
    let mut seen: Vec<String> = Vec::new();
    let mut kept: Vec<Theme> = Vec::new();
    for t in out.themes.drain(..) {
        if seen.contains(&t.id) {
            out.problems.push(format!(
                "{}: id \u{201c}{}\u{201d} is already used by another theme file, so this one is ignored.",
                t.file, t.id
            ));
            continue;
        }
        seen.push(t.id.clone());
        kept.push(t);
    }
    // The compiled-in palettes, unless a file already claims the id.
    for mut t in builtin_themes() {
        if seen.contains(&t.id) {
            continue;
        }
        t.built_in = true;
        seen.push(t.id.clone());
        kept.push(t);
    }
    kept.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out.themes = kept;
    out
}

// ---------------------------------------------------------------------------
// The lock file — cooperative, never enforced
// ---------------------------------------------------------------------------

fn lock_path(dir: &Path) -> PathBuf {
    dir.join("2do.lock")
}

/// Is this pid a live process? On Unix, signal 0 performs the permission and
/// existence checks without actually sending anything. On Windows there is no
/// equivalent, so the process is opened for the cheapest possible query and its
/// exit code asked for: a live process reports STILL_ACTIVE.
///
/// A wrong answer here is not catastrophic in either direction — the lock is a
/// signal, not a gate — but answering `false` for every pid (which is what a
/// missing implementation does) would silently disable stale-lock warnings, so
/// each platform gets a real test.
fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        pid > 0 && unsafe { libc::kill(pid as i32, 0) } == 0
    }
    #[cfg(windows)]
    {
        // 259. Hard-coded rather than imported: the constant has moved between
        // windows-sys releases, and the value is fixed by the Win32 ABI.
        const STILL_ACTIVE: u32 = 259;

        if pid == 0 {
            return false;
        }
        unsafe {
            // LIMITED_INFORMATION is the least privilege that can read an exit
            // code, so this works without elevation on another user's process.
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let read = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            read && code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

/// Announce that 2DO has the store open.
///
/// A stale lock — one whose process is gone, which is what a crash leaves
/// behind — is cleared without ceremony. A lock must never be able to wedge
/// 2DO out of its own store. A *live* lock is only reported: this is a
/// single-user tool, and the file is a signal to external editors, not a gate.
fn claim_lock(dir: &Path, notices: &mut Vec<Notice>) {
    let path = lock_path(dir);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(prev) = serde_json::from_str::<Lock>(&raw) {
            if prev.pid != std::process::id() && pid_alive(prev.pid) {
                notices.push(Notice::new(
                    "warn",
                    "Another 2DO looks like it's already open",
                    format!(
                        "The store is locked by process {} since {}. 2DO has carried on and taken \
                         the lock — but if both windows are editing, the last save wins.",
                        prev.pid, prev.started
                    ),
                ));
            }
            // Anything else is stale: the process is gone. Clear it silently.
        }
    }

    let me = Lock {
        pid: std::process::id(),
        started: now_stamp(),
        app: "2DO".into(),
    };
    let _ = save_pretty(&path, &me);
}

/// Drop the lock on a clean quit — but only if it is still ours, so we never
/// remove a lock another instance has since claimed.
/// Release the store lock from outside the run loop — used before an update
/// relaunches the app, which skips the normal exit path.
pub(crate) fn release_store_lock(app: &tauri::AppHandle) {
    if let Some(db) = app.try_state::<Mutex<Store>>() {
        if let Ok(s) = db.lock() {
            release_lock(&s.dir);
        }
    }
}

fn release_lock(dir: &Path) {
    let path = lock_path(dir);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(l) = serde_json::from_str::<Lock>(&raw) {
            if l.pid != std::process::id() {
                return;
            }
        }
    }
    let _ = fs::remove_file(&path);
}

// ---------------------------------------------------------------------------
// Change detection — has the file moved under us since we loaded it?
// ---------------------------------------------------------------------------

fn file_mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn stamp_of(t: std::time::SystemTime) -> String {
    chrono::DateTime::<Utc>::from(t).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The sentinel a save returns when the file on disk is newer than the one we
/// loaded. The frontend recognises the prefix and offers reload-vs-overwrite
/// rather than showing it as an error.
const CONFLICT: &str = "CONFLICT";

fn conflict_if_stale(
    kind: &str,
    path: &Path,
    seen: Option<std::time::SystemTime>,
) -> Option<String> {
    let (disk, seen) = (file_mtime(path)?, seen?);
    if disk > seen {
        Some(format!("{CONFLICT}|{kind}|{}", stamp_of(disk)))
    } else {
        None
    }
}

struct Store {
    /// The OS app-data folder. Always exists, always holds config.json.
    config_dir: PathBuf,
    /// The store folder — index.json, projects/, exports/. Relocatable.
    dir: PathBuf,
    /// The project list. Kept deliberately small: it is the one file that
    /// must always be readable for the store to make sense.
    index: Index,
    /// Each project's content and progress, keyed by project id.
    data: HashMap<String, ProjectData>,
    notices: Vec<Notice>,
    index_seen: Option<std::time::SystemTime>,
}

/// The project the legacy single-project store becomes on first launch.
/// Written once, to both the folder and index.json, so a store migrated under
/// an earlier name keeps working: the index records whatever id it was given.
const MIGRATED_ID: &str = "migrated-tasks";
const MIGRATED_TITLE: &str = "Migrated tasks";

/// What a brand-new store's first project is called. Deliberately separate
/// from MIGRATED_ID: that one names the project a pre-projects store is
/// migrated *into*. This one is only ever used on a
/// machine that has never run 2DO, and so must carry no one's content.
const FIRST_PROJECT_ID: &str = "my-tasks";
const FIRST_PROJECT_TITLE: &str = "My tasks";

impl Store {
    fn index_path(&self) -> PathBuf {
        self.dir.join("index.json")
    }
    fn projects_dir(&self) -> PathBuf {
        self.dir.join("projects")
    }
    fn project_dir(&self, pid: &str) -> PathBuf {
        self.projects_dir().join(pid)
    }
    fn project_tasks(&self, pid: &str) -> PathBuf {
        self.project_dir(pid).join("tasks.json")
    }
    fn project_state(&self, pid: &str) -> PathBuf {
        self.project_dir(pid).join("state.json")
    }
    /// Backups live *inside* each project, so a project folder is a complete,
    /// self-contained thing to copy — and so backup names never need to encode
    /// which project they belong to.
    fn project_backups(&self, pid: &str) -> PathBuf {
        self.project_dir(pid).join("backups")
    }
    fn backups_dir(&self) -> PathBuf {
        self.dir.join("backups")
    }
    fn exports_dir(&self) -> PathBuf {
        self.dir.join("exports")
    }
    fn templates_dir(&self) -> PathBuf {
        self.dir.join(TEMPLATES_DIR)
    }
    fn themes_dir(&self) -> PathBuf {
        self.dir.join(THEMES_DIR)
    }

    /// The skeleton a new project is built from: the editable copy in the
    /// store if it parses, otherwise the one baked into the binary. A broken
    /// template is reported rather than silently bypassed — otherwise you'd
    /// edit it, see no effect, and have no idea why.
    fn new_project_skeleton(&self) -> Result<Workspace, String> {
        let path = self.templates_dir().join("tasks.json");
        match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
                format!(
                    "{} isn't valid JSON, so a new project can't be built from it — \
                     line {}, column {}: {e}. Fix it, or delete it and 2DO will write \
                     the built-in template back on next launch.",
                    path.display(),
                    e.line(),
                    e.column()
                )
            }),
            Err(_) => serde_json::from_str(TEMPLATE_TASKS)
                .map_err(|e| format!("the built-in project template is broken: {e}")),
        }
    }

    /// The project the UI has open, falling back to the first live one.
    fn current(&self) -> Result<String, String> {
        if !self.index.current.is_empty() && self.data.contains_key(&self.index.current) {
            return Ok(self.index.current.clone());
        }
        self.index
            .projects
            .iter()
            .find(|p| !p.archived)
            .or_else(|| self.index.projects.first())
            .map(|p| p.id.clone())
            .ok_or_else(|| "this store has no projects yet".to_string())
    }

    fn project(&self, pid: &str) -> Result<&ProjectData, String> {
        self.data
            .get(pid)
            .ok_or_else(|| format!("no project with id \u{201c}{pid}\u{201d}"))
    }
    fn project_mut(&mut self, pid: &str) -> Result<&mut ProjectData, String> {
        self.data
            .get_mut(pid)
            .ok_or_else(|| format!("no project with id \u{201c}{pid}\u{201d}"))
    }

    /// Which project owns this board / section / task id. Ids are unique
    /// across the whole store, so a bare id is enough to locate anything —
    /// which is also what makes `2do://task/<id>` work across projects.
    fn owner_of_board(&self, id: &str) -> Option<String> {
        self.data
            .iter()
            .find(|(_, d)| d.content.boards.iter().any(|b| b.id == id))
            .map(|(k, _)| k.clone())
    }
    fn owner_of_section(&self, id: &str) -> Option<String> {
        self.data
            .iter()
            .find(|(_, d)| {
                d.content
                    .boards
                    .iter()
                    .any(|b| b.sections.iter().any(|x| x.id == id))
            })
            .map(|(k, _)| k.clone())
    }
    fn owner_of_task(&self, id: &str) -> Option<String> {
        self.data
            .iter()
            .find(|(_, d)| {
                d.content.boards.iter().any(|b| {
                    b.sections
                        .iter()
                        .any(|s| s.tasks.iter().any(|t| t.id == id))
                })
            })
            .map(|(k, _)| k.clone())
    }

    fn owner_of_event(&self, id: &str) -> Option<String> {
        self.data
            .iter()
            .find(|(_, d)| d.content.events.iter().any(|e| e.id == id))
            .map(|(k, _)| k.clone())
    }

    /// Open the store: migrate a pre-projects layout if we find one, read the
    /// index, then read every project. Never fails on bad content.
    fn open(config_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("could not create {}: {e}", config_dir.display()))?;

        let cfg = read_config(&config_dir);
        let mut notices: Vec<Notice> = Vec::new();

        // A configured folder that isn't there — an external disk not mounted,
        // a synced folder not yet pulled down. Falling back keeps 2DO usable,
        // but it must SAY so: the default folder still holds the copy left
        // behind by the move, so a silent fallback would look like the ticks
        // had rolled back rather than that the real store is offline.
        let dir = match cfg.store_dir.as_ref() {
            Some(p) if Path::new(p).is_dir() => PathBuf::from(p),
            Some(p) => {
                notices.push(Notice::new(
                    "error",
                    "Store folder unreachable",
                    format!(
                        "2DO's store folder is set to {p}, but that folder isn't reachable. \
                         Using the default folder for now — reconnect it, or pick a new \
                         location. Nothing has been deleted."
                    ),
                ));
                config_dir.clone()
            }
            None => config_dir.clone(),
        };
        fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;

        ensure_templates(&dir, &mut notices);
        ensure_themes(&dir, &mut notices);
        migrate_to_projects(&dir, &mut notices)?;

        // First run of all: seed one project from the bundled content.
        let index_path = dir.join("index.json");
        if !index_path.exists() {
            seed_first_project(&dir, &mut notices)?;
        }

        let mut index: Index =
            load_recoverable(&index_path, &dir.join("backups"), "project list", Index::default, &mut notices);
        if index.schema < 2 {
            index.schema = 2;
        }

        // Read every project. A project whose folder has gone is reported and
        // skipped rather than taking the whole store down with it.
        let mut data: HashMap<String, ProjectData> = HashMap::new();
        let mut missing: Vec<String> = Vec::new();
        for proj in &index.projects {
            let pdir = dir.join("projects").join(&proj.id);
            if !pdir.is_dir() {
                missing.push(proj.title.clone());
                continue;
            }
            let backups = pdir.join("backups");
            let content: Workspace = load_recoverable(
                &pdir.join("tasks.json"),
                &backups,
                &format!("content of “{}”", proj.title),
                empty_workspace,
                &mut notices,
            );
            let state_path = pdir.join("state.json");
            let state: State = if state_path.exists() {
                load_recoverable(
                    &state_path,
                    &backups,
                    &format!("ticks and notes of “{}”", proj.title),
                    empty_state,
                    &mut notices,
                )
            } else {
                empty_state()
            };
            data.insert(
                proj.id.clone(),
                ProjectData {
                    tasks_seen: file_mtime(&pdir.join("tasks.json")),
                    state_seen: file_mtime(&state_path),
                    content,
                    state,
                },
            );
        }
        if !missing.is_empty() {
            notices.push(Notice::new(
                "error",
                "Project folders missing",
                format!(
                    "The project list names {} whose folder isn't in projects/: {}. \
                     They have been left in the list — restore the folder and relaunch, \
                     or archive the project.",
                    if missing.len() == 1 { "a project" } else { "projects" },
                    missing.join(", ")
                ),
            ));
        }

        claim_lock(&dir, &mut notices);
        let index_seen = file_mtime(&index_path);

        Ok(Store {
            config_dir,
            dir,
            index,
            data,
            notices,
            index_seen,
        })
    }

    // --- writing -----------------------------------------------------------

    fn save_index(&mut self) -> Result<(), String> {
        self.index.generated = now_stamp();
        let text = serde_json::to_string_pretty(&self.index)
            .map_err(|e| format!("could not encode the project list: {e}"))?;
        back_up(&self.index_path(), &self.backups_dir());
        write_atomic(&self.index_path(), &(text + "\n"))?;
        self.index_seen = file_mtime(&self.index_path());
        Ok(())
    }

    fn save_content_inner(&mut self, pid: &str, force: bool) -> Result<(), String> {
        let path = self.project_tasks(pid);
        if !force {
            let seen = self.project(pid)?.tasks_seen;
            if let Some(c) = conflict_if_stale("tasks", &path, seen) {
                return Err(c);
            }
        }
        let backups = self.project_backups(pid);
        let text = {
            let d = self.project_mut(pid)?;
            d.content.generated = now_stamp();
            serde_json::to_string_pretty(&d.content)
                .map_err(|e| format!("could not encode content: {e}"))?
        };
        back_up(&path, &backups);
        write_atomic(&path, &(text + "\n"))?;
        let seen = file_mtime(&path);
        self.project_mut(pid)?.tasks_seen = seen;
        Ok(())
    }

    fn save_progress_inner(&mut self, pid: &str, force: bool) -> Result<(), String> {
        let path = self.project_state(pid);
        if !force {
            let seen = self.project(pid)?.state_seen;
            if let Some(c) = conflict_if_stale("state", &path, seen) {
                return Err(c);
            }
        }
        let backups = self.project_backups(pid);
        let text = {
            let d = self.project_mut(pid)?;
            d.state.updated = now_stamp();
            serde_json::to_string_pretty(&d.state)
                .map_err(|e| format!("could not encode state: {e}"))?
        };
        back_up(&path, &backups);
        write_atomic(&path, &(text + "\n"))?;
        let seen = file_mtime(&path);
        self.project_mut(pid)?.state_seen = seen;
        Ok(())
    }

    fn save_content(&mut self, pid: &str) -> Result<(), String> {
        self.save_content_inner(pid, false)
    }
    fn save_progress(&mut self, pid: &str) -> Result<(), String> {
        self.save_progress_inner(pid, false)
    }

    /// Every id in use anywhere in the store, so a new one can be made unique
    /// across projects — not just within one.
    fn all_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.index.projects.iter().map(|p| p.id.clone()).collect();
        for d in self.data.values() {
            for b in &d.content.boards {
                ids.push(b.id.clone());
                for s in &b.sections {
                    ids.push(s.id.clone());
                    for t in &s.tasks {
                        ids.push(t.id.clone());
                    }
                }
            }
            for e in &d.content.events {
                ids.push(e.id.clone());
            }
        }
        ids
    }

    /// A stable, readable id derived from the title, uniquified against the
    /// whole store. Ids are the anchor for progress, so they are generated
    /// once and never rewritten when a title changes.
    fn mint_id(&self, title: &str, fallback: &str) -> String {
        let base = slugify(title, fallback);
        let taken = self.all_ids();
        if !taken.iter().any(|x| x == &base) {
            return base;
        }
        let mut n = 2u32;
        loop {
            let cand = format!("{base}-{n}");
            if !taken.iter().any(|x| x == &cand) {
                return cand;
            }
            n += 1;
        }
    }
}

/// Give every board, section and task in `boards` a fresh id that is unique
/// across the whole store, carrying any progress across with it. Used when a
/// project is built from the template and when one is imported — both start
/// from ids that may already be in use.
fn remint_ids(
    boards: &mut [Board],
    incoming: &mut HashMap<String, TaskState>,
    taken: &[String],
) -> HashMap<String, TaskState> {
    let mut minted: Vec<String> = Vec::new();
    let fresh = |want: &str, minted: &mut Vec<String>| -> String {
        let base = slugify(want, "item");
        let mut cand = base.clone();
        let mut n = 2u32;
        while taken.iter().any(|x| x == &cand) || minted.iter().any(|x| x == &cand) {
            cand = format!("{base}-{n}");
            n += 1;
        }
        minted.push(cand.clone());
        cand
    };

    let mut carried: HashMap<String, TaskState> = HashMap::new();
    for b in boards.iter_mut() {
        b.id = fresh(&b.id, &mut minted);
        for sec in b.sections.iter_mut() {
            sec.id = fresh(&sec.id, &mut minted);
            for t in sec.tasks.iter_mut() {
                let new_id = fresh(&t.id, &mut minted);
                if let Some(st) = incoming.remove(&t.id) {
                    carried.insert(new_id.clone(), st);
                }
                t.id = new_id;
            }
        }
    }
    carried
}

/// Give every event a fresh store-unique id. Events carry no progress, so
/// there is nothing to move across — only collisions to avoid.
fn remint_events(events: &mut [Event], taken: &[String], also: &[String]) {
    let mut minted: Vec<String> = Vec::new();
    for e in events.iter_mut() {
        let base = slugify(&e.id, "event");
        let mut cand = base.clone();
        let mut n = 2u32;
        while taken.iter().chain(also).chain(minted.iter()).any(|x| x == &cand) {
            cand = format!("{base}-{n}");
            n += 1;
        }
        minted.push(cand.clone());
        e.id = cand;
    }
}

/// Every id in a set of boards, for collision checks against what is minted.
fn board_ids(boards: &[Board]) -> Vec<String> {
    let mut ids = Vec::new();
    for b in boards {
        ids.push(b.id.clone());
        for s in &b.sections {
            ids.push(s.id.clone());
            ids.extend(s.tasks.iter().map(|t| t.id.clone()));
        }
    }
    ids
}

/// Lower-case, hyphenated, safe as both an id and a folder name.
fn slugify(title: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.extend(ch.to_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.truncate(48);
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// Migration: the pre-projects layout -> projects/
// ---------------------------------------------------------------------------

/// Lift a schema-1 store (tasks.json + state.json at the root, a flat list of
/// boards) into the project layout.
///
/// Nothing is deleted. The old files are renamed aside, and the old backups
/// folder is moved wholesale into the new project — so the recovery path keeps
/// its full history across the migration, which is exactly when you'd want it.
fn migrate_to_projects(dir: &Path, notices: &mut Vec<Notice>) -> Result<(), String> {
    let index_path = dir.join("index.json");
    let legacy_tasks = dir.join("tasks.json");
    if index_path.exists() || !legacy_tasks.exists() {
        return Ok(());
    }

    let legacy_state = dir.join("state.json");
    let legacy_backups = dir.join("backups");

    // Recover here too — migrating a broken file would bake the breakage in.
    let mut content: Workspace = load_recoverable(
        &legacy_tasks,
        &legacy_backups,
        "content",
        empty_workspace,
        notices,
    );
    content.schema = 2;
    let state: State = if legacy_state.exists() {
        load_recoverable(
            &legacy_state,
            &legacy_backups,
            "ticks and notes",
            empty_state,
            notices,
        )
    } else {
        empty_state()
    };

    let pdir = dir.join("projects").join(MIGRATED_ID);
    fs::create_dir_all(&pdir).map_err(|e| format!("could not create {}: {e}", pdir.display()))?;
    save_pretty(&pdir.join("tasks.json"), &content)?;
    save_pretty(&pdir.join("state.json"), &state)?;

    // Carry the backup history into the project it belongs to. Names are
    // unchanged (tasks.<stamp>.json), so recovery finds them as-is.
    if legacy_backups.is_dir() {
        let _ = fs::rename(&legacy_backups, pdir.join("backups"));
    }

    let boards = content.boards.len();
    let index = Index {
        schema: 2,
        generated: now_stamp(),
        current: MIGRATED_ID.to_string(),
        projects: vec![Project {
            id: MIGRATED_ID.to_string(),
            title: MIGRATED_TITLE.to_string(),
            // Generic on purpose. This string is compiled into every copy of
            // the app, and a description naming one organisation's incidents
            // has no business shipping to anyone else.
            desc: "Everything from the pre-projects store, carried across as one project."
                .to_string(),
            order: 0,
            archived: false,
        }],
    };
    save_pretty(&index_path, &index)?;

    // Never delete: keep the originals under an obvious name.
    let kept_tasks = dir.join("tasks.pre-projects.json");
    let kept_state = dir.join("state.pre-projects.json");
    let _ = fs::rename(&legacy_tasks, &kept_tasks);
    if legacy_state.exists() {
        let _ = fs::rename(&legacy_state, &kept_state);
    }

    notices.push(Notice::new(
        "info",
        "Store upgraded to projects",
        format!(
            "Your {boards} boards now live in a project called “{MIGRATED_TITLE}”, at \
             projects/{MIGRATED_ID}/. Task ids, ticks and notes are unchanged. Your \
             previous files were kept as tasks.pre-projects.json and \
             state.pre-projects.json — nothing was deleted."
        ),
    ));
    Ok(())
}

/// Lay the editable templates down beside the store. Written only when
/// missing, so a template you have edited is never clobbered — delete one to
/// get the shipped version back.
fn ensure_templates(dir: &Path, notices: &mut Vec<Notice>) {
    let tdir = dir.join(TEMPLATES_DIR);
    if fs::create_dir_all(&tdir).is_err() {
        return;
    }
    let mut wrote = Vec::new();
    for (name, body) in [("tasks.json", TEMPLATE_TASKS), ("state.json", TEMPLATE_STATE)] {
        let path = tdir.join(name);
        if !path.exists() && write_atomic(&path, body).is_ok() {
            wrote.push(name);
        }
    }
    if wrote.len() == 2 {
        notices.push(Notice::new(
            "info",
            "Project templates added",
            format!(
                "{}/ now holds tasks.json and state.json — the skeletons every new project \
                 is built from. Edit them to change what a new project starts as; delete \
                 one and 2DO writes the built-in version back.",
                tdir.display()
            ),
        ));
    }
}

/// A brand-new store: one project holding the bundled starter content.
fn seed_first_project(dir: &Path, notices: &mut Vec<Notice>) -> Result<(), String> {
    let pdir = dir.join("projects").join(FIRST_PROJECT_ID);
    fs::create_dir_all(&pdir).map_err(|e| format!("could not create {}: {e}", pdir.display()))?;
    if !pdir.join("tasks.json").exists() {
        write_atomic(&pdir.join("tasks.json"), SEED_TASKS)?;
    }
    if !pdir.join("state.json").exists() {
        write_atomic(&pdir.join("state.json"), SEED_STATE)?;
    }
    let index = Index {
        schema: 2,
        generated: now_stamp(),
        current: FIRST_PROJECT_ID.to_string(),
        projects: vec![Project {
            id: FIRST_PROJECT_ID.to_string(),
            title: FIRST_PROJECT_TITLE.to_string(),
            desc: String::new(),
            order: 0,
            archived: false,
        }],
    };
    save_pretty(&dir.join("index.json"), &index)?;
    let _ = notices;
    Ok(())
}

// -- lookup helpers ---------------------------------------------------------

fn board_mut<'a>(ws: &'a mut Workspace, id: &str) -> Result<&'a mut Board, String> {
    ws.boards
        .iter_mut()
        .find(|b| b.id == id)
        .ok_or_else(|| format!("no board with id “{id}”"))
}

fn section_mut<'a>(ws: &'a mut Workspace, id: &str) -> Result<&'a mut Section, String> {
    ws.boards
        .iter_mut()
        .flat_map(|b| b.sections.iter_mut())
        .find(|s| s.id == id)
        .ok_or_else(|| format!("no section with id “{id}”"))
}

fn task_mut<'a>(ws: &'a mut Workspace, id: &str) -> Result<&'a mut Task, String> {
    ws.boards
        .iter_mut()
        .flat_map(|b| b.sections.iter_mut())
        .flat_map(|s| s.tasks.iter_mut())
        .find(|t| t.id == id)
        .ok_or_else(|| format!("no task with id “{id}”"))
}

/// Renumber a list's `order` fields to match its current position.
macro_rules! resequence {
    ($items:expr) => {
        for (i, item) in $items.iter_mut().enumerate() {
            item.order = i;
        }
    };
}

/// Take the store lock. Written against `&Mutex<Store>` rather than the Tauri
/// `State` wrapper so the commands can hand it `&db` and let deref do the work.
fn lock(db: &Mutex<Store>) -> Result<std::sync::MutexGuard<'_, Store>, String> {
    db.lock()
        .map_err(|_| "the store is poisoned — restart 2DO".to_string())
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// The projects, each with its rollup, plus which one is open.
#[tauri::command]
fn load_projects(db: tauri::State<'_, Mutex<Store>>) -> Result<ProjectList, String> {
    let s = lock(&db)?;
    let mut projects: Vec<ProjectSummary> = s
        .index
        .projects
        .iter()
        .map(|p| {
            let (mut boards, mut tasks, mut done) = (0usize, 0usize, 0usize);
            if let Some(d) = s.data.get(&p.id) {
                for b in d.content.boards.iter().filter(|b| !b.archived) {
                    boards += 1;
                    for sec in b.sections.iter().filter(|x| !x.archived) {
                        for t in sec.tasks.iter().filter(|t| !t.archived) {
                            tasks += 1;
                            if d.state.tasks.get(&t.id).map(|x| x.done).unwrap_or(false) {
                                done += 1;
                            }
                        }
                    }
                }
            }
            ProjectSummary {
                id: p.id.clone(),
                title: p.title.clone(),
                desc: p.desc.clone(),
                order: p.order,
                archived: p.archived,
                boards,
                tasks,
                done,
            }
        })
        .collect();
    projects.sort_by_key(|p| p.order);
    Ok(ProjectList {
        projects,
        current: s.current().unwrap_or_default(),
    })
}

/// The open project's boards.
#[tauri::command]
fn load_tasks(db: tauri::State<'_, Mutex<Store>>) -> Result<Workspace, String> {
    let s = lock(&db)?;
    let pid = s.current()?;
    Ok(s.project(&pid)?.content.clone())
}

/// The open project's progress: done + notes per stable task id.
#[tauri::command]
fn load_state(db: tauri::State<'_, Mutex<Store>>) -> Result<State, String> {
    let s = lock(&db)?;
    let pid = s.current()?;
    Ok(s.project(&pid)?.state.clone())
}

/// Where the store lives on disk, for the UI's footer and Reveal action.
#[tauri::command]
fn data_paths(db: tauri::State<'_, Mutex<Store>>) -> Result<Paths, String> {
    let s = lock(&db)?;
    let pid = s.current().unwrap_or_default();
    Ok(Paths {
        dir: s.dir.to_string_lossy().into_owned(),
        tasks: s.project_tasks(&pid).to_string_lossy().into_owned(),
        state: s.project_state(&pid).to_string_lossy().into_owned(),
        backups: s.project_backups(&pid).to_string_lossy().into_owned(),
        exports: s.exports_dir().to_string_lossy().into_owned(),
        config: s.config_dir.join("config.json").to_string_lossy().into_owned(),
        templates: s.templates_dir().to_string_lossy().into_owned(),
        themes: s.themes_dir().to_string_lossy().into_owned(),
        custom: !same_dir(&s.dir, &s.config_dir),
        platform: PLATFORM.to_string(),
        notices: s.notices.clone(),
    })
}

/// Look at a folder before committing to it, so the UI can say what will
/// happen rather than doing something surprising.
#[tauri::command]
fn peek_store(db: tauri::State<'_, Mutex<Store>>, path: String) -> Result<Peek, String> {
    let s = lock(&db)?;
    let dir = PathBuf::from(&path);

    // Either layout counts as "a store is already here": the project index,
    // or a pre-projects tasks.json that would be migrated on open.
    let index_path = dir.join("index.json");
    let legacy = dir.join("tasks.json");
    let has_store = index_path.exists() || legacy.exists();

    let count = if index_path.exists() {
        fs::read_to_string(&index_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Index>(&raw).ok())
            .map(|idx| {
                idx.projects
                    .iter()
                    .filter_map(|p| {
                        fs::read_to_string(dir.join("projects").join(&p.id).join("tasks.json")).ok()
                    })
                    .filter_map(|raw| serde_json::from_str::<Workspace>(&raw).ok())
                    .flat_map(|w| w.boards)
                    .flat_map(|b| b.sections)
                    .map(|sec| sec.tasks.len())
                    .sum()
            })
    } else {
        fs::read_to_string(&legacy)
            .ok()
            .and_then(|raw| serde_json::from_str::<Workspace>(&raw).ok())
            .map(|w| {
                w.boards
                    .iter()
                    .flat_map(|b| b.sections.iter())
                    .map(|sec| sec.tasks.len())
                    .sum()
            })
    };

    Ok(Peek {
        has_store,
        writable: dir.is_dir() && writable(&dir),
        current: same_dir(&dir, &s.dir),
        tasks: count,
    })
}

/// Point the store at another folder — somewhere that gets backed up, say.
/// Pass `None` to go back to the default OS app-data folder.
///
/// Two outcomes, and the UI tells you which before you commit:
///   * the destination already holds a store — 2DO **adopts** it as-is;
///   * it doesn't — the current store is **copied** across, whole tree.
///
/// Either way the old folder stays exactly where it is. Nothing is moved out
/// from under you and nothing is deleted, so a wrong turn is always undoable
/// by pointing the store back.
#[tauri::command]
fn set_store_dir(
    db: tauri::State<'_, Mutex<Store>>,
    path: Option<String>,
) -> Result<StoreMove, String> {
    let mut s = lock(&db)?;

    let target = match &path {
        Some(p) => PathBuf::from(p),
        None => s.config_dir.clone(),
    };
    fs::create_dir_all(&target)
        .map_err(|e| format!("could not create {}: {e}", target.display()))?;
    if !writable(&target) {
        return Err(format!("{} can't be written to.", target.display()));
    }

    let previous = s.dir.clone();
    if same_dir(&target, &previous) {
        return Err("the store is already there.".into());
    }

    // Adopt an existing store; otherwise carry the current one across.
    let adopted = target.join("index.json").exists() || target.join("tasks.json").exists();
    if !adopted {
        copy_tree(&previous, &target).map_err(|e| format!("could not copy the store across: {e}"))?;
    }

    // Record the choice before reloading, so a crash mid-switch still comes
    // back up pointing at the folder that now holds the data.
    // Read-modify-write: the appearance settings live in the same file, and
    // moving the store must not reset them.
    let mut cfg = read_config(&s.config_dir);
    cfg.store_dir = path.map(|_| target.to_string_lossy().into_owned());
    write_config(&s.config_dir, &cfg)?;

    // The lock belongs to whichever folder is live, so hand it across.
    release_lock(&previous);

    // Re-open from scratch: this migrates the destination if it holds a
    // pre-projects store, and reloads every project cleanly.
    let config_dir = s.config_dir.clone();
    *s = Store::open(config_dir)?;

    Ok(StoreMove {
        dir: target.to_string_lossy().into_owned(),
        adopted,
        copied: !adopted,
        left_behind: previous.to_string_lossy().into_owned(),
    })
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

/// Open a different project.
#[tauri::command]
fn set_project(db: tauri::State<'_, Mutex<Store>>, id: String) -> Result<(), String> {
    let mut s = lock(&db)?;
    if !s.data.contains_key(&id) {
        return Err(format!("no project with id “{id}”"));
    }
    s.index.current = id;
    s.save_index()
}

#[tauri::command]
fn create_project(
    db: tauri::State<'_, Mutex<Store>>,
    title: String,
    desc: String,
) -> Result<Project, String> {
    let mut s = lock(&db)?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("a project needs a title".into());
    }
    let id = s.mint_id(&title, "project");
    let project = Project {
        id: id.clone(),
        title: title.clone(),
        desc,
        order: s.index.projects.len(),
        archived: false,
    };

    // Built from _templates/tasks.json, so editing that file changes what a
    // new project starts as. Its placeholder ids are re-minted here, which is
    // why the template can ship with fixed ones.
    let mut content = s.new_project_skeleton()?;
    let taken = s.all_ids();
    let mut none: HashMap<String, TaskState> = HashMap::new();
    remint_ids(&mut content.boards, &mut none, &taken);
    let fresh = board_ids(&content.boards);
    remint_events(&mut content.events, &taken, &fresh);
    content.schema = 2;
    content.generated = now_stamp();
    if content.source.is_empty() {
        content.source = format!("created from {TEMPLATES_DIR}/tasks.json");
    }

    let pdir = s.project_dir(&id);
    fs::create_dir_all(&pdir).map_err(|e| format!("could not create {}: {e}", pdir.display()))?;
    save_pretty(&pdir.join("tasks.json"), &content)?;
    let state = empty_state();
    save_pretty(&pdir.join("state.json"), &state)?;

    s.data.insert(
        id.clone(),
        ProjectData {
            tasks_seen: file_mtime(&pdir.join("tasks.json")),
            state_seen: file_mtime(&pdir.join("state.json")),
            content,
            state,
        },
    );
    s.index.projects.push(project.clone());
    s.index.current = id;
    s.save_index()?;
    Ok(project)
}

#[tauri::command]
fn update_project(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    title: Option<String>,
    desc: Option<String>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    {
        let p = s
            .index
            .projects
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("no project with id “{id}”"))?;
        if let Some(t) = title {
            let t = t.trim().to_string();
            if t.is_empty() {
                return Err("a project needs a title".into());
            }
            p.title = t;
        }
        if let Some(d) = desc {
            p.desc = d;
        }
    }
    s.save_index()
}

/// Archive or restore a project. The folder stays exactly where it is — this
/// only hides it from the switcher.
#[tauri::command]
fn archive_project(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    archived: bool,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    {
        let p = s
            .index
            .projects
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("no project with id “{id}”"))?;
        p.archived = archived;
    }
    if archived && s.index.current == id {
        s.index.current = s
            .index
            .projects
            .iter()
            .find(|p| !p.archived)
            .map(|p| p.id.clone())
            .unwrap_or_default();
    }
    s.save_index()
}

// ---------------------------------------------------------------------------
// Progress
// ---------------------------------------------------------------------------

/// Tick/untick a task and store its note. Keyed by the stable task id, so it
/// survives retitling, reordering, and moving the task to another board — or
/// to another project.
#[tauri::command]
fn save_task_state(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    done: bool,
    notes: String,
) -> Result<String, String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_task(&id)
        .ok_or_else(|| format!("no task with id “{id}”"))?;
    let stamp = now_stamp();
    s.project_mut(&pid)?.state.tasks.insert(
        id,
        TaskState {
            done,
            notes,
            updated: stamp.clone(),
        },
    );
    s.save_progress(&pid)?;
    Ok(stamp)
}

/// Persist the view for the open project: which board, which sections are
/// collapsed, the active filter. Anything left out is kept as-is.
#[tauri::command]
fn save_view(
    db: tauri::State<'_, Mutex<Store>>,
    board: Option<String>,
    collapsed: Option<HashMap<String, bool>>,
    filter: Option<String>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s.current()?;
    {
        let v = &mut s.project_mut(&pid)?.state.view;
        if let Some(b) = board {
            v.board = b;
        }
        if let Some(c) = collapsed {
            v.collapsed = c;
        }
        if let Some(f) = filter {
            v.filter = f;
        }
    }
    s.save_progress(&pid)
}

// ---------------------------------------------------------------------------
// Boards
// ---------------------------------------------------------------------------

#[tauri::command]
fn create_board(
    db: tauri::State<'_, Mutex<Store>>,
    title: String,
    desc: String,
    no: Option<String>,
) -> Result<Board, String> {
    let mut s = lock(&db)?;
    let pid = s.current()?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("a board needs a title".into());
    }
    let id = s.mint_id(&title, "board");
    let section_id = format!("{id}-main");
    let order = s.project(&pid)?.content.boards.len();
    let board = Board {
        id,
        no,
        title,
        desc,
        order,
        archived: false,
        // Every board starts with one unnamed section, so it renders flat until
        // the user actually wants grouping.
        sections: vec![Section {
            id: section_id,
            title: String::new(),
            order: 0,
            archived: false,
            tasks: Vec::new(),
        }],
    };
    s.project_mut(&pid)?.content.boards.push(board.clone());
    s.save_content(&pid)?;
    Ok(board)
}

#[tauri::command]
fn update_board(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    title: Option<String>,
    desc: Option<String>,
    no: Option<String>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_board(&id)
        .ok_or_else(|| format!("no board with id “{id}”"))?;
    {
        let b = board_mut(&mut s.project_mut(&pid)?.content, &id)?;
        if let Some(t) = title {
            let t = t.trim().to_string();
            if t.is_empty() {
                return Err("a board needs a title".into());
            }
            b.title = t;
        }
        if let Some(d) = desc {
            b.desc = d;
        }
        if let Some(n) = no {
            b.no = if n.trim().is_empty() { None } else { Some(n) };
        }
    }
    s.save_content(&pid)
}

/// Archive or restore a board. Never a hard delete — the board and everything
/// under it stays in the file, and its progress stays in state.json.
#[tauri::command]
fn archive_board(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    archived: bool,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_board(&id)
        .ok_or_else(|| format!("no board with id “{id}”"))?;
    board_mut(&mut s.project_mut(&pid)?.content, &id)?.archived = archived;
    s.save_content(&pid)
}

/// Move a whole board to another project, carrying its tasks' ticks and notes
/// across between the two projects' state files.
#[tauri::command]
fn move_board(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    project_id: String,
    index: Option<usize>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let from = s
        .owner_of_board(&id)
        .ok_or_else(|| format!("no board with id “{id}”"))?;
    if !s.data.contains_key(&project_id) {
        return Err(format!("no project with id “{project_id}”"));
    }
    if from == project_id {
        return Err("that board is already in this project.".into());
    }

    // Detach the board, and with it every task id it carries.
    let board = {
        let d = s.project_mut(&from)?;
        let pos = d
            .content
            .boards
            .iter()
            .position(|b| b.id == id)
            .ok_or_else(|| format!("no board with id “{id}”"))?;
        let b = d.content.boards.remove(pos);
        resequence!(d.content.boards);
        b
    };
    let ids: Vec<String> = board
        .sections
        .iter()
        .flat_map(|sec| sec.tasks.iter().map(|t| t.id.clone()))
        .collect();

    // Progress travels with the tasks — it is keyed by task id, and the id
    // does not change, so nothing is stranded.
    let mut carried: HashMap<String, TaskState> = HashMap::new();
    {
        let d = s.project_mut(&from)?;
        for tid in &ids {
            if let Some(st) = d.state.tasks.remove(tid) {
                carried.insert(tid.clone(), st);
            }
        }
    }
    {
        let d = s.project_mut(&project_id)?;
        let at = index.unwrap_or(d.content.boards.len()).min(d.content.boards.len());
        d.content.boards.insert(at, board);
        resequence!(d.content.boards);
        d.state.tasks.extend(carried);
    }

    // Write the destination first: a crash between the two writes then leaves
    // the board in both places rather than in neither.
    s.save_content(&project_id)?;
    s.save_progress(&project_id)?;
    s.save_content(&from)?;
    s.save_progress(&from)
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

#[tauri::command]
fn create_section(
    db: tauri::State<'_, Mutex<Store>>,
    board_id: String,
    title: String,
) -> Result<Section, String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_board(&board_id)
        .ok_or_else(|| format!("no board with id “{board_id}”"))?;
    let id = s.mint_id(&title, "section");
    let order = board_mut(&mut s.project_mut(&pid)?.content, &board_id)?
        .sections
        .len();
    let section = Section {
        id,
        title: title.trim().to_string(),
        order,
        archived: false,
        tasks: Vec::new(),
    };
    board_mut(&mut s.project_mut(&pid)?.content, &board_id)?
        .sections
        .push(section.clone());
    s.save_content(&pid)?;
    Ok(section)
}

#[tauri::command]
fn update_section(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    title: String,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_section(&id)
        .ok_or_else(|| format!("no section with id “{id}”"))?;
    section_mut(&mut s.project_mut(&pid)?.content, &id)?.title = title.trim().to_string();
    s.save_content(&pid)
}

#[tauri::command]
fn archive_section(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    archived: bool,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_section(&id)
        .ok_or_else(|| format!("no section with id “{id}”"))?;
    section_mut(&mut s.project_mut(&pid)?.content, &id)?.archived = archived;
    s.save_content(&pid)
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

#[tauri::command]
fn create_task(
    db: tauri::State<'_, Mutex<Store>>,
    section_id: String,
    title: String,
) -> Result<Task, String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_section(&section_id)
        .ok_or_else(|| format!("no section with id “{section_id}”"))?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("a task needs a title".into());
    }
    let id = s.mint_id(&title, "task");
    let order = section_mut(&mut s.project_mut(&pid)?.content, &section_id)?
        .tasks
        .len();
    let task = Task {
        id,
        no: None,
        title,
        detail: String::new(),
        status: default_status(),
        std: Vec::new(),
        links: Vec::new(),
        due: None,
        order,
        archived: false,
    };
    section_mut(&mut s.project_mut(&pid)?.content, &section_id)?
        .tasks
        .push(task.clone());
    s.save_content(&pid)?;
    Ok(task)
}

/// Edit a task's content. Fields left out are untouched; `id` never changes,
/// so the task keeps its progress across any edit.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn update_task(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    title: Option<String>,
    detail: Option<String>,
    status: Option<String>,
    std: Option<Vec<Std>>,
    links: Option<Vec<Link>>,
    no: Option<String>,
    due: Option<String>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_task(&id)
        .ok_or_else(|| format!("no task with id “{id}”"))?;
    {
        let t = task_mut(&mut s.project_mut(&pid)?.content, &id)?;
        if let Some(v) = title {
            let v = v.trim().to_string();
            if v.is_empty() {
                return Err("a task needs a title".into());
            }
            t.title = v;
        }
        if let Some(v) = detail {
            t.detail = v;
        }
        if let Some(v) = status {
            if !matches!(v.as_str(), "ready" | "progress" | "blocked") {
                return Err(format!("unknown status “{v}”"));
            }
            t.status = v;
        }
        if let Some(v) = std {
            t.std = v;
        }
        if let Some(v) = links {
            t.links = v;
        }
        if let Some(v) = no {
            t.no = if v.trim().is_empty() { None } else { Some(v) };
        }
        if let Some(v) = due {
            t.due = clean_date(&v, "due date")?;
        }
    }
    s.save_content(&pid)
}

#[tauri::command]
fn archive_task(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    archived: bool,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_task(&id)
        .ok_or_else(|| format!("no task with id “{id}”"))?;
    task_mut(&mut s.project_mut(&pid)?.content, &id)?.archived = archived;
    s.save_content(&pid)
}

// ---------------------------------------------------------------------------
// Calendar events
// ---------------------------------------------------------------------------

/// Check an event's dates as a pair: a real start, and an end (if any) that
/// is a real day on or after it. An end equal to the start is dropped.
fn event_dates(date: &str, end: &str) -> Result<(String, Option<String>), String> {
    let date = clean_date(date, "date")?.ok_or("an event needs a date")?;
    let end = clean_date(end, "end date")?;
    match end {
        Some(e) if e < date => Err("the end date is before the start".into()),
        Some(e) if e == date => Ok((date, None)),
        e => Ok((date, e)),
    }
}

/// Add an event to the open project.
#[tauri::command]
fn create_event(
    db: tauri::State<'_, Mutex<Store>>,
    title: String,
    date: String,
    end: Option<String>,
    time: Option<String>,
    detail: Option<String>,
) -> Result<Event, String> {
    let mut s = lock(&db)?;
    let pid = s.current()?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("an event needs a title".into());
    }
    let (date, end) = event_dates(&date, end.as_deref().unwrap_or(""))?;
    let ev = Event {
        id: s.mint_id(&title, "event"),
        title,
        date,
        end,
        time: time.unwrap_or_default().trim().to_string(),
        detail: detail.unwrap_or_default(),
        archived: false,
    };
    s.project_mut(&pid)?.content.events.push(ev.clone());
    s.save_content(&pid)?;
    Ok(ev)
}

/// Edit an event. Every field is sent; the id never changes.
#[tauri::command]
fn update_event(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    title: String,
    date: String,
    end: Option<String>,
    time: Option<String>,
    detail: Option<String>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_event(&id)
        .ok_or_else(|| format!("no event with id “{id}”"))?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("an event needs a title".into());
    }
    let (date, end) = event_dates(&date, end.as_deref().unwrap_or(""))?;
    {
        let ev = s
            .project_mut(&pid)?
            .content
            .events
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| format!("no event with id “{id}”"))?;
        ev.title = title;
        ev.date = date;
        ev.end = end;
        ev.time = time.unwrap_or_default().trim().to_string();
        ev.detail = detail.unwrap_or_default();
    }
    s.save_content(&pid)
}

/// Archive or restore an event. Like everything else, never deleted.
#[tauri::command]
fn archive_event(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    archived: bool,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s
        .owner_of_event(&id)
        .ok_or_else(|| format!("no event with id “{id}”"))?;
    s.project_mut(&pid)?
        .content
        .events
        .iter_mut()
        .find(|e| e.id == id)
        .ok_or_else(|| format!("no event with id “{id}”"))?
        .archived = archived;
    s.save_content(&pid)
}

/// Move a task to another section — possibly in another board, or another
/// project. Its id never changes, so its ticks and notes go with it.
#[tauri::command]
fn move_task(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    section_id: String,
    index: Option<usize>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let from = s
        .owner_of_task(&id)
        .ok_or_else(|| format!("no task with id “{id}”"))?;
    let to = s
        .owner_of_section(&section_id)
        .ok_or_else(|| format!("no section with id “{section_id}”"))?;

    let task = {
        let d = s.project_mut(&from)?;
        let mut taken: Option<Task> = None;
        for b in d.content.boards.iter_mut() {
            for sec in b.sections.iter_mut() {
                if let Some(pos) = sec.tasks.iter().position(|t| t.id == id) {
                    taken = Some(sec.tasks.remove(pos));
                    resequence!(sec.tasks);
                    break;
                }
            }
            if taken.is_some() {
                break;
            }
        }
        taken.ok_or_else(|| format!("no task with id “{id}”"))?
    };

    let carried = if from == to {
        None
    } else {
        s.project_mut(&from)?.state.tasks.remove(&id)
    };

    {
        let d = s.project_mut(&to)?;
        let dest = section_mut(&mut d.content, &section_id)?;
        let at = index.unwrap_or(dest.tasks.len()).min(dest.tasks.len());
        dest.tasks.insert(at, task);
        resequence!(dest.tasks);
        if let Some(st) = carried {
            d.state.tasks.insert(id.clone(), st);
        }
    }

    s.save_content(&to)?;
    if from != to {
        s.save_progress(&to)?;
        s.save_content(&from)?;
        s.save_progress(&from)?;
    }
    Ok(())
}

/// Move a section to another board, tasks and all — across projects if needed.
#[tauri::command]
fn move_section(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    board_id: String,
    index: Option<usize>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let from = s
        .owner_of_section(&id)
        .ok_or_else(|| format!("no section with id “{id}”"))?;
    let to = s
        .owner_of_board(&board_id)
        .ok_or_else(|| format!("no board with id “{board_id}”"))?;

    let section = {
        let d = s.project_mut(&from)?;
        let mut taken: Option<Section> = None;
        for b in d.content.boards.iter_mut() {
            if let Some(pos) = b.sections.iter().position(|x| x.id == id) {
                taken = Some(b.sections.remove(pos));
                resequence!(b.sections);
                break;
            }
        }
        taken.ok_or_else(|| format!("no section with id “{id}”"))?
    };

    let ids: Vec<String> = section.tasks.iter().map(|t| t.id.clone()).collect();
    let mut carried: HashMap<String, TaskState> = HashMap::new();
    if from != to {
        let d = s.project_mut(&from)?;
        for tid in &ids {
            if let Some(st) = d.state.tasks.remove(tid) {
                carried.insert(tid.clone(), st);
            }
        }
    }

    {
        let d = s.project_mut(&to)?;
        let dest = board_mut(&mut d.content, &board_id)?;
        let at = index.unwrap_or(dest.sections.len()).min(dest.sections.len());
        dest.sections.insert(at, section);
        resequence!(dest.sections);
        d.state.tasks.extend(carried);
    }

    s.save_content(&to)?;
    if from != to {
        s.save_progress(&to)?;
        s.save_content(&from)?;
        s.save_progress(&from)?;
    }
    Ok(())
}

/// Reorder projects, boards, a board's sections, or a section's tasks, by
/// handing back the ids in their new order. `kind` is
/// "project" | "board" | "section" | "task"; `parent` is the board id (for
/// sections) or section id (for tasks), unused for projects and boards.
#[tauri::command]
fn reorder(
    db: tauri::State<'_, Mutex<Store>>,
    kind: String,
    parent: Option<String>,
    ids: Vec<String>,
) -> Result<(), String> {
    let mut s = lock(&db)?;
    let rank = |id: &str| ids.iter().position(|x| x == id).unwrap_or(usize::MAX);

    match kind.as_str() {
        "project" => {
            s.index.projects.sort_by_key(|p| rank(&p.id));
            resequence!(s.index.projects);
            return s.save_index();
        }
        "board" => {
            let pid = s.current()?;
            let d = s.project_mut(&pid)?;
            d.content.boards.sort_by_key(|b| rank(&b.id));
            resequence!(d.content.boards);
            s.save_content(&pid)
        }
        "section" => {
            let bid = parent.ok_or("reordering sections needs the board id")?;
            let pid = s
                .owner_of_board(&bid)
                .ok_or_else(|| format!("no board with id “{bid}”"))?;
            let b = board_mut(&mut s.project_mut(&pid)?.content, &bid)?;
            b.sections.sort_by_key(|x| rank(&x.id));
            resequence!(b.sections);
            s.save_content(&pid)
        }
        "task" => {
            let sid = parent.ok_or("reordering tasks needs the section id")?;
            let pid = s
                .owner_of_section(&sid)
                .ok_or_else(|| format!("no section with id “{sid}”"))?;
            let sec = section_mut(&mut s.project_mut(&pid)?.content, &sid)?;
            sec.tasks.sort_by_key(|x| rank(&x.id));
            resequence!(sec.tasks);
            s.save_content(&pid)
        }
        other => Err(format!("can't reorder “{other}”")),
    }
}

// ---------------------------------------------------------------------------
// Exports and sharing (derived — the store stays the master)
// ---------------------------------------------------------------------------

/// The display number for a task: its own if it carries one, else the board's
/// prefix plus its position, so 1.6 / 8.11 / X.4 keep meaning what they did.
fn display_no(board: &Board, task: &Task, index: usize) -> String {
    if let Some(n) = &task.no {
        return n.clone();
    }
    match &board.no {
        Some(prefix) => format!("{prefix}.{}", index + 1),
        None => format!("{}", index + 1),
    }
}

fn write_export(store: &Store, name: &str, text: &str) -> Result<String, String> {
    let dir = store.exports_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let path = dir.join(name);
    write_atomic(&path, text)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Projects in display order, skipping archived ones.
fn live_projects(s: &Store) -> Vec<Project> {
    let mut ps: Vec<Project> = s
        .index
        .projects
        .iter()
        .filter(|p| !p.archived)
        .cloned()
        .collect();
    ps.sort_by_key(|p| p.order);
    ps
}

/// The notes export, in the shape the legacy board produced: every task that
/// is ticked or carries a note, under its board heading, grouped by project.
#[tauri::command]
fn export_notes(db: tauri::State<'_, Mutex<Store>>) -> Result<Export, String> {
    let s = lock(&db)?;
    let mut out = format!(
        "2DO — Notes export ({})\n\n",
        Local::now().format("%d/%m/%Y, %H:%M:%S")
    );

    for proj in live_projects(&s) {
        let Ok(d) = s.project(&proj.id) else { continue };
        let mut body = String::new();
        for board in d.content.boards.iter().filter(|b| !b.archived) {
            let mut rows = String::new();
            for section in board.sections.iter().filter(|x| !x.archived) {
                let live: Vec<&Task> = section.tasks.iter().filter(|t| !t.archived).collect();
                for (i, task) in live.iter().enumerate() {
                    let st = d.state.tasks.get(&task.id);
                    let done = st.map(|x| x.done).unwrap_or(false);
                    let note = st.map(|x| x.notes.as_str()).unwrap_or("");
                    if !done && note.is_empty() {
                        continue;
                    }
                    rows.push_str(&format!(
                        "{} {} {}\n",
                        if done { "[x]" } else { "[ ]" },
                        display_no(board, task, i),
                        task.title
                    ));
                    if !note.is_empty() {
                        rows.push_str(&format!("    note: {}\n", note.replace('\n', "\n    ")));
                    }
                }
            }
            if rows.is_empty() {
                continue;
            }
            let heading = match &board.no {
                Some(n) => format!("## {n} · {}", board.title),
                None => format!("## {}", board.title),
            };
            body.push_str(&format!("{heading}\n{rows}\n"));
        }
        if !body.is_empty() {
            out.push_str(&format!("# {}\n\n{body}", proj.title));
        }
    }

    let name = format!("2DO_Notes_{}.txt", Local::now().format("%Y-%m-%d"));
    let path = write_export(&s, &name, &out)?;
    Ok(Export { text: out, path })
}

/// Render one project as Markdown.
fn markdown_for(d: &ProjectData, proj: &Project, out: &mut String) {
    out.push_str(&format!("## {}\n\n", proj.title));
    if !proj.desc.is_empty() {
        out.push_str(&format!("_{}_\n\n", proj.desc));
    }
    for board in d.content.boards.iter().filter(|b| !b.archived) {
        let heading = match &board.no {
            Some(n) => format!("### {n} · {}", board.title),
            None => format!("### {}", board.title),
        };
        out.push_str(&format!("{heading}\n\n"));
        if !board.desc.is_empty() {
            out.push_str(&format!("_{}_\n\n", board.desc));
        }
        for section in board.sections.iter().filter(|x| !x.archived) {
            if !section.title.is_empty() {
                out.push_str(&format!("#### {}\n\n", section.title));
            }
            let live: Vec<&Task> = section.tasks.iter().filter(|t| !t.archived).collect();
            for (i, task) in live.iter().enumerate() {
                let st = d.state.tasks.get(&task.id);
                let done = st.map(|x| x.done).unwrap_or(false);
                let note = st.map(|x| x.notes.as_str()).unwrap_or("");

                out.push_str(&format!(
                    "##### {} {} — {}\n\n",
                    if done { "[x]" } else { "[ ]" },
                    display_no(board, task, i),
                    task.title
                ));

                let status = match task.status.as_str() {
                    "blocked" => "Blocked",
                    "progress" => "In progress",
                    _ => "Ready / done-able",
                };
                out.push_str(&format!("**Status:** {status}"));
                if let Some(due) = &task.due {
                    out.push_str(&format!("  ·  **Due:** {due}"));
                }
                if !task.std.is_empty() {
                    let chips: Vec<String> = task
                        .std
                        .iter()
                        .map(|c| match c.scheme.as_str() {
                            "9001" => format!("`ISO 9001 {}`", c.clause),
                            "27001" => format!("`ISO 27001 {}`", c.clause),
                            _ => format!("`{}`", c.clause),
                        })
                        .collect();
                    out.push_str(&format!("  ·  **Clauses:** {}", chips.join(" ")));
                }
                out.push_str("\n\n");

                if !task.detail.is_empty() {
                    out.push_str(&format!("{}\n\n", task.detail));
                }
                for l in &task.links {
                    out.push_str(&format!("- [{}]({})\n", l.label, l.url));
                }
                if !task.links.is_empty() {
                    out.push('\n');
                }
                if !note.is_empty() {
                    out.push_str(&format!("> **Note:** {}\n\n", note.replace('\n', "\n> ")));
                }
            }
        }
    }
    let mut events: Vec<&Event> = d.content.events.iter().filter(|e| !e.archived).collect();
    if !events.is_empty() {
        events.sort_by(|a, b| (&a.date, &a.time).cmp(&(&b.date, &b.time)));
        out.push_str("### Events\n\n");
        for e in events {
            let when = match &e.end {
                Some(end) => format!("{} → {end}", e.date),
                None => e.date.clone(),
            };
            let time = if e.time.is_empty() { String::new() } else { format!(" {}", e.time) };
            out.push_str(&format!("- **{when}{time}** — {}", e.title));
            if !e.detail.is_empty() {
                out.push_str(&format!(": {}", e.detail.replace('\n', " ")));
            }
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str("---\n\n");
}

/// The whole store as a Markdown hand-off document, grouped by project.
#[tauri::command]
fn export_markdown(db: tauri::State<'_, Mutex<Store>>) -> Result<Export, String> {
    let s = lock(&db)?;
    let projects = live_projects(&s);

    let (mut total, mut done_count) = (0usize, 0usize);
    for p in &projects {
        if let Ok(d) = s.project(&p.id) {
            for b in d.content.boards.iter().filter(|b| !b.archived) {
                for sec in b.sections.iter().filter(|x| !x.archived) {
                    for t in sec.tasks.iter().filter(|t| !t.archived) {
                        total += 1;
                        if d.state.tasks.get(&t.id).map(|x| x.done).unwrap_or(false) {
                            done_count += 1;
                        }
                    }
                }
            }
        }
    }

    let mut out = String::new();
    out.push_str("# 2DO\n\n");
    out.push_str(&format!(
        "Generated {} · {done_count}/{total} complete · {} project{}\n\n",
        Local::now().format("%d %B %Y, %H:%M"),
        projects.len(),
        if projects.len() == 1 { "" } else { "s" }
    ));
    out.push_str(
        "> Derived export — regenerated from 2DO's store, which is the master.\n\
         > Edits made here are not read back; make them in the app.\n\n---\n\n",
    );
    for p in &projects {
        if let Ok(d) = s.project(&p.id) {
            markdown_for(d, p, &mut out);
        }
    }

    let name = format!("2DO_Programme_{}.md", Local::now().format("%Y-%m-%d"));
    let path = write_export(&s, &name, &out)?;
    Ok(Export { text: out, path })
}

/// Export one project as a single self-contained file, to hand to someone
/// else. `include_progress` decides whether your ticks and notes travel with
/// it — the reason content and progress are separate files in the first place.
#[tauri::command]
fn share_project(
    db: tauri::State<'_, Mutex<Store>>,
    id: String,
    include_progress: bool,
) -> Result<Export, String> {
    let s = lock(&db)?;
    let proj = s
        .index
        .projects
        .iter()
        .find(|p| p.id == id)
        .cloned()
        .ok_or_else(|| format!("no project with id “{id}”"))?;
    let d = s.project(&id)?;

    let bundle = Bundle {
        schema: 2,
        exported: now_stamp(),
        project: proj.clone(),
        boards: d.content.boards.clone(),
        events: d.content.events.clone(),
        state: if include_progress {
            Some(d.state.tasks.clone())
        } else {
            None
        },
    };
    let text = serde_json::to_string_pretty(&bundle)
        .map_err(|e| format!("could not encode the project: {e}"))?
        + "\n";

    let name = format!(
        "2DO_{}_{}.2do.json",
        slugify(&proj.title, "project"),
        Local::now().format("%Y-%m-%d")
    );
    let path = write_export(&s, &name, &text)?;
    Ok(Export { text: String::new(), path })
}

/// Read a shared project file back in as a NEW project. Never merges into an
/// existing one — ids that clash are given fresh ones, so importing can't
/// disturb what you already have.
#[tauri::command]
fn import_project(db: tauri::State<'_, Mutex<Store>>, path: String) -> Result<Project, String> {
    let mut s = lock(&db)?;
    let raw = fs::read_to_string(&path).map_err(|e| format!("could not read {path}: {e}"))?;
    let bundle: Bundle =
        serde_json::from_str(&raw).map_err(|e| format!("{path} is not a 2DO project file: {e}"))?;

    let taken = s.all_ids();
    let pid = {
        let base = slugify(&bundle.project.id, "project");
        let mut cand = base.clone();
        let mut n = 2u32;
        while taken.iter().any(|x| x == &cand) {
            cand = format!("{base}-{n}");
            n += 1;
        }
        cand
    };

    // Remap every id that would collide, carrying the shared progress with it.
    let mut boards = bundle.boards.clone();
    let mut state_in = bundle.state.clone().unwrap_or_default();
    let mut taken_plus = taken.clone();
    taken_plus.push(pid.clone());
    let state_out = remint_ids(&mut boards, &mut state_in, &taken_plus);
    let mut events = bundle.events.clone();
    let fresh = board_ids(&boards);
    remint_events(&mut events, &taken_plus, &fresh);

    let title = {
        let base = bundle.project.title.trim();
        if base.is_empty() { "Imported project".to_string() } else { base.to_string() }
    };
    let project = Project {
        id: pid.clone(),
        title,
        desc: bundle.project.desc.clone(),
        order: s.index.projects.len(),
        archived: false,
    };

    let content = Workspace {
        schema: 2,
        generated: now_stamp(),
        source: format!("imported from {path}"),
        boards,
        events,
    };
    let state = State {
        schema: 1,
        updated: now_stamp(),
        tasks: state_out,
        view: View::default(),
    };

    let pdir = s.project_dir(&pid);
    fs::create_dir_all(&pdir).map_err(|e| format!("could not create {}: {e}", pdir.display()))?;
    save_pretty(&pdir.join("tasks.json"), &content)?;
    save_pretty(&pdir.join("state.json"), &state)?;

    s.data.insert(
        pid.clone(),
        ProjectData {
            tasks_seen: file_mtime(&pdir.join("tasks.json")),
            state_seen: file_mtime(&pdir.join("state.json")),
            content,
            state,
        },
    );
    s.index.projects.push(project.clone());
    s.index.current = pid;
    s.save_index()?;
    Ok(project)
}

// ---------------------------------------------------------------------------
// Conflict resolution and integrity
// ---------------------------------------------------------------------------

/// Throw away what's in memory and re-read the store from disk. The answer to
/// "something else edited this while 2DO was open, and the disk copy is the
/// one I want".
#[tauri::command]
fn reload_store(db: tauri::State<'_, Mutex<Store>>) -> Result<(), String> {
    let mut s = lock(&db)?;
    let config_dir = s.config_dir.clone();
    let fresh = Store::open(config_dir)?;
    *s = fresh;
    Ok(())
}

/// Write the in-memory version over a file that changed on disk, discarding
/// the external edit. Only ever reached through the conflict prompt.
#[tauri::command]
fn force_save(db: tauri::State<'_, Mutex<Store>>, which: String) -> Result<(), String> {
    let mut s = lock(&db)?;
    let pid = s.current()?;
    match which.as_str() {
        "tasks" => s.save_content_inner(&pid, true),
        "state" => s.save_progress_inner(&pid, true),
        other => Err(format!("unknown store file “{other}”")),
    }
}

/// Clear the launch notices once the user has read the banner.
#[tauri::command]
fn dismiss_notices(db: tauri::State<'_, Mutex<Store>>) -> Result<(), String> {
    lock(&db)?.notices.clear();
    Ok(())
}

/// Walk the parsed JSON reporting precise, addressable problems. Done against
/// `Value` rather than the typed structs because serde's own message for a
/// missing field names the field but not *which* of ninety tasks lacks it.
fn structural_checks(
    root: &serde_json::Value,
    label: &str,
    problems: &mut Vec<String>,
    ids: &mut Vec<String>,
) {
    let want_str =
        |obj: &serde_json::Value, key: &str, at: &str, out: &mut Vec<String>| -> Option<String> {
            match obj.get(key) {
                Some(serde_json::Value::String(s)) => Some(s.clone()),
                Some(_) => {
                    out.push(format!("{at}: \"{key}\" is not a string"));
                    None
                }
                None => {
                    out.push(format!("{at}: missing \"{key}\""));
                    None
                }
            }
        };

    let boards = match root.get("boards") {
        Some(serde_json::Value::Array(b)) => b.clone(),
        Some(_) => {
            problems.push(format!("{label}: \"boards\" is present but is not an array"));
            return;
        }
        None => Vec::new(),
    };

    for (bi, board) in boards.iter().enumerate() {
        let at = format!("{label} boards[{bi}]");
        if let Some(id) = want_str(board, "id", &at, problems) {
            ids.push(id);
        }
        want_str(board, "title", &at, problems);

        let sections = match board.get("sections") {
            Some(serde_json::Value::Array(x)) => x.clone(),
            Some(_) => {
                problems.push(format!("{at}: \"sections\" is not an array"));
                continue;
            }
            None => Vec::new(),
        };
        for (si, section) in sections.iter().enumerate() {
            let at = format!("{label} boards[{bi}].sections[{si}]");
            if let Some(id) = want_str(section, "id", &at, problems) {
                ids.push(id);
            }
            let tasks = match section.get("tasks") {
                Some(serde_json::Value::Array(x)) => x.clone(),
                Some(_) => {
                    problems.push(format!("{at}: \"tasks\" is not an array"));
                    continue;
                }
                None => Vec::new(),
            };
            for (ti, task) in tasks.iter().enumerate() {
                let at = format!("{label} boards[{bi}].sections[{si}].tasks[{ti}]");
                if let Some(id) = want_str(task, "id", &at, problems) {
                    ids.push(id);
                }
                want_str(task, "title", &at, problems);
                if let Some(serde_json::Value::String(st)) = task.get("status") {
                    if !matches!(st.as_str(), "ready" | "progress" | "blocked") {
                        problems.push(format!(
                            "{at}: status \"{st}\" is not ready/progress/blocked — it will render with no pill"
                        ));
                    }
                }
                match task.get("due") {
                    None | Some(serde_json::Value::Null) => {}
                    Some(serde_json::Value::String(d)) if valid_date(d) => {}
                    Some(other) => problems.push(format!(
                        "{at}: due {other} is not a YYYY-MM-DD date — it won't show on the calendar"
                    )),
                }
            }
        }
    }

    let events = match root.get("events") {
        Some(serde_json::Value::Array(e)) => e.clone(),
        Some(_) => {
            problems.push(format!("{label}: \"events\" is present but is not an array"));
            return;
        }
        None => Vec::new(),
    };
    for (ei, ev) in events.iter().enumerate() {
        let at = format!("{label} events[{ei}]");
        if let Some(id) = want_str(ev, "id", &at, problems) {
            ids.push(id);
        }
        want_str(ev, "title", &at, problems);
        let start = want_str(ev, "date", &at, problems);
        if let Some(d) = &start {
            if !valid_date(d) {
                problems.push(format!("{at}: date \"{d}\" is not a YYYY-MM-DD date"));
            }
        }
        match ev.get("end") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(e)) if valid_date(e) => {
                if start.as_deref().is_some_and(|d| e.as_str() < d) {
                    problems.push(format!("{at}: end \"{e}\" is before its date"));
                }
            }
            Some(other) => problems.push(format!("{at}: end {other} is not a YYYY-MM-DD date")),
        }
    }
}

/// Run every integrity check against the store **on disk** — not against what
/// the app has in memory. That's the point: it answers "is it safe to relaunch
/// after the edit I just made".
fn validate_at(dir: &Path) -> Validation {
    let mut checks: Vec<Check> = Vec::new();
    let index_path = dir.join("index.json");
    let legacy_tasks = dir.join("tasks.json");

    // One thing to check per project — or, for a store that hasn't been
    // upgraded yet, the single pair of files at the root. Both go through the
    // same checks, so the validator can't disagree with itself about a store
    // depending on which layout it happens to be in.
    struct Unit {
        label: String,
        tasks: PathBuf,
        state: PathBuf,
    }

    let mut all_ids: Vec<String> = Vec::new();
    let mut units: Vec<Unit> = Vec::new();
    let mut expected = 0usize;

    if index_path.exists() {
        match fs::read_to_string(&index_path)
            .map_err(|e| e.to_string())
            .and_then(|raw| serde_json::from_str::<Index>(&raw).map_err(|e| format!("line {}, column {}: {e}", e.line(), e.column())))
        {
            Ok(index) => {
                checks.push(Check {
                    name: "index.json parses".into(),
                    level: "pass".into(),
                    detail: format!(
                        "{} project{}.",
                        index.projects.len(),
                        if index.projects.len() == 1 { "" } else { "s" }
                    ),
                });
                expected = index.projects.len();
                for p in &index.projects {
                    all_ids.push(p.id.clone());
                    let pdir = dir.join("projects").join(&p.id);
                    units.push(Unit {
                        label: format!("“{}”", p.title),
                        tasks: pdir.join("tasks.json"),
                        state: pdir.join("state.json"),
                    });
                }
            }
            Err(detail) => {
                checks.push(Check {
                    name: "index.json parses".into(),
                    level: "fail".into(),
                    detail,
                });
                return Validation {
                    ok: false,
                    dir: dir.to_string_lossy().into_owned(),
                    checks,
                };
            }
        }
    } else if legacy_tasks.exists() {
        // A perfectly healthy store that simply predates projects. Saying
        // FAIL here would be a lie — nothing is wrong with it.
        checks.push(Check {
            name: "Store layout".into(),
            level: "warn".into(),
            detail: "This store is in the pre-projects layout (tasks.json and state.json at the \
                     root). 2DO will upgrade it to projects/ the next time it opens, keeping the \
                     originals as tasks.pre-projects.json and state.pre-projects.json. Nothing is \
                     wrong with it — the checks below ran against it as-is."
                .into(),
        });
        expected = 1;
        units.push(Unit {
            label: "(pre-projects store)".into(),
            tasks: legacy_tasks,
            state: dir.join("state.json"),
        });
    } else {
        checks.push(Check {
            name: "Store layout".into(),
            level: "warn".into(),
            detail: "No index.json and no tasks.json — this folder holds no store yet. 2DO will \
                     seed one the first time it opens here."
                .into(),
        });
    }

    let mut problems: Vec<String> = Vec::new();
    let mut orphans_all: Vec<String> = Vec::new();
    let (mut units_ok, mut task_total) = (0usize, 0usize);

    for unit in &units {
        if !unit.tasks.exists() {
            checks.push(Check {
                name: format!("Project {}", unit.label),
                level: "fail".into(),
                detail: format!("missing: {}", unit.tasks.display()),
            });
            continue;
        }

        let value: serde_json::Value = match fs::read_to_string(&unit.tasks) {
            Err(e) => {
                checks.push(Check {
                    name: format!("Project {}", unit.label),
                    level: "fail".into(),
                    detail: format!("{}: {e}", unit.tasks.display()),
                });
                continue;
            }
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    checks.push(Check {
                        name: format!("Project {} parses", unit.label),
                        level: "fail".into(),
                        detail: format!("tasks.json line {}, column {}: {e}", e.line(), e.column()),
                    });
                    continue;
                }
            },
        };
        structural_checks(&value, &unit.label, &mut problems, &mut all_ids);

        let ws: Workspace = match serde_json::from_value(value) {
            Ok(w) => w,
            Err(e) => {
                checks.push(Check {
                    name: format!("Project {} loads", unit.label),
                    level: "fail".into(),
                    detail: format!("valid JSON, but 2DO can't read it as boards: {e}"),
                });
                continue;
            }
        };
        task_total += ws
            .boards
            .iter()
            .flat_map(|b| b.sections.iter())
            .map(|s| s.tasks.len())
            .sum::<usize>();
        units_ok += 1;

        if unit.state.exists() {
            match fs::read_to_string(&unit.state)
                .ok()
                .and_then(|r| serde_json::from_str::<State>(&r).ok())
            {
                Some(st) => {
                    let live: std::collections::HashSet<&String> = ws
                        .boards
                        .iter()
                        .flat_map(|b| b.sections.iter())
                        .flat_map(|s| s.tasks.iter())
                        .map(|t| &t.id)
                        .collect();
                    for k in st.tasks.keys() {
                        if !live.contains(k) {
                            orphans_all.push(format!("{}: {k}", unit.label));
                        }
                    }
                }
                None => checks.push(Check {
                    name: format!("Project {} state.json parses", unit.label),
                    level: "fail".into(),
                    detail: format!("{} is not readable as 2DO state", unit.state.display()),
                }),
            }
        }
    }

    if expected > 0 {
        checks.push(Check {
            name: "Projects load".into(),
            level: if units_ok == expected { "pass" } else { "fail" }.into(),
            detail: format!(
                "{units_ok}/{expected} readable, {task_total} tasks in total."
            ),
        });
    }

    checks.push(if problems.is_empty() {
        Check {
            name: "Required fields".into(),
            level: "pass".into(),
            detail: "Every board, section and task has the fields 2DO needs.".into(),
        }
    } else {
        Check {
            name: "Required fields".into(),
            level: "fail".into(),
            detail: problems.join("\n"),
        }
    });

    // Duplicate ids are the single most damaging hand-edit: two tasks would
    // share one set of ticks and notes. Checked across ALL projects, because
    // ids are what cross-project links resolve against.
    let mut seen: HashMap<&String, usize> = HashMap::new();
    for id in &all_ids {
        *seen.entry(id).or_insert(0) += 1;
    }
    let mut dupes: Vec<String> = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(id, n)| format!("“{id}” appears {n} times"))
        .collect();
    dupes.sort();
    checks.push(if dupes.is_empty() {
        Check {
            name: "Duplicate ids".into(),
            level: "pass".into(),
            detail: format!("All {} ids are unique across the whole store.", all_ids.len()),
        }
    } else {
        Check {
            name: "Duplicate ids".into(),
            level: "fail".into(),
            detail: dupes.join("\n"),
        }
    });

    // Templates don't affect loading, so a bad one is a warning — but new
    // projects are built from them, so it's worth knowing before you find out
    // by trying to create one.
    let tdir = dir.join(TEMPLATES_DIR);
    if tdir.is_dir() {
        let mut bad: Vec<String> = Vec::new();
        for name in ["tasks.json", "state.json"] {
            let tpath = tdir.join(name);
            if !tpath.exists() {
                continue;
            }
            match fs::read_to_string(&tpath) {
                Ok(raw) => {
                    if let Err(e) = serde_json::from_str::<serde_json::Value>(&raw) {
                        bad.push(format!(
                            "{TEMPLATES_DIR}/{name}: line {}, column {}: {e}",
                            e.line(),
                            e.column()
                        ));
                    } else if name == "tasks.json" {
                        if let Err(e) = serde_json::from_str::<Workspace>(&raw) {
                            bad.push(format!(
                                "{TEMPLATES_DIR}/{name}: valid JSON, but not a usable project skeleton: {e}"
                            ));
                        }
                    }
                }
                Err(e) => bad.push(format!("{TEMPLATES_DIR}/{name}: {e}")),
            }
        }
        checks.push(if bad.is_empty() {
            Check {
                name: "Project templates".into(),
                level: "pass".into(),
                detail: "New projects can be built from _templates/.".into(),
            }
        } else {
            Check {
                name: "Project templates".into(),
                level: "warn".into(),
                detail: format!(
                    "{}\n\nThe store still loads, but creating a new project will fail until \
                     this is fixed. Delete the file to get the built-in template back.",
                    bad.join("\n")
                ),
            }
        });
    }

    // Themes can't stop the store loading either, but a theme you edited and
    // that silently stopped being offered is exactly what a validator is for.
    if dir.join(THEMES_DIR).is_dir() {
        let list = load_themes(dir);
        checks.push(if list.problems.is_empty() {
            Check {
                name: "Themes".into(),
                level: "pass".into(),
                detail: format!(
                    "{} theme{} in {THEMES_DIR}/: {}.",
                    list.themes.len(),
                    if list.themes.len() == 1 { "" } else { "s" },
                    list.themes
                        .iter()
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        } else {
            Check {
                name: "Themes".into(),
                level: "warn".into(),
                detail: format!(
                    "{}\n\nThe app still runs — a theme that can't be read is skipped, and \
                     anything a theme leaves out falls back to the built-in palette.",
                    list.problems.join("\n")
                ),
            }
        });
    }

    orphans_all.sort();
    checks.push(if orphans_all.is_empty() {
        Check {
            name: "Orphaned progress".into(),
            level: "pass".into(),
            detail: "Every entry in every state.json matches a live task.".into(),
        }
    } else {
        Check {
            name: "Orphaned progress".into(),
            level: "warn".into(),
            detail: format!(
                "{} progress entries have no matching task. They are ignored, not deleted — \
                 they'd reattach if the task id came back:\n{}",
                orphans_all.len(),
                orphans_all.join("\n")
            ),
        }
    });

    Validation {
        ok: !checks.iter().any(|c| c.level == "fail"),
        dir: dir.to_string_lossy().into_owned(),
        checks,
    }
}

/// Integrity check, run against the live store folder.
#[tauri::command]
fn validate_store(db: tauri::State<'_, Mutex<Store>>) -> Result<Validation, String> {
    let dir = lock(&db)?.dir.clone();
    Ok(validate_at(&dir))
}

// ---------------------------------------------------------------------------
// Preferences
// ---------------------------------------------------------------------------

/// Everything the appearance side of Preferences needs, in one round trip:
/// the current settings, the themes on disk, and the fonts on offer.
#[derive(Serialize, Debug)]
struct PrefsView {
    theme: String,
    mode: String,
    zoom: f64,
    /// Font overrides. Empty string means "use the theme's".
    font_display: String,
    font_ui: String,
    font_mono: String,
    themes: Vec<Theme>,
    /// Broken theme files, verbatim from the loader.
    problems: Vec<String>,
    themes_dir: String,
    /// Where the settings themselves are recorded.
    config: String,
    /// False on a machine that has never run 2DO — the frontend opens the
    /// welcome panel on the strength of it.
    welcomed: bool,
    /// The running version, so the UI never has to hard-code it.
    version: String,
}

/// The zoom range the UI offers. Below 0.7 the modal chrome stops fitting;
/// above 2.0 the board rail crowds out the board.
const ZOOM_MIN: f64 = 0.7;
const ZOOM_MAX: f64 = 2.0;

fn clamp_zoom(z: f64) -> f64 {
    if !z.is_finite() {
        return 1.0;
    }
    z.clamp(ZOOM_MIN, ZOOM_MAX)
}

/// Read the settings, filling in what has never been chosen. A theme id that
/// no longer resolves to a file falls back to the default rather than leaving
/// the app unstyled.
#[tauri::command]
fn load_prefs(db: tauri::State<'_, Mutex<Store>>) -> Result<PrefsView, String> {
    let (dir, config_dir) = {
        let s = lock(&db)?;
        (s.dir.clone(), s.config_dir.clone())
    };
    let cfg = read_config(&config_dir);
    let list = load_themes(&dir);

    let wanted = cfg.theme.unwrap_or_else(|| DEFAULT_THEME.to_string());
    let theme = if list.themes.iter().any(|t| t.id == wanted) {
        wanted
    } else {
        DEFAULT_THEME.to_string()
    };

    Ok(PrefsView {
        theme,
        mode: match cfg.mode.as_deref() {
            Some("light") => "light".into(),
            _ => "dark".into(),
        },
        zoom: clamp_zoom(cfg.zoom.unwrap_or(1.0)),
        font_display: clean_font(&cfg.font_display).unwrap_or_default(),
        font_ui: clean_font(&cfg.font_ui).unwrap_or_default(),
        font_mono: clean_font(&cfg.font_mono).unwrap_or_default(),
        themes: list.themes,
        problems: list.problems,
        themes_dir: list.dir,
        config: config_dir.join("config.json").to_string_lossy().into_owned(),
        welcomed: cfg.welcomed.unwrap_or(false),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

/// What the frontend may change. Every field is optional, so the UI can save
/// one setting without restating the others.
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct PrefsPatch {
    theme: Option<String>,
    mode: Option<String>,
    zoom: Option<f64>,
    /// An empty string clears the override, handing the choice back to the
    /// theme file. `None` leaves it alone.
    font_display: Option<String>,
    font_ui: Option<String>,
    font_mono: Option<String>,
    welcomed: Option<bool>,
}

/// Merge a patch into config.json and hand back the settled state, so the
/// frontend renders from what was actually stored rather than what it asked
/// for. Values that fail the token filter are dropped here, not silently
/// carried into a stylesheet.
#[tauri::command]
fn save_prefs(
    db: tauri::State<'_, Mutex<Store>>,
    window: tauri::WebviewWindow,
    patch: PrefsPatch,
) -> Result<PrefsView, String> {
    let config_dir = { lock(&db)?.config_dir.clone() };
    let mut cfg = read_config(&config_dir);

    if let Some(id) = patch.theme {
        cfg.theme = clean_token(&id);
    }
    if let Some(m) = patch.mode {
        cfg.mode = Some(if m == "light" { "light".into() } else { "dark".to_string() });
    }
    if let Some(z) = patch.zoom {
        cfg.zoom = Some(clamp_zoom(z));
    }
    if let Some(w) = patch.welcomed {
        cfg.welcomed = Some(w);
    }
    // An empty override means "back to the theme's own font".
    for (field, value) in [
        (&mut cfg.font_display, patch.font_display),
        (&mut cfg.font_ui, patch.font_ui),
        (&mut cfg.font_mono, patch.font_mono),
    ] {
        if let Some(v) = value {
            *field = if v.trim().is_empty() {
                None
            } else {
                clean_value(&v)
            };
        }
    }

    write_config(&config_dir, &cfg)?;

    // Zoom is the webview's, not the stylesheet's — apply it now so the change
    // is visible the moment it is saved.
    if let Some(z) = cfg.zoom {
        let _ = window.set_zoom(z);
    }

    load_prefs(db)
}

/// Every theme on disk, re-read. Called after editing a theme file by hand, so
/// the change lands without relaunching.
#[tauri::command]
fn list_themes(db: tauri::State<'_, Mutex<Store>>) -> Result<ThemeList, String> {
    let dir = lock(&db)?.dir.clone();
    Ok(load_themes(&dir))
}

/// Copy a theme to a new id, as the starting point for one of your own. The
/// copy is a plain file in `_themes/` like any other.
#[tauri::command]
fn duplicate_theme(
    db: tauri::State<'_, Mutex<Store>>,
    from: String,
    name: String,
) -> Result<Theme, String> {
    let dir = lock(&db)?.dir.clone();
    let list = load_themes(&dir);

    let mut theme = list
        .themes
        .into_iter()
        .find(|t| t.id == from)
        .ok_or_else(|| format!("there's no theme with the id “{from}”."))?;

    let label = name.trim();
    if label.is_empty() {
        return Err("a new theme needs a name.".into());
    }
    // The id is derived from the name so the filename, the id and what the
    // menu shows can't drift apart.
    let id: String = label
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let id = id.trim_matches('-').to_string();
    let id = clean_token(&id).ok_or_else(|| {
        format!("“{label}” doesn't reduce to a usable id — use letters and digits.")
    })?;

    let path = dir.join(THEMES_DIR).join(format!("{id}.json"));
    if path.exists() {
        return Err(format!(
            "{THEMES_DIR}/{id}.json already exists. Pick another name, or edit that file."
        ));
    }

    theme.id = id;
    theme.name = label.to_string();
    theme.author = String::new();
    theme.description = format!("Copied from the {from} theme.");
    theme.built_in = false;
    write_atomic(&path, &theme_file_text(&theme)?)?;

    theme.file = path.to_string_lossy().into_owned();
    Ok(theme)
}

// ---------------------------------------------------------------------------
// Conveniences (shared with Fathom and Aloft)
// ---------------------------------------------------------------------------

/// Reveal a path in the OS file manager, selecting the item in its enclosing
/// folder. The command keeps its original name because the frontend calls it
/// by that name; what it actually opens is Finder, Explorer or the desktop's
/// file manager, and the UI labels it from `Paths::platform`.
/// Write a theme made in the theme maker or brought in by Import Theme to
/// `_themes/<id>.json`. `replace` names a theme of the user's own to
/// overwrite (editing it); otherwise a fresh id is minted from the name, so an
/// import can never overwrite anything. Built-in themes are never written —
/// editing one saves a copy.
#[tauri::command]
fn save_theme(
    db: tauri::State<'_, Mutex<Store>>,
    theme: Theme,
    replace: Option<String>,
) -> Result<Theme, String> {
    let dir = lock(&db)?.dir.clone();
    let list = load_themes(&dir);
    let tdir = dir.join(THEMES_DIR);
    fs::create_dir_all(&tdir).map_err(|e| format!("could not create {}: {e}", tdir.display()))?;

    let label = theme.name.trim().to_string();
    if label.is_empty() {
        return Err("a theme needs a name.".into());
    }
    let mut problems = Vec::new();
    let mut out = Theme {
        id: String::new(),
        name: label.clone(),
        author: theme.author.trim().to_string(),
        description: theme.description.trim().to_string(),
        fonts: ThemeFonts {
            display: clean_font(&theme.fonts.display),
            ui: clean_font(&theme.fonts.ui),
            mono: clean_font(&theme.fonts.mono),
        },
        dark: clean_tokens(&theme.dark, "dark", "theme", &mut problems),
        light: clean_tokens(&theme.light, "light", "theme", &mut problems),
        file: String::new(),
        built_in: false,
    };
    if out.dark.is_empty() && out.light.is_empty() {
        return Err("that theme has no usable colours for light or dark.".into());
    }

    let editing = replace
        .as_deref()
        .and_then(|id| list.themes.iter().find(|t| t.id == id && !t.built_in));
    let path = match editing {
        Some(t) => {
            out.id = t.id.clone();
            PathBuf::from(&t.file)
        }
        None => {
            let base = theme_id_for(&label)
                .ok_or_else(|| format!("“{label}” doesn't reduce to a usable id — use letters and digits."))?;
            let mut id = base.clone();
            let mut n = 2u32;
            while list.themes.iter().any(|t| t.id == id) || tdir.join(format!("{id}.json")).exists() {
                id = format!("{base}-{n}");
                n += 1;
            }
            out.id = id.clone();
            tdir.join(format!("{id}.json"))
        }
    };
    write_atomic(&path, &theme_file_text(&out)?)?;
    out.file = path.to_string_lossy().into_owned();
    Ok(out)
}

/// Write a theme to `exports/` as a file someone else can Import.
#[tauri::command]
fn export_theme(db: tauri::State<'_, Mutex<Store>>, id: String) -> Result<Export, String> {
    let s = lock(&db)?;
    let mut theme = load_themes(&s.dir)
        .themes
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| format!("there's no theme with the id “{id}”."))?;
    // Fathom reads only the palette, so a token-only theme gets one added —
    // the same file then imports into both apps.
    add_palette(&mut theme.dark);
    add_palette(&mut theme.light);
    let path = write_export(&s, &format!("{}.2do-theme.json", theme.id), &theme_file_text(&theme)?)?;
    Ok(Export { text: String::new(), path })
}

/// Read a theme file the user picked for Import Theme. Text only, capped, and
/// only theme-shaped extensions — the frontend does the parsing.
#[tauri::command]
fn read_theme_file(path: String) -> Result<String, String> {
    let p = Path::new(&path);
    let ok = p
        .extension()
        .map(|x| x.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|x| matches!(x.as_str(), "json" | "jsonc" | "yaml" | "yml"));
    if !ok {
        return Err("pick a .json, .jsonc, .yaml or .yml theme file.".into());
    }
    let meta = fs::metadata(p).map_err(|e| format!("could not read {path}: {e}"))?;
    if meta.len() > 2_000_000 {
        return Err("that file is too big to be a theme.".into());
    }
    fs::read_to_string(p).map_err(|e| format!("could not read {path}: {e}"))
}

#[tauri::command]
fn reveal_in_finder(path: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", &path])
            .spawn()
            .map_err(|e| format!("could not reveal {path}: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        // `/select,<path>` is one argument, comma included — Explorer does not
        // accept it split in two. Explorer also exits non-zero on success, so
        // spawn and never wait on it.
        std::process::Command::new("explorer")
            .arg(format!("/select,{path}"))
            .spawn()
            .map_err(|e| format!("could not reveal {path}: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // No portable "select this item" on Linux, so open the enclosing folder
        // and let the user's eye do the selecting.
        let p = Path::new(&path);
        let target = if p.is_dir() { p } else { p.parent().unwrap_or(p) };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("could not reveal {path}: {e}"))?;
        Ok(())
    }
}

/// Open a path or URL with the OS default handler.
#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");

    cmd.arg(&path)
        .spawn()
        .map_err(|e| format!("could not open {path}: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The menu bar
// ---------------------------------------------------------------------------
//
// Tauri gives a default menu with little more than Quit. This replaces it so
// that Preferences has a home, and so the font size has real accelerators
// (⌘+ / ⌘− / ⌘0) rather than only a control buried in a panel.
//
// Nothing here touches the store: each item emits a "menu" event carrying its
// id, and the frontend does the work — the same path the in-window buttons
// take, so a menu item and its button can never drift apart.

fn build_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{AboutMetadata, MenuBuilder, MenuItemBuilder, SubmenuBuilder};

    let prefs = MenuItemBuilder::with_id("prefs", "Preferences…")
        .accelerator("CmdOrCtrl+,")
        .build(app)?;

    // Preferences sits under File because that is where it was asked for.
    // macOS convention would also put it in the application menu; it is in
    // both, since ⌘, is the shortcut people actually reach for.
    let file = SubmenuBuilder::new(app, "File")
        .item(&prefs)
        .separator()
        .item(
            &MenuItemBuilder::with_id("new-task", "New Task")
                .accelerator("CmdOrCtrl+N")
                .build(app)?,
        )
        .item(&MenuItemBuilder::with_id("new-board", "New Board").build(app)?)
        .item(&MenuItemBuilder::with_id("new-project", "New Project").build(app)?)
        .separator()
        .item(
            &MenuItemBuilder::with_id("export-md", "Export Markdown…")
                .accelerator("CmdOrCtrl+Shift+E")
                .build(app)?,
        )
        .item(
            &MenuItemBuilder::with_id("export-notes", "Export Notes…")
                .accelerator("CmdOrCtrl+E")
                .build(app)?,
        )
        .separator()
        .item(
            &MenuItemBuilder::with_id("reveal-store", "Reveal Store Folder")
                .accelerator("CmdOrCtrl+Shift+R")
                .build(app)?,
        )
        .item(&MenuItemBuilder::with_id("validate", "Validate Store…").build(app)?)
        .separator()
        .close_window()
        .build()?;

    // The standard edit items are needed by hand once a custom menu replaces
    // the default one — without them ⌘C and ⌘V stop working in the fields.
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;

    let view = SubmenuBuilder::new(app, "View")
        .item(
            &MenuItemBuilder::with_id("calendar", "Calendar")
                .accelerator("CmdOrCtrl+Shift+C")
                .build(app)?,
        )
        .separator()
        .item(
            &MenuItemBuilder::with_id("headlines", "Headlines Only")
                .accelerator("CmdOrCtrl+Shift+H")
                .build(app)?,
        )
        .item(
            &MenuItemBuilder::with_id("expand-all", "Expand All")
                .accelerator("CmdOrCtrl+Shift+X")
                .build(app)?,
        )
        .item(&MenuItemBuilder::with_id("collapse-all", "Collapse Sections").build(app)?)
        .separator()
        .item(
            &MenuItemBuilder::with_id("zoom-in", "Bigger Text")
                .accelerator("CmdOrCtrl+Plus")
                .build(app)?,
        )
        .item(
            &MenuItemBuilder::with_id("zoom-out", "Smaller Text")
                .accelerator("CmdOrCtrl+-")
                .build(app)?,
        )
        .item(
            &MenuItemBuilder::with_id("zoom-reset", "Actual Size")
                .accelerator("CmdOrCtrl+0")
                .build(app)?,
        )
        .separator()
        .item(
            &MenuItemBuilder::with_id("toggle-mode", "Switch Light / Dark")
                .accelerator("CmdOrCtrl+Shift+L")
                .build(app)?,
        )
        .item(&MenuItemBuilder::with_id("themes", "Themes…").build(app)?)
        .separator()
        .item(
            &MenuItemBuilder::with_id("reload", "Reload From Disk")
                .accelerator("CmdOrCtrl+R")
                .build(app)?,
        )
        .item(&MenuItemBuilder::with_id("archived", "Show Archived").build(app)?)
        .build()?;

    let help = SubmenuBuilder::new(app, "Help")
        .item(&MenuItemBuilder::with_id("welcome", "Welcome to 2DO").build(app)?)
        .item(&MenuItemBuilder::with_id("check-updates", "Check for Updates…").build(app)?)
        .build()?;

    let window = SubmenuBuilder::new(app, "Window")
        .minimize()
        .maximize()
        .separator()
        .fullscreen()
        .build()?;

    let app_menu = SubmenuBuilder::new(app, "2DO")
        .about(Some(AboutMetadata {
            name: Some("2DO".into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            comments: Some("Programme and task tracker on a plain-JSON store.".into()),
            ..Default::default()
        }))
        .separator()
        .item(&prefs)
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;

    MenuBuilder::new(app)
        .items(&[&app_menu, &file, &edit, &view, &window, &help])
        .build()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(update::Pending::default())
        .setup(|app| {
            let dir = app
                .path()
                .app_data_dir()
                .map_err(|e| format!("could not find the app data folder: {e}"))?;
            let mut store = Store::open(dir)?;
            // APP_ID is duplicated for the CLI path, which has no app handle.
            // Catch any drift rather than letting --validate quietly inspect
            // the wrong folder.
            if app.config().identifier != APP_ID {
                store.notices.push(Notice::new(
                    "error",
                    "Build inconsistency",
                    format!(
                        "The bundle identifier is {} but APP_ID in lib.rs is {APP_ID}.                          `2DO --validate` will look in the wrong place until they match.",
                        app.config().identifier
                    ),
                ));
            }
            // Restore the saved zoom before the window is shown, so the app
            // does not visibly resize itself on every launch.
            let zoom = read_config(&store.config_dir).zoom.map(clamp_zoom);
            app.manage(Mutex::new(store));

            if let Some(z) = zoom {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.set_zoom(z);
                }
            }

            app.set_menu(build_menu(app.handle())?)?;
            app.on_menu_event(|app, event| {
                // The menu does not act on the store itself — it tells the
                // frontend what was chosen, and the frontend owns the change.
                // One code path for a menu item and its in-window equivalent.
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.emit("menu", event.id().0.as_str());
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_projects,
            load_tasks,
            load_state,
            data_paths,
            set_project,
            create_project,
            update_project,
            archive_project,
            move_board,
            share_project,
            import_project,
            peek_store,
            set_store_dir,
            save_task_state,
            save_view,
            create_board,
            update_board,
            archive_board,
            create_section,
            update_section,
            archive_section,
            create_task,
            create_event,
            save_theme,
            export_theme,
            read_theme_file,
            update::update_check,
            update::update_install,
            update_event,
            archive_event,
            update_task,
            archive_task,
            move_task,
            move_section,
            reorder,
            export_notes,
            export_markdown,
            reload_store,
            force_save,
            dismiss_notices,
            validate_store,
            reveal_in_finder,
            open_path,
            load_prefs,
            save_prefs,
            list_themes,
            duplicate_theme
        ])
        .build(tauri::generate_context!())
        .expect("error while building 2DO")
        // Drop the lock on a clean quit. A crash skips this, which is exactly
        // the case the stale-pid check in `claim_lock` exists to absorb.
        .run(|handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(db) = handle.try_state::<Mutex<Store>>() {
                    if let Ok(s) = db.lock() {
                        release_lock(&s.dir);
                    }
                }
            }
        });
}

// ---------------------------------------------------------------------------
// Command line: `2DO --validate`
// ---------------------------------------------------------------------------

/// Which OS this build is for. Sent to the frontend in `Paths` so that shared
/// copy can name the right file manager and app-data folder.
pub const PLATFORM: &str = if cfg!(target_os = "macos") {
    "macos"
} else if cfg!(target_os = "windows") {
    "windows"
} else {
    "linux"
};

/// Must match `identifier` in tauri.conf.json. Checked at startup against the
/// real value (see `setup`), so the two can't drift apart silently.
pub const APP_ID: &str = "uk.jrpc.twodo";

/// Where config.json lives. This one location IS fixed — it is the thing that
/// records where the relocatable store went, so it can't itself move.
fn default_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support").join(APP_ID))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(APP_ID))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .map(|b| b.join(APP_ID))
    }
}

/// Resolve the store folder the same way the app does — config.json first,
/// default only as a fallback. Never assumes the default.
pub fn resolve_store_dir() -> Option<PathBuf> {
    let config_dir = default_config_dir()?;
    let cfg = read_config(&config_dir);
    match cfg.store_dir {
        Some(p) if Path::new(&p).is_dir() => Some(PathBuf::from(p)),
        Some(_) | None => Some(config_dir),
    }
}

/// `2DO --migrate`: open the store exactly as the app would — upgrading a
/// pre-projects layout in the process — and report what happened, without
/// putting a window on screen. Useful for checking an upgrade before trusting
/// it, and for driving the store from a script.
pub fn migrate_cli() -> i32 {
    let Some(config_dir) = default_config_dir() else {
        eprintln!("2DO: could not work out where the store lives.");
        return 2;
    };
    match Store::open(config_dir) {
        Ok(s) => {
            println!("2DO store — {}\n", s.dir.display());
            if s.notices.is_empty() {
                println!("No notices — the store opened cleanly.\n");
            } else {
                for n in &s.notices {
                    println!("[{}] {}", n.level, n.title);
                    for line in n.detail.lines() {
                        println!("        {line}");
                    }
                    println!();
                }
            }
            let mut projects: Vec<&Project> = s.index.projects.iter().collect();
            projects.sort_by_key(|p| p.order);
            println!(
                "{} project{}:",
                projects.len(),
                if projects.len() == 1 { "" } else { "s" }
            );
            for p in projects {
                let (mut boards, mut tasks, mut done) = (0usize, 0usize, 0usize);
                if let Some(d) = s.data.get(&p.id) {
                    for b in d.content.boards.iter().filter(|b| !b.archived) {
                        boards += 1;
                        for sec in b.sections.iter().filter(|x| !x.archived) {
                            for t in sec.tasks.iter().filter(|t| !t.archived) {
                                tasks += 1;
                                if d.state.tasks.get(&t.id).map(|x| x.done).unwrap_or(false) {
                                    done += 1;
                                }
                            }
                        }
                    }
                }
                println!(
                    "  {:<28} {boards:>2} boards  {done:>3}/{tasks:<3} done{}",
                    p.title,
                    if p.archived { "  (archived)" } else { "" }
                );
            }
            // This is a one-shot inspection, not a running app.
            release_lock(&s.dir);
            0
        }
        Err(e) => {
            eprintln!("2DO: {e}");
            2
        }
    }
}

/// `2DO --validate`: run the integrity check and print it. Returns the process
/// exit code — 0 clean, 1 problems found, 2 couldn't find the store.
pub fn validate_cli() -> i32 {
    let Some(dir) = resolve_store_dir() else {
        eprintln!("2DO: could not work out where the store lives.");
        return 2;
    };

    let report = validate_at(&dir);
    println!("2DO store check — {}\n", report.dir);
    for c in &report.checks {
        let tag = match c.level.as_str() {
            "pass" => "  ok  ",
            "warn" => " warn ",
            _ => " FAIL ",
        };
        println!("[{tag}] {}", c.name);
        for line in c.detail.lines() {
            println!("         {line}");
        }
    }
    let fails = report.checks.iter().filter(|c| c.level == "fail").count();
    let warns = report.checks.iter().filter(|c| c.level == "warn").count();
    println!(
        "\n{}",
        if report.ok && warns == 0 {
            "Clean — safe to launch.".to_string()
        } else if report.ok {
            format!("Safe to launch, with {warns} warning(s).")
        } else {
            format!("{fails} problem(s) would stop the store loading cleanly.")
        }
    );
    i32::from(!report.ok)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
//
// The theme loader is the one place 2DO reads a file that someone else may
// have written and puts it into a stylesheet, so the filter it goes through is
// worth pinning down. The last test also proves the two shipped themes survive
// their own filter with every token intact — a typo in either file would
// otherwise show up as a colour quietly falling back to the default.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_names_are_css_custom_property_safe() {
        for good in ["panel-1", "accent", "ok-bg", "field-shadow", "x9"] {
            assert_eq!(clean_token(good).as_deref(), Some(good), "{good}");
        }
        for bad in ["", "Panel", "panel 1", "panel;1", "panel}", "pänel", "-x", "9lives", "--"] {
            assert!(clean_token(bad).is_none(), "{bad:?} should be rejected");
        }
        // The CSS spelling is what someone hand-writing a theme will copy, so
        // it is accepted and normalised rather than silently ignored.
        assert_eq!(clean_token("--panel-1").as_deref(), Some("panel-1"));
    }

    #[test]
    fn real_palette_values_pass() {
        for good in [
            "#dd8843",
            "rgba(255, 255, 255, 0.07)",
            "linear-gradient(#0e100b, #070805)",
            "0 10px 24px -12px rgba(0, 0, 0, 0.55)",
            "inset 0 2px 8px rgba(0, 0, 0, 0.6)",
            "\"Space Grotesk\", \"Helvetica Neue\", sans-serif",
            "transparent",
            "hsl(210 40% 50% / 0.5)",
        ] {
            assert!(clean_value(good).is_some(), "{good} should pass");
        }
    }

    #[test]
    fn values_that_could_escape_the_declaration_are_rejected() {
        for bad in [
            "#fff; position: fixed",              // ends the declaration
            "red } body { display: none",         // closes the rule
            "url(https://example.com/beacon.png)", // fetches
            "image-set(\"a.png\")",
            "\\75 rl(x)",                          // the same, escaped
            "#fff /* comment */",
            "rgba(0,0,0",                          // leaves a paren open
            "rgb(0,0,0))",
            "@import 'x'",
            "",
            "   ",
        ] {
            assert!(clean_value(bad).is_none(), "{bad:?} should be rejected");
        }
        assert!(clean_value(&"#".repeat(201)).is_none(), "over-long value");
    }

    /// A scratch store folder, removed when the test ends.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("2do-test-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join(THEMES_DIR)).unwrap();
            Tmp(dir)
        }
        fn theme(&self, name: &str, body: &str) {
            fs::write(self.0.join(THEMES_DIR).join(name), body).unwrap();
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loader_reports_what_it_could_not_use() {
        let t = Tmp::new("loader");
        t.theme("good.json", r##"{ "name": "Good", "dark": { "accent": "#0f0" } }"##);
        t.theme("broken.json", "{ not json");
        t.theme("empty.json", r##"{ "name": "Empty" }"##);
        t.theme("nasty.json", r##"{ "name": "Nasty", "dark": { "accent": "#fff; top: 0", "ink": "#111" } }"##);

        let mut list = load_themes(&t.0);
        list.themes.retain(|x| !x.file.is_empty());
        let ids: Vec<&str> = list.themes.iter().map(|x| x.id.as_str()).collect();

        // "empty" has no usable tokens and "broken" does not parse, so neither
        // is offered; "nasty" is, minus the one bad token.
        assert_eq!(ids, vec!["good", "nasty"], "offered themes");
        let nasty = list.themes.iter().find(|x| x.id == "nasty").unwrap();
        assert_eq!(nasty.dark.get("ink").map(String::as_str), Some("#111"));
        assert!(!nasty.dark.contains_key("accent"), "bad token was dropped");

        assert_eq!(list.problems.len(), 3, "one per problem: {:?}", list.problems);
        assert!(list.problems.iter().any(|p| p.contains("broken.json")));
        assert!(list.problems.iter().any(|p| p.contains("empty.json")));
        assert!(list.problems.iter().any(|p| p.contains("nasty.json") && p.contains("accent")));

        // The id falls back to the filename stem, and the name to the same.
        let good = &list.themes[0];
        assert_eq!(good.id, "good");
        assert_eq!(good.name, "Good");
    }

    #[test]
    fn underscore_keys_are_notes_and_pass_without_complaint() {
        let t = Tmp::new("notes");
        t.theme(
            "noted.json",
            r##"{ "_why": "a note about the palette",
                  "dark": { "_note": "the accent is deliberate", "accent": "#0f0" } }"##,
        );
        let list = load_themes(&t.0);
        assert!(list.problems.is_empty(), "notes are not problems: {:?}", list.problems);
        let th = list.themes.iter().find(|x| x.id == "noted").unwrap();
        assert_eq!(th.dark.len(), 1, "the note is not a token");
        assert_eq!(th.dark.get("accent").map(String::as_str), Some("#0f0"));
    }

    #[test]
    fn duplicate_ids_keep_the_first_file_and_say_so() {
        let t = Tmp::new("dupes");
        t.theme("a-first.json", r##"{ "id": "twin", "name": "A", "dark": { "ink": "#111" } }"##);
        t.theme("b-second.json", r##"{ "id": "twin", "name": "B", "dark": { "ink": "#222" } }"##);

        let mut list = load_themes(&t.0);
        list.themes.retain(|x| !x.file.is_empty());
        assert_eq!(list.themes.len(), 1);
        assert_eq!(list.themes[0].name, "A", "files are sorted, so the first wins");
        assert!(list.problems.iter().any(|p| p.contains("b-second.json")));
    }

    #[test]
    fn shipped_themes_survive_their_own_filter_intact() {
        let t = Tmp::new("shipped");
        let mut notices = Vec::new();
        ensure_themes(&t.0, &mut notices);
        assert_eq!(notices.len(), 1, "one notice the first time they are written");
        assert!(notices[0].detail.contains("gruvbox-dark.json"), "the notice names what it wrote");

        let list = load_themes(&t.0);
        assert!(list.problems.is_empty(), "shipped themes must be clean: {:?}", list.problems);

        // The files written to the store — Plvs Ultra is no longer one of them.
        let mut files: Vec<&Theme> = list.themes.iter().filter(|x| !x.file.is_empty()).collect();
        files.sort_by(|a, b| a.id.cmp(&b.id));
        let ids: Vec<&str> = files.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["fascia", "gruvbox-dark"]);
        assert!(!list.themes.iter().any(|x| x.id == "plvs-ultra"), "Plvs Ultra is an import, not a built-in");

        // Every shipped theme carries the same token set, and none of it was
        // filtered out: a theme is only interchangeable with another if the
        // names line up. Anything missing would fall back to the stylesheet
        // mid-palette, which looks like a bug rather than a theme.
        let mut tokens: Option<Vec<String>> = None;
        for th in &files {
            assert_eq!(th.dark.len(), 39, "{} dark tokens", th.id);
            assert_eq!(th.light.len(), 39, "{} light tokens", th.id);
            assert!(th.fonts.ui.is_some() && th.fonts.mono.is_some() && th.fonts.display.is_some());
            assert!(th.built_in, "{} should be flagged built-in", th.id);

            let mut names: Vec<String> = th.dark.keys().cloned().collect();
            names.sort();
            match &tokens {
                None => tokens = Some(names),
                Some(first) => assert_eq!(&names, first, "{} defines a different token set", th.id),
            }
        }

        // Written only when absent: an edited theme is never clobbered.
        fs::write(t.0.join(THEMES_DIR).join("fascia.json"), r##"{ "name": "Mine", "dark": { "ink": "#abc" } }"##).unwrap();
        let mut again = Vec::new();
        ensure_themes(&t.0, &mut again);
        assert!(again.is_empty(), "nothing rewritten on a second pass");
        let list = load_themes(&t.0);
        assert_eq!(list.themes.iter().find(|x| x.id == "fascia").unwrap().name, "Mine");
    }

    /// The seed ships inside the binary and lands on every fresh install, so
    /// it must never carry anyone's content. This is the test that was missing
    /// when the legacy PU import sat in `seed/` and went out with the app.
    #[test]
    fn a_new_store_carries_no_content() {
        let content: Workspace = serde_json::from_str(SEED_TASKS).expect("seed tasks.json parses");
        let state: State = serde_json::from_str(SEED_STATE).expect("seed state.json parses");

        let tasks: usize = content
            .boards
            .iter()
            .flat_map(|b| b.sections.iter())
            .map(|sec| sec.tasks.len())
            .sum();
        assert_eq!(tasks, 0, "a new store must start with no tasks");
        assert_eq!(content.boards.len(), 1, "one board to start on");
        assert!(state.tasks.is_empty(), "a new store must start with no ticks or notes");

        // A cheap smell test for real content having crept back in: incident
        // and non-conformance numbers, and ISO clause chips, which a blank
        // seed has no reason to carry.
        let hay = format!("{SEED_TASKS}{SEED_STATE}").to_lowercase();
        for leak in ["inc-20", "nc-20", "iso 9001", "27001", "\"std\": [{"] {
            assert!(!hay.contains(leak), "seed mentions {leak:?} — that is someone's real content");
        }
        assert!(SEED_TASKS.len() < 4000, "the seed got big; has real content been pasted in?");
    }

    /// An older config.json predates every appearance key, and the welcome
    /// panel must read that as "never welcomed" without the file having to be
    /// migrated. The inverse matters too: what is written back must not grow
    /// keys nobody set.
    #[test]
    fn an_older_config_still_reads() {
        // Bound, not a temporary: Tmp removes its folder on drop, and a
        // temporary would take the directory with it before the first write.
        let tmp = Tmp::new("config");
        let dir = tmp.0.clone();

        // Exactly what 0.7.0 and earlier wrote.
        fs::write(
            dir.join("config.json"),
            r##"{ "store_dir": "/somewhere/else" }"##,
        )
        .unwrap();

        let cfg = read_config(&dir);
        assert_eq!(cfg.store_dir.as_deref(), Some("/somewhere/else"));
        assert_eq!(cfg.welcomed, None, "an old config has never been welcomed");
        assert_eq!(cfg.theme, None);
        assert_eq!(cfg.zoom, None);

        // Round-trip: setting one field must not invent the others.
        let mut next = cfg;
        next.welcomed = Some(true);
        write_config(&dir, &next).unwrap();
        let raw = fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(raw.contains("\"welcomed\": true"), "{raw}");
        assert!(!raw.contains("theme"), "unset keys stay out of the file:\n{raw}");
    }

    #[test]
    fn zoom_is_clamped_to_something_usable() {
        assert_eq!(clamp_zoom(1.0), 1.0);
        assert_eq!(clamp_zoom(0.1), ZOOM_MIN);
        assert_eq!(clamp_zoom(99.0), ZOOM_MAX);
        assert_eq!(clamp_zoom(f64::NAN), 1.0);
        assert_eq!(clamp_zoom(f64::INFINITY), 1.0);
    }

    #[test]
    fn dates_are_real_calendar_days() {
        assert!(valid_date("2026-12-11"));
        assert!(valid_date("2028-02-29"));
        assert!(!valid_date("2026-02-30"));
        assert!(!valid_date("2026-1-5"));
        assert!(!valid_date("11/12/2026"));
        assert_eq!(clean_date("  ", "due").unwrap(), None, "blank clears a due date");
        assert!(clean_date("tomorrow", "due").is_err());
    }

    #[test]
    fn event_ranges_must_run_forwards() {
        assert_eq!(event_dates("2026-12-11", "").unwrap(), ("2026-12-11".into(), None));
        assert_eq!(event_dates("2026-12-11", "2026-12-11").unwrap().1, None, "a same-day end is dropped");
        assert_eq!(event_dates("2026-12-11", "2026-12-14").unwrap().1.as_deref(), Some("2026-12-14"));
        assert!(event_dates("2026-12-11", "2026-12-10").is_err());
        assert!(event_dates("", "").is_err(), "an event needs a date");
    }

    #[test]
    fn a_store_without_dates_is_written_exactly_as_before() {
        let ws: Workspace = serde_json::from_str(
            r#"{ "boards": [ { "id": "b", "title": "B", "sections": [ { "id": "s", "tasks": [ { "id": "t", "title": "T" } ] } ] } ] }"#,
        )
        .unwrap();
        let out = serde_json::to_string(&ws).unwrap();
        assert!(!out.contains("\"due\""), "{out}");
        assert!(!out.contains("\"events\""), "{out}");
    }

    #[test]
    fn validation_names_bad_dates() {
        let root: serde_json::Value = serde_json::from_str(
            r#"{
              "boards": [ { "id": "b", "title": "B", "sections": [ { "id": "s", "tasks": [
                { "id": "t1", "title": "ok", "due": "2026-12-11" },
                { "id": "t2", "title": "bad", "due": "next week" }
              ] } ] } ],
              "events": [
                { "id": "e1", "title": "Audit", "date": "2026-12-14", "end": "2026-12-16" },
                { "id": "e2", "title": "Backwards", "date": "2026-12-14", "end": "2026-12-01" },
                { "id": "e3", "title": "No date" }
              ]
            }"#,
        )
        .unwrap();
        let mut problems = Vec::new();
        let mut ids = Vec::new();
        structural_checks(&root, "p", &mut problems, &mut ids);
        assert_eq!(problems.len(), 3, "{problems:#?}");
        assert!(problems.iter().any(|p| p.contains("tasks[1]") && p.contains("due")));
        assert!(problems.iter().any(|p| p.contains("events[1]") && p.contains("before")));
        assert!(problems.iter().any(|p| p.contains("events[2]") && p.contains("date")));
        assert!(ids.contains(&"e1".to_string()), "event ids join the duplicate check");
    }

    #[test]
    fn imported_events_never_collide() {
        let mut evs = vec![Event {
            id: "audit".into(),
            title: "Audit".into(),
            date: "2026-12-14".into(),
            end: None,
            time: String::new(),
            detail: String::new(),
            archived: false,
        }];
        remint_events(&mut evs, &["audit".to_string()], &["audit-2".to_string()]);
        assert_eq!(evs[0].id, "audit-3");
    }

    #[test]
    fn fathom_palettes_are_built_in_and_clean() {
        let all = builtin_themes();
        assert_eq!(all.len(), 18, "every Fathom theme but its Gruvbox, which 2DO already has");
        let raw: Vec<Theme> = serde_json::from_str(THEMES_BUILTIN).unwrap();
        for (t, r) in all.iter().zip(raw.iter()) {
            assert_eq!(t.dark.len(), r.dark.len(), "{}: dark tokens filtered out", t.id);
            assert_eq!(t.light.len(), r.light.len(), "{}: light tokens filtered out", t.id);
            for m in [&t.dark, &t.light] {
                if !m.is_empty() {
                    assert!(m.contains_key("background") && m.contains_key("text"), "{} needs background + text", t.id);
                }
            }
        }
        // Offered alongside the files, flagged built-in, never written to disk.
        let tmp = Tmp::new("builtin");
        let list = load_themes(&tmp.0);
        assert!(list.themes.iter().any(|t| t.id == "nord" && t.built_in && t.file.is_empty()));
    }

    #[test]
    fn a_file_overrides_a_builtin_of_the_same_id() {
        let tmp = Tmp::new("override");
        let tdir = tmp.0.join(THEMES_DIR);
        fs::create_dir_all(&tdir).unwrap();
        fs::write(tdir.join("nord.json"), r##"{ "name": "My Nord", "dark": { "background": "#000000", "text": "#ffffff" } }"##).unwrap();
        let list = load_themes(&tmp.0);
        let nords: Vec<&Theme> = list.themes.iter().filter(|t| t.id == "nord").collect();
        assert_eq!(nords.len(), 1);
        assert_eq!(nords[0].name, "My Nord");
    }

    #[test]
    fn the_plvs_ultra_import_file_is_a_clean_theme() {
        let raw = include_str!("../../extras/themes/plvs-ultra.json");
        let t: Theme = serde_json::from_str(raw).unwrap();
        let mut problems = Vec::new();
        // 39 tokens for 2DO, plus a 12-colour palette so Fathom can import it too.
        for m in [&t.dark, &t.light] {
            let clean = clean_tokens(m, "mode", "pu", &mut problems);
            assert_eq!(clean.len(), 39 + 12 - 1, "accent is both a token and a palette key");
            for k in ["background", "text", "accent", "panel-1", "ink"] {
                assert!(clean.contains_key(k), "missing {k}");
            }
        }
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn theme_files_leave_out_loader_bookkeeping() {
        let t: Theme = serde_json::from_str(r##"{ "id": "x", "name": "X", "dark": { "background": "#000" } }"##).unwrap();
        let text = theme_file_text(&t).unwrap();
        assert!(!text.contains("built_in") && !text.contains("\"file\"") && !text.contains("light"), "{text}");
        assert_eq!(theme_id_for("My  Theme!"), Some("my-theme".into()));
    }

    #[test]
    fn exported_token_themes_carry_a_palette_for_fathom() {
        let t: Theme = serde_json::from_str(THEME_FASCIA).unwrap();
        let mut dark = t.dark.clone();
        add_palette(&mut dark);
        assert_eq!(dark.get("background").map(String::as_str), Some("#1c1e18"));
        assert_eq!(dark.get("text").map(String::as_str), Some("#e9eae1"));
        assert_eq!(dark.get("panel-1"), t.dark.get("panel-1"), "tokens untouched");
        let mut empty = HashMap::new();
        add_palette(&mut empty);
        assert!(empty.is_empty(), "no mode is invented");
    }
}
