pub mod preview;
pub mod tabs;
pub mod ui;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc::Receiver, Arc};
use std::time::{Duration, Instant};

use color_eyre::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};

use crate::cli::convert::Convert;
use crate::cli::ThreadNice;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};
use crate::core::preview::LivePreview;
use crate::encoders::avif::encode::GridMode;
use crate::name_fun::Name;
use crate::utils::parse_files;
use preview::{PreviewMode, PreviewPane, Source};
use std::path::PathBuf;

// ─── Tab ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Convert,
    Inspect,
}

impl Tab {
    pub const ALL: &'static [Tab] = &[Tab::Convert, Tab::Inspect];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Convert => "Convert",
            Tab::Inspect => "Inspect",
        }
    }

    pub fn next(self) -> Tab {
        match self {
            Tab::Convert => Tab::Inspect,
            Tab::Inspect => Tab::Convert,
        }
    }

    pub fn prev(self) -> Tab {
        match self {
            Tab::Convert => Tab::Inspect,
            Tab::Inspect => Tab::Convert,
        }
    }
}

// ─── Settings fields ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsField {
    Quality,
    Speed,
    BitDepth,
    Threads,
    NameType,
    Replace,
    RemoveAlpha,
    Score,
}

impl SettingsField {
    pub const ALL: &'static [SettingsField] = &[
        SettingsField::Quality,
        SettingsField::Speed,
        SettingsField::BitDepth,
        SettingsField::Threads,
        SettingsField::NameType,
        SettingsField::Replace,
        SettingsField::RemoveAlpha,
        SettingsField::Score,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsField::Quality => "Quality",
            SettingsField::Speed => "Speed",
            SettingsField::BitDepth => "Bit Depth",
            SettingsField::Threads => "Threads",
            SettingsField::NameType => "Name Type",
            SettingsField::Replace => "Replace Original",
            SettingsField::RemoveAlpha => "Remove Alpha",
            SettingsField::Score => "SSIMULACRA 2",
        }
    }

    pub fn next(self) -> Self {
        let pos = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(pos + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let pos = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(pos + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

// ─── Job state ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Idle,
    Running,
    /// Stop requested; waiting for the files already encoding to finish.
    Stopping,
    Done,
}

// ─── Row state ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum RowState {
    Queued,
    Encoding {
        since: Instant,
        progress: Arc<crate::encoders::avif::encode::EncodeProgress>,
        preview: Option<Arc<LivePreview>>,
    },
    Done {
        orig: u64,
        enc: u64,
        elapsed: Duration,
        score: Option<f64>,
        /// Where the AVIF was written; `None` in benchmark mode.
        output: Option<PathBuf>,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct FileRow {
    pub name: String,
    pub orig_size: u64,
    /// Source path; identifies the row (names are not unique).
    pub path: PathBuf,
    /// If true this file is excluded from the next encode run.
    pub skipped: bool,
    pub state: RowState,
}

// ─── Editable settings ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ConvertSettings {
    pub quality: u8,
    pub speed: u8,
    pub bit_depth: u8,
    /// Not editable in the popup; taken from `--grid`.
    pub grid: GridMode,
    pub threads: usize,
    pub name_type: Name,
    pub replace: bool,
    /// Not editable in the popup; taken from `--overwrite`.
    pub overwrite: bool,
    pub remove_alpha: bool,
    /// Compute the SSIMULACRA 2 score of each result.
    pub score: bool,
    /// Not editable in the popup; taken from `--priority`.
    pub priority: ThreadNice,
}

impl ConvertSettings {
    pub fn new(convert: &Convert) -> Self {
        let encode = &convert.encode;
        ConvertSettings {
            quality: encode.quality,
            speed: encode.speed,
            bit_depth: encode.bit_depth,
            grid: encode.grid,
            threads: encode.threads,
            name_type: encode.name_type,
            replace: encode.replace,
            overwrite: encode.overwrite,
            remove_alpha: encode.remove_alpha,
            score: convert.score,
            priority: encode.priority,
        }
    }
}

// ─── Inspect state ───────────────────────────────────────────────────────────

/// One visible row in the flattened box tree.
#[derive(Debug, Clone)]
pub struct FlatNode {
    pub offset: usize,
    pub depth: usize,
    pub fourcc: [u8; 4],
    pub size: usize,
    pub has_children: bool,
    pub is_expanded: bool,
    pub detail: crate::isobmff::BoxDetail,
}

pub struct InspectState {
    pub file_path: Option<std::path::PathBuf>,
    pub parsed: Option<crate::isobmff::ParsedAvif>,
    pub error: Option<String>,
    pub flat: Vec<FlatNode>,
    pub cursor: usize,
    expanded: std::collections::HashSet<usize>,
}

impl InspectState {
    fn new() -> Self {
        InspectState {
            file_path: None,
            parsed: None,
            error: None,
            flat: Vec::new(),
            cursor: 0,
            expanded: std::collections::HashSet::new(),
        }
    }

    pub fn load(&mut self, path: std::path::PathBuf) {
        self.file_path = Some(path.clone());
        self.cursor = 0;
        match crate::isobmff::parse_file(&path) {
            Ok(parsed) => {
                // Pre-expand top-level boxes for a useful default view.
                self.expanded.clear();
                for n in &parsed.root_boxes {
                    // expand meta and its direct children by default
                    if &n.fourcc == b"meta" {
                        self.expanded.insert(n.offset);
                        for c in &n.children {
                            if matches!(&c.fourcc, b"iprp" | b"iinf") {
                                self.expanded.insert(c.offset);
                            }
                        }
                    }
                }
                self.flat = Self::build_flat(&parsed.root_boxes, &self.expanded, 0);
                self.parsed = Some(parsed);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
                self.parsed = None;
                self.flat = Vec::new();
            }
        }
    }

    pub fn toggle_expand(&mut self) {
        if let Some(node) = self.flat.get(self.cursor) {
            if !node.has_children {
                return;
            }
            let off = node.offset;
            if self.expanded.contains(&off) {
                self.expanded.remove(&off);
            } else {
                self.expanded.insert(off);
            }
            if let Some(parsed) = &self.parsed {
                self.flat = Self::build_flat(&parsed.root_boxes, &self.expanded, 0);
            }
            self.cursor = self.cursor.min(self.flat.len().saturating_sub(1));
        }
    }

    fn build_flat(
        nodes: &[crate::isobmff::BoxNode],
        expanded: &std::collections::HashSet<usize>,
        depth: usize,
    ) -> Vec<FlatNode> {
        let mut out = Vec::new();
        for n in nodes {
            let is_expanded = expanded.contains(&n.offset);
            out.push(FlatNode {
                offset: n.offset,
                depth,
                fourcc: n.fourcc,
                size: n.size,
                has_children: !n.children.is_empty(),
                is_expanded,
                detail: n.detail.clone(),
            });
            if is_expanded {
                out.extend(Self::build_flat(&n.children, expanded, depth + 1));
            }
        }
        out
    }
}

// ─── App ────────────────────────────────────────────────────────────────────

pub struct App {
    pub tab: Tab,
    /// Whether the settings popup overlay is open.
    pub settings_open: bool,
    pub active_field: SettingsField,
    pub settings: ConvertSettings,
    pub job_status: JobStatus,
    pub cancel: Arc<AtomicBool>,

    // File table
    pub rows: Vec<FileRow>,
    /// Cursor position in the file table (absolute row index).
    pub cursor: usize,
    pub total_files: usize,
    pub done_count: usize,
    pub error_count: usize,
    pub total_orig: u64,
    pub total_enc: u64,
    pub run_elapsed: Option<Duration>,
    pub pipeline_done: bool,
    /// The last run was stopped before all files were encoded.
    pub run_cancelled: bool,
    /// Last error that is not tied to a file, shown in the totals bar.
    pub message: Option<String>,
    /// `q` was pressed while running: quit once the pipeline finishes.
    quit_pending: bool,

    pub inspect: InspectState,
    pub preview: PreviewPane,
    pub tick: u64,
    rx: Option<Receiver<ConvEvent>>,
}

impl App {
    pub fn new(convert: &Convert, preview: PreviewPane) -> Self {
        App {
            tab: Tab::Convert,
            settings_open: false,
            active_field: SettingsField::Quality,
            settings: ConvertSettings::new(convert),
            job_status: JobStatus::Idle,
            cancel: Arc::new(AtomicBool::new(false)),
            rows: Vec::new(),
            cursor: 0,
            total_files: 0,
            done_count: 0,
            error_count: 0,
            total_orig: 0,
            total_enc: 0,
            run_elapsed: None,
            pipeline_done: false,
            run_cancelled: false,
            message: None,
            quit_pending: false,
            inspect: InspectState::new(),
            preview,
            tick: 0,
            rx: None,
        }
    }

    /// Discover files from the given paths and populate rows as Queued.
    /// Called at startup so the user sees the file list before pressing Enter.
    pub fn discover(&mut self, convert: &Convert) {
        let files = parse_files(&convert.path, convert.depth);
        self.total_files = files.len();
        // Preserve existing skip flags when re-discovering (c=clear re-uses this).
        self.rows = files
            .into_iter()
            .map(|f| {
                let prev_skipped = self
                    .rows
                    .iter()
                    .find(|r| r.path == f.metadata.path)
                    .map(|r| r.skipped)
                    .unwrap_or(false);
                FileRow {
                    name: f.metadata.filename.clone(),
                    orig_size: f.metadata.size,
                    path: f.metadata.path.clone(),
                    skipped: prev_skipped,
                    state: RowState::Queued,
                }
            })
            .collect();
    }

    /// Start encoding with the current settings.
    pub fn start_pipeline(&mut self, convert: &Convert) {
        // Sources removed by a previous run (replace on) can't be re-encoded.
        self.rows.retain(|r| r.path.is_file());
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.rows
            .iter_mut()
            .for_each(|r| r.state = RowState::Queued);
        self.done_count = 0;
        self.error_count = 0;
        self.total_orig = 0;
        self.total_enc = 0;
        self.run_elapsed = None;
        self.pipeline_done = false;
        self.message = None;

        let paths: Vec<PathBuf> = self
            .rows
            .iter()
            .filter(|r| !r.skipped)
            .map(|r| r.path.clone())
            .collect();
        self.total_files = paths.len();

        let s = &self.settings;
        let opts = EncodeOpts {
            quality: s.quality,
            speed: s.speed,
            bit_depth: s.bit_depth,
            grid: s.grid,
            threads: s.threads,
            name_type: s.name_type,
            replace: s.replace,
            overwrite: s.overwrite,
            remove_alpha: s.remove_alpha,
            benchmark: convert.benchmark,
            output_file: convert.output_file.clone(),
            priority: s.priority,
            cancel: Arc::new(AtomicBool::new(false)),
            score: s.score,
            preview: true,
        };

        if paths.is_empty() {
            self.job_status = JobStatus::Done;
            return;
        }
        if let Err(e) = opts.validate(paths.len()) {
            self.message = Some(e.to_string());
            self.job_status = JobStatus::Idle;
            return;
        }

        self.cancel = Arc::clone(&opts.cancel);
        self.job_status = JobStatus::Running;
        let (tx, rx) = std::sync::mpsc::channel::<ConvEvent>();
        self.rx = Some(rx);
        std::thread::spawn(move || run_pipeline(paths, opts, tx));
    }

    pub fn stop_pipeline(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        for row in &self.rows {
            if let RowState::Encoding { progress, .. } = &row.state {
                progress.cancel();
            }
        }
        self.job_status = JobStatus::Stopping;
    }

    pub fn clear_results(&mut self, convert: &Convert) {
        self.job_status = JobStatus::Idle;
        self.done_count = 0;
        self.error_count = 0;
        self.total_orig = 0;
        self.total_enc = 0;
        self.run_elapsed = None;
        self.pipeline_done = false;
        self.message = None;
        self.rx = None;
        // Re-discover so the list is refreshed.
        self.discover(convert);
    }

    pub fn poll_events(&mut self) {
        #[cfg(feature = "viewer")]
        if let Some(error) = crate::viewer::take_error() {
            self.message = Some(error);
        }
        let rx = match self.rx.as_ref() {
            Some(r) => r,
            None => {
                self.tick = self.tick.wrapping_add(1);
                return;
            }
        };

        while let Ok(event) = rx.try_recv() {
            let (path, state) = match event {
                ConvEvent::Begin {
                    path,
                    progress,
                    preview,
                } => (
                    path,
                    RowState::Encoding {
                        since: Instant::now(),
                        progress,
                        preview,
                    },
                ),
                ConvEvent::Done {
                    path,
                    output,
                    orig_size,
                    enc_size,
                    elapsed,
                    score,
                } => {
                    self.total_orig += orig_size;
                    self.total_enc += enc_size;
                    self.done_count += 1;
                    let state = RowState::Done {
                        orig: orig_size,
                        enc: enc_size,
                        elapsed,
                        score,
                        output,
                    };
                    (path, state)
                }
                ConvEvent::Error { path, error } => {
                    self.error_count += 1;
                    (path, RowState::Error(error))
                }
                ConvEvent::Cancelled { path } => (path, RowState::Queued),
                ConvEvent::Finished { elapsed, cancelled } => {
                    self.run_elapsed = Some(elapsed);
                    self.run_cancelled = cancelled;
                    self.pipeline_done = true;
                    self.job_status = JobStatus::Done;
                    continue;
                }
            };
            if let Some(row) = self.rows.iter_mut().find(|r| r.path == path) {
                if let RowState::Encoding {
                    preview: Some(preview),
                    ..
                } = &row.state
                {
                    if let RowState::Done { output, .. } = &state {
                        self.preview.last = Some((row.name.clone(), Arc::clone(preview)));
                        // A window watching this encode moves on to its file.
                        #[cfg(feature = "viewer")]
                        if let Some(output) = output.as_ref().filter(|_| row.path.is_file()) {
                            crate::viewer::finished(
                                preview,
                                crate::viewer::Request::Files {
                                    original: row.path.clone(),
                                    encoded: output.clone(),
                                },
                            );
                        }
                        #[cfg(not(feature = "viewer"))]
                        let _ = output;
                    }
                }
                row.state = state;
            }
        }

        self.tick = self.tick.wrapping_add(1);
    }

    /// The image for the preview pane: the one under the cursor if it is
    /// encoding, else the one that started last, else the last one done.
    /// `None` when the pane is off or there is nothing to show.
    pub fn preview_source(&self) -> Option<Source<'_>> {
        if self.preview.mode == PreviewMode::Off {
            return None;
        }
        fn encoding(row: &FileRow) -> Option<(Instant, &str, &Arc<LivePreview>)> {
            match &row.state {
                RowState::Encoding {
                    since,
                    preview: Some(preview),
                    ..
                } => Some((*since, row.name.as_str(), preview)),
                _ => None,
            }
        }
        let (name, preview) = self
            .rows
            .get(self.cursor)
            .and_then(encoding)
            .or_else(|| self.rows.iter().filter_map(encoding).max_by_key(|e| e.0))
            .map(|(_, name, preview)| (name, preview))
            .or_else(|| self.preview.last.as_ref().map(|(n, p)| (n.as_str(), p)))?;
        Some(Source { name, preview })
    }

    /// Opens the comparison window for the row under the cursor.
    #[cfg(feature = "viewer")]
    fn open_viewer(&mut self) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        self.message = match &row.state {
            RowState::Done {
                output: Some(output),
                ..
            } if row.path.is_file() => {
                crate::viewer::open(crate::viewer::Request::Files {
                    original: row.path.clone(),
                    encoded: output.clone(),
                });
                None
            }
            RowState::Done { output: None, .. } => {
                Some("Nothing to compare: benchmark mode saves no AVIF".into())
            }
            RowState::Done { .. } => Some(format!("{} was removed (replace is on)", row.name)),
            RowState::Encoding {
                preview: Some(preview),
                ..
            } => {
                crate::viewer::open(crate::viewer::Request::Live {
                    original: row.path.clone(),
                    preview: Arc::clone(preview),
                });
                None
            }
            _ => Some("Compare: pick a file that is encoding or done".into()),
        };
    }

    /// No job is running or stopping.
    pub fn is_idle(&self) -> bool {
        matches!(self.job_status, JobStatus::Idle | JobStatus::Done)
    }

    // ─── Settings field mutation ──────────────────────────────────────────

    pub fn settings_increment(&mut self) {
        match self.active_field {
            SettingsField::Quality => self.settings.quality = (self.settings.quality + 1).min(100),
            SettingsField::Speed => self.settings.speed = (self.settings.speed + 1).min(10),
            SettingsField::BitDepth => {
                self.settings.bit_depth = match self.settings.bit_depth {
                    8 => 10,
                    10 => 12,
                    _ => 8,
                };
            }
            SettingsField::Threads => self.settings.threads += 1,
            SettingsField::NameType => {
                self.settings.name_type = cycle_name(self.settings.name_type, 1)
            }
            SettingsField::Replace => self.settings.replace = !self.settings.replace,
            SettingsField::RemoveAlpha => self.settings.remove_alpha = !self.settings.remove_alpha,
            SettingsField::Score => self.settings.score = !self.settings.score,
        }
    }

    pub fn settings_decrement(&mut self) {
        match self.active_field {
            SettingsField::Quality => {
                self.settings.quality = (self.settings.quality).saturating_sub(1).max(1)
            }
            SettingsField::Speed => {
                self.settings.speed = (self.settings.speed).saturating_sub(1).max(1)
            }
            SettingsField::BitDepth => {
                self.settings.bit_depth = match self.settings.bit_depth {
                    12 => 10,
                    10 => 8,
                    _ => 12,
                };
            }
            SettingsField::Threads => {
                self.settings.threads = self.settings.threads.saturating_sub(1)
            }
            SettingsField::NameType => {
                self.settings.name_type = cycle_name(self.settings.name_type, -1)
            }
            SettingsField::Replace => self.settings.replace = !self.settings.replace,
            SettingsField::RemoveAlpha => self.settings.remove_alpha = !self.settings.remove_alpha,
            SettingsField::Score => self.settings.score = !self.settings.score,
        }
    }
}

fn cycle_name(current: Name, dir: i32) -> Name {
    use Name::*;
    let order = [MD5, SHA256, Blake2, Random, Same];
    let pos = order
        .iter()
        .position(|n| {
            matches!(
                (n, current),
                (MD5, MD5) | (SHA256, SHA256) | (Blake2, Blake2) | (Random, Random) | (Same, Same)
            )
        })
        .unwrap_or(0);
    let next = ((pos as i32 + dir).rem_euclid(order.len() as i32)) as usize;
    order[next]
}

// ─── Entry point ─────────────────────────────────────────────────────────────

pub fn run(convert: Convert) -> Result<()> {
    install_panic_hook();
    let mut terminal = ratatui::try_init()?;
    // Before the event loop reads stdin: the terminal answers there.
    let preview = PreviewPane::detect();
    let result = event_loop(&mut terminal, &convert, preview);
    ratatui::restore();
    result
}

/// Restores the terminal before a panic on the UI thread is reported.
/// Panics on encoder threads are caught and shown as row errors instead,
/// so they must not tear down the UI or print over it.
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() == Some("main") {
            ratatui::restore();
            default(info);
        }
    }));
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    convert: &Convert,
    preview: PreviewPane,
) -> Result<()> {
    let mut app = App::new(convert, preview);
    // Discover files immediately so the list is visible before the job starts.
    app.discover(convert);

    let tick_interval = Duration::from_millis(50); // ~20 fps
    loop {
        app.poll_events();
        if app.quit_pending && app.job_status != JobStatus::Stopping {
            return Ok(());
        }
        terminal.draw(|f| ui::draw(f, &app))?;

        if event::poll(tick_interval)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && handle_key(&mut app, convert, key.code) {
                    return Ok(());
                }
            }
        }
    }
}

/// Handles one key press. Returns true when the app should quit now.
fn handle_key(app: &mut App, convert: &Convert, code: KeyCode) -> bool {
    match code {
        KeyCode::Esc if app.settings_open => {
            app.settings_open = false;
            return false;
        }
        // While encoding, the first `q` stops and quits once in-flight files
        // finish (so no half-written output is left); a second `q` forces it.
        KeyCode::Char('q') => {
            if app.quit_pending
                || !matches!(app.job_status, JobStatus::Running | JobStatus::Stopping)
            {
                return true;
            }
            app.stop_pipeline();
            app.quit_pending = true;
            return false;
        }
        _ => {}
    }

    // Settings popup is open — all keys go to the settings handler.
    if app.settings_open {
        handle_settings_keys(app, convert, code);
        return false;
    }

    // Normal navigation.
    match code {
        // Tab / Shift-Tab: cycle through main tabs.
        KeyCode::Tab | KeyCode::BackTab => {
            let next_tab = if code == KeyCode::Tab {
                app.tab.next()
            } else {
                app.tab.prev()
            };
            app.tab = next_tab;
            // When switching to Inspect, load the file under the Convert cursor.
            if next_tab == Tab::Inspect {
                if let Some(row) = app.rows.get(app.cursor) {
                    let path = match &row.state {
                        RowState::Done {
                            output: Some(out), ..
                        } => out.clone(),
                        _ => row.path.clone(),
                    };
                    app.inspect.load(path);
                }
            }
        }
        // `s` or `?`: open settings popup (Convert only).
        KeyCode::Char('s') | KeyCode::Char('?') if app.tab == Tab::Convert => {
            if app.is_idle() {
                app.settings_open = true;
            }
        }

        // ── Inspect tab navigation ──────────────────────────────────────────
        KeyCode::Down | KeyCode::Char('j') if app.tab == Tab::Inspect => {
            app.inspect.cursor =
                (app.inspect.cursor + 1).min(app.inspect.flat.len().saturating_sub(1));
        }
        KeyCode::Up | KeyCode::Char('k') if app.tab == Tab::Inspect => {
            app.inspect.cursor = app.inspect.cursor.saturating_sub(1);
        }
        KeyCode::Enter | KeyCode::Char(' ') if app.tab == Tab::Inspect => {
            app.inspect.toggle_expand();
        }

        // ── Convert tab navigation ──────────────────────────────────────────
        KeyCode::Down | KeyCode::Char('j') => {
            app.cursor = (app.cursor + 1).min(app.rows.len().saturating_sub(1));
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.cursor = app.cursor.saturating_sub(1);
        }
        // Space: toggle skip flag (only when idle/done).
        KeyCode::Char(' ') if app.is_idle() => {
            if let Some(row) = app.rows.get_mut(app.cursor) {
                if matches!(row.state, RowState::Queued) {
                    row.skipped = !row.skipped;
                }
            }
        }
        // Start / re-run.
        KeyCode::Char('r') | KeyCode::Enter if app.tab == Tab::Convert && app.is_idle() => {
            app.start_pipeline(convert);
        }
        // Compare the file under the cursor with its AVIF in a window.
        #[cfg(feature = "viewer")]
        KeyCode::Char('v') if app.tab == Tab::Convert => app.open_viewer(),
        // Preview: terminal graphics, half blocks, off.
        KeyCode::Char('p') if app.tab == Tab::Convert => app.preview.next_mode(),
        // Stop.
        KeyCode::Char('x') if app.job_status == JobStatus::Running => {
            app.stop_pipeline();
        }
        // Clear.
        KeyCode::Char('c') if app.job_status == JobStatus::Done => {
            app.clear_results(convert);
        }
        _ => {}
    }
    false
}

fn handle_settings_keys(app: &mut App, convert: &Convert, code: KeyCode) {
    match code {
        KeyCode::Down | KeyCode::Char('j') => app.active_field = app.active_field.next(),
        KeyCode::Up | KeyCode::Char('k') => app.active_field = app.active_field.prev(),
        KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('+') => app.settings_increment(),
        KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('-') => app.settings_decrement(),
        // Enter / r from inside the popup also starts the job and closes the popup.
        KeyCode::Char('r') | KeyCode::Enter if app.is_idle() => {
            app.settings_open = false;
            app.start_pipeline(convert);
        }
        // `s` or `?` closes the popup.
        KeyCode::Char('s') | KeyCode::Char('?') => {
            app.settings_open = false;
        }
        _ => {}
    }
}
