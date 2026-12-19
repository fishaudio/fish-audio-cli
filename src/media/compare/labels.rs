use super::Session;
use crate::terminal::{fit, one_line, preview::timestamp};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

// Include only enough parent directories to distinguish identical basenames.
pub(super) fn names(a: &Path, b: &Path) -> [String; 2] {
    let common = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    [a, b].map(|path| {
        let suffix: PathBuf = path
            .iter()
            .skip(path.iter().count().saturating_sub(common + 1))
            .collect();
        one_line(&suffix.to_string_lossy())
    })
}

fn head(text: &str, mut cells: usize) -> &str {
    for (i, g) in text.grapheme_indices(true) {
        let Some(left) = cells.checked_sub(g.width()) else {
            return &text[..i];
        };
        cells = left;
    }
    text
}

fn tail(text: &str, mut cells: usize) -> &str {
    for (i, g) in text.grapheme_indices(true).rev() {
        let Some(left) = cells.checked_sub(g.width()) else {
            return &text[i + g.len()..];
        };
        cells = left;
    }
    text
}

fn shorten(name: &str, difference: usize, width: usize) -> String {
    if name.width() <= width {
        return name.to_owned();
    }
    if width < 4 {
        return fit(name, width);
    }
    let start = head(name, (width - 1) / 3);
    let end = tail(name, width - start.width() - 1);
    if difference < start.len() || difference >= name.len() - end.len() {
        return format!("{start}…{end}");
    }
    // The identifying part would disappear in the middle. Show its context instead.
    let before = tail(&name[..difference], (width - 2) * 2 / 5);
    let after = head(&name[difference..], width - before.width() - 2);
    format!("…{before}{after}…")
}

pub(super) fn titles(
    names: [&str; 2],
    durations: [Option<Duration>; 2],
    state: &Session,
    width: usize,
    color: bool,
) -> [String; 2] {
    let totals = durations.map(|d| d.map(timestamp).unwrap_or_else(|| "…".into()));
    let position = timestamp(
        state
            .position
            .min(durations[state.index].unwrap_or(Duration::MAX)),
    );
    // Reserve the same columns for both clocks even when only one track is playing.
    let digits = totals
        .iter()
        .map(|s| s.width())
        .max()
        .unwrap()
        .max(position.len())
        .max(6);
    let separator = if width >= 44 { " / " } else { "/" };
    let both = 2 * digits + separator.len();
    let clock_width = if width >= both + 16 { both } else { digits };
    let gutter = if width >= 44 { 3 } else { 1 };
    let budget = width.saturating_sub(5 + gutter + clock_width);
    let difference = names[0]
        .graphemes(true)
        .zip(names[1].graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(g, _)| g.len())
        .sum();
    [0, 1].map(|i| {
        let active = state.index == i;
        let badge = match (active, state.playing) {
            (true, true) => "▶",
            (true, false) => "■",
            _ => " ",
        };
        let label = ["A", "B"][i];
        let name = shorten(names[i], difference, budget);
        let total = &totals[i];
        let clock = if active && clock_width == both {
            format!("{position}{separator}{total}")
        } else {
            total.clone()
        };
        let gap = " ".repeat(
            width
                .saturating_sub(5 + name.width() + clock.width())
                .max(1),
        );
        let mut title = format!("{badge} {label}  {name}{gap}{clock}");
        if title.width() > width {
            title = head(&title, width).to_owned();
        }
        if active && color {
            format!("\x1b[1m{title}\x1b[0m")
        } else {
            title
        }
    })
}

pub(super) fn keys(width: usize, playing: bool, color: bool) -> String {
    let action = if playing { "stop" } else { "replay" };
    // Shorten the explanations before dropping the keys. Keep Enter visible.
    let text = match width {
        47.. => format!("A/B play   Space {action:<6}   Enter pick   Esc exit"),
        44.. => format!("A/B play  Space {action:<6}  Enter pick  Esc exit"),
        41.. => format!("A/B play Space {action:<6} Enter pick Esc exit"),
        31.. => format!("A/B Space {action:<6} Enter pick Esc"),
        24.. => "A/B Space Enter pick Esc".into(),
        19.. => "A/B Space Enter Esc".into(),
        _ => fit("A/B Enter Esc", width),
    };
    if !color {
        return text;
    }
    text.split(' ')
        .map(|word| match word {
            "A/B" | "Space" | "Enter" | "Esc" => format!("\x1b[1m{word}\x1b[0m"),
            _ => word.into(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(names: [&str; 2], index: usize, width: usize) -> [String; 2] {
        titles(
            names,
            [Some(Duration::from_secs(9)), Some(Duration::from_secs(7))],
            &Session {
                index,
                playing: true,
                position: Duration::from_millis(750),
            },
            width,
            false,
        )
    }

    #[test]
    fn both_names_keep_their_distinguishing_text_across_switches() {
        for (names, parts) in [
            (
                [
                    "launch-narration-s3-pro-slow.wav",
                    "launch-narration-s3-pro-fast.wav",
                ],
                ["slow.wav", "fast.wav"],
            ),
            (
                [
                    "episode-studio-v1-section-one-final.wav",
                    "episode-studio-v2-section-one-final.wav",
                ],
                ["v1", "v2"],
            ),
            (
                [
                    "生日祝福-温柔女声-缓慢版.wav",
                    "生日祝福-温柔女声-快速版.wav",
                ],
                ["缓慢", "快速"],
            ),
        ] {
            for width in [31, 42, 47, 88] {
                let a = rows(names, 0, width);
                let b = rows(names, 1, width);
                for i in 0..2 {
                    let label = |row: &str| {
                        row.split_whitespace()
                            .find(|s| s.contains(parts[i]))
                            .unwrap()
                            .to_owned()
                    };
                    assert_eq!(label(&a[i]), label(&b[i]));
                    assert_eq!(a[i].width(), width);
                    assert_eq!(b[i].width(), width);
                }
            }
        }
    }

    #[test]
    fn same_file_name_only_reveals_the_distinct_parent_and_shared_suffix() {
        let paths = names(
            Path::new("workspace/v1/out.wav"),
            Path::new("workspace/v2/out.wav"),
        );
        assert_eq!(
            paths,
            [Path::new("v1/out.wav"), Path::new("v2/out.wav")].map(|p| p
                .components()
                .collect::<PathBuf>()
                .display()
                .to_string())
        );
        let paths = names(Path::new("dir/original.mp3"), Path::new("dir/next.mp3"));
        assert_eq!(paths, ["original.mp3", "next.mp3"]);
    }

    #[test]
    fn width_limits_hold_for_long_clocks_and_composed_characters() {
        let name = "e\u{301}👩‍💻-示例文件-sample-👩‍💻.wav";
        for width in 0..=100 {
            let lines = titles(
                [name, "second.wav"],
                [Some(Duration::from_secs(36000)), None],
                &Session {
                    index: 0,
                    playing: false,
                    position: Duration::from_secs(36000),
                },
                width,
                false,
            );
            for line in lines {
                assert!(line.width() <= width, "{line}");
                assert!(!line.replace("👩‍💻", "").contains(['👩', '💻', '\u{200d}']));
            }
        }
    }

    #[test]
    fn shortcut_hints_keep_the_same_actions_at_all_supported_widths() {
        for width in 0..=100 {
            for playing in [true, false] {
                let line = keys(width, playing, false);
                assert!(line.width() <= width, "{width} {line}");
                if width >= 24 {
                    for label in ["A/B", "Space", "Enter pick", "Esc"] {
                        assert!(line.contains(label), "{line}");
                    }
                }
                if width >= 31 {
                    assert!(line.contains(if playing {
                        "Space stop"
                    } else {
                        "Space replay"
                    }));
                }
            }
        }
    }
}
