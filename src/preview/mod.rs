//! Previews of attachments that are not images: the first page of a PDF file, and the first frame
//! of a video
//!
//! A preview is made without being asked for, and the file can come from anyone. Therefore this
//! happens in a second process, which has little time and memory, and which cannot open files or
//! connections. This process is gurk itself, started with [`RENDER_ARG`]: it reads the file from
//! its standard input, and writes the preview as PNG to its standard output.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, ensure};

use crate::signal::Attachment;

#[cfg(feature = "previews")]
mod pdf;
#[cfg(feature = "previews")]
mod renderer;
#[cfg(feature = "previews")]
mod video;

#[cfg(feature = "previews")]
pub use renderer::run as run_renderer;

const RENDER_ARG: &str = "--render-preview";

/// Limit for the size of a preview
const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;

/// Kinds of files that have a preview
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum Kind {
    Pdf,
    Video,
}

impl Kind {
    pub fn of(attachment: &Attachment) -> Option<Self> {
        if !cfg!(feature = "previews") {
            return None;
        }
        let extension = attachment.filename.extension().unwrap_or_default();
        if attachment.content_type == "application/pdf" || extension.eq_ignore_ascii_case("pdf") {
            Some(Self::Pdf)
        } else if attachment.content_type.starts_with("video/") {
            Some(Self::Video)
        } else {
            None
        }
    }
}

/// Sizes in pixels
#[derive(Debug, Clone, Copy)]
pub(crate) struct PreviewSize {
    /// Height of a line in the terminal
    pub line_height: u32,
    pub max_height: u32,
}

/// Makes the preview of the file at `path`, as PNG
pub(crate) fn make(path: &Path, kind: Kind, size: PreviewSize) -> anyhow::Result<Vec<u8>> {
    // on Linux, this also works if gurk was updated while it is running
    let gurk = if cfg!(target_os = "linux") {
        PathBuf::from("/proc/self/exe")
    } else {
        std::env::current_exe()?
    };
    let mut process = Command::new(gurk)
        .arg(RENDER_ARG)
        .arg(kind.to_string())
        .arg(size.line_height.to_string())
        .arg(size.max_height.to_string())
        .stdin(File::open(path)?)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to start the renderer")?;
    let stdout = process.stdout.take().context("no output")?;
    let mut output = Vec::new();
    let read = stdout.take(MAX_PNG_BYTES).read_to_end(&mut output);
    // ends at the latest when its time is up
    let status = process.wait()?;
    read?;
    ensure!(
        status.success(),
        "{status}: {}",
        String::from_utf8_lossy(&output).trim()
    );
    Ok(output)
}

#[cfg(all(test, feature = "previews"))]
mod tests {
    use super::*;

    #[test]
    fn test_kind_of_attachment() {
        let kind = |content_type: &str, filename: &str| {
            Kind::of(&Attachment {
                id: "1".to_owned(),
                content_type: content_type.to_owned(),
                filename: filename.into(),
                size: 1,
            })
        };
        assert_eq!(kind("application/pdf", "/files/paper"), Some(Kind::Pdf));
        let unknown = "application/octet-stream";
        assert_eq!(kind(unknown, "/files/paper.PDF"), Some(Kind::Pdf));
        assert_eq!(kind("video/mp4", "/files/a.mp4"), Some(Kind::Video));
        assert_eq!(kind("audio/aac", "/files/a.aac"), None);
        assert_eq!(kind(unknown, "/files/pdf"), None);
    }
}
