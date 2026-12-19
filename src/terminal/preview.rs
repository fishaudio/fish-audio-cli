mod panel;
use crate::terminal::{Animation, color_enabled};
use panel::Panel;
pub(crate) use panel::{compare_wave, timestamp};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use symphonia::core::audio::{AudioBuffer, AudioBufferRef, Signal};
use symphonia::core::conv::IntoSample;
use symphonia::core::sample::Sample;

const BUCKET_MS: u64 = 64;

fn peak<S: Sample + IntoSample<f32>>(audio: &AudioBuffer<S>) -> f32 {
    (0..audio.spec().channels.count())
        .flat_map(|ch| audio.chan(ch).iter().step_by(4))
        .map(|&sample| IntoSample::<f32>::into_sample(sample).abs())
        .fold(0.0, f32::max)
}

pub(crate) fn level(audio: &AudioBufferRef<'_>) -> (Duration, u8) {
    let duration =
        Duration::from_secs_f64(audio.frames() as f64 / f64::from(audio.spec().rate.max(1)));
    let peak = match audio {
        AudioBufferRef::U8(pcm) => peak(pcm),
        AudioBufferRef::U16(pcm) => peak(pcm),
        AudioBufferRef::U24(pcm) => peak(pcm),
        AudioBufferRef::U32(pcm) => peak(pcm),
        AudioBufferRef::S8(pcm) => peak(pcm),
        AudioBufferRef::S16(pcm) => peak(pcm),
        AudioBufferRef::S24(pcm) => peak(pcm),
        AudioBufferRef::S32(pcm) => peak(pcm),
        AudioBufferRef::F32(pcm) => peak(pcm),
        AudioBufferRef::F64(pcm) => peak(pcm),
    };
    let db = 20.0 * peak.log10();
    (duration, ((db + 54.0) / 7.0).clamp(0.0, 7.0) as u8)
}

pub(crate) fn level_i16(samples: &[i16], channels: u16, rate: u32) -> (Duration, u8) {
    let frames = samples.len() / usize::from(channels.max(1));
    let duration = Duration::from_secs_f64(frames as f64 / f64::from(rate.max(1)));
    let peak = samples
        .iter()
        .step_by(4)
        .map(|&s| (f32::from(s) / 32768.0).abs())
        .fold(0.0_f32, f32::max);
    let db = 20.0 * peak.log10();
    (duration, ((db + 54.0) / 7.0).clamp(0.0, 7.0) as u8)
}

#[derive(Default, Clone, Copy)]
pub(crate) enum Phase {
    #[default]
    Setup,
    Request,
    Reading,
}

#[derive(Default)]
struct State {
    phase: Phase,
    ttfa_ms: Option<u64>,
    duration: Duration,
    levels: VecDeque<(u64, u8)>,
    // A bounded overview of the whole clip, including audio older than the live window.
    overview: Vec<u8>,
    merges: u32,
}

impl State {
    fn push(&mut self, ttfa_ms: u64, (duration, level): (Duration, u8)) {
        self.ttfa_ms.get_or_insert(ttfa_ms);
        let bin = self.duration.as_millis() as u64 / BUCKET_MS;
        self.duration += duration;
        let mut group = (bin >> self.merges) as usize;
        while group >= 128 {
            self.overview.resize(128, 0);
            for i in 0..64 {
                self.overview[i] = self.overview[i * 2].max(self.overview[i * 2 + 1]);
            }
            self.overview.truncate(64);
            self.merges += 1;
            group /= 2;
        }
        self.overview.resize(group + 1, 0);
        self.overview[group] = self.overview[group].max(level);
        if let Some((last_bin, peak)) = self.levels.back_mut()
            && *last_bin == bin
        {
            *peak = (*peak).max(level);
            return;
        }
        if self.levels.len() == 512 {
            self.levels.pop_front();
        }
        self.levels.push_back((bin, level));
    }

    fn position(&self, elapsed_ms: u64, done: bool) -> u64 {
        let duration = self.duration.as_millis() as u64;
        if done {
            duration
        } else {
            duration.min(elapsed_ms.saturating_sub(self.ttfa_ms.unwrap_or(elapsed_ms)))
        }
    }

    fn wave(&self, position: u64, columns: usize, done: bool) -> Vec<u8> {
        if done {
            let count = columns.min(self.overview.len());
            return (0..count)
                .map(|i| {
                    let start = i * self.overview.len() / count;
                    let end = (i + 1) * self.overview.len() / count;
                    self.overview[start..end].iter().copied().max().unwrap_or(0)
                })
                .collect();
        }
        let end = position / BUCKET_MS;
        let start = (end + 1).saturating_sub(columns as u64);
        self.levels
            .iter()
            .filter(|(bin, _)| (start..=end).contains(bin))
            .map(|v| v.1)
            .collect()
    }
}

/// Accumulate a bounded overview while decoding local tracks in short slices.
/// This lets long recordings begin playing before the waveform is complete.
#[derive(Default)]
pub(crate) struct FileWave(State);

impl FileWave {
    pub(crate) fn push(&mut self, frame: (Duration, u8)) {
        self.0.push(0, frame);
    }

    pub(crate) fn duration(&self) -> Duration {
        self.0.duration
    }

    fn bin(&self, time: Duration) -> usize {
        ((time.as_millis() as u64 / BUCKET_MS) >> self.0.merges) as usize
    }

    pub(crate) fn trail(&self, position: Duration) -> [u8; 7] {
        std::array::from_fn(|i| {
            position
                .checked_sub(Duration::from_millis((6 - i as u64) * BUCKET_MS))
                .and_then(|t| self.0.overview.get(self.bin(t)))
                .copied()
                .unwrap_or(0)
        })
    }

    pub(crate) fn columns(&self, duration: Duration, width: usize) -> Vec<u8> {
        let bins = &self.0.overview;
        let count = self.bin(duration.saturating_sub(Duration::from_nanos(1))) + 1;
        (0..width)
            .map(|i| {
                let start = ((i as u128 * count as u128) / width as u128) as usize;
                let end = (((i + 1) as u128 * count as u128) / width as u128) as usize;
                let end = end.max(start + 1).min(bins.len());
                bins.get(start..end)
                    .and_then(|part| part.iter().max())
                    .copied()
                    .unwrap_or(0)
            })
            .collect()
    }
}

pub(crate) struct Preview {
    state: Arc<Mutex<State>>,
    animation: Animation,
}

impl Preview {
    pub(crate) fn open(
        started: Instant,
        model: &str,
        latency: &str,
        voice: Option<&str>,
    ) -> Option<Self> {
        let color = color_enabled();
        let panel = Panel::new(model, latency, voice, color);
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        let animation = Animation::open(started, move |elapsed, width, height, done| {
            panel.rows(&shared.lock().unwrap(), elapsed, width, height, done)
        })?;
        Some(Self { state, animation })
    }
    pub(crate) fn phase(&self, phase: Phase) {
        self.state.lock().unwrap().phase = phase;
    }
    pub(crate) fn frame(&self, ttfa: u64, level: (Duration, u8)) {
        self.state.lock().unwrap().push(ttfa, level);
    }

    pub(crate) fn complete(self) -> bool {
        self.animation.complete()
    }
}

pub(crate) fn local_file(
    name: &str,
    bytes: u64,
    duration: Option<Duration>,
    mut levels: impl Iterator<Item = (Duration, u8)> + Send + 'static,
) -> Option<Animation> {
    let panel = Panel::local(name, bytes, duration, color_enabled());
    let mut state = State::default();
    Animation::open(Instant::now(), move |elapsed, width, height, done| {
        // Decode only the visible portion. Long files should start immediately.
        let horizon = elapsed + Duration::from_millis(BUCKET_MS);
        for _ in 0..128 {
            if state.duration >= horizon {
                break;
            }
            let Some(level) = levels.next() else {
                break;
            };
            state.push(0, level);
        }
        panel.rows(&state, elapsed, width, height, done)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_preview_uses_the_audio_clock_and_fits_wide_filenames() {
        use unicode_width::UnicodeWidthStr;
        let name = format!("试听\n{}", "声音".repeat(30));
        let panel = Panel::local(&name, 4096, Some(Duration::from_secs(5)), false);
        let mut state = State::default();
        state.push(0, (Duration::from_millis(64), 7));
        let elapsed = Duration::from_millis(1250);
        let full = panel.rows(&state, elapsed, 72, 24, false);
        assert!(full[0].is_empty());
        assert!(full.iter().all(|s| !s.contains('\n') && s.width() <= 72));
        let text = full.join("\n");
        assert!(
            text.contains("Fish Audio")
                && text.contains("试听 声音")
                && text.contains("0:01.2 / 0:05.0")
        );
        assert!(!text.contains("TTFA") && !text.contains("Voice"));
        let compact = panel.rows(&state, elapsed, 30, 9, false);
        assert_eq!(compact.len(), 1);
        assert!(compact[0].starts_with("Playing  0:01.2 / 0:05.0"));
        let done = panel.rows(&state, elapsed, 80, 24, true).join("\n");
        assert!(
            done.contains("Played") && done.contains("0:05.0 / 0:05.0") && !done.contains("Ctrl-C")
        );
        let unknown = Panel::local("clip", 32, None, false);
        let compact = unknown.rows(&State::default(), elapsed, 30, 9, false);
        assert_eq!(compact, ["Playing  0:01.2"]);
    }

    #[test]
    fn waveform_follows_pcm_levels_in_both_channels() {
        use std::borrow::Cow;
        use symphonia::core::audio::{Channels, SignalSpec};
        let spec = SignalSpec::new(8000, Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        let mut pcm = AudioBuffer::<i16>::new(800, spec);
        pcm.render_silence(None);
        assert_eq!(
            level(&AudioBufferRef::S16(Cow::Borrowed(&pcm))),
            (Duration::from_millis(100), 0)
        );
        pcm.chan_mut(1).fill(i16::MAX);
        assert_eq!(
            level(&AudioBufferRef::S16(Cow::Borrowed(&pcm))),
            (Duration::from_millis(100), 7)
        );
    }

    #[test]
    fn terminal_layout_keeps_metrics_on_completion_and_handles_compact_windows() {
        let panel = Panel::new("s3-pro", "balanced", Some("user\x1b[2J\nvoice"), false);
        let mut state = State::default();
        let now = Duration::from_millis(1650);
        assert!(
            panel
                .rows(&state, now, 80, 24, false)
                .join("\n")
                .contains("Preparing")
        );
        state.phase = Phase::Request;
        assert!(
            panel
                .rows(&state, now, 80, 24, false)
                .join("\n")
                .contains("Waiting for audio")
        );
        for peak in [1, 4, 0, 7, 1] {
            state.push(1300, (Duration::from_millis(64), peak));
        }
        for width in [8, 28, 54, 72, 120] {
            let rows = panel.rows(&state, now, width, 24, true);
            assert!(
                rows.iter()
                    .all(|s| s.chars().count() <= width && !s.contains(['\x1b', '\n']))
            );
            let text = rows.join("\n");
            assert!(
                !text.contains("Prep ")
                    && !text.contains("First byte")
                    && !text.contains("Buffer ")
            );
            if width >= 28 {
                assert!(text.contains("TTFA 1300 ms"));
            }
        }
        for done in [false, true] {
            assert!(panel.rows(&state, now, 80, 24, done)[0].is_empty());
        }
        for (width, height) in [(28, 24), (80, 10)] {
            let compact = panel.rows(&state, now, width, height, false);
            assert_eq!(compact.len(), 1);
            assert!(!compact[0].is_empty());
            let done = panel.rows(&state, now, width, height, true);
            assert_eq!(done.len(), 2);
            assert_eq!(done[1], "s3-pro  /  balanced");
        }
        let rows = panel.rows(&state, now, 80, 24, true);
        assert_eq!(rows.len(), super::super::fish::FISH_ROWS + 1);
        let full = rows.join("\n");
        assert!(full.contains("TTFA 1300 ms  ·  Audio 0.3 s"));
        assert!(full.contains("Fish Audio") && full.contains("Played") && full.contains("█"));
        let active = panel.rows(&state, now, 80, 24, false).join("\n");
        assert!(active.contains("Playing"));
    }

    #[test]
    fn overview_retains_an_early_peak_and_bounds_long_streams() {
        let mut state = State::default();
        for i in 0..5000 {
            state.push(100, (Duration::from_millis(72), if i == 0 { 7 } else { 1 }));
        }
        assert!(state.overview.len() <= 128 && state.levels.len() <= 512);
        assert_eq!(state.wave(360_000, 32, true)[0], 7);
        assert!(state.wave(360_000, 32, false).iter().all(|v| *v == 1));
    }
}
