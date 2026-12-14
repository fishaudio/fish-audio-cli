use super::{Phase, State};
use crate::terminal::{
    fish::{FISH_ROWS, FISH_WIDTH, fish},
    fit,
};
use std::time::Duration;

const WAVE: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

pub(super) struct Panel {
    title: String,
    detail: String,
    source: Source,
    color: bool,
}

enum Source {
    Synthesis,
    Local { duration: Option<Duration> },
}

impl Panel {
    pub(super) fn new(model: &str, latency: &str, voice: Option<&str>, color: bool) -> Self {
        // Only show a compact, printable identifier, including when arguments come from a script.
        let voice = voice.map_or_else(
            || "Service default".to_owned(),
            |id| {
                let clean: String = id
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    .take(64)
                    .collect();
                if clean.len() > 20 {
                    format!("{}…{}", &clean[..10], &clean[clean.len() - 6..])
                } else {
                    clean
                }
            },
        );
        Self {
            title: format!("{model}  /  {latency}"),
            detail: format!("Voice  {voice}"),
            source: Source::Synthesis,
            color,
        }
    }

    pub(super) fn local(name: &str, bytes: u64, duration: Option<Duration>, color: bool) -> Self {
        let size = if bytes >= 1024 * 1024 {
            format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
        } else {
            format!("{:.1} KiB", bytes as f64 / 1024.0)
        };
        Self {
            title: crate::terminal::one_line(name),
            detail: format!("Local file  ·  {size}"),
            source: Source::Local { duration },
            color,
        }
    }

    fn ink(&self, text: &str, code: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    pub(super) fn rows(
        &self,
        state: &State,
        elapsed: Duration,
        width: usize,
        height: usize,
        receipt: Option<&str>,
    ) -> Vec<String> {
        let done = receipt.is_some();
        let ms = elapsed.as_millis() as u64;
        let phase = if done {
            "Played"
        } else if matches!(self.source, Source::Local { .. }) || state.ttfa_ms.is_some() {
            "Playing"
        } else {
            match state.phase {
                Phase::Setup => "Preparing",
                Phase::Request => "Waiting for audio",
                Phase::Reading => "Receiving audio",
            }
        };
        let (position, clock, ttfa) = match self.source {
            Source::Local { duration } => {
                let pos = duration.map_or(
                    elapsed,
                    |total| if done { total } else { elapsed.min(total) },
                );
                let clock = match duration {
                    Some(total) => format!("{} / {}", timestamp(pos), timestamp(total)),
                    None => timestamp(pos),
                };
                (pos.as_millis() as u64, clock, None)
            }
            Source::Synthesis => {
                let pos = state.position(ms, done);
                (
                    pos,
                    format!("{:.1} s", pos as f64 / 1000.0),
                    state.ttfa_ms.map(|v| format!("TTFA {v} ms")),
                )
            }
        };
        let local = matches!(self.source, Source::Local { .. });
        let has_wave = !state.levels.is_empty();
        let content_width = width.saturating_sub(FISH_WIDTH + 5);
        let compact = content_width < 32 || height < FISH_ROWS + 4;
        let mut rows = if compact {
            let label = ttfa.as_deref().unwrap_or(phase);
            let mut text = if local {
                format!("{phase}  {clock}")
            } else if ttfa.is_some() {
                format!("{label}  ·  {phase} {clock}")
            } else {
                format!("{label}  {:.1} s", elapsed.as_secs_f64())
            };
            let space = width.saturating_sub(text.chars().count() + 2).min(18);
            if space >= 5 && has_wave {
                text.push_str("  ");
                text.push_str(&wave(&state.wave(position, space, done)));
            }
            vec![fit(&text, width)]
        } else {
            let phase_mark = if done {
                "✓"
            } else if local || state.ttfa_ms.is_some() {
                "●"
            } else {
                "◌"
            };
            let status = format!(
                "{}   {}",
                self.ink("Fish Audio", "1"),
                self.ink(
                    &format!("{phase_mark} {phase}"),
                    if done { "32" } else { "36" }
                )
            );
            let columns = content_width.min(42);
            let bars = if has_wave {
                self.ink(&wave(&state.wave(position, columns, done)), "36")
            } else if local {
                String::new()
            } else {
                self.ink(&format!("Waiting  {:.1} s", elapsed.as_secs_f64()), "2")
            };
            let timing = if local {
                clock
            } else {
                ttfa.as_ref()
                    .map_or_else(String::new, |t| format!("{t}  ·  Audio {clock}"))
            };
            let metadata = [
                String::new(),
                status,
                fit(&self.title, content_width),
                self.ink(&fit(&self.detail, content_width), "2"),
                bars,
                fit(&timing, content_width),
                if local && !done {
                    self.ink("Ctrl-C to stop", "2")
                } else {
                    String::new()
                },
            ];
            let level = state.current_level(position);
            let motion = if done {
                0.0
            } else if has_wave {
                f64::from(level) / 7.0
            } else {
                1.0
            };
            let mut rows = vec![String::new()];
            rows.extend(
                fish(ms, motion, self.color)
                    .into_iter()
                    .zip(metadata)
                    .map(|(art, label)| format!("  {art}   {label}")),
            );
            rows
        };
        if let Some(receipt) = receipt {
            if compact {
                rows.push(fit(&self.title, width));
            }
            if !compact && !receipt.is_empty() {
                rows.push(String::new());
            }
            // Keep the individual timings readable in narrow terminals too.
            let mut row = String::new();
            for part in receipt.split("  ·  ") {
                if !row.is_empty() && row.chars().count() + part.len() + 5 > width {
                    rows.push(self.ink(&fit(&row, width), "2"));
                    row.clear();
                }
                if !row.is_empty() {
                    row.push_str("  ·  ");
                }
                row.push_str(part);
            }
            if !row.is_empty() {
                rows.push(self.ink(&fit(&row, width), "2"));
            }
        }
        rows
    }
}

fn timestamp(time: Duration) -> String {
    let s = time.as_secs();
    format!("{}:{:02}.{}", s / 60, s % 60, time.subsec_millis() / 100)
}

fn wave(values: &[u8]) -> String {
    values.iter().map(|&v| WAVE[v as usize]).collect()
}
