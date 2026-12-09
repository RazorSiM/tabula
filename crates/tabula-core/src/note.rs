//! One Note's source text: the YAML frontmatter block plus the markdown body, kept verbatim
//! wherever it travels. `title` and `tags` are the
//! only keys the app reads — for indexing — and every other frontmatter key is the user's
//! property, round-tripping untouched because the store keeps raw source (spec,
//! "Frontmatter").
//!
//! comrak parses the frontmatter block under its `front_matter_delimiter` rules; the block it
//! hands back is the source's own verbatim prefix, so the body this module slices out is
//! byte-true. The two indexed keys are read with a small scalar/list reader rather than a full
//! YAML library: only `title` (a plain scalar) and `tags` (a list of strings) are ever
//! interpreted, and nothing else needs to be — round-trip fidelity never depends on parsing.

use comrak::nodes::NodeValue;
use comrak::{Arena, Options};

/// The delimiter that opens and closes a Note's frontmatter block, as comrak's
/// `front_matter_delimiter` matches it.
const FRONTMATTER_DELIMITER: &str = "---";

/// A Note's raw source split at the frontmatter boundary: the block with its delimiters, then
/// everything after it. Both borrow from `source`, byte for byte.
pub struct Source<'a> {
    pub frontmatter: Option<&'a str>,
    pub body: &'a str,
}

/// Splits a Note's source into its optional frontmatter block and body.
pub fn split_source(source: &str) -> Source<'_> {
    // comrak skips a leading BOM before matching a frontmatter block; keep every offset true
    // to the original text either way.
    let stripped = source.strip_prefix('\u{feff}').unwrap_or(source);
    let bom = source.len() - stripped.len();
    let Some(raw) = frontmatter_raw(stripped) else {
        return Source {
            frontmatter: None,
            body: source,
        };
    };
    // The block comrak parsed is the source's own prefix; fall back to treating the whole
    // source as body if that ever fails to hold.
    let split = stripped
        .get(..raw.len())
        .filter(|block| *block == raw.as_str())
        .map(|_| bom + raw.len());
    match split {
        Some(end) => Source {
            frontmatter: Some(&source[..end]),
            body: &source[end..],
        },
        None => Source {
            frontmatter: None,
            body: source,
        },
    }
}

/// The frontmatter block comrak parsed out of `source`, verbatim with its delimiters, or
/// `None` when the source opens with no frontmatter.
fn frontmatter_raw(source: &str) -> Option<String> {
    if !source.starts_with(FRONTMATTER_DELIMITER) {
        return None;
    }
    let mut options = Options::default();
    options.extension.front_matter_delimiter = Some(FRONTMATTER_DELIMITER.to_owned());
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, source, &options);
    let first = root.children().next()?;
    match &first.data.borrow().value {
        NodeValue::FrontMatter(raw) => Some(raw.clone()),
        _ => None,
    }
}

/// A Note's display title: the frontmatter's `title` when the user set one, else the first
/// non-blank line of the body with markdown heading markers stripped; `""` for a Note with no
/// line of its own yet (spec: "a note's display title derives from its first line").
pub fn derive_title(source: &str) -> String {
    let split = split_source(source);
    if let Some(raw) = split.frontmatter {
        if let Some(title) = indexed_keys(raw).0 {
            return title;
        }
    }
    for line in split.body.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        return line.trim_start_matches('#').trim().to_string();
    }
    String::new()
}

/// The frontmatter `tags` key's strings, as the Palette and All Notes search them; a Note
/// without tags has none.
pub fn frontmatter_tags(source: &str) -> Vec<String> {
    split_source(source)
        .frontmatter
        .map_or_else(Vec::new, |raw| indexed_keys(raw).1)
}

/// How many characters a Note's snippet (the All Notes row's excerpt) runs to before its
/// ellipsis.
const SNIPPET_MAX: usize = 120;

/// A Note's snippet as the All Notes list shows it (spec: "each row showing title, date,
/// snippet and tags"): the first line of prose past the title's own line — the frontmatter's
/// `title` when the Note has one, else the body's first line — with heading markers stripped,
/// at most [`SNIPPET_MAX`] characters and an ellipsis past that. `""` for a Note with nothing
/// written past its title.
pub fn snippet(source: &str) -> String {
    let split = split_source(source);
    let titled_in_frontmatter = split
        .frontmatter
        .is_some_and(|raw| indexed_keys(raw).0.is_some());
    let mut lines = split.body.lines().filter(|line| !line.trim().is_empty());
    if !titled_in_frontmatter {
        // The body's first line is the title's own (derive_title reads it there).
        lines.next();
    }
    let Some(line) = lines.next() else {
        return String::new();
    };
    let text = line.trim().trim_start_matches('#').trim();
    if text.chars().count() <= SNIPPET_MAX {
        return text.to_string();
    }
    let cut: String = text.chars().take(SNIPPET_MAX).collect();
    format!("{cut}\u{2026}")
}

/// A Note's age as a relative date (spec: "title, date, snippet and tags" — the GLOSSARY's
/// "recent first" made readable): "just now" under a minute, then minutes, hours, days. A
/// clock that reads before the Note's own stamp (skew) is the present, never the future.
pub fn relative_date(age_seconds: f64) -> String {
    match age_seconds.max(0.0) as u64 {
        0..=59 => "just now".to_owned(),
        secs if secs < 3_600 => format!("{} min ago", secs / 60),
        secs if secs < 86_400 => format!("{} h ago", secs / 3_600),
        secs => format!("{} d ago", secs / 86_400),
    }
}

/// A Note's edited date as the absolute short form the All Notes table's wide rows carry
/// Short date formatting: `12 Mar`, the day and the month in UTC, whichever year it was.
/// does not drift as the clock runs, where [`relative_date`] is the narrow window's form.
pub fn short_date(unix_seconds: f64) -> String {
    if !unix_seconds.is_finite() {
        return String::new();
    }
    let days = (unix_seconds / 86_400.0)
        .floor()
        .clamp(-700_000.0, 700_000.0) as i64;
    let [_, month, day] = civil_from_days(days);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{day} {}", MONTHS[(month - 1) as usize])
}

/// The civil date `[year, month 1–12, day 1–31]` that `days` after the Unix epoch runs
/// from, UTC — Howard Hinnant's `civil_from_days`, pure arithmetic, no calendar library.
fn civil_from_days(days: i64) -> [i64; 3] {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    [
        if month <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        month,
        day,
    ]
}

/// Reads the two app-indexed keys out of raw frontmatter text (delimiters included): `title`
/// as a plain scalar, `tags` as a list of strings — `[a, b]` inline or one `- item` per line.
/// No other key is interpreted, and no value beyond those shapes: everything else is the
/// user's property, untouched (spec, "Frontmatter").
fn indexed_keys(raw: &str) -> (Option<String>, Vec<String>) {
    let mut title = None;
    let mut tags = Vec::new();
    let mut in_tags = false;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == FRONTMATTER_DELIMITER {
            in_tags = false;
            continue;
        }
        // A list item may itself hold a colon; only a bare `key:` line starts a key.
        let key_line = trimmed
            .split_once(':')
            .filter(|(key, _)| !key.starts_with('-'));
        if let Some((key, value)) = key_line {
            let value = value.trim();
            match key.trim() {
                "title" => {
                    title = Some(strip_scalar(value)).filter(|t| !t.is_empty());
                    in_tags = false;
                }
                "tags" => {
                    tags = inline_list(value);
                    in_tags = value.is_empty();
                }
                _ => in_tags = false,
            }
        } else if in_tags {
            if let Some(item) = trimmed.strip_prefix("- ") {
                let item = strip_scalar(item.trim());
                if !item.is_empty() {
                    tags.push(item);
                }
            } else if !trimmed.is_empty() {
                in_tags = false;
            }
        }
    }
    (title, tags)
}

/// A YAML scalar as a string: surrounding quotes stripped, nothing else interpreted.
fn strip_scalar(value: &str) -> String {
    let v = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = v.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            return inner.trim().to_string();
        }
    }
    v.to_string()
}

/// An inline YAML list `[a, b]` as strings; anything else is no list.
fn inline_list(value: &str) -> Vec<String> {
    let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) else {
        return Vec::new();
    };
    inner
        .split(',')
        .map(strip_scalar)
        .filter(|t| !t.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The absolute short form names the day and the month in UTC, whichever year it was,
    /// and a day's own clock never moves it: the epoch's first day, a leap day the civil
    /// arithmetic has to place, and the last second of a day all read as themselves.
    #[test]
    fn the_short_date_names_the_day_and_month_in_utc() {
        assert_eq!(short_date(0.0), "1 Jan");
        assert_eq!(
            short_date(951_782_400.0),
            "29 Feb",
            "the year 2000's leap day"
        );
        assert_eq!(short_date(1_741_737_600.0), "12 Mar");
        assert_eq!(
            short_date(1_741_737_600.0 + 86_399.0),
            "12 Mar",
            "a day's last second is still that day"
        );
        assert_eq!(short_date(f64::NAN), "");
        assert_eq!(short_date(f64::INFINITY), "");
    }

    #[test]
    fn split_source_preserves_leading_bom_verbatim() {
        let plain = "\u{feff}# title\n\nbody\n";
        let s = split_source(plain);
        assert_eq!(s.frontmatter, None);
        assert_eq!(s.body, plain);

        let with_fm = "\u{feff}---\ntitle: bom\ntags: [a, b]\n---\n\nbody\n";
        let s = split_source(with_fm);
        assert_eq!(
            s.frontmatter,
            Some("\u{feff}---\ntitle: bom\ntags: [a, b]\n---\n\n")
        );
        assert_eq!(s.body, "body\n");
        assert_eq!(derive_title(with_fm), "bom");
        assert_eq!(frontmatter_tags(with_fm), ["a", "b"]);
    }
}
