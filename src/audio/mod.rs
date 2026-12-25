//! Playback of audio attachments, e.g. voice notes
//!
//! An audio file is drawn as a line with its progress and length. The length is read in the
//! background when the file is drawn for the first time. Until then, and if the file cannot be
//! decoded, the file is not playable, and its path is shown instead.
//!
//! One file is played at a time, by a thread which ends when the file ends or is paused, so nothing
//! keeps the sound device open in the meantime.
//!
//! Without the `audio` feature, no file is playable.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::anyhow;
use tokio::sync::mpsc;
use tracing::warn;

use crate::event::Event;

#[cfg(feature = "audio")]
mod engine;

/// Replaces decoding and output when gurk is built without them
#[cfg(not(feature = "audio"))]
mod engine {
    use super::*;

    pub(super) fn read_length(_path: &Path) -> anyhow::Result<Duration> {
        Err(anyhow!("built without audio support"))
    }

    pub(super) fn play(
        _path: &Path,
        _start: Duration,
        _playback: &Arc<Playback>,
        _on_progress: impl FnMut(),
    ) -> anyhow::Result<()> {
        Err(anyhow!("built without audio support"))
    }
}

/// How much is played again after a pause
///
/// What the sound device has already received but not played yet is lost when pausing.
const REWIND: Duration = Duration::from_millis(500);

const MIN_BAR_WIDTH: usize = 8;
const MAX_BAR_WIDTH: usize = 30;

pub struct AudioPlayer {
    lengths: Arc<Mutex<HashMap<PathBuf, Length>>>,
    /// The file that was played last
    current: Option<Track>,
    event_tx: mpsc::UnboundedSender<Event>,
}

/// Length of an audio file
#[derive(Debug, Clone, Copy)]
enum Length {
    Reading,
    Known(Duration),
    /// The file cannot be decoded
    Unplayable,
}

struct Track {
    path: PathBuf,
    playback: Arc<Playback>,
    /// The playing thread
    thread: Option<JoinHandle<()>>,
}

/// State shared with the playing thread
struct Playback {
    position_ms: AtomicU64,
    state: Mutex<State>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// The playing thread stops as soon as the state is a different one
    Playing,
    Paused,
    Ended,
    Failed(String),
}

impl Playback {
    fn new(start: Duration) -> Self {
        Self {
            position_ms: AtomicU64::new(start.as_millis() as u64),
            state: Mutex::new(State::Playing),
        }
    }

    fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms.load(Ordering::Relaxed))
    }

    fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn pause(&self) {
        self.finish(State::Paused);
    }

    /// Changes the state, unless the playback was finished before
    fn finish(&self, state: State) {
        let mut current = self.state.lock().unwrap();
        if *current == State::Playing {
            *current = state;
        }
    }
}

/// Used by the playing thread
#[cfg(feature = "audio")]
impl Playback {
    fn set_position(&self, position: Duration) {
        self.position_ms
            .store(position.as_millis() as u64, Ordering::Relaxed);
    }

    fn is_playing(&self) -> bool {
        *self.state.lock().unwrap() == State::Playing
    }
}

impl AudioPlayer {
    pub fn new(event_tx: mpsc::UnboundedSender<Event>) -> Self {
        Self {
            lengths: Default::default(),
            current: None,
            event_tx,
        }
    }

    /// Whether the file can be played; `false` until its length is known
    pub fn is_playable(&self, path: &Path) -> bool {
        self.length(path).is_some()
    }

    /// Plays the file, or pauses it if it is playing
    pub fn toggle(&mut self, path: &Path) {
        let mut start = Duration::ZERO;
        if let Some(track) = self.current.as_ref().filter(|track| track.path == path) {
            match track.playback.state() {
                State::Playing => return track.playback.pause(),
                State::Paused => start = track.playback.position().saturating_sub(REWIND),
                State::Ended | State::Failed(_) => {}
            }
        }
        self.play(path, start);
    }

    /// Pauses the file that is playing, or resumes the paused one
    pub fn toggle_current(&mut self) {
        if let Some(track) = self.current.as_ref()
            && matches!(track.playback.state(), State::Playing | State::Paused)
        {
            let path = track.path.clone();
            self.toggle(&path);
        }
    }

    /// Line with the progress and the length of the file
    ///
    /// It fits into `width` columns, unless that is less than the minimum. Returns `None` if the
    /// file is not playable.
    pub fn line(&self, path: &Path, width: usize) -> Option<String> {
        let length = self.length(path)?;
        let track = self.current.as_ref().filter(|track| track.path == path);
        Some(match track {
            Some(Track { playback, .. }) => {
                format_line(&playback.state(), playback.position(), length, width)
            }
            None => format_line(&State::Ended, Duration::ZERO, length, width),
        })
    }

    fn play(&mut self, path: &Path, start: Duration) {
        let previous = self.stop();

        let path = path.to_owned();
        let playback = Arc::new(Playback::new(start));
        let event_tx = self.event_tx.clone();
        let thread = std::thread::spawn({
            let path = path.clone();
            let playback = playback.clone();
            move || {
                if let Some(previous) = previous {
                    // some sound devices cannot be opened twice
                    let _ = previous.join();
                }
                let result = no_panic(|| {
                    engine::play(&path, start, &playback, || {
                        let _ = event_tx.send(Event::AudioProgress);
                    })
                });
                playback.finish(match result {
                    Ok(()) => State::Ended,
                    Err(error) => {
                        warn!(path = %path.display(), "failed to play audio: {error:#}");
                        State::Failed(error.to_string())
                    }
                });
                let _ = event_tx.send(Event::AudioProgress);
            }
        });

        self.current = Some(Track {
            path,
            playback,
            thread: Some(thread),
        });
    }

    /// Stops what is playing, and returns the thread to wait for until the sound device is closed
    fn stop(&mut self) -> Option<JoinHandle<()>> {
        let mut track = self.current.take()?;
        track.playback.pause();
        track.thread.take()
    }

    /// Length of the file, `None` if it is not playable
    ///
    /// The first call for a file starts reading its length, and an [`Event::AudioProgress`] is sent
    /// when it is known.
    fn length(&self, path: &Path) -> Option<Duration> {
        if !cfg!(feature = "audio") {
            return None;
        }

        let mut lengths = self.lengths.lock().unwrap();
        match lengths.get(path) {
            Some(Length::Known(length)) => return Some(*length),
            Some(Length::Reading | Length::Unplayable) => return None,
            None => lengths.insert(path.to_owned(), Length::Reading),
        };

        let path = path.to_owned();
        let lengths = self.lengths.clone();
        let event_tx = self.event_tx.clone();
        std::thread::spawn(move || {
            let length = match no_panic(|| engine::read_length(&path)) {
                Ok(length) => Length::Known(length),
                Err(error) => {
                    warn!(path = %path.display(), "audio cannot be played: {error:#}");
                    Length::Unplayable
                }
            };
            lengths.lock().unwrap().insert(path, length);
            let _ = event_tx.send(Event::AudioProgress);
        });
        None
    }

    #[cfg(all(test, feature = "audio"))]
    pub(crate) fn set_length(&self, path: &Path, length: Duration) {
        self.lengths
            .lock()
            .unwrap()
            .insert(path.to_owned(), Length::Known(length));
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        // do not exit while the sound device is in use
        if let Some(thread) = self.stop() {
            let _ = thread.join();
        }
    }
}

/// Turns a panic into an error
///
/// The input is any file a contact sent, so a panicking decoder must only fail this file.
fn no_panic<T>(f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(anyhow!("the decoder panicked")))
}

fn format_line(state: &State, position: Duration, length: Duration, width: usize) -> String {
    let symbol = match state {
        State::Playing => "▌▌",
        _ => "▶ ",
    };
    let total = format_time(length);
    let time_width = 2 * total.len() + " / ".len();
    let bar_width = width
        .saturating_sub("▶  ".chars().count() + 1 + time_width)
        .clamp(MIN_BAR_WIDTH, MAX_BAR_WIDTH);

    let (played, time) = match state {
        State::Playing | State::Paused => {
            let position = position.min(length);
            let ratio = position.as_secs_f64() / length.as_secs_f64().max(f64::MIN_POSITIVE);
            let played = (ratio * bar_width as f64).round() as usize;
            (played, format!("{} / {total}", format_time(position)))
        }
        State::Ended | State::Failed(_) => (0, total),
    };
    let bar = "━".repeat(played) + &"─".repeat(bar_width - played);

    let line = match state {
        State::Failed(_) => format!("{symbol} {bar} {time}"),
        // the line has always the same width, so that the messages do not move when it is played
        _ => format!("{symbol} {bar} {time:<time_width$}"),
    };
    // non-breaking spaces, so that the line is not wrapped in the middle
    let mut line = line.replace(' ', "\u{A0}");
    if let State::Failed(reason) = state {
        line.push_str(&format!(" (could not be played: {reason})"));
    }
    line
}

fn format_time(time: Duration) -> String {
    let secs = time.as_secs_f64().round() as u64;
    let (hours, mins, secs) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(state: State, position: f64, length: f64, width: usize) -> String {
        format_line(
            &state,
            Duration::from_secs_f64(position),
            Duration::from_secs_f64(length),
            width,
        )
        .replace('\u{A0}', " ")
        .trim_end()
        .to_string()
    }

    #[test]
    fn test_format_line() {
        // the bar is as wide as possible, and does not change its width
        assert_eq!(line(State::Ended, 0., 20., 25), "▶  ────────── 0:20");
        assert_eq!(
            line(State::Playing, 0., 20., 25),
            "▌▌ ────────── 0:00 / 0:20"
        );
        assert_eq!(
            line(State::Playing, 5.9, 20., 25),
            "▌▌ ━━━─────── 0:06 / 0:20"
        );
        assert_eq!(
            line(State::Paused, 10., 20., 25),
            "▶  ━━━━━───── 0:10 / 0:20"
        );
        // the last packet can start after the length
        assert_eq!(
            line(State::Playing, 21., 20., 25),
            "▌▌ ━━━━━━━━━━ 0:20 / 0:20"
        );
        // the position is forgotten when the file ends
        assert_eq!(line(State::Ended, 20., 20., 25), "▶  ────────── 0:20");
        assert_eq!(
            line(State::Failed("no device".into()), 0., 20., 25),
            "▶  ────────── 0:20 (could not be played: no device)"
        );
    }

    #[test]
    fn test_format_line_width() {
        let bar_width = |width| line(State::Ended, 0., 20., width).matches('─').count();
        assert_eq!(bar_width(0), MIN_BAR_WIDTH);
        assert_eq!(bar_width(30), 15);
        assert_eq!(bar_width(200), MAX_BAR_WIDTH);

        let length = Duration::from_secs(754);
        for state in [State::Playing, State::Paused, State::Ended] {
            for position in [Duration::ZERO, Duration::from_secs(700), length] {
                let line = format_line(&state, position, length, 40);
                assert_eq!(line.chars().count(), 40, "{state:?} {position:?}");
            }
        }
    }

    #[test]
    fn test_format_time() {
        let format = |secs| format_time(Duration::from_secs_f64(secs));
        assert_eq!(format(0.4), "0:00");
        assert_eq!(format(0.6), "0:01");
        assert_eq!(format(59.7), "1:00");
        assert_eq!(format(754.), "12:34");
        assert_eq!(format(3725.), "1:02:05");
    }

    #[test]
    fn test_pause_and_finish() {
        let playback = Playback::new(Duration::from_secs(3));
        assert_eq!(playback.state(), State::Playing);
        playback.pause();
        // the playing thread ends after it was paused
        playback.finish(State::Ended);
        assert_eq!(playback.state(), State::Paused);
        assert_eq!(playback.position(), Duration::from_secs(3));
    }

    #[test]
    fn test_no_panic() {
        assert_eq!(no_panic(|| Ok(42)).unwrap(), 42);
        assert!(no_panic::<()>(|| panic!("broken file")).is_err());
    }
}
