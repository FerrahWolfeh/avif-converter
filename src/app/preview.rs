//! The live preview pane: draws a [`LivePreview`] with whatever graphics the
//! terminal has (kitty, sixel or iTerm2 images; coloured half blocks
//! anywhere else).

use std::cell::RefCell;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use image::{imageops::FilterType, DynamicImage, RgbImage};
use ratatui::{
    layout::{Rect, Size},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use ratatui_image::{
    picker::{cap_parser::QueryStdioOptions, Picker, ProtocolType},
    protocol::Protocol,
    Image, Resize,
};

use crate::core::preview::LivePreview;

/// What the pane draws with; `p` steps through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    /// The terminal's own graphics, as detected at start.
    Graphics(ProtocolType),
    /// Coloured half blocks: works in any truecolour terminal.
    Halfblocks,
    Off,
}

impl PreviewMode {
    pub fn label(self) -> &'static str {
        match self {
            PreviewMode::Graphics(ProtocolType::Kitty) => "kitty",
            PreviewMode::Graphics(ProtocolType::Sixel) => "sixel",
            PreviewMode::Graphics(ProtocolType::Iterm2) => "iTerm2",
            PreviewMode::Graphics(ProtocolType::Halfblocks) | PreviewMode::Halfblocks => {
                "half blocks"
            }
            PreviewMode::Off => "off",
        }
    }
}

/// The image an encoder is drawing, under a name for the pane's title.
pub struct Source<'a> {
    pub name: &'a str,
    pub preview: &'a Arc<LivePreview>,
}

pub struct PreviewPane {
    picker: Picker,
    pub mode: PreviewMode,
    /// The last image that finished, shown when nothing is encoding.
    pub last: Option<(String, Arc<LivePreview>)>,
    cache: RefCell<Option<Cached>>,
}

/// The terminal image for one state of one preview in one area.
struct Cached {
    source: Weak<LivePreview>,
    generation: u64,
    area: Rect,
    mode: PreviewMode,
    built: Instant,
    image: Result<Protocol, String>,
}

impl PreviewPane {
    /// Asks the terminal what it can draw. Call before reading any input:
    /// the answer comes in on stdin.
    pub fn detect() -> Self {
        // In kitty, images can go through shared memory rather than
        // base64 down the tty; the probe falls back if the terminal says no.
        let options = QueryStdioOptions {
            kitty_shared_memory_object: QueryStdioOptions::probe_kitty_smo(),
            ..Default::default()
        };
        let picker =
            Picker::from_query_stdio_with_options(options).unwrap_or_else(|_| Picker::halfblocks());
        let mode = match picker.protocol_type() {
            ProtocolType::Halfblocks => PreviewMode::Halfblocks,
            other => PreviewMode::Graphics(other),
        };
        PreviewPane {
            picker,
            mode,
            last: None,
            cache: RefCell::new(None),
        }
    }

    /// Graphics (if any), half blocks, off, and round again.
    pub fn next_mode(&mut self) {
        let graphics = match self.picker.protocol_type() {
            ProtocolType::Halfblocks => None,
            other => Some(PreviewMode::Graphics(other)),
        };
        self.mode = match self.mode {
            PreviewMode::Graphics(_) => PreviewMode::Halfblocks,
            PreviewMode::Halfblocks => PreviewMode::Off,
            PreviewMode::Off => graphics.unwrap_or(PreviewMode::Halfblocks),
        };
        self.cache.replace(None);
    }

    /// Images are rebuilt at most this often while an encode changes them:
    /// half blocks are cheap, graphics resend the whole picture.
    fn interval(&self) -> Duration {
        match self.mode {
            PreviewMode::Graphics(_) => Duration::from_millis(250),
            _ => Duration::from_millis(100),
        }
    }

    pub fn draw(&self, f: &mut Frame, area: Rect, source: Source<'_>) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(Span::styled(
                format!(" {} ", source.name),
                Style::default().fg(Color::Cyan),
            ))
            .title_bottom(Line::from(Span::styled(
                format!(" p=preview: {} ", self.mode.label()),
                Style::default().fg(Color::DarkGray),
            )));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let mut cache = self.cache.borrow_mut();
        let generation = source.preview.generation();
        let stale = match cache.as_ref() {
            None => true,
            Some(c) => {
                c.source
                    .upgrade()
                    .is_none_or(|prev| !Arc::ptr_eq(&prev, source.preview))
                    || c.area != inner
                    || c.mode != self.mode
                    || (c.generation != generation && c.built.elapsed() >= self.interval())
            }
        };
        if stale {
            *cache = Some(Cached {
                source: Arc::downgrade(source.preview),
                generation,
                area: inner,
                mode: self.mode,
                built: Instant::now(),
                image: self.build(source.preview, inner),
            });
        }

        match &cache.as_ref().expect("just filled").image {
            Ok(image) => {
                // Centre what the image takes up in the pane.
                let size = image.size();
                let x = inner.x + inner.width.saturating_sub(size.width) / 2;
                let y = inner.y + inner.height.saturating_sub(size.height) / 2;
                let at = Rect::new(x, y, size.width, size.height).intersection(inner);
                f.render_widget(Image::new(image), at);
            }
            Err(e) => f.render_widget(
                Paragraph::new(e.as_str()).style(Style::default().fg(Color::DarkGray)),
                inner,
            ),
        }
    }

    fn build(&self, preview: &LivePreview, area: Rect) -> Result<Protocol, String> {
        let (width, height, rgb) = preview.snapshot().ok_or("loading…")?;
        let image = RgbImage::from_raw(width, height, rgb).ok_or("bad preview size")?;
        let mut picker = self.picker.clone();
        if self.mode == PreviewMode::Halfblocks {
            picker.set_protocol_type(ProtocolType::Halfblocks);
        }
        picker
            .new_protocol(
                DynamicImage::ImageRgb8(image),
                Size::new(area.width, area.height),
                Resize::Scale(Some(FilterType::Triangle)),
            )
            .map_err(|e| e.to_string())
    }
}
