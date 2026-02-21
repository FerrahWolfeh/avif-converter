pub mod tabs;
pub mod ui;

use std::sync::mpsc::Receiver;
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
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};

/// Which top-level tab is active.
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

/// State for each row in the file table.
#[derive(Debug, Clone)]
pub enum RowState {
    #[allow(dead_code)] // will be used when pre-populating rows from dir scans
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
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct FileRow {
    pub name: String,
    pub orig_size: u64,
    pub state: RowState,
}

/// Overall application state.
pub struct App {
    pub tab: Tab,
    /// Live file rows driven by ConvEvent messages.
    pub rows: Vec<FileRow>,
    /// Running totals.
    pub total_files: usize,
    pub done_count: usize,
    pub error_count: usize,
    pub total_orig: u64,
    pub total_enc: u64,
    pub run_elapsed: Option<Duration>,
    pub pipeline_done: bool,
    /// Tick to animate in-progress spinners.
    pub tick: u64,
    /// Receiver from the pipeline thread. None before the run starts.
    rx: Option<Receiver<ConvEvent>>,
}

impl App {
    pub fn new() -> Self {
        App {
            tab: Tab::Convert,
            rows: Vec::new(),
            total_files: 0,
            done_count: 0,
            error_count: 0,
            total_orig: 0,
            total_enc: 0,
            run_elapsed: None,
            pipeline_done: false,
            tick: 0,
            rx: None,
        }
    }

    /// Kick off the encoding pipeline in a background thread.
    pub fn start_pipeline(&mut self, avif_cmd: &Avif, globals: &Globals) {
        let opts = EncodeOpts {
            quality: globals.quality,
            speed: globals.speed,
            bit_depth: globals.bit_depth,
            threads: globals.threads,
            name_type: globals.name_type,
            keep: globals.keep,
            remove_alpha: globals.remove_alpha,
            benchmark: avif_cmd.benchmark,
            output_file: avif_cmd.output_file.clone(),
            depth: avif_cmd.depth,
            priority: globals.priority,
            quiet: globals.quiet,
            #[cfg(feature = "ssim")]
            ssim: avif_cmd.ssim,
            #[cfg(feature = "ssim")]
            ssim_save: avif_cmd.ssim_save,
            #[cfg(feature = "ssim")]
            window_size: avif_cmd.window_size,
        };

        let paths = avif_cmd.path.clone();
        let (tx, rx) = std::sync::mpsc::channel::<ConvEvent>();
        self.rx = Some(rx);

        std::thread::spawn(move || {
            let _ = run_pipeline(&paths, opts, tx);
        });
    }

    /// Drain pending pipeline events into application state.
    pub fn poll_events(&mut self) {
        let rx = match self.rx.as_ref() {
            Some(r) => r,
            None => return,
        };

        while let Ok(event) = rx.try_recv() {
            match event {
                ConvEvent::FileList { files } => {
                    // Pre-populate every file as Queued so the table appears immediately.
                    self.rows = files
                        .into_iter()
                        .map(|(name, orig_size)| FileRow {
                            name,
                            orig_size,
                            state: RowState::Queued,
                        })
                        .collect();
                }
                ConvEvent::Started { total } => {
                    self.total_files = total;
                }
                ConvEvent::FileBegin { name } => {
                    // Transition the matching row from Queued → Encoding.
                    if let Some(row) = self.rows.iter_mut().find(|r| r.name == name) {
                        row.state = RowState::Encoding {
                            since: Instant::now(),
                        };
                    }
                }
                ConvEvent::FileDone {
                    name,
                    orig_size,
                    enc_size,
                    elapsed,
                    ssim,
                    psnr,
                } => {
                    self.total_orig += orig_size;
                    self.total_enc += enc_size;
                    self.done_count += 1;

                    if let Some(row) = self.rows.iter_mut().find(|r| r.name == name) {
                        row.state = RowState::Done {
                            orig: orig_size,
                            enc: enc_size,
                            elapsed,
                            ssim,
                            psnr,
                        };
                    } else {
                        self.rows.push(FileRow {
                            name: name.clone(),
                            orig_size,
                            state: RowState::Done {
                                orig: orig_size,
                                enc: enc_size,
                                elapsed,
                                ssim,
                                psnr,
                            },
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
                            state: RowState::Error(error),
                        });
                    }
                }
                ConvEvent::Complete { elapsed, .. } => {
                    self.run_elapsed = Some(elapsed);
                    self.pipeline_done = true;
                }
            }
        }

        self.tick = self.tick.wrapping_add(1);
    }
}

/// Entry point for TUI mode. Sets up the terminal, runs the event loop, then restores.
pub fn run(avif_cmd: Avif, globals: &Globals) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new();
    app.start_pipeline(&avif_cmd, globals);

    // Pre-populate rows as Queued so they appear immediately.
    for path in &avif_cmd.path {
        // If a single directory was passed, we don't know the file list yet;
        // rows will be added dynamically as Done events arrive.
        if path.is_file() {
            if let Some(name) = path.file_name() {
                let size = path.metadata().map(|m| m.len()).unwrap_or(0);
                app.rows.push(FileRow {
                    name: name.to_string_lossy().to_string(),
                    orig_size: size,
                    state: RowState::Encoding {
                        since: Instant::now(),
                    },
                });
                app.total_files += 1;
            }
        }
    }

    let tick_interval = Duration::from_millis(80);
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
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Tab => app.tab = app.tab.next(),
                        KeyCode::BackTab => app.tab = app.tab.prev(),
                        _ => {}
                    }
                }
            }
        }

        if last_tick.elapsed() >= tick_interval {
            last_tick = Instant::now();
        }
    }

    // Restore terminal.
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    Ok(())
}
