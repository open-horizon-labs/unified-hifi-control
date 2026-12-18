//! The listener profile is plain text the host owns. Only its own bullet labels are read
//! (as in the Linux `TasteGuide`); free-form notes never change what the DJ does.
use super::text::{contains, key};

const STYLES: &str = "- Styles: ";
const ARTISTS: &str = "- Artists: ";
const AVOID: &str = "- Avoid unless requested: ";

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Taste {
    pub styles: Vec<String>,
    pub artists: Vec<String>,
    pub avoid: Vec<Avoid>,
}

/// One "leave it out" answer, applied to the DJ's own choices only.
/// A listener who searches for or plays something explicitly always gets it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Avoid {
    /// An artist, style or word in the title, album or genre.
    Term(String),
    /// "Title by Artist", one recording.
    Recording { title: String, artist: String },
    /// A release variant, matched in the album or a bracketed or trailing part of the title.
    Edition(&'static [&'static str]),
    /// Anything heard in the room during the past week.
    Repeats,
}

fn values(line: &str) -> impl Iterator<Item = String> + '_ {
    line.split("; ")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

impl Avoid {
    fn parse(value: &str) -> Self {
        match key(value).as_str() {
            "live versions" => return Self::Edition(&["live"]),
            "remixes" => return Self::Edition(&["remix", "remixes", "remixed"]),
            "covers" => return Self::Edition(&["cover", "covers", "tribute"]),
            "explicit lyrics" => return Self::Edition(&["explicit"]),
            "repeats from the past week" => return Self::Repeats,
            _ => {}
        }
        if let Some((title, artist)) = value.rsplit_once(" by ") {
            if !key(title).is_empty() && !key(artist).is_empty() {
                return Self::Recording {
                    title: title.trim().into(),
                    artist: artist.trim().into(),
                };
            }
        }
        Self::Term(value.trim().into())
    }
}

impl Taste {
    pub fn parse(profile: &str) -> Self {
        let mut taste = Self::default();
        for line in profile.lines().map(str::trim_start) {
            if let Some(rest) = line.strip_prefix(STYLES) {
                taste.styles.extend(values(rest));
            } else if let Some(rest) = line.strip_prefix(ARTISTS) {
                taste.artists.extend(values(rest));
            } else if let Some(rest) = line.strip_prefix(AVOID) {
                taste.avoid.extend(values(rest).map(|v| Avoid::parse(&v)));
            }
        }
        taste
    }

    /// Literal mix search terms: chosen artists first, then styles.
    pub fn seeds(&self, rejected: &[String]) -> String {
        self.artists
            .iter()
            .chain(&self.styles)
            .filter(|seed| !rejected.iter().any(|artist| key(artist) == key(seed)))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(";")
    }
}

/// The part of a title that names a variant: "Song (Live)", "Song [Remix]", "Song - Live at X".
pub(crate) fn variant(title: &str) -> String {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in title.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                if depth == 1 {
                    continue;
                }
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    parts.push(std::mem::take(&mut current));
                    continue;
                }
            }
            _ => {}
        }
        if depth > 0 {
            current.push(c);
        }
    }
    if let Some((_, tail)) = title.split_once(" - ") {
        parts.push(tail.into());
    }
    parts.join(" ")
}

pub(crate) fn edition(words: &[&str], title: &str, album: Option<&str>) -> bool {
    let variant = variant(title);
    words
        .iter()
        .any(|w| contains(&variant, w) || album.is_some_and(|a| contains(a, w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_guides_own_labels() {
        let taste = Taste::parse(
            "I like it loud\n- Styles: Jazz; Soul\n- Artists: Nina Simone\n\
             - Discovery: Mostly familiar songs\n\
             - Avoid unless requested: Live versions; Repeats from the past week; \
             Hurt by Johnny Cash; Country; Drum and Bass\nStyles: ignored",
        );
        assert_eq!(taste.styles, ["Jazz", "Soul"]);
        assert_eq!(taste.artists, ["Nina Simone"]);
        assert_eq!(taste.seeds(&[]), "Nina Simone;Jazz;Soul");
        assert_eq!(taste.seeds(&["nina simone".into()]), "Jazz;Soul");
        assert_eq!(
            taste.avoid,
            [
                Avoid::Edition(&["live"]),
                Avoid::Repeats,
                Avoid::Recording {
                    title: "Hurt".into(),
                    artist: "Johnny Cash".into()
                },
                Avoid::Term("Country".into()),
                Avoid::Term("Drum and Bass".into()),
            ]
        );
        assert_eq!(Taste::parse(""), Taste::default());
    }

    #[test]
    fn editions_match_variants_not_ordinary_titles() {
        assert!(edition(&["live"], "Song (Live)", None));
        assert!(edition(&["live"], "Song - Live at Wembley", None));
        assert!(edition(&["remix", "remixes"], "Song [Club Remix]", None));
        assert!(edition(&["live"], "Song", Some("Live at Budokan")));
        assert!(!edition(
            &["live"],
            "Live Forever",
            Some("Definitely Maybe")
        ));
        assert!(!edition(&["cover"], "Cover Me", None));
    }
}
