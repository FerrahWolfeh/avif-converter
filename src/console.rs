//! Desktop notifications.

use color_eyre::Result;
use notify_rust::Notification;

pub fn notify(summary: &str, body: &str) -> Result<()> {
    Notification::new()
        .appname("AVIF Converter")
        .summary(summary)
        .body(body)
        .icon("folder")
        .show()?;
    Ok(())
}
