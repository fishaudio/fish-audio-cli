//! Receives encoded MP3 in wire order while retaining the latest alignment per text chunk.
mod live;
mod sse;

use super::Payload;
use super::audio;
use crate::{failure, terminal};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    thread,
    time::Instant,
};
use tokio::sync::mpsc;

pub(super) use live::{EmptyInteractiveSession, Input};

#[derive(Deserialize, Serialize, Debug, PartialEq)]
struct Segment {
    text: String,
    start: f64,
    end: f64,
}

#[derive(Deserialize)]
struct Snapshot {
    segments: Vec<Segment>,
}

#[derive(Default)]
struct Timeline {
    chunks: BTreeMap<u64, (f64, Option<Snapshot>)>,
}

impl Timeline {
    fn observe(&mut self, seq: u64, offset: f64, alignment: Option<Snapshot>) -> Result<()> {
        ensure!(
            offset.is_finite() && offset >= 0.0,
            "Invalid timestamp offset."
        );
        let (last_offset, last_snapshot) = self.chunks.entry(seq).or_default();
        *last_offset = offset;
        if alignment.is_some() {
            *last_snapshot = alignment;
        }
        Ok(())
    }

    fn finish(self, transport: &'static str) -> Result<Report> {
        let mut segments = Vec::new();
        let mut missing = false;
        let mut previous = 0.0;
        for (offset, entry) in self.chunks.into_values() {
            let Some(snapshot) = entry else {
                missing = true;
                continue;
            };
            missing |= snapshot.segments.is_empty();
            for mut seg in snapshot.segments {
                ensure!(
                    seg.start >= 0.0 && seg.end >= seg.start,
                    "Invalid relative word times."
                );
                seg.start += offset;
                seg.end += offset;
                ensure!(
                    seg.start >= previous && seg.end.is_finite(),
                    "Invalid absolute word times."
                );
                previous = seg.start;
                segments.push(seg);
            }
        }
        let alignment_status = if segments.is_empty() {
            "unavailable"
        } else if missing {
            "partial"
        } else {
            "complete"
        };
        Ok(Report {
            transport,
            alignment_status,
            segments,
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Report {
    transport: &'static str,
    alignment_status: &'static str,
    segments: Vec<Segment>,
}

#[derive(Debug, PartialEq)]
struct Cue {
    start: f64,
    end: f64,
    text: String,
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3000}'..='\u{303f}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff00}'..='\u{ffef}'
            | '\u{ac00}'..='\u{d7af}'
    )
}

fn join_verbatim(current: &mut String, next: &str) {
    if current.is_empty() {
        current.push_str(next);
        return;
    }
    let last_ch = current.chars().next_back();
    let first_ch = next.chars().next();
    if let (Some(a), Some(b)) = (last_ch, first_ch)
        && a.is_ascii_alphanumeric()
        && b.is_ascii_alphanumeric()
    {
        current.push(' ');
    }
    current.push_str(next);
}

fn format_timestamp(seconds: f64, decimal: char) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    format!("{h:02}:{m:02}:{s:02}{decimal}{ms:03}")
}

impl Report {
    pub(super) fn display(&self) -> String {
        let mut lines = Vec::new();
        for s in &self.segments {
            lines.push(format!(
                "{:.3}–{:.3} s  {}",
                s.start,
                s.end,
                terminal::one_line(&s.text)
            ));
        }
        if self.alignment_status != "complete" {
            lines.push(format!("Word timestamps: {}", self.alignment_status));
        }
        lines.join("\n")
    }

    fn cues(&self) -> Vec<Cue> {
        let mut cues: Vec<Cue> = Vec::new();
        for seg in &self.segments {
            if seg.text.is_empty() {
                continue;
            }
            let should_split = if let Some(cur) = cues.last() {
                let gap = seg.start - cur.end;
                let trimmed = cur.text.trim_end();
                let ends_clause = trimmed
                    .ends_with(['。', '！', '？', '；', '.', '!', '?', ';', ',', '，', '、']);
                let ends_sentence = trimmed.ends_with(['。', '！', '？', '.', '!', '?']);
                let chars = trimmed.chars().count();
                let cjk_count = trimmed.chars().filter(|&c| is_cjk(c)).count();
                let char_limit = if cjk_count * 2 >= chars.max(1) {
                    22
                } else {
                    42
                };
                let next_chars = chars + seg.text.chars().count();
                let next_duration = seg.end - cur.start;
                gap >= 0.45
                    || (ends_sentence && chars >= 8)
                    || (ends_clause && (chars >= 14 || (cur.end - cur.start) >= 2.2))
                    || next_chars > char_limit
                    || next_duration > 4.5
            } else {
                true
            };
            if should_split {
                cues.push(Cue {
                    start: seg.start,
                    end: seg.end.max(seg.start),
                    text: seg.text.clone(),
                });
            } else if let Some(cur) = cues.last_mut() {
                cur.end = cur.end.max(seg.end);
                join_verbatim(&mut cur.text, &seg.text);
            }
        }
        for cue in &mut cues {
            cue.text = cue.text.trim().to_owned();
        }
        cues.retain(|c| !c.text.is_empty());
        cues
    }

    pub(super) fn to_srt(&self) -> String {
        let mut out = String::new();
        for (idx, cue) in self.cues().iter().enumerate() {
            out.push_str(&format!(
                "{}\n{} --> {}\n{}\n\n",
                idx + 1,
                format_timestamp(cue.start, ','),
                format_timestamp(cue.end, ','),
                cue.text
            ));
        }
        out
    }

    pub(super) fn to_vtt(&self) -> String {
        let mut out = String::from("WEBVTT\n\n");
        for cue in self.cues() {
            out.push_str(&format!(
                "{} --> {}\n{}\n\n",
                format_timestamp(cue.start, '.'),
                format_timestamp(cue.end, '.'),
                cue.text
            ));
        }
        out
    }
}

struct AudioReader {
    queue: mpsc::Receiver<Vec<u8>>,
    current: io::Cursor<Vec<u8>>,
}
impl Read for AudioReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.current.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            let Some(bytes) = self.queue.blocking_recv() else {
                return Ok(0);
            };
            self.current = io::Cursor::new(bytes);
        }
    }
}

pub(super) struct Request {
    pub model: String,
    pub payload: Payload,
    pub live_input: Option<Input>,
}

pub(super) fn stream(
    client: &Client,
    issuer: &str,
    bearer: String,
    request: Request,
    out: &mut audio::AudioOutput,
    started: Instant,
) -> Result<(audio::Stats, u64, Option<Report>)> {
    let (tx, queue) = mpsc::channel(4);
    let reader = AudioReader {
        queue,
        current: io::Cursor::default(),
    };
    let client = client.clone();
    let issuer = issuer.to_owned();
    let Request {
        model,
        payload,
        live_input,
    } = request;
    let (finish, outcome) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let receive = || -> Result<(u64, Option<Report>)> {
            if let Some(input) = live_input {
                return tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(live::run(
                        &issuer,
                        &bearer,
                        &model,
                        payload,
                        input,
                        tx.clone(),
                        started,
                    ));
            }
            sse::request(&client, &issuer, &bearer, &model, payload, &tx, started)
                .map(|(ms, r)| (ms, Some(r)))
        };
        // Publish the result before closing the audio channel. An HTTP/protocol error
        // can otherwise look like a short MP3 to the decoder.
        let _ = finish.send(receive());
        drop(tx);
    });
    match audio::stream(reader, out, started) {
        Ok(stats) => {
            let (headers, report) = outcome.recv().context("Synthesis worker stopped.")??;
            Ok((stats, headers, report))
        }
        Err(local) => match outcome.try_recv() {
            Ok(Err(transport)) => Err(transport),
            _ => Err(local),
        },
    }
}

fn stream_error() -> anyhow::Error {
    failure(
        "synthesis_unconfirmed",
        1,
        "The synthesis stream ended unexpectedly. Check team usage before trying again.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_and_vtt_preserve_every_word_verbatim() {
        let report = Report {
            transport: "sse",
            alignment_status: "complete",
            segments: vec![
                Segment {
                    text: "Hello".into(),
                    start: 0.1,
                    end: 0.4,
                },
                Segment {
                    text: "world.".into(),
                    start: 0.45,
                    end: 0.9,
                },
                Segment {
                    text: "Next".into(),
                    start: 1.6,
                    end: 1.9,
                },
                Segment {
                    text: "line!".into(),
                    start: 1.95,
                    end: 2.3,
                },
            ],
        };
        let srt = report.to_srt();
        assert!(srt.contains("1\n00:00:00,100 --> 00:00:00,900\nHello world.\n\n"));
        assert!(srt.contains("2\n00:00:01,600 --> 00:00:02,300\nNext line!\n\n"));
        let vtt = report.to_vtt();
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:00.100 --> 00:00:00.900\nHello world.\n\n"));
        assert!(vtt.contains("00:00:01.600 --> 00:00:02.300\nNext line!\n\n"));
    }
}
