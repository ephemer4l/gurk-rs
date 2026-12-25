//! Decoding of audio files and output to the sound device

use std::fs::File;
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, TrySendError, sync_channel};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use rodio::{ChannelCount, DeviceSinkBuilder, MixerDeviceSink, Player, SampleRate, Source};
use symphonia::core::audio::{SampleBuffer, SignalSpec};
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::{FormatOptions, FormatReader, Packet};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::TimeBase;
use tracing::{debug, warn};

use super::Playback;

/// Number of decoded packets waiting for the sound device, usually less than a second
const QUEUE_LEN: usize = 32;
/// How often the playing thread checks whether it has something to do
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Time after which a sound device that does not take any samples is given up
const DEVICE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for the sound device to play what is left in its buffer
const DRAIN_TIME: Duration = Duration::from_millis(300);

/// Returns the length of the audio file at `path`, or an error if it cannot be decoded
///
/// This reads the whole file, because the length is not stored in all formats. In particular, it
/// can only be estimated from the beginning of a voice note.
pub(super) fn read_length(path: &Path) -> anyhow::Result<Duration> {
    let mut file = AudioFile::open(path)?;
    file.decode_next(Duration::ZERO)
        .context("the file contains no audio")?;
    while file.next_packet().is_some() {}
    ensure!(!file.end.is_zero(), "the file is empty");
    Ok(file.end)
}

/// Plays the audio file at `path` from `start` on, until it ends or `playback` is paused
///
/// The file is decoded here, and not in the thread of the sound device, which only takes samples
/// out of a queue. So the sound does not depend on how fast the file can be read.
pub(super) fn play(
    path: &Path,
    start: Duration,
    playback: &Arc<Playback>,
    mut on_progress: impl FnMut(),
) -> anyhow::Result<()> {
    let mut file = AudioFile::open(path)?;
    let Some(chunk) = file.decode_next(start) else {
        return Ok(()); // `start` is at the end
    };

    let spec = chunk.spec;
    let sample_rate = NonZero::new(spec.rate).context("invalid sample rate")?;
    let channels = u16::try_from(spec.channels.count())
        .ok()
        .and_then(NonZero::new)
        .context("invalid number of channels")?;

    let device = open_device(sample_rate)?;
    let (queue, chunks) = sync_channel(QUEUE_LEN);
    let player = Player::connect_new(device.mixer());
    player.append(QueuedSamples {
        chunks,
        samples: Vec::new().into_iter(),
        playback: playback.clone(),
        channels,
        sample_rate,
    });

    let mut last_progress = Instant::now();
    let mut last_position = playback.position();
    let mut moved_at = Instant::now();
    let mut wait = || {
        if playback.position() != last_position {
            last_position = playback.position();
            moved_at = Instant::now();
        }
        ensure!(
            moved_at.elapsed() < DEVICE_TIMEOUT,
            "the sound device does not respond"
        );
        if last_progress.elapsed() >= PROGRESS_INTERVAL {
            last_progress = Instant::now();
            on_progress();
        }
        sleep(POLL_INTERVAL);
        Ok(())
    };

    let mut next_chunk = Some(chunk);
    while let Some(mut chunk) = next_chunk {
        ensure!(chunk.spec == spec, "the format changes within the file");
        // wait for space in the queue
        loop {
            if !playback.is_playing() {
                return Ok(());
            }
            chunk = match queue.try_send(chunk) {
                Ok(()) => break,
                Err(TrySendError::Full(chunk)) => chunk,
                Err(TrySendError::Disconnected(_)) => bail!("the sound device stopped"),
            };
            wait()?;
        }
        next_chunk = file.decode_next(start);
    }

    drop(queue); // the sound ends at the end of the queue
    while !player.empty() {
        if !playback.is_playing() {
            return Ok(());
        }
        wait()?;
    }
    sleep(DRAIN_TIME);
    Ok(())
}

/// Opens the default sound device, if possible with the sample rate of the file
fn open_device(sample_rate: SampleRate) -> anyhow::Result<MixerDeviceSink> {
    // ALSA prints its errors to stderr, i.e. over the UI, unless the thread has a handler for them
    #[cfg(any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "netbsd"
    ))]
    let alsa_output = alsa::Output::local_error_handler()?;

    let device = DeviceSinkBuilder::from_default_device().and_then(|builder| {
        builder
            .with_sample_rate(sample_rate)
            .open_sink_or_fallback()
    });

    #[cfg(any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "netbsd"
    ))]
    if device.is_err() {
        warn!(output = %alsa_output.borrow(), "failed to open the sound device");
    }

    device.context("cannot open the sound device")
}

struct AudioFile {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: TimeBase,
    /// End of the last packet that was read
    end: Duration,
}

/// The samples of a packet
struct Chunk {
    /// Position in the file
    position: Duration,
    spec: SignalSpec,
    /// Interleaved samples
    samples: Vec<f32>,
}

impl AudioFile {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let source = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
            hint.with_extension(extension);
        }
        let format = symphonia::default::get_probe()
            .format(
                &hint,
                source,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )?
            .format;

        let track = format
            .tracks()
            .iter()
            .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
            .context("the file contains no audio track")?;
        let params = &track.codec_params;
        let time_base = params
            .time_base
            .or_else(|| {
                let sample_rate = params.sample_rate.filter(|&rate| rate > 0)?;
                Some(TimeBase::new(1, sample_rate))
            })
            .context("the file has no time base")?;
        let decoder = symphonia::default::get_codecs().make(params, &DecoderOptions::default())?;

        Ok(Self {
            track_id: track.id,
            decoder,
            time_base,
            format,
            end: Duration::ZERO,
        })
    }

    /// Next packet of the audio track with its position, `None` at the end of the file
    ///
    /// The end can also be the place where the file is damaged or cut off.
    fn next_packet(&mut self) -> Option<(Duration, Packet)> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(error) => {
                    debug!(%error, "end of the audio file");
                    return None;
                }
            };
            if packet.track_id() == self.track_id {
                let position = self.time(packet.ts());
                self.end = self.time(packet.ts().saturating_add(packet.dur()));
                return Some((position, packet));
            }
        }
    }

    /// Decodes the next packet that ends after `start`, `None` at the end of the file
    fn decode_next(&mut self, start: Duration) -> Option<Chunk> {
        while let Some((position, packet)) = self.next_packet() {
            if self.end <= start {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    let mut samples = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                    samples.copy_interleaved_ref(decoded);
                    return Some(Chunk {
                        position,
                        spec,
                        samples: samples.samples().to_vec(),
                    });
                }
                Err(Error::DecodeError(error)) => {
                    debug!(%error, "skipping a damaged audio packet");
                }
                Err(error) => {
                    debug!(%error, "failed to decode audio");
                    return None;
                }
            }
        }
        None
    }

    fn time(&self, timestamp: u64) -> Duration {
        self.time_base.calc_time(timestamp).into()
    }
}

/// Samples from the queue, for the thread of the sound device
struct QueuedSamples {
    chunks: Receiver<Chunk>,
    samples: std::vec::IntoIter<f32>,
    playback: Arc<Playback>,
    channels: ChannelCount,
    sample_rate: SampleRate,
}

impl Iterator for QueuedSamples {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(sample) = self.samples.next() {
                return Some(sample);
            }
            self.samples = match self.chunks.try_recv() {
                Ok(chunk) => {
                    self.playback.set_position(chunk.position);
                    chunk.samples.into_iter()
                }
                // decoding is late: be silent for a few milliseconds
                Err(TryRecvError::Empty) => {
                    vec![0.0; 256 * usize::from(self.channels.get())].into_iter()
                }
                Err(TryRecvError::Disconnected) => return None,
            };
        }
    }
}

impl Source for QueuedSamples {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mono, 16 kHz, like the voice notes of the Signal app for Android: AAC in ADTS frames, which
    /// store no length
    const VOICE_NOTE: &[u8] = include_bytes!("test_data/voice_note.aac");

    /// Two seconds of a rising ramp in stereo
    fn wav() -> Vec<u8> {
        const RATE: u32 = 8000;
        const FRAMES: u32 = 2 * RATE;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + 4 * FRAMES).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // PCM
        wav.extend(2u16.to_le_bytes()); // channels
        wav.extend(RATE.to_le_bytes());
        wav.extend((4 * RATE).to_le_bytes());
        wav.extend(4u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((4 * FRAMES).to_le_bytes());
        for frame in 0..FRAMES as i16 {
            wav.extend(frame.to_le_bytes());
            wav.extend((-frame).to_le_bytes());
        }
        wav
    }

    fn with_file<T>(name: &str, data: &[u8], f: impl FnOnce(&Path) -> T) -> T {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        f(&path)
    }

    /// All samples from `start` on, and the position of the first one
    fn decode(path: &Path, start: Duration) -> (Duration, Vec<f32>) {
        let mut file = AudioFile::open(path).unwrap();
        let first = file.decode_next(start).unwrap();
        let mut samples = first.samples;
        while let Some(chunk) = file.decode_next(start) {
            samples.extend(chunk.samples);
        }
        (first.position, samples)
    }

    #[test]
    fn test_voice_note() {
        // the extension is not needed
        for name in ["voice_note.aac", "voice_note"] {
            with_file(name, VOICE_NOTE, |path| {
                let length = read_length(path).unwrap().as_secs_f64();
                assert!((1.0..1.2).contains(&length), "length: {length}");

                let (_, samples) = decode(path, Duration::ZERO);
                assert_eq!(samples.len(), (length * 16000.).round() as usize);
                // 440 Hz cross zero 880 times a second
                let middle = &samples[4000..12000];
                let crossings = middle.windows(2).filter(|w| (w[0] < 0.) != (w[1] < 0.));
                assert!((430..450).contains(&crossings.count()));
            });
        }
    }

    #[test]
    fn test_decode_from_start() {
        with_file("ramp.wav", &wav(), |path| {
            assert_eq!(read_length(path).unwrap(), Duration::from_secs(2));

            let (position, samples) = decode(path, Duration::ZERO);
            assert_eq!(position, Duration::ZERO);
            assert_eq!(samples.len(), 2 * 16000);

            // starts with the packet at this position, with the right samples
            let start = Duration::from_millis(1234);
            let (position, samples) = decode(path, start);
            assert!(position <= start && start < position + Duration::from_millis(500));
            let frame = (samples[0] * 32768.).round();
            assert_eq!(frame, (position.as_secs_f32() * 8000.).round());
            assert_eq!(samples[1], -samples[0]);

            // nothing is left after the end
            let mut file = AudioFile::open(path).unwrap();
            assert!(file.decode_next(Duration::from_secs(2)).is_none());
        });
    }

    #[test]
    fn test_broken_files() {
        // a file that was cut off is played until there
        let cut_off = &VOICE_NOTE[..VOICE_NOTE.len() / 2];
        let length = with_file("cut_off.aac", cut_off, read_length).unwrap();
        assert!((0.3..0.7).contains(&length.as_secs_f64()), "{length:?}");

        assert!(with_file("empty.aac", b"", read_length).is_err());
        assert!(with_file("text.mp3", &b"not audio ".repeat(1000), read_length).is_err());
        assert!(with_file("header.wav", &wav()[..44], read_length).is_err());
        assert!(read_length(Path::new("/does/not/exist.aac")).is_err());
    }

    #[test]
    fn test_queued_samples() {
        let spec = SignalSpec::new(8000, symphonia::core::audio::Layout::Stereo.into_channels());
        let (queue, chunks) = sync_channel(2);
        let playback = Arc::new(Playback::new(Duration::ZERO));
        let mut source = QueuedSamples {
            chunks,
            samples: Vec::new().into_iter(),
            playback: playback.clone(),
            channels: NonZero::new(2).unwrap(),
            sample_rate: NonZero::new(8000).unwrap(),
        };

        let position = Duration::from_millis(500);
        let samples = vec![0.1, 0.2];
        queue
            .send(Chunk {
                position,
                spec,
                samples,
            })
            .unwrap();
        assert_eq!((source.next(), source.next()), (Some(0.1), Some(0.2)));
        assert_eq!(playback.position(), position);

        // whole frames of silence while the queue is empty
        assert_eq!(source.next(), Some(0.));
        let samples = vec![0.3, 0.4];
        queue
            .send(Chunk {
                position,
                spec,
                samples,
            })
            .unwrap();
        drop(queue);
        let rest: Vec<f32> = source.collect();
        assert_eq!(rest.len() % 2, 1);
        assert_eq!(rest[rest.len() - 2..], [0.3, 0.4]);
        assert!(rest[..rest.len() - 2].iter().all(|&sample| sample == 0.));
    }
}
