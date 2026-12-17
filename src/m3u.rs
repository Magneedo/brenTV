use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, Write};

use anyhow::{Context, Result, bail};
use types::Source;

use crate::generated_proto::RefreshStats;
use crate::utils;
use crate::{
    media_type, sql,
    types::{self, ChannelHttpHeaders},
    utils::get_user_agent_from_source,
};

struct M3uEntry {
    name: Box<str>,
    group: Option<Box<str>>,
    image: Option<Box<str>>,
    url: Box<str>,
    epg_id: Option<Box<str>>,
    headers: Option<ChannelHttpHeaders>,
    position: usize,
}

pub fn read_m3u8(mut source: Source, _wipe: bool) -> Result<RefreshStats> {
    source.id = Some(sql::do_tx(|tx| {
        sql::create_or_find_source_by_name(tx, &source)
    })?);
    let result = source
        .url
        .as_ref()
        .context("no file path found")
        .and_then(|path| File::open(path).context("Failed to open m3u8 file"))
        .and_then(|file| import_file(&source, file));
    match result {
        Ok(stats) => Ok(stats),
        Err(e) => Ok(sql::failed_stats(&source, &e)),
    }
}

fn import_file(source: &Source, file: File) -> Result<RefreshStats> {
    let source_id = source.id.context("no source id")?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let rules = sql::CategoryRules::load(source_id)?;
    // Entries per media type bucket (live, movies, series episodes).
    // Deduplicate per type during parsing so `seen` is freed before `RefreshState` loads DB keys.
    let mut entries: [Vec<M3uEntry>; 3] = Default::default();
    let mut seen: [HashSet<String>; 3] = Default::default();
    let mut failures: [Option<String>; 3] = Default::default();
    let mut info: Option<String> = None;
    let mut headers: Option<ChannelHttpHeaders> = None;
    let mut position = 0;
    let mut playlist = false;
    let mut line_buf = String::with_capacity(256);
    let mut key_buf = String::with_capacity(128);
    // Some providers omit EXTM3U. Malformed entries preserve the affected
    // media type instead of silently deleting its previous channels.
    loop {
        line_buf.clear();
        let n = reader
            .read_line(&mut line_buf)
            .context("Failed to read playlist")?;
        if n == 0 {
            break;
        }
        let line = line_buf.trim();
        if line
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("#EXTM3U"))
        {
            playlist = true;
            if source.epg_url.is_none()
                && let Some(url) = extract_epg_url(line)
            {
                sql::get_conn()?.execute(
                    "UPDATE sources SET epg_url=? WHERE id=? AND epg_url IS NULL",
                    rusqlite::params![url, source_id],
                )?;
            }
        }
        if line
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("#EXTINF"))
        {
            playlist = true;
            if info.is_some() {
                bail!("Playlist entry has no URL");
            }
            info = Some(line.to_owned());
            headers = None;
        } else if line
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("#EXTVLCOPT"))
        {
            set_http_headers(
                line,
                headers.get_or_insert_with(ChannelHttpHeaders::default),
            );
        } else if !line.is_empty()
            && !line.starts_with('#')
            && let Some(first) = info.take()
        {
            let mt = media_bucket(line);
            if source.imports(mt) {
                match parse_entry(&first, line, headers.take(), position) {
                    Ok(entry) => {
                        key_buf.clear();
                        key_buf.push_str(&entry.url);
                        key_buf.push('\t');
                        key_buf.push_str(&entry.name);
                        if !seen[mt as usize].contains(key_buf.as_str()) {
                            seen[mt as usize].insert(key_buf.clone());
                            entries[mt as usize].push(entry);
                        }
                    }
                    Err(e) => failures[mt as usize] = Some(crate::redact::error(&e, &[])),
                }
            }
            position += 1;
        }
    }
    drop(seen);
    if !playlist {
        bail!("Not an M3U playlist");
    }
    if info.is_some() {
        bail!("Playlist entry has no URL");
    }
    let mut conn = sql::get_conn()?;
    let tx = conn.transaction()?;
    let mut state = sql::RefreshState::begin(&tx, source_id)?;
    let mut stats = RefreshStats {
        source_id,
        ..Default::default()
    };
    for (mt, entries) in entries.into_iter().enumerate() {
        let mt = mt as u8;
        let mut count = crate::generated_proto::MediaTypeStats {
            media_type: mt as u32,
            enabled: source.imports(mt),
            ..Default::default()
        };
        if source.imports(mt)
            && entries.is_empty()
            && failures[mt as usize].is_none()
            && state.has_media_rows(mt)
        {
            failures[mt as usize] = Some("Provider returned an empty list".into());
        }
        if let Some(error) = failures[mt as usize].take() {
            count.failed = true;
            count.error = Some(error);
        } else {
            let mut groups: HashMap<String, i64> = HashMap::new();
            let mut categories: HashMap<String, u32> = HashMap::new();
            for entry in entries {
                count.fetched += 1;
                if let Some(group) = entry.group.as_deref() {
                    if let Some(c) = categories.get_mut(group) {
                        *c += 1;
                    } else {
                        categories.insert(group.to_owned(), 1);
                    }
                }
                if !rules.allows(mt, entry.group.as_deref()) {
                    count.excluded += 1;
                    continue;
                }
                key_buf.clear();
                key_buf.push_str(&entry.url);
                key_buf.push('\t');
                key_buf.push_str(&entry.name);
                let group_id = sql::get_or_insert_group_cached(
                    &mut groups,
                    entry.group.as_deref(),
                    entry.image.as_deref(),
                    &tx,
                    source_id,
                    mt,
                )?;
                let input = sql::ChannelInput {
                    name: &entry.name,
                    group_id,
                    image: entry.image.as_deref(),
                    url: Some(&entry.url),
                    source_id,
                    media_type: mt,
                    stream_id: None,
                    tv_archive: None,
                    archive_days: None,
                    epg_id: entry.epg_id.as_deref(),
                };
                let id = state.upsert(&tx, &input, &key_buf, entry.position)?;
                state.sync_channel_headers(&tx, id, entry.headers)?;
                count.imported += 1;
            }
            count.categories = categories.len() as u32;
            count.categories_excluded = categories
                .keys()
                .filter(|name| !rules.allows(mt, Some(name)))
                .count() as u32;
            if count.enabled {
                sql::sync_categories(
                    &tx,
                    source_id,
                    mt,
                    &categories
                        .into_iter()
                        .map(|(name, count)| (name, None, Some(count)))
                        .collect::<Vec<_>>(),
                    false,
                )?;
            }
            state.finish_type(&tx, mt)?;
        }
        stats.types.push(count);
    }
    if stats.types.iter().any(|t| t.enabled)
        && stats.types.iter().filter(|t| t.enabled).all(|t| t.failed)
    {
        tx.rollback()?;
        stats.error = Some("All enabled media types failed".into());
    } else {
        state.finish_refresh(&tx)?;
        tx.commit()?;
        stats.success = true;
    }
    Ok(stats)
}

pub async fn get_m3u8_from_link(mut source: Source, _wipe: bool) -> Result<RefreshStats> {
    source.id = Some(sql::do_tx(|tx| {
        sql::create_or_find_source_by_name(tx, &source)
    })?);
    let result: Result<RefreshStats> = async {
        let client = crate::utils::provider_client(10)
            .user_agent(get_user_agent_from_source(&source)?)
            .connect_timeout(std::time::Duration::from_secs(10))
            .read_timeout(std::time::Duration::from_secs(30))
            .build()?;
        let mut response = client
            .get(source.url.as_deref().context("Invalid source")?)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(crate::utils::provider_error)?;
        // The playlist can contain credentials. Keep one anonymous file per refresh.
        let dir = utils::TEMP_PATH.get().context("no temp path")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::tempfile_in(dir)?;
        let mut size = 0;
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            size += chunk.len();
            if size > utils::MAX_CATALOG_BYTES {
                bail!("Playlist is too large");
            }
            file.write_all(&chunk)?;
        }
        file.rewind()?;
        import_file(&source, file)
    }
    .await;
    Ok(result.unwrap_or_else(|e| sql::failed_stats(&source, &e)))
}

#[inline]
fn find_quoted_attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[inline]
fn non_empty_trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn extract_epg_url(line: &str) -> Option<&str> {
    let candidates = [
        line.find("x-tvg-url=\"").map(|i| (i, i + 11)),
        line.find("url-tvg=\"").map(|i| (i, i + 9)),
    ];
    let (_, start) = candidates.into_iter().flatten().min_by_key(|&(i, _)| i)?;
    let rest = &line[start..];
    let end = rest.find('"')?;
    let val = &rest[..end];
    (!val.is_empty()).then_some(val)
}

#[inline]
fn comma_name(line: &str) -> Option<&str> {
    let idx = line.find(',')?;
    let rest = &line[idx + 1..];
    let end = rest.find(['\n', '\r', '\t']).unwrap_or(rest.len());
    Some(&rest[..end])
}

fn set_http_headers(line: &str, headers: &mut ChannelHttpHeaders) -> bool {
    if let Some(pos) = line.find("http-origin=") {
        let val = &line[pos + 12..];
        if !val.trim().is_empty() {
            headers.http_origin = Some(val.to_owned());
            return true;
        }
    }
    if let Some(pos) = line.find("http-referrer=") {
        let val = &line[pos + 14..];
        if !val.trim().is_empty() {
            headers.referrer = Some(val.to_owned());
            return true;
        }
    }
    if let Some(pos) = line.find("http-user-agent=") {
        let val = &line[pos + 16..];
        if !val.trim().is_empty() {
            headers.user_agent = Some(val.to_owned());
            return true;
        }
    }
    false
}

fn parse_entry(
    first: &str,
    second: &str,
    headers: Option<ChannelHttpHeaders>,
    position: usize,
) -> Result<M3uEntry> {
    let url = second.trim();
    if url.is_empty() {
        bail!("second line is empty");
    }
    let raw_id = find_quoted_attr(first, "tvg-id=\"");
    let name = non_empty_trimmed(find_quoted_attr(first, "tvg-name=\""))
        .or_else(|| non_empty_trimmed(comma_name(first)))
        .or_else(|| non_empty_trimmed(raw_id))
        .context("Couldn't find name from Name or ID")?;
    let group = non_empty_trimmed(find_quoted_attr(first, "group-title=\"")).map(Box::from);
    let image = non_empty_trimmed(find_quoted_attr(first, "tvg-logo=\"")).map(Box::from);
    let epg_id = raw_id.filter(|s| !s.is_empty()).map(Box::from);
    Ok(M3uEntry {
        name: Box::from(name),
        group,
        image,
        url: Box::from(url),
        epg_id,
        headers,
        position,
    })
}

/// Which media type toggle an entry falls under: series (an Xtream-style
/// `/series/` path), movie (`/movie/` path or a video file) or live.
fn media_bucket(url: &str) -> u8 {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let mut is_movie = false;
    for part in path.split('/') {
        if part.eq_ignore_ascii_case("series") {
            return media_type::SERIE;
        }
        if part.eq_ignore_ascii_case("movie") {
            is_movie = true;
        }
    }
    if is_movie
        || [".mp4", ".mkv", ".avi", ".m4v", ".mov", ".webm"]
            .iter()
            .any(|ext| {
                path.get(path.len().saturating_sub(ext.len())..)
                    .is_some_and(|s| s.eq_ignore_ascii_case(ext))
            })
    {
        media_type::MOVIE
    } else {
        media_type::LIVESTREAM
    }
}

#[cfg(test)]
mod test_m3u {
    use super::*;
    use crate::types::Channel;

    fn get_channel_from_lines(first: String, second: String, source_id: i64) -> Result<Channel> {
        let entry = parse_entry(&first, &second, None, 0)?;
        let mt = media_bucket(&entry.url);
        Ok(Channel {
            id: None,
            name: String::from(entry.name),
            group: entry.group.map(String::from),
            image: entry.image.map(String::from),
            url: Some(String::from(entry.url)),
            media_type: mt,
            source_id: Some(source_id),
            series_id: None,
            group_id: None,
            hidden: false,
            archive_days: None,
            epg_id: entry.epg_id.map(String::from),
            favorite: false,
            stream_id: None,
            tv_archive: None,
            season_id: None,
            episode_num: None,
            quality: 0,
            alt_key: None,
        })
    }

    #[test]
    fn test_get_channel_from_lines() {
        get_channel_from_lines(r#"#EXTINF:-1 tvg-id="Amazing Channel" tvg-name="Amazing Channel" tvg-logo="http://myurl.local/logos/amazing/amazing-1.png" group-title="The Best Channels"#.to_string()
       , r#"http://myurl.local/1234/1234/1234"#.to_string(), 0).unwrap();
        get_channel_from_lines(r#"#EXTINF:-1 tvg-id="Amazing Channel" tvg-name="" tvg-logo="http://myurl.local/logos/amazing/amazing-1.png" group-title="The Best Channels"#.to_string()
       , r#"http://myurl.local/1234/1234/1234"#.to_string(), 0).unwrap();
        assert!(get_channel_from_lines(r#"#EXTINF:-1 tvg-id="" tvg-name="" tvg-logo="http://myurl.local/logos/amazing/amazing-1.png" group-title="The Best Channels"#.to_string()
       , r#"http://myurl.local/1234/1234/1234"#.to_string(), 0).is_err());
        assert!(get_channel_from_lines(r#"#EXTINF:-1 tvg-id=" " tvg-name="" tvg-logo="http://myurl.local/logos/amazing/amazing-1.png" group-title="The Best Channels"#.to_string()
       , r#"http://myurl.local/1234/1234/1234"#.to_string(), 0).is_err());
        assert!(get_channel_from_lines(r#"#EXTINF:-1 tvg-id="Id Of Channel" tvg-name="Name Of Channel" tvg-logo="http://myurl.local/amazing/stuff.png" group-title="|EU| FRANCE HEVC",Alt Name Of Channel"#.to_string(), "http://myurl.local/1111/1111.ts".to_string(), 0).unwrap().name == "Name Of Channel");
        assert!(get_channel_from_lines(r#"#EXTINF:-1 tvg-id="Id Of Channel" tvg-name="" tvg-logo="http://myurl.local/amazing/stuff.png" group-title="|EU| FRANCE HEVC",Alt Name Of Channel"#.to_string(), "http://myurl.local/1111/1111.ts".to_string(), 0).unwrap().name == "Alt Name Of Channel");
    }
}
