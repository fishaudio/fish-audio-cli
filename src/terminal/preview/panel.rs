use super::{Phase, State};
use crate::terminal::{
    file_size,
    fish::{FISH_ROWS, FISH_WIDTH, fish, reacting},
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
        let size = file_size(bytes);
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
        done: bool,
    ) -> Vec<String> {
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
                text.push_str(&wave(&state.wave(position, space, done), false, None));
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
                wave(&state.wave(position, columns, done), self.color, None)
            } else if local {
                String::new()
            } else {
                self.ink(&format!("Elapsed  {:.1} s", elapsed.as_secs_f64()), "2")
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
            let logo = if done {
                fish(0, 0.0, self.color)
            } else if has_wave {
                reacting(ms, self.color, &state.wave(position, 7, false))
            } else {
                fish(ms, 1.0, self.color)
            };
            let mut rows = vec![String::new()];
            rows.extend(
                logo.into_iter()
                    .zip(metadata)
                    .map(|(art, label)| format!("  {art}   {label}")),
            );
            rows
        };
        if compact && done {
            rows.push(fit(&self.title, width));
        }
        rows
    }
}

pub(crate) fn timestamp(time: Duration) -> String {
    let s = time.as_secs();
    format!("{}:{:02}.{}", s / 60, s % 60, time.subsec_millis() / 100)
}

fn wave(values: &[u8], color: bool, cursor: Option<usize>) -> String {
    paint_wave(values.iter().map(|&v| WAVE[v as usize]), color, cursor)
}

fn paint_wave(
    cells: impl ExactSizeIterator<Item = char>,
    color: bool,
    cursor: Option<usize>,
) -> String {
    use std::fmt::Write as _;
    // The logo can be bright. Small waveform dots need midtones on both light and dark backgrounds.
    const WAVE_COLORS: [u8; 8] = [30, 31, 32, 33, 68, 63, 99, 134];
    let mut row = String::new();
    let mut last = None;
    let width = cells.len();
    for (i, glyph) in cells.enumerate() {
        if cursor == Some(i) {
            // The same terminal foreground marks the current track and the playhead.
            row.push_str(if color { "\x1b[0;1m┃\x1b[0m" } else { "┃" });
            last = None;
            continue;
        }
        let ink = match cursor {
            Some(pos) if i > pos => 67,
            _ => WAVE_COLORS[i * WAVE_COLORS.len() / width],
        };
        if color && last != Some(ink) {
            let _ = write!(row, "\x1b[38;5;{ink}m");
            last = Some(ink);
        }
        row.push(glyph);
    }
    if last.is_some() {
        row.push_str("\x1b[0m");
    }
    row
}

// Two peak samples per cell, mirrored about the center line. Short terminals keep
// the single-row meter used during streaming.
pub(crate) fn compare_wave(
    levels: &[u8],
    color: bool,
    cursor: Option<usize>,
    expanded: bool,
) -> Vec<String> {
    if !expanded {
        return vec![wave(levels, color, cursor)];
    }
    const DOTS: [[u32; 4]; 2] = [[1, 2, 4, 64], [8, 16, 32, 128]];
    (0..3)
        .map(|row| {
            let cells = levels.as_chunks::<2>().0.iter().map(|pair| {
                let mut dots = 0;
                for (side, &level) in pair.iter().enumerate() {
                    let amplitude = [0, 1, 1, 2, 2, 3, 4, 6][level as usize];
                    for (dy, bit) in DOTS[side].iter().enumerate() {
                        let y = row * 4 + dy;
                        if (6 - amplitude..6 + amplitude).contains(&y) || y == 6 {
                            dots |= bit;
                        }
                    }
                }
                // Some fonts draw a faint grid even for the blank Braille character.
                if dots == 0 {
                    ' '
                } else {
                    char::from_u32(0x2800 + dots).unwrap()
                }
            });
            paint_wave(cells, color, cursor)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_regions_leave_only_the_center_line_and_a_synchronized_playhead() {
        for i in 0..12 {
            let lines = compare_wave(&[0; 24], false, Some(i), true);
            assert_eq!(lines.len(), 3);
            for (row, line) in lines.iter().enumerate() {
                assert_eq!(line.chars().count(), 12);
                for (col, ch) in line.chars().enumerate() {
                    assert_eq!(
                        ch,
                        if col == i {
                            '┃'
                        } else if row == 1 {
                            '⠤'
                        } else {
                            ' '
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn playhead_uses_the_terminal_foreground_and_resets_its_style() {
        for row in compare_wave(&[7; 16], true, Some(3), true) {
            assert!(row.contains("\x1b[0;1m┃\x1b[0m"));
            assert!(!row.contains("\x1b[38;5;220m"));
        }
    }
}
