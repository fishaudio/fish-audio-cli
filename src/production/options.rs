use crate::media::invalid;
use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use reqwest::blocking::RequestBuilder;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Copy, Clone, Default, Debug, PartialEq, ValueEnum)]
pub(super) enum Format {
    #[default]
    Mp3,
    Wav,
    Pcm,
    Opus,
}
impl Format {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::Pcm => "pcm",
            Self::Opus => "opus",
        }
    }
}

#[derive(Default, Args)]
pub(super) struct Options {
    /// Stream text over the plain TTS WebSocket. Newline flushes a phrase; EOF finishes it
    #[arg(long, conflicts_with_all=["live","timestamps"])]
    pub(super) websocket: bool,
    /// Audio encoding; use the matching output extension
    #[arg(long, value_enum, default_value = "mp3")]
    pub(super) format: Format,
    /// Output Hz (MP3 32000/44100, PCM or WAV 8000/16000/24000/32000/44100, Opus 48000)
    #[arg(long)]
    pub(super) sample_rate: Option<u32>,
    /// MP3 bitrate in kbps (64, 128 or 192)
    #[arg(long)]
    mp3_bitrate: Option<u32>,
    /// Opus bitrate in bps (-1000 for automatic, or 24000/32000/48000/64000)
    #[arg(long, allow_hyphen_values = true)]
    opus_bitrate: Option<i32>,
    /// Inline reference recording; repeat with one --reference-text per recording
    #[arg(long, conflicts_with = "voice", value_name = "FILE")]
    reference_audio: Vec<PathBuf>,
    /// Exact transcript of the corresponding --reference-audio
    #[arg(long, value_name = "TEXT")]
    reference_text: Vec<String>,
    /// Speaking speed multiplier (0.5 to 2.0, free models require 1)
    #[arg(long)]
    speed: Option<f64>,
    /// Volume adjustment in dB (-20.0 to 20.0, free models require 0)
    #[arg(long, allow_hyphen_values = true)]
    volume: Option<f64>,
    /// Normalize output loudness
    #[arg(long, action = clap::ArgAction::Set)]
    normalize_loudness: Option<bool>,
    /// Text normalization before synthesis
    #[arg(long, action = clap::ArgAction::Set)]
    normalize: Option<bool>,
    /// Target language hint (e.g. en or zh)
    #[arg(long)]
    language: Option<String>,
    /// Sampling temperature (0.0 to 2.0)
    #[arg(long)]
    temperature: Option<f64>,
    /// Nucleus sampling threshold (0.0 to 1.0)
    #[arg(long)]
    top_p: Option<f64>,
    /// Chunk length in characters (100 to 300)
    #[arg(long, value_parser = clap::value_parser!(u32).range(100..=300))]
    chunk_length: Option<u32>,
    /// Repetition penalty (0.9 to 2.0)
    #[arg(long)]
    repetition_penalty: Option<f64>,
}

#[derive(Serialize)]
struct Reference {
    #[serde(with = "serde_bytes")]
    audio: Vec<u8>,
    text: String,
}

#[derive(Serialize)]
pub(in crate::production) struct Payload {
    #[serde(flatten)]
    fields: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    references: Vec<Reference>,
}
impl From<Value> for Payload {
    fn from(fields: Value) -> Self {
        Self {
            fields,
            references: Vec::new(),
        }
    }
}
impl Payload {
    pub(in crate::production) fn attach(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        Ok(if self.references.is_empty() {
            request.json(self)
        } else {
            request
                .header("Content-Type", "application/msgpack")
                .body(rmp_serde::to_vec_named(self)?)
        })
    }
}
impl Options {
    pub(super) fn check_free_prosody(&self) -> Result<()> {
        // Match the gateway's tolerance for both HTTP and WebSocket requests.
        const TOLERANCE: f64 = 1e-6;
        let custom = |value: f64| !value.is_finite() || value.abs() > TOLERANCE;
        if self.speed.is_some_and(|speed| custom(speed - 1.0)) || self.volume.is_some_and(custom) {
            return Err(invalid(
                "Free models require --speed 1 and --volume 0. Omit both options or set them to these defaults.",
            ));
        }
        Ok(())
    }

    pub(super) fn preview_voice<'a>(&self, voice: Option<&'a str>) -> Option<&'a str> {
        voice.or_else(|| (!self.reference_audio.is_empty()).then_some("inline-reference"))
    }

    // Use a positive list. Serializing the payload would include text and reference audio.
    pub(super) fn add_receipt_settings(&self, data: &mut Value, voice: Option<&str>) {
        data["voice_id"] = json!(voice.map(crate::sanitize_diagnostic));
        data["voice_source"] = json!(if voice.is_some() {
            "voice_id"
        } else if self.reference_audio.is_empty() {
            "service_default"
        } else {
            "inline"
        });
        data["speed"] = json!(self.speed);
        for (key, value) in [
            ("volume", json!(self.volume)),
            ("normalize_loudness", json!(self.normalize_loudness)),
            ("normalize", json!(self.normalize)),
            (
                "language",
                json!(
                    self.language
                        .as_deref()
                        .map(str::trim)
                        .map(crate::sanitize_diagnostic)
                ),
            ),
            ("temperature", json!(self.temperature)),
            ("top_p", json!(self.top_p)),
            ("chunk_length", json!(self.chunk_length)),
            ("repetition_penalty", json!(self.repetition_penalty)),
            ("sample_rate", json!(self.sample_rate)),
            ("mp3_bitrate", json!(self.mp3_bitrate)),
            ("opus_bitrate", json!(self.opus_bitrate)),
        ] {
            if !value.is_null() {
                data[key] = value;
            }
        }
    }

    pub(super) fn payload(&self, mut fields: Value) -> Result<Payload> {
        let format = self.format;
        if let Some(rate) = self.sample_rate {
            let allowed = match format {
                Format::Mp3 => matches!(rate, 32000 | 44100),
                Format::Opus => rate == 48000,
                _ => matches!(rate, 8000 | 16000 | 24000 | 32000 | 44100),
            };
            if !allowed {
                return Err(invalid(
                    "Unsupported sample rate for this format. See 'fa tts --help'.",
                ));
            }
            fields["sample_rate"] = json!(rate);
        }
        if let Some(rate) = self.mp3_bitrate {
            if format != Format::Mp3 || !matches!(rate, 64 | 128 | 192) {
                return Err(invalid("Use --mp3-bitrate 64, 128 or 192 with MP3."));
            }
            fields["mp3_bitrate"] = json!(rate);
        }
        if let Some(rate) = self.opus_bitrate {
            if format != Format::Opus || !matches!(rate, -1000 | 24000 | 32000 | 48000 | 64000) {
                return Err(invalid("Invalid Opus bitrate or format."));
            }
            fields["opus_bitrate"] = json!(rate);
        }
        if self.reference_audio.len() != self.reference_text.len() {
            return Err(invalid(
                "Supply one --reference-text for each --reference-audio.",
            ));
        }
        let mut references = Vec::new();
        for (path, text) in self.reference_audio.iter().zip(&self.reference_text) {
            let audio = std::fs::read(path)
                .with_context(|| format!("Cannot read reference {}", path.display()))?;
            if audio.is_empty() || text.trim().is_empty() {
                return Err(invalid("Reference audio and transcript must be nonempty."));
            }
            references.push(Reference {
                audio,
                text: text.clone(),
            });
        }
        if let Some(speed) = self.speed
            && (!speed.is_finite() || !(0.5..=2.0).contains(&speed))
        {
            return Err(invalid("Use --speed between 0.5 and 2.0."));
        }
        if let Some(volume) = self.volume
            && (!volume.is_finite() || !(-20.0..=20.0).contains(&volume))
        {
            return Err(invalid("Use --volume between -20.0 and 20.0 dB."));
        }
        if self.speed.is_some() || self.volume.is_some() || self.normalize_loudness.is_some() {
            let mut prosody = serde_json::Map::new();
            if let Some(speed) = self.speed {
                prosody.insert("speed".into(), json!(speed));
            }
            if let Some(volume) = self.volume {
                prosody.insert("volume".into(), json!(volume));
            }
            if let Some(norm) = self.normalize_loudness {
                prosody.insert("normalize_loudness".into(), json!(norm));
            }
            fields["prosody"] = Value::Object(prosody);
        }
        if let Some(normalize) = self.normalize {
            fields["normalize"] = json!(normalize);
        }
        if let Some(language) = &self.language {
            if language.trim().is_empty() {
                return Err(invalid("Provide a nonempty --language."));
            }
            fields["language"] = json!(language.trim());
        }
        if let Some(temp) = self.temperature {
            if !temp.is_finite() || !(0.0..=2.0).contains(&temp) {
                return Err(invalid("Use --temperature between 0.0 and 2.0."));
            }
            fields["temperature"] = json!(temp);
        }
        if let Some(top_p) = self.top_p {
            if !top_p.is_finite() || !(0.0..=1.0).contains(&top_p) {
                return Err(invalid("Use --top-p between 0.0 and 1.0."));
            }
            fields["top_p"] = json!(top_p);
        }
        if let Some(chunk_length) = self.chunk_length {
            fields["chunk_length"] = json!(chunk_length);
        }
        if let Some(penalty) = self.repetition_penalty {
            if !penalty.is_finite() || !(0.9..=2.0).contains(&penalty) {
                return Err(invalid("Use --repetition-penalty between 0.9 and 2.0."));
            }
            fields["repetition_penalty"] = json!(penalty);
        }
        fields["format"] = json!(format.name());
        Ok(Payload { fields, references })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prosody_and_sampling_fields_are_serialized_only_when_set() {
        let opts = Options {
            speed: Some(1.15),
            volume: Some(-2.0),
            normalize_loudness: Some(true),
            normalize: Some(false),
            language: Some("zh".into()),
            temperature: Some(0.8),
            top_p: Some(0.9),
            chunk_length: Some(200),
            repetition_penalty: Some(1.1),
            ..Default::default()
        };
        let payload = opts
            .payload(json!({"text":"hi","format":"mp3","latency":"balanced"}))
            .unwrap();
        assert_eq!(
            payload.fields["prosody"],
            json!({"speed": 1.15, "volume": -2.0, "normalize_loudness": true})
        );
        assert_eq!(payload.fields["normalize"], false);
        assert_eq!(payload.fields["language"], "zh");
        assert_eq!(payload.fields["temperature"], 0.8);
        assert_eq!(payload.fields["top_p"], 0.9);
        assert_eq!(payload.fields["chunk_length"], 200);
        assert_eq!(payload.fields["repetition_penalty"], 1.1);
    }
}
