use crate::{Output, terminal};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

pub(super) struct Report {
    json: bool,
    jsonl: bool,
    timestamps: bool,
    interactive: bool,
    is_mic: bool,
    draft_visible: bool,
    last_draft: String,
    had_nonzero_audio: bool,
    started_at: Instant,
    turns: Vec<Value>,
    committed: std::collections::BTreeSet<u64>,
    request_id: Option<String>,
}
fn line(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{text}")?;
    out.flush()
}

fn vu_meter(level: u8) -> String {
    const BARS: [char; 5] = ['▁', '▂', '▄', '▆', '█'];
    let filled = ((usize::from(level) * 5) + 3) / 7;
    let mut out = String::with_capacity(9);
    out.push('[');
    for (i, ch) in BARS.iter().enumerate() {
        out.push(if i < filled { *ch } else { '·' });
    }
    out.push(']');
    out
}

impl Report {
    pub fn new(json: bool, jsonl: bool, timestamps: bool, is_mic: bool) -> Self {
        Self {
            json,
            jsonl,
            timestamps,
            interactive: !json && !jsonl && terminal::can_redraw_stderr(),
            is_mic,
            draft_visible: false,
            last_draft: String::new(),
            had_nonzero_audio: false,
            started_at: Instant::now(),
            turns: vec![],
            committed: Default::default(),
            request_id: None,
        }
    }

    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    pub fn started(&mut self, e: &Value) -> Result<()> {
        self.request_id = e["request_id"].as_str().map(str::to_owned);
        self.started_at = Instant::now();
        if self.jsonl {
            line(&e.to_string())?;
        }
        Ok(())
    }

    fn clear(&mut self) {
        if self.draft_visible {
            let _ = write!(io::stderr(), "\r\x1b[K");
            let _ = io::stderr().flush();
            self.draft_visible = false;
        }
    }

    fn render_status(&mut self, prefix: &str, text: &str) -> io::Result<()> {
        let width = terminal_size::terminal_size_of(io::stderr()).map_or(80, |(w, _)| w.0 as usize);
        let prefix_width: usize = prefix
            .chars()
            .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
            .sum();
        let budget = width.saturating_sub(prefix_width + 2);
        let mut tail = String::new();
        let mut cells = 0;
        for ch in text.chars().rev() {
            let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if cells + w > budget {
                break;
            }
            cells += w;
            tail.push(ch);
        }
        let body: String = tail.chars().rev().collect();
        write!(io::stderr(), "\r\x1b[K{prefix}{body}")?;
        io::stderr().flush()?;
        self.draft_visible = true;
        Ok(())
    }

    pub fn tick(&mut self, level: u8, sent_ms: u64) -> io::Result<()> {
        if !self.interactive {
            return Ok(());
        }
        if level > 0 {
            self.had_nonzero_audio = true;
        }
        if self.is_mic {
            let meter = vu_meter(level);
            if !self.last_draft.is_empty() {
                let draft = self.last_draft.clone();
                self.render_status(&format!("{meter} … "), &draft)
            } else if !self.had_nonzero_audio && self.started_at.elapsed() >= Duration::from_secs(6)
            {
                self.render_status(
                    &format!("{meter} "),
                    "Listening… (no mic signal detected — check microphone permission/device)",
                )
            } else {
                self.render_status(&format!("{meter} "), "Listening… (Ctrl-C to finish)")
            }
        } else if !self.last_draft.is_empty() {
            let draft = self.last_draft.clone();
            self.render_status("… ", &draft)
        } else if sent_ms > 0 {
            self.render_status("", &format!("Streaming {:.1} s…", sent_ms as f64 / 1000.0))
        } else {
            Ok(())
        }
    }

    pub fn update(&mut self, e: Value, level: u8) -> Result<()> {
        let index = e["turn_index"]
            .as_u64()
            .context("Missing ASR turn index.")?;
        if self.committed.contains(&index) {
            return Ok(());
        }
        let text = e["text"].as_str().context("Missing ASR turn text.")?;
        if e["type"] == "draft" {
            if self.jsonl {
                line(&e.to_string())?;
            }
            if self.interactive {
                self.last_draft = terminal::one_line(text);
                if self.is_mic {
                    let prefix = format!("{} … ", vu_meter(level));
                    let draft = self.last_draft.clone();
                    self.render_status(&prefix, &draft)?;
                } else {
                    let draft = self.last_draft.clone();
                    self.render_status("… ", &draft)?;
                }
            }
            return Ok(());
        }
        let start = e["audio_start_ms"]
            .as_u64()
            .context("Missing ASR turn start.")?;
        let end = e["audio_end_ms"]
            .as_u64()
            .context("Missing ASR turn end.")?;
        ensure!(end >= start, "Invalid ASR turn times.");
        self.last_draft.clear();
        self.clear();
        self.committed.insert(index);
        if self.jsonl {
            line(&e.to_string())?;
        }
        if !self.json && !self.jsonl && !text.is_empty() {
            let text = terminal::one_line(text);
            let speaker = e["speaker"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!("[{}] ", terminal::one_line(s)))
                .unwrap_or_default();
            if self.timestamps {
                line(&format!(
                    "{:.3}–{:.3} s  {speaker}{text}",
                    start as f64 / 1000.,
                    end as f64 / 1000.
                ))?;
            } else {
                line(&format!("{speaker}{text}"))?;
            }
        }
        if self.json {
            self.turns.push(e);
        }
        Ok(())
    }
    pub fn finish(&mut self, done: Value, model: &str) -> Result<Option<Output>> {
        self.clear();
        ensure!(
            done["stats"]["turns"].as_u64() == Some(self.committed.len() as u64),
            "Realtime ASR finished with missing committed turns. The transcript is incomplete."
        );
        if self.jsonl {
            line(&done.to_string())?;
        }
        if !self.json {
            if self.interactive && self.committed.is_empty() {
                eprintln!("No speech detected.");
            }
            return Ok(None);
        }
        let text = self
            .turns
            .iter()
            .filter_map(|v| v["text"].as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Some(Output::new(
            json!({
                "model": model,
                "request_id": self.request_id,
                "duration_ms": done["stats"]["audio_ms"],
                "text": text,
                "turns": self.turns,
            }),
            String::new(),
        )))
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        self.clear();
    }
}
