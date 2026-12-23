//! What a channel's name says about its picture, and what it has in common
//! with the names of other feeds of the same channel.

/// Decorations that look like small raised letters.
fn raised(c: char) -> bool {
    matches!(c, 'ᴬ'..='ᵿ' | 'ᶛ'..='ᶿ' | '⁰'..='⁹' | 'ˢ' | 'ˣ')
}

fn separates(c: char) -> bool {
    matches!(
        c,
        ' ' | '|' | ':' | '-' | '_' | '.' | '[' | ']' | '(' | ')' | '{' | '}'
    ) || (!c.is_ascii_alphanumeric() && c.is_whitespace())
}

/// "h.264" and "h.265" as one word.
fn join_codecs(name: &mut String) {
    let mut from = 0;
    while let Some(i) = memchr::memmem::find(&name.as_bytes()[from..], b"h.26") {
        let at = from + i;
        from = at + 4;
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut after = name[from..].chars();
        if !name[..at].ends_with(word)
            && matches!(after.next(), Some('4' | '5'))
            && !after.next().is_some_and(word)
        {
            name.remove(at + 1);
        }
    }
}

fn quality_of(word: &str) -> u8 {
    match word {
        "uhd" | "4k" | "8k" | "2160p" => 4,
        "fhd" | "1080p" | "1080i" => 3,
        "hd" | "720p" => 2,
        "sd" | "576p" | "576i" | "480p" => 1,
        _ => 0,
    }
}

/// The quality, 0 to 4, and the words alternate feeds have in common, which
/// go to `keep`. Numbers, timeshifts, country prefixes and words like "raw",
/// "plus" or "vip" stay: they tell channels apart.
fn read<'a>(lower: &'a str, mut keep: impl FnMut(&'a str)) -> u8 {
    let mut quality = 0;
    let mut words = lower.split(separates).filter(|w| !w.is_empty()).peekable();
    let mut first = true;
    while let Some(word) = words.next() {
        let leads = std::mem::take(&mut first);
        let bytes = word.as_bytes();
        // Nothing below is longer, but for "alternative".
        if bytes.len() > 6 && word != "alternative" {
            keep(word);
            continue;
        }
        let own = quality_of(word);
        quality = quality.max(own);
        // They never lead a name: "ALT TV" keeps "alt".
        let backup = !leads && matches!(word, "backup" | "bkp" | "bk" | "alt" | "alternative");
        let number = |w: &str| w.bytes().all(|b| b.is_ascii_digit());
        let rate = |w: &str| matches!(w, "24" | "25" | "30" | "50" | "60" | "120");
        if backup {
            words.next_if(|w| number(w));
            continue;
        }
        if rate(word) && words.next_if_eq(&"fps").is_some() {
            continue;
        }
        let numbered = !leads && bytes.len() > 1 && bytes[0] == b'b' && number(&word[1..]);
        let tag = matches!(
            word,
            "qhd" | "1440p" | "hq" | "lq" | "hevc" | "h265" | "x265" | "h264" | "x264" | "avc"
        ) || word.strip_suffix("fps").is_some_and(rate);
        if own == 0 && !numbered && !tag {
            keep(word);
        }
    }
    quality
}

fn lower(name: &str, lower: &mut String) {
    lower.clear();
    if name.is_ascii() {
        lower.push_str(name);
        lower.make_ascii_lowercase();
    } else {
        lower.push_str(&name.replace(raised, " ").to_lowercase());
    }
    join_codecs(lower);
}

fn raised_quality(name: &str) -> u8 {
    let all = ["ˢᴰ", "ᴴᴰ", "ᶠᴴᴰ", "ᵁᴴᴰ"];
    match name.is_ascii() {
        true => 0,
        false => (1..=4)
            .rev()
            .find(|q| name.contains(all[q - 1]))
            .unwrap_or(0) as u8,
    }
}

/// The quality of a feed, and what alternate feeds have in common with it:
/// nothing if hardly a word is left.
pub fn describe(name: &str) -> (u8, Option<String>) {
    let (mut text, mut key) = (String::new(), String::new());
    lower(name, &mut text);
    let quality = read(&text, |word| {
        if !key.is_empty() {
            key.push(' ');
        }
        key.push_str(word);
    });
    let enough = key.chars().filter(|c| c.is_alphanumeric()).nth(1).is_some();
    (quality.max(raised_quality(name)), enough.then_some(key))
}

/// What the catalog keeps of it: never 0, which is for nothing in common.
pub fn mark(key: &str) -> u32 {
    let mut m = Mark::default();
    key.split(' ').for_each(|word| m.add(word));
    m.0 as u32 | 1
}

#[derive(Default)]
struct Mark(u64);
impl Mark {
    fn add(&mut self, word: &str) {
        self.0 = crate::util::hash(&[&self.0.to_le_bytes(), word.as_bytes()]);
    }
}

/// [`describe`] and [`mark`] in one go, for many names.
pub fn describe_fast(name: &str, scratch: &mut String) -> (u8, u32) {
    lower(name, scratch);
    let (mut m, mut letters) = (Mark::default(), 0);
    let quality = read(scratch, |word| {
        if letters < 2 {
            letters += word.chars().filter(|c| c.is_alphanumeric()).count();
        }
        m.add(word);
    });
    let mark = if letters < 2 { 0 } else { m.0 as u32 | 1 };
    (quality.max(raised_quality(name)), mark)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feeds_of_a_channel_are_alike() {
        let key = |name| describe(name).1;
        for name in [
            "US: ESPN HD",
            "US| ESPN FHD",
            "us - espn ᵁᴴᴰ",
            "US ESPN H.265 60 FPS",
            "US ESPN h.264",
            "US ESPN 4K HEVC backup 2",
            "US ESPN 50fps b3",
        ] {
            assert_eq!(key(name).as_deref(), Some("us espn"), "{name}");
        }
        for (name, own) in [
            ("ESPN 2 HD", Some("espn 2")),
            ("ALT TV", Some("alt tv")),
            ("BBC One +1", Some("bbc one +1")),
            ("HD", None),
            ("A HD", None),
            ("Sky RAW", Some("sky raw")),
            ("Sky ᴿᴬᵂ", Some("sky")),
        ] {
            assert_eq!(key(name).as_deref(), own, "{name}");
            let fast = describe_fast(name, &mut String::new()).1;
            assert_eq!(fast, own.map_or(0, mark), "{name}");
        }
        assert_eq!(describe("x ᶠᴴᴰ").0, 3);
        assert_eq!(describe("x UHD 720p").0, 4);
    }

    #[test]
    fn names_and_qualities() {
        let espn = "ESPN FHD|ESPN HD|ESPN ᴴᴰ|ESPN ᶠᴴᴰ|ESPN ᵁᴴᴰ|ESPN ˢᴰ|ESPN ᴿᴬᵂ|ESPN (Backup)\
            |ESPN 1080p 50fps|ESPN [backup 2]|ESPN alt 1|ESPN b2|ESPN H.265 50 fps| ESPN__HEVC...HQ ";
        for name in espn.split('|') {
            assert_eq!(describe(name).1.as_deref(), Some("espn"), "{name}");
        }
        let apart = "ESPN/ESPN 2|BBC One/BBC One Scotland|Sky Sports Main Event/Sky Sports Main Event +1\
            |CNN/CNN International|UK: Sky News/US: Sky News|Channel/HDTV Channel|TV/SHDTV\
            |Canal/Canal plus|Feed/Feed raw|Feed/Feed vip|Feed/Feed multi|Sky +1/Sky +2|TV/ALT TV\
            |Bk/BK Sports|Radio/Radio 576";
        for (a, b) in apart.split('|').filter_map(|p| p.split_once('/')) {
            assert_ne!(describe(a).1, describe(b).1, "{a} / {b}");
        }
        for name in ["", "HD FHD backup 2", "ᴴᴰ", "a", "[4K] 50 fps", "-"] {
            assert_eq!(describe(name).1, None, "{name}");
        }
        let qualities = [
            "ESPN|HDTV Channel|SHDTV",
            "ESPN sd|ESPN 576i|ESPN 480p|ESPN ˢᴰ",
            "ESPN hd|ESPN 720p|ESPN ᴴᴰ",
            "ESPN ᶠᴴᴰ|ESPN 1080i|ESPN FHD",
            "ESPN UHD HD|ESPN ᵁᴴᴰ|ESPN 2160p|ESPN 4k|ESPN 8k",
        ];
        for (quality, names) in qualities.iter().enumerate() {
            for name in names.split('|') {
                assert_eq!(describe(name).0 as usize, quality, "{name}");
            }
        }
        let words = [
            ("ESPN h.264!", "espn h264!"),
            ("ESPN ah.265", "espn ah 265"),
            ("ESPN h.265a", "espn h 265a"),
            ("ESPN _h.265 x", "espn h 265 x"),
            ("Café München ᶠᴴᴰ (Backup 2)", "café münchen"),
            ("Channel\twith\u{a0}nbsp", "channel with nbsp"),
            ("ΑΝΤΙΣ HD", "αντις"),
            ("aa\x0bbb\x0ccc|ee:f(g)", "aa bb cc ee f g"),
        ];
        for (name, own) in words {
            assert_eq!(describe(name).1.as_deref(), Some(own), "{name}");
        }
    }
}
