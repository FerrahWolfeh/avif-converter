pub mod tabs;
pub mod ui;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc::Receiver, Arc};
use std::time::{Duration, Instant};

use color_eyre::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};

use crate::cli::commands::avif::Avif;
use crate::cli::Args as Globals;
use crate::cli::ThreadNice;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};
use crate::name_fun::Name;
use crate::utils::parse_files;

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
    Keep,
    RemoveAlpha,
}

impl SettingsField {
    pub const ALL: &'static [SettingsField] = &[
        SettingsField::Quality,
        SettingsField::Speed,
        SettingsField::BitDepth,
        SettingsField::Threads,
        SettingsField::NameType,
        SettingsField::Keep,
        SettingsField::RemoveAlpha,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsField::Quality => "Quality",
            SettingsField::Speed => "Speed",
            SettingsField::BitDepth => "Bit Depth",
            SettingsField::Threads => "Threads",
            SettingsField::NameType => "Name Type",
            SettingsField::Keep => "Keep Original",
            SettingsField::RemoveAlpha => "Remove Alpha",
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
    Done,
}

// ─── Row state ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum RowState {
    Queued,
    Encoding {
        since: Instant,
    },
    Done {
        orig: u64,
        enc: u64,
        elapsed: Duration,
        ssim: Option<f64>,
        psnr: Option<f64>,
        output_name: String,
        /// Full path to the encoded AVIF file, used by the Inspect tab.
        output_path: std::path::PathBuf,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct FileRow {
    pub name: String,
    pub orig_size: u64,
    /// Full path used when assembling the encode job list.
    pub path: std::path::PathBuf,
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
    pub threads: usize,
    pub name_type: Name,
    pub keep: bool,
    pub remove_alpha: bool,
}

impl ConvertSettings {
    pub fn from_globals(globals: &Globals) -> Self {
        ConvertSettings {
            quality: globals.quality,
            speed: globals.speed,
            bit_depth: globals.bit_depth,
            threads: globals.threads,
            name_type: globals.name_type,
            keep: globals.keep,
            remove_alpha: globals.remove_alpha,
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

    pub inspect: InspectState,
    pub tick: u64,
    rx: Option<Receiver<ConvEvent>>,
}

impl App {
    pub fn new(globals: &Globals) -> Self {
        App {
            tab: Tab::Convert,
            settings_open: false,
            active_field: SettingsField::Quality,
            settings: ConvertSettings::from_globals(globals),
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
            inspect: InspectState::new(),
            tick: 0,
            rx: None,
        }
    }

    /// Discover files from the given paths and populate rows as Queued.
    /// Called at startup so the user sees the file list before pressing Enter.
    pub fn discover(&mut self, avif_cmd: &Avif) {
        let files = parse_files(&avif_cmd.path, avif_cmd.depth);
        let mut files = files;
        files.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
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
    pub fn start_pipeline(&mut self, avif_cmd: &Avif) {
        // Reset rows to Queued (preserve skipped state).
        self.rows
            .iter_mut()
            .for_each(|r| r.state = RowState::Queued);
        self.done_count = 0;
        self.error_count = 0;
        self.total_orig = 0;
        self.total_enc = 0;
        self.run_elapsed = None;
        self.pipeline_done = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.job_status = JobStatus::Running;

        // Only encode non-skipped files.
        let paths: Vec<std::path::PathBuf> = self
            .rows
            .iter()
            .filter(|r| !r.skipped)
            .map(|r| r.path.clone())
            .collect();

        if paths.is_empty() {
            self.job_status = JobStatus::Done;
            return;
        }

        let opts = EncodeOpts {
            quality: self.settings.quality,
            speed: self.settings.speed,
            bit_depth: self.settings.bit_depth,
            threads: self.settings.threads,
            name_type: self.settings.name_type,
            keep: self.settings.keep,
            remove_alpha: self.settings.remove_alpha,
            benchmark: avif_cmd.benchmark,
            output_file: avif_cmd.output_file.clone(),
            depth: avif_cmd.depth,
            priority: ThreadNice::Default,
            quiet: false,
            cancel: Arc::clone(&self.cancel),
            #[cfg(feature = "ssim")]
            ssim: avif_cmd.ssim,
            #[cfg(feature = "ssim")]
            ssim_save: avif_cmd.ssim_save,
            #[cfg(feature = "ssim")]
            window_size: avif_cmd.window_size,
        };

        let (tx, rx) = std::sync::mpsc::channel::<ConvEvent>();
        self.rx = Some(rx);

        std::thread::spawn(move || {
            let _ = run_pipeline(&paths, opts, tx);
        });
    }

    pub fn stop_pipeline(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn clear_results(&mut self, avif_cmd: &Avif) {
        self.job_status = JobStatus::Idle;
        self.done_count = 0;
        self.error_count = 0;
        self.total_orig = 0;
        self.total_enc = 0;
        self.run_elapsed = None;
        self.pipeline_done = false;
        self.rx = None;
        // Re-discover so the list is refreshed.
        self.discover(avif_cmd);
    }

    pub fn poll_events(&mut self) {
        let rx = match self.rx.as_ref() {
            Some(r) => r,
            None => {
                self.tick = self.tick.wrapping_add(1);
                return;
            }
        };

        while let Ok(event) = rx.try_recv() {
            match event {
                // Pipeline re-sends the file list; update sizes in case they differ.
                ConvEvent::FileList { .. } => {}
                ConvEvent::Started { total } => {
                    self.total_files = total;
                }
                ConvEvent::FileBegin { name } => {
                    if let Some(row) = self.rows.iter_mut().find(|r| r.name == name) {
                        row.state = RowState::Encoding {
                            since: Instant::now(),
                        };
                    }
                }
                ConvEvent::FileDone {
                    name,
                    output_name,
                    output_path,
                    orig_size,
                    enc_size,
                    elapsed,
                    ssim,
                    psnr,
                } => {
                    self.total_orig += orig_size;
                    self.total_enc += enc_size;
                    self.done_count += 1;

                    let new_state = RowState::Done {
                        orig: orig_size,
                        enc: enc_size,
                        elapsed,
                        ssim,
                        psnr,
                        output_name,
                        output_path,
                    };
                    if let Some(row) = self.rows.iter_mut().find(|r| r.name == name) {
                        row.state = new_state;
                    } else {
                        self.rows.push(FileRow {
                            name,
                            orig_size,
                            path: std::path::PathBuf::new(),
                            skipped: false,
                            state: new_state,
                        });
                    }
                }
                ConvEvent::FileError { name, error } => {
                    self.error_count += 1;
                    if let Some(row) = self.rows.iter_mut().find(|r| r.name == name) {
                        row.state = RowState::Error(error);
                    } else {
                        self.rows.push(FileRow {
                            name,
                            orig_size: 0,
                            path: std::path::PathBuf::new(),
                            skipped: false,
                            state: RowState::Error(error),
                        });
                    }
                }
                ConvEvent::Complete { elapsed, .. } => {
                    self.run_elapsed = Some(elapsed);
                    self.pipeline_done = true;
                    self.job_status = JobStatus::Done;
                }
            }
        }

        self.tick = self.tick.wrapping_add(1);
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
            SettingsField::Keep => self.settings.keep = !self.settings.keep,
            SettingsField::RemoveAlpha => self.settings.remove_alpha = !self.settings.remove_alpha,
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
            SettingsField::Keep => self.settings.keep = !self.settings.keep,
            SettingsField::RemoveAlpha => self.settings.remove_alpha = !self.settings.remove_alpha,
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

pub fn run(avif_cmd: Avif, globals: &Globals) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(globals);
    // Discover files immediately so the list is visible before the job starts.
    app.discover(&avif_cmd);

    let tick_interval = Duration::from_millis(50); // ~20 fps
    let mut last_tick = Instant::now();

    loop {
        app.poll_events();
        terminal.draw(|f| ui::draw(f, &app))?;

        let timeout = tick_interval
            .checked_sub(last_tick.elapsed())
            .unwrap_or(Duration::ZERO);

        if event::poll(timeout)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    handle_key(&mut app, &avif_cmd, key.code);
                }
            }
        }

        if last_tick.elapsed() >= tick_interval {
            last_tick = Instant::now();
        }
    }
}

fn handle_key(app: &mut App, avif_cmd: &Avif, code: KeyCode) {
    // `q` / Esc always quits (unless settings popup is open, where Esc closes it).
    match code {
        KeyCode::Esc if app.settings_open => {
            app.settings_open = false;
            return;
        }
        KeyCode::Char('q') => {
            let _ = disable_raw_mode();
            let _ = execute!(std::io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
            std::process::exit(0);
        }
        _ => {}
    }

    // Settings popup is open — all keys go to the settings handler.
    if app.settings_open {
        handle_settings_keys(app, avif_cmd, code);
        return;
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
                        RowState::Done { output_path, .. }
                            if !output_path.as_os_str().is_empty() =>
                        {
                            output_path.clone()
                        }
                        _ => row.path.clone(),
                    };
                    app.inspect.load(path);
                }
            }
        }
        // `s` or `?`: open settings popup (Convert only).
        KeyCode::Char('s') | KeyCode::Char('?') if app.tab == Tab::Convert => {
            if app.job_status != JobStatus::Running {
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
        KeyCode::Char(' ') if app.job_status != JobStatus::Running => {
            if let Some(row) = app.rows.get_mut(app.cursor) {
                if matches!(row.state, RowState::Queued) {
                    row.skipped = !row.skipped;
                }
            }
        }
        // Start / re-run.
        KeyCode::Char('r') | KeyCode::Enter
            if app.tab == Tab::Convert && app.job_status != JobStatus::Running =>
        {
            app.start_pipeline(avif_cmd);
        }
        // Stop.
        KeyCode::Char('x') if app.job_status == JobStatus::Running => {
            app.stop_pipeline();
        }
        // Clear.
        KeyCode::Char('c') if app.job_status == JobStatus::Done => {
            app.clear_results(avif_cmd);
        }
        _ => {}
    }
}

fn handle_settings_keys(app: &mut App, avif_cmd: &Avif, code: KeyCode) {
    match code {
        KeyCode::Down | KeyCode::Char('j') => app.active_field = app.active_field.next(),
        KeyCode::Up | KeyCode::Char('k') => app.active_field = app.active_field.prev(),
        KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('+') => app.settings_increment(),
        KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('-') => app.settings_decrement(),
        // Enter / r from inside the popup also starts the job and closes the popup.
        KeyCode::Char('r') | KeyCode::Enter if app.job_status != JobStatus::Running => {
            app.settings_open = false;
            app.start_pipeline(avif_cmd);
        }
        // `s` or `?` closes the popup.
        KeyCode::Char('s') | KeyCode::Char('?') => {
            app.settings_open = false;
        }
        _ => {}
    }
}
