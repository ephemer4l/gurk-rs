//! The process that makes a preview

use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;

use anyhow::Context;
use image::codecs::png::PngEncoder;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use super::{Kind, PreviewSize, RENDER_ARG, pdf, video};

/// Makes a preview, if this process was started for that
///
/// Must be called at the start of the program.
pub fn run(mut args: impl Iterator<Item = OsString>) -> Option<anyhow::Result<()>> {
    if args.nth(1)? != RENDER_ARG {
        return None;
    }
    let result = render(args);
    if let Err(error) = &result {
        // for the log of the process that needs the preview
        println!("{error:#}");
    }
    Some(result)
}

fn render(args: impl Iterator<Item = OsString>) -> anyhow::Result<()> {
    let args: Vec<String> = args.filter_map(|arg| arg.into_string().ok()).collect();
    let [kind, line_height, max_height] = args
        .as_array()
        .context("expected a kind, a line height and a maximum height")?;
    let kind = kind.parse()?;
    let size = PreviewSize {
        line_height: line_height.parse()?,
        max_height: max_height.parse()?,
    };

    // not buffered, and with random access
    let file = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    limit_resources()?;
    let preview = match kind {
        Kind::Pdf => pdf::render(file, size)?,
        Kind::Video => video::render(file, size)?,
    };
    let mut png = Vec::new();
    preview.write_with_encoder(PngEncoder::new(&mut png))?;
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&png)?;
    stdout.flush()?;
    Ok(())
}

fn limit_resources() -> anyhow::Result<()> {
    let limits = [
        (Resource::Cpu, 15), // seconds
        (Resource::As, 1024 * 1024 * 1024),
        // the input and the output are open already, nothing else is needed
        (Resource::Nofile, 0),
        (Resource::Fsize, 0),
        (Resource::Core, 0),
    ];
    for (resource, limit) in limits {
        // the limit of the user can be lower
        let max = getrlimit(resource).maximum;
        let limit = max.map_or(limit, |max| max.min(limit));
        let limit = Rlimit {
            current: Some(limit),
            maximum: Some(limit),
        };
        setrlimit(resource, limit)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_arguments() {
        let run = |args: &[&str]| run(args.iter().map(OsString::from));
        assert!(run(&["gurk"]).is_none());
        assert!(run(&["gurk", "--relink"]).is_none());
        assert!(run(&["gurk", RENDER_ARG]).unwrap().is_err());
        assert!(run(&["gurk", RENDER_ARG, "pdf", "20"]).unwrap().is_err());
        assert!(
            run(&["gurk", RENDER_ARG, "zip", "20", "200"])
                .unwrap()
                .is_err()
        );
        assert!(
            run(&["gurk", RENDER_ARG, "pdf", "x", "200"])
                .unwrap()
                .is_err()
        );
    }
}
