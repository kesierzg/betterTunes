//! Text for devices whose fonts lack many symbols.
//!
//! iPhone OS 1.x (the first iPod touch) has Latin, Greek, Cyrillic and
//! Japanese fonts; the Japanese one also brings the common JIS symbols
//! (☆★♪○●◆→ and so on). Anything else, such as dingbats (✮✿), most math
//! symbols (⋆), weather and moon symbols (☁☾) and all emoji, shows as a box.
//! Those are replaced by a look-alike the device has, or dropped.

/// Symbols beyond the general ranges that the Japanese font covers.
const JIS_SYMBOLS: &str = "○●◎◇◆□■△▲▽▼★☆♪♭♯♂♀※→←↑↓⇒⇔∀∃∈∋⊂⊃∪∩∧∨¬∠⊥⌒∂∇≡≒≪≫√∽∝∵∫∬∞∴Å‰†‡¶◯";

/// `s` with what the device can't draw replaced or removed, and spaces
/// tidied. `None` if nothing is left.
pub fn for_old_device(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if let Some(c) = look_alike(c) {
            out.push(c);
        } else if supported(c) {
            out.push(c);
        } else if c.is_whitespace() {
            out.push(' ');
        }
    }
    let tidy = out.split_whitespace().collect::<Vec<_>>().join(" ");
    (!tidy.is_empty()).then_some(tidy)
}

fn look_alike(c: char) -> Option<char> {
    Some(match c {
        '✮' | '✩' | '✪' | '✫' | '✬' | '✭' | '✯' | '✰' | '⭐' | '✦' | '✧' | '⋆' | '✱' | '✲'
        | '✳' | '✴' | '✵' | '✶' | '✷' | '✸' | '✹' | '✺' | '✻' | '✼' | '✽' | '✾' | '✿' | '❀'
        | '❁' | '❃' | '❋' => '*',
        '♫' | '♬' | '♩' => '♪',
        '✓' | '✔' => 'v',
        '✗' | '✘' | '✕' | '✖' => 'x',
        _ => return None,
    })
}

fn supported(c: char) -> bool {
    matches!(c as u32,
        0x20..=0x7E            // ASCII
        | 0xA0..=0x24F         // Latin-1, Latin Extended-A and -B
        | 0x370..=0x3FF        // Greek
        | 0x400..=0x4FF        // Cyrillic
        | 0x2010..=0x2027      // dashes, quotes, ellipsis
        | 0x2030..=0x203B      // per mille, primes, ※
        | 0x20A0..=0x20B5      // currency
        | 0x2100..=0x2122      // letterlike: ℃ № ™
        | 0x3000..=0x30FF      // CJK punctuation, hiragana, katakana
        | 0x4E00..=0x9FFF      // CJK ideographs
        | 0xFF01..=0xFFEF      // full- and half-width forms
    ) || JIS_SYMBOLS.contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_old_fonts_have() {
        let keep = |s: &str| assert_eq!(for_old_device(s).as_deref(), Some(s));
        keep("Łódź – Zażółć gęślą jaźń");
        keep("Кино — Группа крови");
        keep("さよなら ｡ﾟ ☆ ★ ♪");
        keep("Beyoncé ‘Irreplaceable’ …");
    }

    #[test]
    fn replaces_or_drops_the_rest() {
        let simple = |s: &str| for_old_device(s);
        assert_eq!(simple("☆ 5 star ✮⋆˙").as_deref(), Some("☆ 5 star **"));
        assert_eq!(simple("⋆｡ﾟ☁︎｡⋆｡ ﾟ☾ ﾟ｡⋆").as_deref(), Some("*｡ﾟ｡*｡ ﾟ ﾟ｡*"));
        assert_eq!(simple("pop radio ♫").as_deref(), Some("pop radio ♪"));
        assert_eq!(simple("aura ✿").as_deref(), Some("aura *"));
        assert_eq!(simple("party 🎉🎉 time").as_deref(), Some("party time"));
        assert_eq!(simple("🎉"), None);
    }
}
