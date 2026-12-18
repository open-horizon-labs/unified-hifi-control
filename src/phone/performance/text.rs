//! The one folding convention for every comparison the DJ makes (Swift `DJProgram.key`).

/// Case, diacritic and width insensitive words joined by one space.
/// Punctuation and symbols separate words; they never join them.
pub(crate) fn key(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut gap = false;
    let mut push = |c: char| {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else if !combining(c) {
            gap = true;
        }
    };
    for c in value.chars() {
        for lower in narrow(c).to_lowercase() {
            match lower {
                'ß' => {
                    push('s');
                    push('s');
                }
                other => push(base(other)),
            }
        }
    }
    out
}

/// A whole-word match, so "rock" excludes "Hard Rock" but not "Rockabilly".
pub(crate) fn contains(text: &str, term: &str) -> bool {
    let needle = key(term);
    !needle.is_empty() && format!(" {} ", key(text)).contains(&format!(" {needle} "))
}

fn narrow(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        other => other,
    }
}

fn combining(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' |
        '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

fn base(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_case_diacritics_width_and_punctuation_like_the_phone() {
        assert_eq!(key("  Björk — Jóga (Live) "), "bjork joga live");
        assert_eq!(key("ＡＢＣ　Straße"), "abc strasse");
        // Decomposed input must not split a word at its combining mark.
        assert_eq!(key("Beyonce\u{301}"), "beyonce");
        assert_eq!(key("AC/DC"), "ac dc");
        assert_eq!(key("!!!"), "");
    }

    #[test]
    fn contains_only_whole_words() {
        assert!(contains("Hard Rock", "rock"));
        assert!(!contains("Rockabilly", "rock"));
        assert!(contains("Live at Wembley", "LIVE"));
        assert!(!contains("anything", " - "));
    }
}
