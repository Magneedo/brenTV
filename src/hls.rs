//! Finds out whether a channel has a playlist of several qualities.

use crate::address;
use crate::net::{self, Request};

/// The address of the playlist, if there is one with a choice. `headers` are
/// referrer, user agent and origin.
pub fn master(url: &str, headers: &[String; 3]) -> Option<String> {
    let twin = playlist_twin(url);
    let [referrer, agent, origin] = headers;
    let own = [("Referer", &referrer[..]), ("Origin", origin)];
    let request = Request {
        agent,
        headers: own.into_iter().filter(|h| !h.1.is_empty()).collect(),
        limit: 512 << 10,
        total: 8,
        ..Request::new(twin.as_deref().unwrap_or(url))
    };
    // A stream would go on for ever: only what begins like a playlist is read.
    let mut text = vec![];
    let answer = net::send(&request, &mut |_, bytes| {
        text.extend_from_slice(bytes);
        let begin = text.trim_ascii_start();
        let known = begin.len().min(7);
        Ok(begin[..known] == b"#EXTM3U"[..known] && (known == 7 || text.len() < 4096))
    });
    let answer = answer.ok().filter(|a| a.is_good())?;
    let base = answer.url.clone();
    (variants(&String::from_utf8_lossy(&text), &base) > 1).then_some(base)
}

/// Providers that send a channel as one stream often have it as a playlist
/// too.
pub fn playlist_twin(url: &str) -> Option<String> {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let path = url[..end]
        .strip_suffix(".ts")
        .filter(|p| p.contains("/live/"))?;
    Some(format!("{path}.m3u8{}", &url[end..]))
}

fn variants(text: &str, base: &str) -> usize {
    let mut seen: Vec<String> = vec![];
    let mut announced = false;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with("#EXT-X-STREAM-INF:") {
            announced = true;
        } else if !line.starts_with('#') && std::mem::take(&mut announced) {
            seen.extend(address::join(base, line).filter(|u| !seen.contains(u)));
        }
    }
    seen.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_needs_two_streams() {
        let base = "http://localhost/redirected/master.m3u8";
        let text = "#EXTM3U\r\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"audio/en.m3u8\"\r\n\
            #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=100,URI=\"iframe.m3u8\"\r\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1280000\r\n../720.m3u8\r\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2560000\r\nhttp://localhost/full.m3u8\r\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2560000\r\nhttp://localhost/full.m3u8\r\n";
        assert_eq!(variants(text, base), 2);
        assert_eq!(variants("#EXTM3U\n#EXTINF:10\nsegment.ts\n", base), 0);
    }

    #[test]
    fn only_live_streams_have_a_twin() {
        let twin = playlist_twin("http://a/live/u/p/7.ts?x=1");
        assert_eq!(twin.as_deref(), Some("http://a/live/u/p/7.m3u8?x=1"));
        assert_eq!(playlist_twin("http://a/movie/u/p/7.ts"), None);
    }
}
