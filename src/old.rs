//! Takes over the library of brenTV 1.0 and older, an SQLite database, when
//! there is no other yet. The database stays as it is, for good: nothing here
//! writes to it or removes it.

use std::collections::HashMap;
use std::ffi::c_int;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};
use serde_json::Value;

use crate::alike;
use crate::catalog::{Builder, Part, Row, plain, playlist_id};
use crate::kind::{LIVE, SERIES};
use crate::sqlite::{Cells, Db, Mode};
use crate::state::*;
use crate::store::Show;
use crate::util::hash;

pub const FILE: &str = "db_rust.sqlite";

/// What makes a database whole: itself, and its log or what a change that was
/// not finished has written over.
const WHOLE: [&str; 3] = ["", "-wal", "-journal"];

/// A copy of the database: SQLite makes and changes files beside one that it
/// only reads.
struct Old {
    db: Db,
    _copy: Copy,
}

impl Old {
    fn open(path: &Path) -> Result<Old> {
        let copy = Copy(path.with_extension("copy"));
        // 1.0 may still run, and only what it didn't write to meanwhile is
        // whole.
        for _ in 0..20 {
            copy.remove();
            let before = written(path);
            let copied = WHOLE.into_iter().try_for_each(|end| {
                let (from, to) = (with(path, end), with(&copy.0, end));
                if from.exists() {
                    std::fs::copy(from, &to)?;
                    std::fs::set_permissions(to, Permissions::from_mode(0o600))?;
                }
                anyhow::Ok(())
            });
            if written(path) == before {
                copied?;
                let db = Db::open(&copy.0, Mode::Write)?;
                return Ok(Old { db, _copy: copy });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("brenTV 1.0 is still writing to it")
    }
}

fn with(path: &Path, end: &str) -> PathBuf {
    format!("{}{end}", path.display()).into()
}

/// How long the files of the database are, and when they were written to.
fn written(path: &Path) -> [Option<(u64, SystemTime)>; 3] {
    WHOLE.map(|end| {
        let about = std::fs::metadata(with(path, end)).ok()?;
        Some((about.len(), about.modified().ok()?))
    })
}

struct Copy(PathBuf);

impl Copy {
    fn remove(&self) {
        for end in WHOLE.into_iter().chain(["-shm"]) {
            let _ = std::fs::remove_file(with(&self.0, end));
        }
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        self.remove();
    }
}

/// The key of a channel, series or video as it is now: names have no control
/// characters any more.
fn key(source: Option<i64>, key: &str) -> Key {
    let key = match key.split_once('\t') {
        Some((url, name)) => format!("{url}\t{}", plain(name)),
        None => key.into(),
    };
    Key {
        source: source.unwrap_or(0) as u32,
        key,
    }
}

/// An episode from its key, name, season, number and address, which are the
/// columns after the number of its series.
fn episode(c: &Cells, i: c_int) -> Option<Episode> {
    Some(Episode {
        series: c.number(i)?,
        id: c.text(i + 1).rsplit(':').next()?.parse().ok()?,
        name: c.string(i + 2),
        season: c.number(i + 3).unwrap_or(NO_SEASON),
        number: c.number(i + 4),
        file: file_kind(c.text(i + 5)).into(),
    })
}

/// Reads everything, and writes the lists to where [`Part`] looks for them.
/// Returns the known episodes as well.
pub fn read(folder: &Path) -> Result<(State, Vec<Show>)> {
    let old = Old::open(&folder.join(FILE))?;
    let db = &old.db;
    let version = db.number("PRAGMA user_version")?;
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
            p.position, {}, c.series_id, c.ext_key, c.name, s.season_number, c.episode_num, c.url
            FROM channels c LEFT JOIN movie_positions p ON p.channel_id = c.id
            LEFT JOIN seasons s ON s.id = c.season_id
            WHERE c.ext_key IS NOT NULL AND (c.favorite > 0 OR c.last_watched IS NOT NULL
            OR p.position IS NOT NULL OR {hidden} = 1 OR {chosen} IS NOT NULL OR {unwatched} IS NOT NULL)",
            since(8, "p.updated_at")
        ),
        |c| {
            state.marks.push(Mark {
                key: key(c.number(0), c.text(1)),
                favorite: c.number(2).unwrap_or(0),
                favorite_at: c.number(3),
                hidden: c.number(4) == Some(1),
                watched: c.number(5),
                unwatched: c.number(6),
                position: c.number(7),
                position_at: c.number(8),
                episode: episode(&c, 9),
                kind: None,
            });
        },
    )?;
    db.each(
        "SELECT source_id, ext_key, kind, target_source_id, target_ext_key FROM alt_overrides",
        |c| {
            let key = |i| key(c.number(i), c.text(i + 1));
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
    jobs(db, &saved, &mut state)?;
    lists(
        db,
        folder,
        &state,
        since(6, "c.archive_days"),
        since(6, "c.epg_id"),
    )?;
    let shows = shows(db)?;
    Ok((state, shows))
}

/// The episodes of the series that were opened once.
fn shows(db: &Db) -> Result<Vec<Show>> {
    let mut all: Vec<Show> = vec![];
    db.each(
        "SELECT c.source_id, c.series_id, c.ext_key, c.name, s.season_number, c.episode_num, c.url
        FROM channels c LEFT JOIN seasons s ON s.id = c.season_id
        WHERE c.series_id IS NOT NULL AND c.ext_key IS NOT NULL
        ORDER BY c.source_id, c.series_id, s.season_number, c.episode_num, c.id",
        |c| {
            let (Some(source), Some(e)) = (c.number(0), episode(&c, 1)) else {
                return;
            };
            let source = source as u32;
            match all.last_mut() {
                Some(show) if (show.source, show.series) == (source, e.series) => {
                    show.episodes.push(e);
                }
                _ => all.push(Show {
                    source,
                    series: e.series,
                    name: String::new(),
                    fetched: 0,
                    episodes: vec![e],
                }),
            }
        },
    )?;
    Ok(all)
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
            builder.write(&Part::path(folder, source as u32, kind), 0)?;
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
        keys.insert(c.number(0).unwrap_or(0), key(c.number(1), c.text(2)));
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
            furthest: 0,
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

    /// The library of 1.0 in a new folder, and still open.
    fn old(name: &str) -> (PathBuf, Db) {
        let folder = std::env::temp_dir().join(format!("brentv-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let old = include_bytes!("../tests/1.0.0.sqlite.gz");
        let old = crate::gzip::unpack(old, 1 << 20).unwrap();
        std::fs::write(folder.join(FILE), old).unwrap();
        let db = Db::open(&folder.join(FILE), Mode::Write).unwrap();
        (folder, db)
    }

    /// The three files of an open database, with what is in them.
    fn files(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let all = std::fs::read_dir(folder).unwrap().map(|f| f.unwrap());
        let own = all.filter(|f| f.file_name().to_string_lossy().starts_with("db_rust"));
        let own = own.map(|f| (f.path(), std::fs::read(f.path()).unwrap()));
        let mut own: Vec<_> = own.collect();
        own.sort();
        own
    }

    /// Without a log SQLite changes the database itself, and keeps beside it
    /// what was there before. Only that tells that a change was not finished.
    #[test]
    fn what_was_not_finished_is_not_taken() {
        let (folder, db) = old("unfinished");
        let path = folder.join(FILE);
        // What is kept counts from the first moment if nothing waits for the
        // disk. The power fails when all is written and it is still there.
        db.run(
            "PRAGMA journal_mode = DELETE; PRAGMA synchronous = OFF; BEGIN;
            UPDATE channels SET name = 'Unfinished'",
        )
        .unwrap();
        let kept = std::fs::read(with(&path, "-journal")).unwrap();
        db.run("COMMIT").unwrap();
        drop(db);
        std::fs::write(with(&path, "-journal"), kept).unwrap();
        let before = files(&folder);
        assert_eq!(before.len(), 2);
        let unfinished = |bytes: &[u8]| bytes.windows(10).any(|w| w == b"Unfinished");
        assert!(unfinished(&before[0].1));
        std::fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        let store = crate::store::Store::open(&folder);
        assert_eq!(store.broken, None);
        assert!(files(&folder) == before);
        for file in std::fs::read_dir(&folder).unwrap() {
            let path = file.unwrap().path();
            let own = path.to_string_lossy().contains("db_rust") || path.is_dir();
            assert!(
                own || !unfinished(&std::fs::read(&path).unwrap()),
                "{path:?}"
            );
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// A name with a line break has a new key, and a video that only waits to
    /// be downloaded is found by it, though nothing marks it. 1.0 still has the
    /// database open, with this in its log, and all three files stay as they
    /// are.
    #[test]
    fn what_only_a_download_names_is_kept() {
        let (folder, db) = old("old");
        db.run("PRAGMA journal_mode = WAL").unwrap();
        db.run(
            r#"UPDATE settings SET value = '[
            {"id":"d1","channelId":50,"sourceId":1,"title":"Part 3","file":"/tmp/3.mkv","state":"paused"},
            {"id":"d2","channelId":39,"sourceId":2,"title":"Own Film","file":"/tmp/o.mkv","state":"queued"}
            ]' WHERE key = 'downloadJobs';
            UPDATE channels SET name = 'Own' || char(10) || 'Film',
            ext_key = 'http://a.example/film.mkv' || char(9) || 'Own' || char(10) || 'Film' WHERE id = 39"#,
        )
        .unwrap();
        let before = files(&folder);
        assert_eq!(before.len(), 3);
        let store = crate::store::Store::open(&folder);
        assert_eq!(store.broken, None);
        assert!(files(&folder) == before);
        drop(db);
        let names = ["Series - S02E03 - Part 3", "Own Film"];
        assert_eq!(store.state.downloads.len(), names.len());
        for (download, name) in store.state.downloads.iter().zip(names) {
            let item = store.find(download.key.as_ref().unwrap()).expect(name);
            assert_eq!(item.name, name);
            assert!(item.url.starts_with("http"), "{}", item.url);
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
