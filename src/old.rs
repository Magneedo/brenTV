//! Takes over the library of brenTV 1.0 and older, an SQLite database, when
//! there is no other yet. The database stays as it is for a month, for those
//! who want to go back.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use crate::alike;
use crate::catalog::{Builder, Part, Row, playlist_id};
use crate::kind::{LIVE, SERIES};
use crate::state::*;
use crate::util::hash;

pub const FILE: &str = "db_rust.sqlite";

struct Sqlite {
    open: unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
    prepare: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *const c_void,
    ) -> c_int,
    step: unsafe extern "C" fn(*mut c_void) -> c_int,
    finalize: unsafe extern "C" fn(*mut c_void) -> c_int,
    kind: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    number: unsafe extern "C" fn(*mut c_void, c_int) -> i64,
    blob: unsafe extern "C" fn(*mut c_void, c_int) -> *const u8,
    bytes: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    error: unsafe extern "C" fn(*mut c_void) -> *const c_char,
}

#[cfg(target_os = "ios")]
fn sqlite() -> Option<Sqlite> {
    #[link(name = "sqlite3")]
    unsafe extern "C" {
        fn sqlite3_open_v2(
            name: *const c_char,
            db: *mut *mut c_void,
            flags: c_int,
            vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_close(db: *mut c_void) -> c_int;
        fn sqlite3_prepare_v2(
            db: *mut c_void,
            sql: *const c_char,
            len: c_int,
            s: *mut *mut c_void,
            tail: *const c_void,
        ) -> c_int;
        fn sqlite3_step(s: *mut c_void) -> c_int;
        fn sqlite3_finalize(s: *mut c_void) -> c_int;
        fn sqlite3_column_type(s: *mut c_void, i: c_int) -> c_int;
        fn sqlite3_column_int64(s: *mut c_void, i: c_int) -> i64;
        fn sqlite3_column_blob(s: *mut c_void, i: c_int) -> *const u8;
        fn sqlite3_column_bytes(s: *mut c_void, i: c_int) -> c_int;
        fn sqlite3_errmsg(db: *mut c_void) -> *const c_char;
    }
    Some(Sqlite {
        open: sqlite3_open_v2,
        close: sqlite3_close,
        prepare: sqlite3_prepare_v2,
        step: sqlite3_step,
        finalize: sqlite3_finalize,
        kind: sqlite3_column_type,
        number: sqlite3_column_int64,
        blob: sqlite3_column_blob,
        bytes: sqlite3_column_bytes,
        error: sqlite3_errmsg,
    })
}

#[cfg(not(target_os = "ios"))]
fn sqlite() -> Option<Sqlite> {
    use crate::net::{library, symbol};
    let s = library(&[c"libsqlite3.so.0"])?;
    unsafe {
        Some(Sqlite {
            open: symbol(s, c"sqlite3_open_v2")?,
            close: symbol(s, c"sqlite3_close")?,
            prepare: symbol(s, c"sqlite3_prepare_v2")?,
            step: symbol(s, c"sqlite3_step")?,
            finalize: symbol(s, c"sqlite3_finalize")?,
            kind: symbol(s, c"sqlite3_column_type")?,
            number: symbol(s, c"sqlite3_column_int64")?,
            blob: symbol(s, c"sqlite3_column_blob")?,
            bytes: symbol(s, c"sqlite3_column_bytes")?,
            error: symbol(s, c"sqlite3_errmsg")?,
        })
    }
}

struct Db {
    lib: Sqlite,
    db: *mut c_void,
}

/// The columns of a row.
struct Cells<'a>(&'a Sqlite, *mut c_void);

impl Cells<'_> {
    fn number(&self, i: c_int) -> Option<i64> {
        let null = unsafe { (self.0.kind)(self.1, i) } == 5;
        (!null).then(|| unsafe { (self.0.number)(self.1, i) })
    }

    fn blob(&self, i: c_int) -> &[u8] {
        let (at, len) = unsafe { ((self.0.blob)(self.1, i), (self.0.bytes)(self.1, i)) };
        if at.is_null() || len <= 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(at, len as usize) }
    }

    fn text(&self, i: c_int) -> &str {
        std::str::from_utf8(self.blob(i)).unwrap_or("")
    }

    fn string(&self, i: c_int) -> String {
        self.text(i).into()
    }
}

impl Db {
    fn open(path: &Path) -> Result<Db> {
        const READ_ONLY: c_int = 1;
        const READ_WRITE: c_int = 2;
        // Some SQLite can't read one with a log of changes before it has put
        // the log in order.
        Db::open_as(path, READ_ONLY).or_else(|_| Db::open_as(path, READ_WRITE))
    }

    fn open_as(path: &Path, mode: c_int) -> Result<Db> {
        let lib = sqlite()
            .ok_or_else(|| anyhow!("SQLite is missing. Install it and start brenTV again"))?;
        let name = CString::new(path.to_string_lossy().as_bytes())?;
        let mut db = std::ptr::null_mut();
        let result = unsafe { (lib.open)(name.as_ptr(), &mut db, mode, std::ptr::null()) };
        let db = Db { lib, db };
        if result != 0 {
            bail!(db.trouble());
        }
        db.each("SELECT name FROM sqlite_master", |_| {})?;
        Ok(db)
    }

    fn trouble(&self) -> String {
        unsafe { CStr::from_ptr((self.lib.error)(self.db)) }
            .to_string_lossy()
            .into_owned()
    }

    fn each(&self, sql: &str, mut row: impl FnMut(Cells)) -> Result<()> {
        let sql = CString::new(sql)?;
        let mut s = std::ptr::null_mut();
        let null = std::ptr::null();
        if unsafe { (self.lib.prepare)(self.db, sql.as_ptr(), -1, &mut s, null) } != 0 {
            bail!(self.trouble());
        }
        let end = loop {
            match unsafe { (self.lib.step)(s) } {
                100 => row(Cells(&self.lib, s)),
                end => break end,
            }
        };
        unsafe { (self.lib.finalize)(s) };
        if end != 101 {
            bail!(self.trouble());
        }
        Ok(())
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        unsafe { (self.lib.close)(self.db) };
    }
}

/// Removes the old library a month after it was taken over or last used.
pub fn forget(folder: &Path) {
    let path = folder.join(FILE);
    let since = std::fs::metadata(path).and_then(|file| file.modified());
    let since = since.ok().and_then(|time| time.elapsed().ok());
    if since.is_some_and(|time| time > Duration::from_secs(30 * 24 * 3600)) {
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(folder.join(format!("{FILE}{end}")));
        }
    }
}

/// Reads everything, and writes the lists to where [`Part`] looks for them.
pub fn read(folder: &Path) -> Result<State> {
    let db = Db::open(&folder.join(FILE))?;
    let mut version = 0;
    db.each("PRAGMA user_version", |c| {
        version = c.number(0).unwrap_or(0)
    })?;
    if version > 9 {
        bail!("It was made by a newer version");
    }
    if version < 2 {
        bail!("It is from before brenTV 0.1. Open it with brenTV 1.0 once");
    }
    // Columns that came with later versions.
    let since = |v: i64, name: &'static str| if version >= v { name } else { "NULL" };
    let mut state = State::default();

    let guide = since(6, "epg_url");
    db.each(
        &format!(
            "SELECT id, name, source_type, url, username, password, enabled, user_agent,
            stream_user_agent, {guide}, import_live, import_movies, import_series,
            category_mode_live, category_mode_movies, category_mode_series, last_updated,
            last_refresh_stats FROM sources ORDER BY id"
        ),
        |c| {
            let on = |i| c.number(i).unwrap_or(1) != 0;
            state.sources.push(Source {
                id: c.number(0).unwrap_or(0) as u32,
                name: c.string(1),
                kind: match c.number(2) {
                    Some(0) => SourceKind::File,
                    Some(1) => SourceKind::Link,
                    _ => SourceKind::Xtream,
                },
                url: c.string(3),
                username: c.string(4),
                password: c.string(5),
                enabled: on(6),
                agent: c.string(7),
                stream_agent: c.string(8),
                guide: c.string(9),
                imports: [on(10), on(11), on(12)],
                rules: [13, 14, 15].map(|i| Rule {
                    only: c.number(i) == Some(1),
                    categories: vec![],
                }),
                updated: c.number(16).unwrap_or(0),
                stats: stats(c.blob(17)),
                marks: [0; 3],
            });
        },
    )?;
    state.next = state.sources.iter().map(|s| s.id + 1).max().unwrap_or(1);
    db.each(
        "SELECT source_id, media_type, name, listed, stream_count FROM source_categories ORDER BY name",
        |c| {
            let source = state.sources.iter_mut().find(|s| Some(s.id as i64) == c.number(0));
            if let Some(source) = source
                && let Some(rule) = source.rules.get_mut(c.number(1).unwrap_or(9) as usize)
            {
                rule.categories.push(Category {
                    name: c.string(2),
                    listed: c.number(3) == Some(1),
                    count: c.number(4).map(|n| n as u32),
                });
            }
        },
    )?;

    // Categories by number: what they are called here.
    let mut groups: HashMap<i64, Key> = HashMap::new();
    db.each(
        &format!(
            "SELECT id, source_id, name, media_type, {}, {}, {} FROM groups",
            since(5, "favorite"),
            since(8, "favorite_at"),
            since(6, "hidden")
        ),
        |c| {
            let key = Key {
                source: c.number(1).unwrap_or(0) as u32,
                key: c.string(2),
            };
            groups.insert(c.number(0).unwrap_or(0), key.clone());
            let mark = Mark {
                key,
                favorite: c.number(4).unwrap_or(0),
                favorite_at: c.number(5),
                hidden: c.number(6) == Some(1),
                kind: c.number(3).filter(|k| (0..3).contains(k)).map(|k| k as u8),
                ..Default::default()
            };
            if mark.is_used() {
                state.groups.push(mark);
            }
        },
    )?;

    let hidden = since(6, "c.hidden");
    let (chosen, unwatched) = (since(8, "c.favorite_at"), since(8, "c.unwatched_at"));
    db.each(
        &format!(
            "SELECT c.source_id, c.ext_key, c.favorite, {chosen}, {hidden}, c.last_watched, {unwatched},
            p.position, {}, c.series_id, c.name, s.season_number, c.episode_num, c.url
            FROM channels c LEFT JOIN movie_positions p ON p.channel_id = c.id
            LEFT JOIN seasons s ON s.id = c.season_id
            WHERE c.ext_key IS NOT NULL AND (c.favorite > 0 OR c.last_watched IS NOT NULL
            OR p.position IS NOT NULL OR {hidden} = 1 OR {chosen} IS NOT NULL OR {unwatched} IS NOT NULL)",
            since(8, "p.updated_at")
        ),
        |c| {
            let key = Key { source: c.number(0).unwrap_or(0) as u32, key: c.string(1) };
            let id = key.key.rsplit(':').next().and_then(|id| id.parse().ok());
            let episode = c.number(9).zip(id).map(|(series, id)| Episode {
                series,
                id,
                name: c.string(10),
                season: c.number(11).unwrap_or(NO_SEASON),
                number: c.number(12),
                file: file_kind(c.text(13)).into(),
            });
            state.marks.push(Mark {
                key,
                favorite: c.number(2).unwrap_or(0),
                favorite_at: c.number(3),
                hidden: c.number(4) == Some(1),
                watched: c.number(5),
                unwatched: c.number(6),
                position: c.number(7),
                position_at: c.number(8),
                episode,
                kind: None,
            });
        },
    )?;
    db.each(
        "SELECT source_id, ext_key, kind, target_source_id, target_ext_key FROM alt_overrides",
        |c| {
            let key = |i| Key {
                source: c.number(i).unwrap_or(0) as u32,
                key: c.string(i + 1),
            };
            let what = match c.number(2) {
                Some(1) => Choice::With(key(3)),
                Some(2) => Choice::Preferred,
                _ => Choice::Alone,
            };
            state.overrides.push(Override { key: key(0), what });
        },
    )?;

    let mut saved: HashMap<String, String> = HashMap::new();
    db.each(
        "SELECT key, value FROM settings WHERE value IS NOT NULL",
        |c| {
            saved.insert(c.string(0), c.string(1));
        },
    )?;
    state.settings = settings(&saved, &groups);
    state.sync = Sync {
        server: saved.get("autoSyncServer").cloned().unwrap_or_default(),
        code: saved.get("autoSyncCode").cloned().unwrap_or_default(),
        last: saved
            .get("autoSyncLast")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
        error: saved
            .get("autoSyncError")
            .filter(|e| !e.is_empty())
            .cloned(),
        unmatched: None,
    };
    jobs(&db, &saved, &mut state)?;
    lists(
        &db,
        folder,
        &state,
        since(6, "c.archive_days"),
        since(6, "c.epg_id"),
    )?;
    // The month of [`forget`] begins now.
    let file = std::fs::File::options().write(true).open(folder.join(FILE));
    let _ = file.and_then(|file| file.set_modified(SystemTime::now()));
    Ok(state)
}

/// The channels, movies and series, so that nothing has to be fetched first.
fn lists(db: &Db, folder: &Path, state: &State, days: &str, guide: &str) -> Result<()> {
    let mut parts: HashMap<(i64, u8), (Builder, HashMap<i64, usize>)> = HashMap::new();
    let mut scratch = String::new();
    db.each(
        &format!(
            "SELECT c.source_id, c.media_type, c.ext_key, c.url, c.name, c.group_id, g.name, c.position,
            {days}, {guide}, h.referrer, h.user_agent, h.http_origin
            FROM channels c LEFT JOIN groups g ON g.id = c.group_id
            LEFT JOIN channel_http_headers h ON h.channel_id = c.id
            WHERE c.series_id IS NULL AND c.ext_key IS NOT NULL ORDER BY c.position, c.id"
        ),
        |c| {
            let (Some(source), Some(kind @ 0..3)) = (c.number(0), c.number(1)) else { return };
            let kind = kind as u8;
            let (url, name) = (c.text(3), c.text(4));
            let (id, link) = match c.text(2).split_once('\t') {
                Some((url, name)) => (playlist_id(url, name), url),
                None => {
                    let id = c.text(2).rsplit(':').next().and_then(|id| id.parse::<i64>().ok());
                    let Some(id) = id else { return };
                    (id as u64, if kind == SERIES { "" } else { file_kind(url) })
                }
            };
            let (builder, known) = parts.entry((source, kind)).or_default();
            let next = known.len();
            let group = c.number(5).map(|g| (*known.entry(g).or_insert(next), c.text(6)));
            let (quality, alike) = match kind {
                LIVE => alike::describe_fast(name, &mut scratch),
                _ => (0, 0),
            };
            let headers = [c.text(10), c.text(11), c.text(12)];
            let headers = if headers == [""; 3] { String::new() } else { headers.join("\t") };
            builder.add(&Row {
                id,
                place: c.number(7).unwrap_or(0).max(0) as u32,
                name,
                group,
                link,
                guide: c.text(9),
                headers: &headers,
                alike,
                quality,
                days: c.number(8).unwrap_or(0).clamp(0, 0x1fff) as u16,
            });
        },
    )?;
    for ((source, kind), (builder, _)) in parts {
        if state.sources.iter().any(|s| s.id as i64 == source) {
            builder.write(&Part::path(folder, source as u32, kind))?;
        }
    }
    Ok(())
}

/// "mkv" for "http://a.example/movie/me/secret/7.mkv?x=1".
fn file_kind(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let name = path.rsplit('/').next().unwrap_or("");
    name.rsplit_once('.').map_or("ts", |(_, kind)| kind)
}

fn settings(saved: &HashMap<String, String>, groups: &HashMap<i64, Key>) -> Settings {
    let text = |name: &str| saved.get(name).map(String::as_str);
    let on = |name: &str, usual: bool| text(name).map_or(usual, |v| v == "true");
    let number = |name: &str| text(name).and_then(|v| v.parse::<i64>().ok());
    let limited =
        |name: &str, usual: u32| number(name).map_or(usual, |n| n.clamp(0, 1 << 20) as u32);
    let page = |name: &str| match name {
        "all" => Some(Page::All),
        "categories" => Some(Page::Categories),
        "favorites" => Some(Page::Favorites),
        "history" => Some(Page::History),
        "downloads" | "localMedia" => Some(Page::Downloads),
        "recordings" => Some(Page::Recordings),
        _ => None,
    };
    let usual = Settings::default();
    let start = match number("defaultView") {
        Some(1) => Page::Categories,
        Some(2) => Page::Favorites,
        Some(3) => Page::History,
        Some(4) => Page::Settings,
        Some(5 | 7) => Page::Downloads,
        Some(6) => Page::Recordings,
        _ => Page::All,
    };
    let bar: Vec<Value> = text("bottomBar")
        .and_then(|b| serde_json::from_str(b).ok())
        .unwrap_or_default();
    let bar = bar
        .iter()
        .filter_map(|p| Some((page(p["page"].as_str()?)?, p["visible"].as_bool()?)));
    let (mpv, decoder) = (text("mpvPath"), text("hwdec"));
    Settings {
        start,
        start_group: number("startGroupId")
            .and_then(|id| groups.get(&id))
            .cloned(),
        bar: bar.collect(),
        sort: match number("defaultSort") {
            Some(0) => Sort::Up,
            Some(1) => Sort::Down,
            _ => Sort::Provider,
        },
        refresh_on_start: on("refreshOnStart", false),
        shows: ["showLivestreams", "showMovies", "showSeries"].map(|name| on(name, true)),
        tv: on("forceTvMode", false),
        square: on("squareCorners", false),
        scale: limited("uiScalePercent", usual.scale),
        shortcuts: on("keyboardShortcuts", true),
        search_delay: limited("searchDelayMs", usual.search_delay),
        guide: on("showProgrammes", true),
        guide_tiles: on("guideTileText", true),
        guide_titles: on("guidePlayerTitles", true),
        full_guide: on("enableFullGuide", true),
        catch_up: on("enableCatchup", true),
        xmltv: on("enableXmltv", false),
        embedded: number("linuxPlayer") == Some(1),
        mpv: mpv
            .filter(|m| !m.is_empty())
            .map_or(usual.mpv, String::from),
        decoder: decoder.map_or(usual.decoder, String::from),
        cache_seconds: limited("cacheSecs", usual.cache_seconds),
        cache_megabytes: limited("demuxerMaxMb", usual.cache_megabytes),
        mpv_options: text("mpvExtraArgs").unwrap_or("").into(),
        reuse_window: on("mpvReuseWindow", true),
        low_latency: !on("useStreamingCaching", true),
        number_keys: on("numberKeySwitching", false),
        find_qualities: on("autoQualityDiscovery", true),
        native_player: on("iosNativePlayer", true),
        prefer_hls: on("iosPreferHls", true),
        background_audio: on("backgroundAudio", true),
        auto_pip: on("autoPip", true),
    }
}

/// Recordings, downloads and the choices about them, which were JSON.
fn jobs(db: &Db, saved: &HashMap<String, String>, state: &mut State) -> Result<()> {
    let json = |name: &str| {
        saved
            .get(name)
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
            .unwrap_or_default()
    };
    let texts = |v: &Value| -> Vec<String> {
        let all = v
            .as_array()
            .map(|a| a.iter().filter_map(|t| Some(t.as_str()?.to_string())));
        all.map(Iterator::collect).unwrap_or_default()
    };
    let (prefs, recordings, downloads) = (
        json("mediaPreferences"),
        json("recordingJobs"),
        json("downloadJobs"),
    );
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let (recordings, downloads, relayed) = (
        list(&recordings),
        list(&downloads),
        list(&prefs["relayChannels"]),
    );

    // They name channels by number.
    let numbers = recordings
        .iter()
        .chain(&downloads)
        .map(|j| &j["channelId"])
        .chain(&relayed);
    let numbers: Vec<String> = numbers
        .filter_map(|n| Some(n.as_i64()?.to_string()))
        .collect();
    let mut keys: HashMap<i64, Key> = HashMap::new();
    let sql = format!(
        "SELECT id, source_id, ext_key FROM channels WHERE ext_key IS NOT NULL AND id IN ({})",
        numbers.join(",")
    );
    db.each(&sql, |c| {
        let key = Key {
            source: c.number(1).unwrap_or(0) as u32,
            key: c.string(2),
        };
        keys.insert(c.number(0).unwrap_or(0), key);
    })?;
    let key_of = |job: &Value| {
        job["channelId"]
            .as_i64()
            .and_then(|id| keys.get(&id))
            .cloned()
    };
    let source_of = |job: &Value| job["sourceId"].as_i64().unwrap_or(0) as u32;
    let text = |v: &Value| v.as_str().map(String::from);
    let whole = |v: &Value| v.as_i64().unwrap_or(0);
    let number = |job: &Value| match job["id"].as_str() {
        Some(id) => hash(&[id.as_bytes()]),
        None => whole(&job["id"]) as u64,
    };

    let media = &mut state.media;
    let usual = Media::default();
    media.recordings = text(&prefs["recordingFolder"]).unwrap_or_default();
    media.movies = text(&prefs["moviesFolder"]).unwrap_or_default();
    media.series = text(&prefs["seriesFolder"]).unwrap_or_default();
    // The usual folders are not a choice.
    let folders = [
        (&mut media.recordings, "DVR"),
        (&mut media.movies, "Movies"),
        (&mut media.series, "Series"),
    ];
    for (own, name) in folders {
        if *own == format!("{}/{name}", crate::media::videos()) {
            own.clear();
        }
    }
    media.at_once = prefs["concurrentDownloads"]
        .as_i64()
        .map_or(usual.at_once, |n| n.clamp(1, 4) as usize);
    media.streams = whole(&prefs["connectionLimit"]).clamp(0, 8) as u32;
    media.before = prefs["paddingBefore"]
        .as_i64()
        .map_or(usual.before, |n| n.clamp(0, 60));
    media.after = prefs["paddingAfter"]
        .as_i64()
        .map_or(usual.after, |n| n.clamp(0, 120));
    media.relay_always = prefs["relayAlways"] == true;
    media.relayed = relayed
        .iter()
        .filter_map(|id| keys.get(&id.as_i64()?).cloned())
        .collect();
    media.hints = texts(&prefs["usedFeatures"]);
    media.hints.extend(
        texts(&prefs["dismissedTips"])
            .iter()
            .map(|tip| match &tip[..] {
                "recording" => "tip recording".to_string(),
                _ => "tip offline".into(),
            }),
    );

    state.recordings = recordings
        .iter()
        .map(|j| Recording {
            id: number(j),
            key: key_of(j).unwrap_or(Key {
                source: source_of(j),
                key: String::new(),
            }),
            channel: text(&j["channelName"]).unwrap_or_default(),
            title: text(&j["title"]).unwrap_or_default(),
            identity: 0,
            start: whole(&j["start"]),
            stop: whole(&j["stop"]),
            state: serde_json::from_value(j["state"].clone()).unwrap_or(Recorded::Failed),
            by_player: j["viaPlayer"] == true,
            file: text(&j["file"]),
            note: text(&j["error"]),
            began: j["actualStart"].as_i64(),
        })
        .collect();
    let wanted = downloads.iter().filter(|j| j["state"] != "canceled");
    state.downloads = wanted
        .map(|j| Download {
            id: number(j),
            key: key_of(j).or((source_of(j) > 0).then(|| Key {
                source: source_of(j),
                key: String::new(),
            })),
            title: text(&j["title"]).unwrap_or_default(),
            identity: 0,
            file: text(&j["conversionTarget"])
                .or(text(&j["file"]))
                .unwrap_or_default(),
            state: match j["state"].as_str() {
                Some("downloading") => Loaded::Loading,
                _ => serde_json::from_value(j["state"].clone()).unwrap_or(Loaded::Failed),
            },
            bytes: whole(&j["bytes"]),
            total: whole(&j["total"]),
            attempts: whole(&j["attempts"]) as u32,
            retry_at: whole(&j["retryAt"]),
            etag: text(&j["etag"]),
            modified: text(&j["lastModified"]),
            note: text(&j["error"]),
            original: text(&j["conversionSource"]),
            throwaway: j["conversionSourceIsPartial"] == true,
            made: None,
        })
        .collect();
    Ok(())
}

/// How the last import went, from a protocol buffer.
fn stats(bytes: &[u8]) -> Option<Stats> {
    let mut stats = Stats::default();
    for (field, number, bytes) in fields(bytes) {
        match field {
            3 => {
                let (mut kind, mut found) = (9, KindStats::default());
                for (field, number, bytes) in fields(bytes) {
                    let small = number as u32;
                    match field {
                        1 => kind = number as usize,
                        2 => found.enabled = number == 1,
                        4 => found.error = Some(String::from_utf8_lossy(bytes).into()),
                        5 => found.fetched = small,
                        6 => found.imported = small,
                        7 => found.excluded = small,
                        8 => found.categories = small,
                        9 => found.categories_excluded = small,
                        _ => {}
                    }
                }
                // Those that are zero are left out, the kind too.
                *stats.kinds.get_mut(if kind == 9 { 0 } else { kind })? = found;
            }
            4 => stats.milliseconds = number as u32,
            5 => stats.finished = number as i64,
            7 => stats.error = Some(String::from_utf8_lossy(bytes).into()),
            _ => {}
        }
    }
    (stats.finished > 0).then_some(stats)
}

/// Fields with their numbers; each has a number or bytes.
fn fields(mut all: &[u8]) -> Vec<(u64, u64, &[u8])> {
    fn number(all: &mut &[u8]) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (first, rest) = all.split_first()?;
            *all = rest;
            value |= ((first & 0x7f) as u64) << shift;
            if first & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
    let mut found = vec![];
    while let Some(head) = number(&mut all) {
        let Some(value) = number(&mut all) else { break };
        let bytes = match head & 7 {
            0 => &[][..],
            2 if value as usize <= all.len() => {
                let (own, rest) = all.split_at(value as usize);
                all = rest;
                own
            }
            _ => break,
        };
        found.push((head >> 3, value, bytes));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_how_an_import_went() {
        // finished_at 5, duration_ms 300, a kind with fetched 9 and an error.
        let bytes = [
            0x1a, 7, 0x08, 1, 0x28, 9, 0x22, 1, b'x', 0x20, 0xac, 2, 0x28, 5,
        ];
        let stats = stats(&bytes).unwrap();
        assert_eq!((stats.finished, stats.milliseconds), (5, 300));
        assert_eq!(
            (stats.kinds[1].fetched, stats.kinds[1].error.as_deref()),
            (9, Some("x"))
        );
        assert!(super::stats(&[0x1a, 200, 1]).is_none());
    }

    #[test]
    fn kinds_of_files() {
        assert_eq!(
            file_kind("http://a.example/movie/me/secret/7.mkv?x=1.a"),
            "mkv"
        );
        assert_eq!(file_kind("http://a.example/live/me/secret/7"), "ts");
    }
}
