//! Small things several modules need: time, hashes, addresses, clean texts.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970.
pub fn millis() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_millis() as i64)
}

/// Seconds since 1970.
pub fn now() -> i64 {
    millis() / 1000
}

/// A calendar date and a time of day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Date {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 is Sunday.
    pub weekday: u32,
}

/// `time` where this device is.
pub fn local(time: i64) -> Date {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&time, &mut t) };
    date(&t)
}

fn date(t: &libc::tm) -> Date {
    Date {
        year: t.tm_year as i64 + 1900,
        month: t.tm_mon as u32 + 1,
        day: t.tm_mday as u32,
        hour: t.tm_hour as u32,
        minute: t.tm_min as u32,
        second: t.tm_sec as u32,
        weekday: t.tm_wday as u32,
    }
}

/// `time` in Greenwich.
pub fn clock_of(time: i64) -> Date {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&time, &mut t) };
    date(&t)
}

/// Midnight here, `days` after the day of `time`.
pub fn midnight(time: i64, days: i32) -> i64 {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&time, &mut t);
        (t.tm_hour, t.tm_min, t.tm_sec, t.tm_isdst) = (0, 0, 0, -1);
        t.tm_mday += days;
        libc::mktime(&mut t)
    }
}

pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
pub const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// Seconds since 1970 of a date without a time zone; nothing if there is no
/// such date.
pub fn seconds(year: i64, month: i64, day: i64, h: i64, m: i64, s: i64) -> Option<i64> {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let last = match month {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    let fits = (1..=last).contains(&day) && (0..24).contains(&h) && (0..60).contains(&m);
    if !fits || !(0..=60).contains(&s) || !(1..=9999).contains(&year) {
        return None;
    }
    // Days from 1970, after Howard Hinnant.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let of_era = y - era * 400;
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(days * 86_400 + h * 3600 + m * 60 + s.min(59))
}

/// The number made of the digits in `text`, which must be all of it.
pub fn digits(text: &[u8]) -> Option<i64> {
    if text.is_empty() || text.len() > 18 || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(text.iter().fold(0, |n, d| n * 10 + (d - b'0') as i64))
}

/// "1:02:03" or "2:03".
pub fn clock(seconds: i64) -> String {
    let s = seconds.max(0);
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// The same on every device and in every version: it is stored.
pub fn hash(parts: &[&[u8]]) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h = K;
    for part in parts {
        let (words, rest) = part.as_chunks::<8>();
        for word in words {
            h = (h ^ u64::from_le_bytes(*word))
                .wrapping_mul(K)
                .rotate_left(29);
        }
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        h = (h ^ u64::from_le_bytes(last))
            .wrapping_mul(K)
            .rotate_left(29);
        h = (h ^ part.len() as u64).wrapping_mul(K);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(K);
    h ^ (h >> 29)
}

/// Percent-encodes one value of a query, or one step of a path.
pub fn encode(out: &mut String, text: &str) {
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

/// `url` with more in its query; what it says about the same names already
/// goes.
pub fn with_query(url: &str, pairs: &[(&str, &str)]) -> String {
    let url = url.split('#').next().unwrap_or(url);
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let mut out = format!("{base}?");
    let start = out.len();
    let kept = query.split('&').filter(|p| {
        let name = p.split('=').next().unwrap_or("");
        !name.is_empty() && pairs.iter().all(|(n, _)| *n != name)
    });
    for pair in kept {
        if out.len() > start {
            out.push('&');
        }
        out.push_str(pair);
    }
    for (name, value) in pairs {
        if out.len() > start {
            out.push('&');
        }
        out.push_str(name);
        out.push('=');
        encode(&mut out, value);
    }
    out
}

/// Masks credentials in `text`: in addresses, and the `secrets` of a source
/// wherever they stand.
pub fn redact(text: &str, secrets: &[&str]) -> String {
    const NAMES: [&str; 8] = [
        "username", "password", "passwd", "user", "pass", "token", "auth", "key",
    ];
    const FOLDERS: [&str; 4] = ["live", "movie", "series", "timeshift"];
    let ends = |c: char| c.is_whitespace() || matches!(c, '\'' | '"');
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    'all: while at < text.len() {
        let rest = &lower[at..];
        let begins = !lower[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        if begins {
            for name in NAMES {
                if rest.starts_with(name) && rest[name.len()..].starts_with('=') {
                    let from = name.len() + 1;
                    out.push_str(&text[at..at + from]);
                    out.push_str("***");
                    let end = rest[from..].find(|c| ends(c) || matches!(c, '&' | ')'));
                    at += from + end.unwrap_or(rest.len() - from);
                    continue 'all;
                }
            }
        }
        if let Some(path) = rest.strip_prefix('/') {
            let mut steps = path.split('/');
            let folder = steps.next().unwrap_or("");
            if let (true, Some(a), Some(b), Some(_)) = (
                FOLDERS.contains(&folder),
                steps.next().filter(|s| !s.is_empty() && !s.contains(ends)),
                steps.next().filter(|s| !s.is_empty() && !s.contains(ends)),
                steps.next(),
            ) {
                out.push_str(&text[at..at + 1 + folder.len()]);
                out.push_str("/***/***");
                at += 3 + folder.len() + a.len() + b.len();
                continue;
            }
            if rest.starts_with("//") && lower[..at].ends_with(':') {
                let end = rest[2..].find(|c| ends(c) || c == '/').map(|i| i + 2);
                let server = &rest[2..end.unwrap_or(rest.len())];
                if let Some(user) = server.rfind('@').filter(|i| *i > 0) {
                    out.push_str("//***");
                    at += 2 + user;
                    continue;
                }
            }
        }
        let c = text[at..].chars().next().unwrap_or(' ');
        out.push(c);
        at += c.len_utf8();
    }
    for secret in secrets.iter().filter(|s| s.len() >= 3) {
        out = out.replace(secret, "***");
    }
    out
}

/// An error and its causes in one line, without credentials.
pub fn explain(e: &anyhow::Error, secrets: &[&str]) -> String {
    redact(&format!("{e:#}"), secrets)
}

/// Random bytes from the system.
pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system has no random numbers");
    bytes
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What C or Swift hands over, where nothing may come without a place.
///
/// # Safety
/// `at` is null, or `len` bytes are there for as long as the result is used.
pub unsafe fn bytes<'a>(at: *const u8, len: usize) -> &'a [u8] {
    match at.is_null() {
        true => &[],
        false => unsafe { std::slice::from_raw_parts(at, len) },
    }
}

/// "1.4 GB"
pub fn size(bytes: i64) -> String {
    let n = bytes.max(0) as f64;
    match n / (1 << 20) as f64 {
        megabytes if megabytes >= 1024.0 => format!("{:.1} GB", megabytes / 1024.0),
        megabytes if megabytes >= 1.0 => format!("{megabytes:.1} MB"),
        _ => format!("{:.0} KB", n / 1024.0),
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 for addresses, without padding.
pub fn to_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 3);
    for three in bytes.chunks(3) {
        let n = three
            .iter()
            .chain(&[0, 0])
            .take(3)
            .fold(0, |n, b| n << 8 | *b as usize);
        for i in 0..=three.len() {
            out.push(BASE64[n >> (18 - 6 * i) & 63] as char);
        }
    }
    out
}

/// Reads base64 of both kinds, with or without padding.
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for four in text.chunks(4) {
        let mut n = 0u32;
        for c in four {
            let c = match c {
                b'+' => b'-',
                b'/' => b'_',
                c => *c,
            };
            n = n << 6 | BASE64.iter().position(|b| *b == c)? as u32;
        }
        if four.len() == 1 {
            return None;
        }
        let bytes = (n << (32 - 6 * four.len())).to_be_bytes();
        out.extend_from_slice(&bytes[..four.len() * 3 / 4]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_masked() {
        for (text, clean) in [
            (
                "http://h/player_api.php?username=joe&password=s3cret&action=x",
                "http://h/player_api.php?username=***&password=***&action=x",
            ),
            (
                "GET http://h/live/joe/s3cret/1.ts failed",
                "GET http://h/live/***/***/1.ts failed",
            ),
            ("https://joe:pw@h/x", "https://***@h/x"),
            ("monkey=1 'token=abc'", "monkey=1 'token=***'"),
            ("é/live/tv", "é/live/tv"),
        ] {
            assert_eq!(redact(text, &[]), clean);
        }
        assert_eq!(redact("joe said pw", &["joe", "pw"]), "*** said pw");
    }

    #[test]
    fn queries_replace_what_they_repeat() {
        let url = "http://h/p?username=old&x=1#top";
        let new = with_query(url, &[("username", "a b"), ("action", "é")]);
        assert_eq!(new, "http://h/p?x=1&username=a%20b&action=%C3%A9");
    }

    #[test]
    fn base64_goes_both_ways() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("a?>~", "YT8-fg"),
        ] {
            assert_eq!(to_base64(plain.as_bytes()), coded);
            assert_eq!(from_base64(coded).unwrap(), plain.as_bytes());
        }
        assert_eq!(from_base64("YT8+fg==").unwrap(), b"a?>~");
        assert_eq!((from_base64("a"), from_base64("a b=")), (None, None));
    }

    #[test]
    fn dates_are_checked() {
        assert_eq!(seconds(2026, 12, 22, 1, 2, 3), Some(1_797_901_323));
        assert_eq!(seconds(2026, 2, 29, 0, 0, 0), None);
        assert_eq!(seconds(2024, 2, 29, 0, 0, 0), Some(1_709_164_800));
    }
}
