mod labels;

use super::{file_levels, inspect, player::Player};
use crate::{
    Output, failure,
    terminal::{
        self, Screen, fish, fit,
        preview::{FileWave, compare_wave},
    },
};
use anyhow::Result;
use crossterm::{
    cursor::{Hide, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use std::{
    io::{self, IsTerminal},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use terminal_size::{Height, Width, terminal_size_of};

struct Track<'a> {
    path: &'a Path,
    name: String,
    duration: Option<Duration>,
    waveform: FileWave,
    decoder: Option<Box<dyn Iterator<Item = (Duration, u8)>>>,
}

impl<'a> Track<'a> {
    fn open(path: &'a Path, name: String) -> Result<Self> {
        let (_, duration) = inspect(path)?;
        let unsupported = || {
            failure(
                "decode_failed",
                2,
                &format!("Cannot decode {name} for comparison. Try MP3 or PCM WAV."),
            )
        };
        let mut decoder = file_levels(path).map_err(|_| unsupported())?;
        let mut waveform = FileWave::default();
        waveform.push(decoder.next().ok_or_else(unsupported)?);
        Ok(Self {
            path,
            name,
            duration,
            waveform,
            decoder: Some(Box::new(decoder)),
        })
    }

    fn analyze(&mut self) {
        if let Some(decoder) = &mut self.decoder {
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(3) {
                let Some(frame) = decoder.next() else {
                    self.duration = Some(self.waveform.duration());
                    self.decoder = None;
                    break;
                };
                self.waveform.push(frame);
            }
        }
    }

    fn bars(
        &self,
        index: usize,
        state: &Session,
        width: usize,
        color: bool,
        expanded: bool,
    ) -> Vec<String> {
        let active = index == state.index;
        let columns = width.saturating_sub(5);
        let duration = self.duration.unwrap_or_else(|| self.waveform.duration());
        let cursor = if active && state.playing && !duration.is_zero() {
            let pos = state.position.min(duration);
            Some((columns as u128 * pos.as_nanos() / duration.as_nanos()) as usize)
        } else {
            None
        };
        let levels = self
            .waveform
            .columns(duration, if expanded { columns * 2 } else { columns });
        let padding = " ".repeat(width.min(5));
        compare_wave(&levels, color && active, cursor, expanded)
            .into_iter()
            .map(|row| {
                if color && !active {
                    format!("{padding}\x1b[38;5;244m{row}\x1b[0m")
                } else {
                    format!("{padding}{row}")
                }
            })
            .collect()
    }
}

struct Session {
    index: usize,
    playing: bool,
    position: Duration,
}

impl Session {
    fn rows(
        &self,
        tracks: &[Track<'_>; 2],
        width: usize,
        height: usize,
        color: bool,
    ) -> Vec<String> {
        let logo = width >= 76 && height >= 11;
        let w = if logo {
            width - fish::FISH_WIDTH - 5
        } else {
            width
        };
        let w = w.min(88);
        let expanded = height >= 15 && w >= 40;
        let [a, b] = labels::titles(
            tracks.each_ref().map(|t| t.name.as_str()),
            tracks.each_ref().map(|t| t.duration),
            self,
            w,
            color,
        );
        let footer = labels::keys(w, self.playing, color);
        if height < 8 {
            return if height >= 4 {
                vec![a, b, footer]
            } else {
                let track = if self.index == 0 { "A" } else { "B" };
                vec![fit(
                    &format!(
                        "{track}  {}",
                        labels::keys(w.saturating_sub(3), self.playing, false)
                    ),
                    w,
                )]
            };
        }
        let title = fit("Fish Audio   ·   Compare", w);
        let title = if color {
            format!("\x1b[1m{title}\x1b[0m")
        } else {
            title
        };
        let mut labels = vec![title];
        if expanded {
            labels.push(String::new());
        }
        labels.push(a);
        labels.extend(tracks[0].bars(0, self, w, color, expanded));
        labels.extend([String::new(), b]);
        labels.extend(tracks[1].bars(1, self, w, color, expanded));
        if expanded {
            labels.push(String::new());
        }
        labels.push(footer);
        if !logo {
            return labels;
        }
        let trails = tracks[self.index].waveform.trail(self.position);
        let art = if self.playing {
            fish::reacting(self.position.as_millis() as u64, color, &trails)
        } else {
            fish::fish(0, 0.0, color)
        };
        let offset = (labels.len() - art.len()) / 2;
        let indent = " ".repeat(fish::FISH_WIDTH);
        let mut rows = vec![String::new()];
        rows.extend(labels.into_iter().enumerate().map(|(i, label)| {
            let bar = i
                .checked_sub(offset)
                .and_then(|index| art.get(index))
                .unwrap_or(&indent);
            format!("  {bar}   {label}")
        }));
        rows
    }
}

// Keep the terminal local to this operation. Errors and early returns must restore echo.
struct Console(Screen);
impl Console {
    fn open() -> io::Result<Self> {
        enable_raw_mode()?;
        let console = Self(Screen::default());
        execute!(io::stderr(), Hide)?;
        Ok(console)
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let mut output = io::stderr().lock();
        let _ = self.0.draw(&mut output, &[]);
        let _ = execute!(output, Show);
        let _ = disable_raw_mode();
    }
}

fn play(track: &Track<'_>) -> Result<Player> {
    Player::start(track.path, None)
        .map_err(|err| failure("playback_failed", 1, &format!("{err:#}")))
}

pub(crate) fn compare(a: &Path, b: &Path, json: bool) -> Result<Option<Output>> {
    if json
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !terminal::can_redraw_stderr()
        || std::env::var_os("CI").is_some_and(|v| !v.is_empty() && v != "false" && v != "0")
    {
        return Err(failure(
            "interactive_required",
            2,
            "Comparison needs an interactive terminal without --json. Run 'fa play FILE --compare FILE_B' in a terminal, or use 'fa play FILE' for one file.",
        ));
    }
    // Validate both files before activating the terminal or starting either player.
    let [name_a, name_b] = labels::names(a, b);
    let mut tracks = [Track::open(a, name_a)?, Track::open(b, name_b)?];
    let cancelled = Arc::new(AtomicBool::new(false));
    // External termination should reap the player and restore terminal echo too.
    #[cfg(unix)]
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        signal_hook::flag::register(signal, Arc::clone(&cancelled))?;
    }
    #[cfg(windows)]
    {
        let signal = Arc::clone(&cancelled);
        ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))?;
    }
    let mut console = Console::open()?;
    let mut player = Some(play(&tracks[0])?);
    let mut started = Instant::now();
    let mut state = Session {
        index: 0,
        playing: true,
        position: Duration::ZERO,
    };
    let color = terminal::color_enabled();
    let mut last_rows = Vec::new();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(failure("cancelled", 130, "Cancelled."));
        }
        for track in &mut tracks {
            track.analyze();
        }
        if let Some(active) = &mut player {
            state.position = started.elapsed();
            if active
                .finished()
                .map_err(|e| failure("playback_failed", 1, &format!("{e:#}")))?
            {
                player = None;
                state.playing = false;
            }
        }
        let (Width(w), Height(h)) =
            terminal_size_of(io::stderr()).unwrap_or((Width(80), Height(24)));
        let rows = state.rows(&tracks, usize::from(w).saturating_sub(1), h.into(), color);
        if rows != last_rows {
            console.0.draw(&mut io::stderr().lock(), &rows)?;
            last_rows = rows;
        }
        if !event::poll(Duration::from_millis(60))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Err(failure("cancelled", 130, "Cancelled."));
            }
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => return Ok(None),
            KeyCode::Enter => {
                let file = tracks[state.index].path.to_string_lossy();
                let label = if state.index == 0 { "A" } else { "B" };
                return Ok(Some(Output::new(
                    serde_json::json!({"choice":label, "path":file}),
                    format!("Selected {label}  ·  {}", terminal::one_line(&file)),
                )));
            }
            KeyCode::Char(' ') if state.playing => {
                player = None;
                state.playing = false;
                state.position = Duration::ZERO;
                continue;
            }
            KeyCode::Char('a' | 'A') => state.index = 0,
            KeyCode::Char('b' | 'B') => state.index = 1,
            KeyCode::Char(' ') => {}
            _ => continue,
        }
        drop(player.take());
        player = Some(play(&tracks[state.index])?);
        state.playing = true;
        started = Instant::now();
    }
}
