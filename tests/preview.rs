//! Runs the process that makes the previews, with its limits
#![cfg(feature = "previews")]

use std::fs::File;
use std::process::{Command, Output};

fn render_preview(kind: &str, file: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gurk"))
        .args(["--render-preview", kind, "20", "64"])
        .stdin(File::open(file).unwrap())
        .output()
        .unwrap()
}

#[test]
fn test_render_preview() {
    const VIDEO: &str = "src/preview/test_data/video.mp4";

    let output = render_preview("video", VIDEO);
    assert!(output.status.success(), "{output:?}");
    let image = image::load_from_memory(&output.stdout).unwrap();
    assert_eq!((image.width(), image.height()), (48, 64));

    let output = render_preview("pdf", VIDEO);
    assert!(!output.status.success());
    let message = String::from_utf8(output.stdout).unwrap();
    assert!(message.starts_with("invalid PDF file"), "{message}");
}
