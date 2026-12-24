//! Talks to mpv, which runs as a program of its own or as a part of this one.
//! Both take the same commands, lines of JSON over a pair of sockets.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::state::Settings;

/// Our end of the connection.
pub struct Link {
    socket: UnixStream,
    asked: u64,
}

/// What mpv says that somebody here wants to know.
pub enum Heard {
    Loaded,
    /// It goes to another place of the file.
    Seek,
    /// The file ended: its entry, and whether something went wrong or the
    /// stream just ended, rather than somebody having stopped it.
    Ended(Option<i64>, bool),
    /// A key bound in [`KEYS`].
    Key(String),
    /// A property that is watched.
    Property(String, Value),
    /// What [`Link::ask`] was asked under that name.
    Answer(String, Vec<String>),
    /// The number of the entry a `loadfile` made.
    Entry(u64, i64),
    /// mpv is gone.
    Gone,
}

impl Link {
    /// Returns mpv's end too. `hear` runs on a thread of its own.
    pub fn new(hear: impl Fn(Heard) + Send + 'static) -> Result<(Link, OwnedFd)> {
        let (socket, theirs) = UnixStream::pair()?;
        socket.set_write_timeout(Some(Duration::from_secs(1)))?;
        let read = BufReader::new(socket.try_clone()?);
        std::thread::Builder::new().spawn(move || {
            for line in read.lines().map_while(Result::ok) {
                if let Some(heard) = understand(&line) {
                    hear(heard);
                }
            }
            hear(Heard::Gone);
        })?;
        Ok((Link { socket, asked: 0 }, theirs.into()))
    }

    /// Returns the number of the request. That mpv is gone shows elsewhere.
    pub fn send(&mut self, command: Value) -> u64 {
        self.asked += 1;
        let mut line = json!({"command": command, "request_id": self.asked}).to_string();
        line.push('\n');
        let _ = self.socket.write_all(line.as_bytes());
        self.asked
    }

    pub fn set(&mut self, property: &str, value: impl Into<Value>) {
        self.send(json!(["set_property", property, value.into()]));
    }

    /// The answers come together, empty ones for what is not known.
    pub fn ask(&mut self, name: &str, properties: &[&str]) {
        let all = properties.iter().map(|p| format!("\t${{={p}}}"));
        self.send(json!([
            "expand-text",
            name.to_string() + &all.collect::<String>()
        ]));
    }

    /// Has mpv tell now and whenever one of these changes.
    pub fn watch(&mut self, properties: &[&str]) {
        for (i, property) in properties.iter().enumerate() {
            self.send(json!(["observe_property", i + 1, property]));
        }
    }

    pub fn close(&self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

fn understand(line: &str) -> Option<Heard> {
    let mut m: Value = serde_json::from_str(line).ok()?;
    let entry = |m: &Value| m["playlist_entry_id"].as_i64();
    Some(match m["event"].as_str() {
        Some("file-loaded") => Heard::Loaded,
        Some("seek") => Heard::Seek,
        Some("end-file") => {
            let ended = matches!(m["reason"].as_str(), Some("error" | "eof"));
            Heard::Ended(entry(&m), ended)
        }
        Some("client-message") => Heard::Key(m["args"][0].as_str()?.into()),
        Some("property-change") => Heard::Property(m["name"].as_str()?.into(), m["data"].take()),
        Some(_) => return None,
        None => {
            if let Some(entry) = entry(&m["data"]) {
                return Some(Heard::Entry(m["request_id"].as_u64()?, entry));
            }
            let (name, all) = m["data"].as_str()?.split_once('\t')?;
            Heard::Answer(name.into(), all.split('\t').map(String::from).collect())
        }
    })
}

/// Splits arguments as a shell does.
pub fn split(text: &str) -> Result<Vec<String>> {
    let (mut all, mut word, mut quote) = (vec![], None::<String>, None);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => match chars.next() {
                Some(c) => word.get_or_insert_default().push(c),
                None => bail!("Unclosed mpv argument"),
            },
            '"' | '\'' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            c if quote == Some(c) => quote = None,
            c if quote.is_none() && c.is_whitespace() => all.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        bail!("Unclosed mpv argument");
    }
    all.extend(word);
    Ok(all)
}

pub const KEYS: [(&str, &str); 18] = [
    ("PGUP", "next"),
    ("PGDWN", "prev"),
    ("CHANNEL_UP", "next"),
    ("CHANNEL_DOWN", "prev"),
    ("a", "feed-next"),
    ("A", "feed-prev"),
    ("i", "info"),
    ("r", "record"),
    ("BS", "last"),
    ("F1", "favorite-1"),
    ("F2", "favorite-2"),
    ("F3", "favorite-3"),
    ("F4", "favorite-4"),
    ("F5", "favorite-5"),
    ("F6", "favorite-6"),
    ("F7", "favorite-7"),
    ("F8", "favorite-8"),
    ("F9", "favorite-9"),
];

/// What mpv is started with, apart from the connection. When it changes, a
/// running mpv cannot be used again.
pub fn arguments(s: &Settings, live: bool) -> Result<Vec<String>> {
    let mut all = split(&s.mpv_options)?;
    let idle = if s.reuse_window || live {
        "yes"
    } else {
        "once"
    };
    all.push(format!("--idle={idle}"));
    all.push("--force-window=immediate".into());
    if !s.decoder.is_empty() {
        all.push(format!("--hwdec={}", s.decoder));
    }
    all.push("--cache=yes".into());
    all.push(format!("--cache-secs={}", s.cache_seconds));
    all.push(format!("--demuxer-readahead-secs={}", s.cache_seconds));
    all.push(format!("--demuxer-max-bytes={}MiB", s.cache_megabytes));
    if live && s.low_latency {
        all.push("--profile=low-latency".into());
    }
    Ok(all)
}

/// Starts mpv in a window of its own.
pub fn start(s: &Settings, live: bool, link: &mut Link, theirs: OwnedFd) -> Result<Child> {
    let (ours, theirs) = (link.socket.as_raw_fd(), theirs);
    let fd = theirs.as_raw_fd();
    let mut command = Command::new(&s.mpv);
    command
        .args(arguments(s, live)?)
        .arg(format!("--input-ipc-client=fd://{fd}"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // mpv ends when the connection does. It gets our end as well, so that it
    // goes on playing after this program was closed.
    let keep = move |fd| match unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    };
    unsafe { command.pre_exec(move || keep(fd).and_then(|_| keep(ours))) };
    let child = command
        .spawn()
        .with_context(|| format!("Cannot start {}", s.mpv))?;
    let own = (0..10).map(|n| (n.to_string(), format!("number-{n}")));
    let own = own.chain(
        [("ENTER", "number-go"), ("ESC", "number-cancel")].map(|(k, w)| (k.into(), w.into())),
    );
    let keys = KEYS.iter().map(|(k, w)| (k.to_string(), w.to_string()));
    for (key, what) in keys.chain(own.filter(|_| s.number_keys)) {
        link.send(json!([
            "keybind",
            key,
            format!("script-message brentv-{what}")
        ]));
    }
    if !s.number_keys {
        link.send(json!(["keybind", "ESC", "quit"]));
    }
    Ok(child)
}

/// Ends mpv, which may take it a moment.
pub fn stop(child: Child) {
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    std::thread::spawn(move || wait(child));
}

/// Waits for mpv to end, but not for long. True if all went well.
pub fn wait(mut child: Child) -> bool {
    let until = Instant::now() + Duration::from_secs(3);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() > until {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait().is_ok_and(|status| status.success())
}

/// A button in mpv's own controls that records.
pub fn record_button(live: bool) -> [String; 4] {
    let look = if live { r"{\c&H0000FF&}●" } else { "" };
    [
        "osc-layout=bottombar".into(),
        format!("osc-custom_button_1_content={look}"),
        "osc-custom_button_1_mbtn_left_command=script-message brentv-record-button".into(),
        "osc-custom_button_1_mbtn_right_command=show-text \"Record or stop live TV (R)\"".into(),
    ]
}

/// What the player inside the window is started with.
pub fn options(s: &Settings, live: bool) -> Vec<(String, String)> {
    let hwdec = if s.decoder.is_empty() {
        "auto-safe"
    } else {
        &s.decoder
    };
    let mut all: Vec<(String, String)> = [
        // mpv leaves out MPEG-2, which broadcasts still use.
        (
            "hwdec-codecs",
            "h264,vc1,hevc,vp8,vp9,av1,prores,prores_raw,ffv1,dpx,apv,mpeg2video".into(),
        ),
        ("hwdec", hwdec.to_string()),
        ("cache", "yes".into()),
        ("cache-on-disk", "no".into()),
        ("cache-secs", s.cache_seconds.to_string()),
        ("demuxer-readahead-secs", s.cache_seconds.to_string()),
        ("demuxer-max-bytes", format!("{}MiB", s.cache_megabytes)),
        ("network-timeout", "20".into()),
        ("osd-level", "0".into()),
    ]
    .map(|(k, v)| (k.into(), v))
    .into();
    if live && s.low_latency {
        all.insert(0, ("profile".into(), "low-latency".into()));
    }
    all.extend(own_options(&s.mpv_options));
    all
}

/// Options about the window, which that player doesn't have, or that would
/// take it from us.
const WINDOW: [&str; 25] = [
    "vo",
    "gpu-context",
    "gpu-api",
    "wid",
    "input-ipc-server",
    "input-ipc-client",
    "idle",
    "force-window",
    "config",
    "config-dir",
    "osc",
    "border",
    "geometry",
    "autofit",
    "autofit-larger",
    "autofit-smaller",
    "fs",
    "fullscreen",
    "ontop",
    "title",
    "terminal",
    "input-default-bindings",
    "input-vo-keyboard",
    "player-operation-mode",
    "video-timing-offset",
];

fn own_options(options: &str) -> Vec<(String, String)> {
    let mut all = vec![];
    for option in split(options).unwrap_or_default() {
        let Some(option) = option.strip_prefix("--").filter(|o| !o.is_empty()) else {
            continue;
        };
        let (name, value) = match (option.split_once('='), option.strip_prefix("no-")) {
            (Some((name, value)), _) => (name, value),
            (None, Some(name)) => (name, "no"),
            (None, None) => (option, "yes"),
        };
        if !name.is_empty() && !WINDOW.contains(&name) {
            all.push((name.into(), value.into()));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn arguments_are_split_as_by_a_shell() {
        let all = split(r#"--a=b  "--c d" --e='f "g' h\ i ''"#).unwrap();
        assert_eq!(all, ["--a=b", "--c d", r#"--e=f "g"#, "h i", ""]);
        assert!(split("--a='b").is_err() && split("a\\").is_err());
        assert!(split(" ").unwrap().is_empty());
    }

    #[test]
    fn the_player_inside_takes_no_window_options() {
        let all = own_options("--no-deband --vo=gpu --volume=50 --fs --mute file");
        let all: Vec<_> = all.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(all, [("deband", "no"), ("volume", "50"), ("mute", "yes")]);
    }

    /// With the real mpv, if there is one.
    #[test]
    fn mpv_answers() {
        if Command::new("mpv").arg("--version").output().is_err() {
            return;
        }
        let (tell, hear) = channel();
        let (mut link, theirs) = Link::new(move |h| drop(tell.send(h))).unwrap();
        let s = Settings {
            mpv_options: "--no-config --vo=null --ao=null".into(),
            ..Default::default()
        };
        let child = start(&s, true, &mut link, theirs).unwrap();
        link.ask("both", &["cache-secs", "video-bitrate"]);
        let load = link.send(json!(["loadfile", "/does/not/exist", "replace"]));
        let mut seen = vec![];
        while let Ok(heard) = hear.recv_timeout(Duration::from_secs(10)) {
            match heard {
                Heard::Answer(name, all) => seen.push(format!("{name}={}", all.join("|"))),
                Heard::Entry(id, entry) => seen.push(format!("{} {entry}", id == load)),
                Heard::Ended(entry, true) => {
                    seen.push(format!("ended {entry:?}"));
                    break;
                }
                _ => {}
            }
        }
        let all = ["both=10.000000|", "true 1", "ended Some(1)"];
        assert_eq!(seen, all);
        stop(child);
        let gone = std::iter::from_fn(|| hear.recv_timeout(Duration::from_secs(5)).ok());
        assert!(gone.into_iter().any(|h| matches!(h, Heard::Gone)));
    }
}
