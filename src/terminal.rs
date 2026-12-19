pub(crate) mod fish;
pub(crate) mod preview;

use std::{
    io::{self, IsTerminal, Write},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use terminal_size::{Height, Width, terminal_size_of};

pub(crate) fn color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

pub(crate) fn file_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn can_redraw_stderr() -> bool {
    let supported =
        io::stderr().is_terminal() && std::env::var_os("TERM").is_none_or(|v| v != "dumb");
    #[cfg(windows)]
    let supported = supported && anstyle_query::windows::enable_ansi_colors() == Some(true);
    supported
}

pub(crate) fn fit(text: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.chars().count() <= width && text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut cells = 0;
    text.chars()
        .take(width - 1)
        .take_while(|ch| {
            cells += ch.width().unwrap_or(0);
            cells < width
        })
        .chain(['…'])
        .collect()
}

// The cursor stays on the last line of the panel. Only the panel's own lines are redrawn.
#[derive(Default)]
pub(crate) struct Screen {
    lines: usize,
}

impl Screen {
    pub(crate) fn draw(&mut self, out: &mut impl Write, rows: &[String]) -> io::Result<()> {
        let mut frame = Vec::new();
        let height = self.lines.max(rows.len());
        if self.lines > 1 {
            write!(frame, "\x1b[{}A", self.lines - 1)?;
        }
        for i in 0..height {
            if i != 0 {
                writeln!(frame)?;
            }
            write!(frame, "\r{}\x1b[K", rows.get(i).map_or("", String::as_str))?;
        }
        let surplus = height.saturating_sub(rows.len().max(1));
        if surplus > 0 {
            write!(frame, "\x1b[{surplus}A")?;
        }
        write!(frame, "\r")?;
        out.write_all(&frame)?;
        self.lines = rows.len();
        out.flush()
    }
}

pub(crate) struct Animation {
    stop: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl Animation {
    pub(crate) fn open(
        started: Instant,
        mut render: impl FnMut(Duration, usize, usize, bool) -> Vec<String> + Send + 'static,
    ) -> Option<Self> {
        if !can_redraw_stderr() {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("terminal-animation".into())
            .spawn(move || {
                let stderr = io::stderr();
                let mut screen = Screen::default();
                let mut done = false;
                loop {
                    let (Width(w), Height(h)) =
                        terminal_size_of(&stderr).unwrap_or((Width(80), Height(24)));
                    let rows = render(
                        started.elapsed(),
                        usize::from(w).saturating_sub(1),
                        usize::from(h),
                        done,
                    );
                    screen.draw(&mut stderr.lock(), &rows)?;
                    if done {
                        return writeln!(stderr.lock());
                    }
                    match rx.recv_timeout(Duration::from_millis(75)) {
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Ok(()) => done = true,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return screen.draw(&mut stderr.lock(), &[]);
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            stop: Some(tx),
            worker: Some(worker),
        })
    }

    pub(crate) fn complete(mut self) -> bool {
        let sent = self.stop.take().unwrap().send(()).is_ok();
        self.worker.take().unwrap().join().is_ok_and(|r| r.is_ok()) && sent
    }
}

impl Drop for Animation {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn loading(label: &'static str, json_mode: bool) -> Option<Animation> {
    if json_mode || !io::stdout().is_terminal() {
        return None;
    }
    Animation::open(Instant::now(), move |elapsed, width, _, _| {
        vec![loading_line(label, elapsed, width)]
    })
}

fn loading_line(label: &str, elapsed: Duration, width: usize) -> String {
    const FRAMES: [char; 4] = ['|', '/', '-', '\\'];
    let frame = (elapsed.as_millis() / 150) % FRAMES.len() as u128;
    // Screen parks the cursor in column one. Leave that cell clear of the spinner.
    fit(&format!(" {} {label}", FRAMES[frame as usize]), width)
}

pub(crate) fn one_line(text: &str) -> String {
    text.split(|ch: char| {
        ch.is_control()
            || ch.is_whitespace()
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_file_sizes_in_binary_units() {
        assert_eq!(file_size(821), "821 B");
        assert_eq!(file_size(1024), "1.0 KiB");
        assert_eq!(file_size(46437), "45.3 KiB");
        assert_eq!(file_size(1_572_864), "1.5 MiB");
    }

    #[test]
    fn loading_fits_one_line_and_animates_only_the_icon() {
        let label = "Creating payment link";
        for (index, icon) in ['|', '/', '-', '\\', '|'].into_iter().enumerate() {
            let elapsed = Duration::from_millis(index as u64 * 150);
            assert_eq!(loading_line(label, elapsed, 80), format!(" {icon} {label}"));
        }
        for width in 0..=32 {
            let line = loading_line(label, Duration::ZERO, width);
            assert!(line.chars().count() <= width && !line.contains(['\n', '\r']));
        }
    }

    #[test]
    fn screen_clears_old_rows_when_resized_or_aborted() {
        let mut screen = Screen::default();
        let mut buf = vec![];
        screen
            .draw(&mut buf, &["a".into(), "b".into(), "c".into()])
            .unwrap();
        buf.clear();
        screen.draw(&mut buf, &["compact".into()]).unwrap();
        let redraw = String::from_utf8(buf).unwrap();
        assert!(redraw.starts_with("\x1b[2A") && redraw.matches("\x1b[K").count() == 3);
        let mut buf = vec![];
        screen.draw(&mut buf, &[]).unwrap();
        assert_eq!(screen.lines, 0);
        assert!(buf.windows(3).any(|w| w == b"\x1b[K"));
    }
}
