use crate::generated_proto::{CategoryList, RefreshStats};
use crate::media_type;
use crate::sql;
use crate::sql::insert_season;
use crate::types::Channel;
use crate::types::Season;
use crate::types::Source;
use crate::utils::get_user_agent_from_source;
use anyhow::anyhow;
use anyhow::{Context, Result};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Client;
use reqwest::Url;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Deserializer, Serialize, de};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::LazyLock;
use std::time::Duration;

const GET_LIVE_STREAMS: &str = "get_live_streams";
const GET_VODS: &str = "get_vod_streams";
const GET_SERIES: &str = "get_series";
const GET_SERIES_INFO: &str = "get_series_info";
const GET_SERIES_CATEGORIES: &str = "get_series_categories";
const GET_LIVE_STREAM_CATEGORIES: &str = "get_live_categories";
const GET_VOD_CATEGORIES: &str = "get_vod_categories";
const LIVE_STREAM_EXTENSION: &str = "ts";
const NO_SEASON_NUMBER: i64 = -9999;
// Reuse HTTP connections across requests and bound stalled provider refreshes.
static CLIENT: LazyLock<Client> = LazyLock::new(|| {
    crate::utils::provider_client(10)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()
        .expect("HTTP client")
});

/// Flexible JSON scalar accepting an integer or string (ignoring null/other
/// types just like `get_serde_json_string`/`get_serde_json_i64` did with `Value`),
/// avoiding `serde_json::Value` heap allocations for 160k+ catalog entries.
#[derive(Clone, Debug, Default)]
enum FlexId {
    #[default]
    None,
    Int(i64),
    Str(Box<str>),
}

impl FlexId {
    fn as_i64(&self) -> Option<i64> {
        match self {
            FlexId::Int(n) => Some(*n),
            FlexId::Str(s) => s.trim().parse::<i64>().ok(),
            FlexId::None => None,
        }
    }

    fn write_trimmed_to(&self, out: &mut String) -> bool {
        match self {
            FlexId::Int(n) => {
                let _ = write!(out, "{n}");
                true
            }
            FlexId::Str(s) => {
                out.push_str(s.trim());
                true
            }
            FlexId::None => false,
        }
    }

    fn to_trimmed_string(&self) -> Option<String> {
        match self {
            FlexId::Int(n) => Some(n.to_string()),
            FlexId::Str(s) => Some(s.trim().to_owned()),
            FlexId::None => None,
        }
    }
}

#[derive(Hash, PartialEq, Eq)]
enum SeenKey {
    Int(i64),
    Str(String),
}

impl SeenKey {
    fn from_flex(id: &FlexId) -> Option<Self> {
        match id {
            FlexId::Int(n) => Some(SeenKey::Int(*n)),
            FlexId::Str(s) => {
                let t = s.trim();
                if let Ok(n) = t.parse::<i64>()
                    && n.to_string() == t
                {
                    Some(SeenKey::Int(n))
                } else {
                    Some(SeenKey::Str(t.to_owned()))
                }
            }
            FlexId::None => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
enum Ext {
    #[default]
    None,
    Mp4,
    Mkv,
    Ts,
    Other(Box<str>),
}

impl Ext {
    fn as_str(&self) -> &str {
        match self {
            Ext::None | Ext::Ts => LIVE_STREAM_EXTENSION,
            Ext::Mp4 => "mp4",
            Ext::Mkv => "mkv",
            Ext::Other(s) => s,
        }
    }
}

impl<'de> Deserialize<'de> for Ext {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let opt = Option::<String>::deserialize(deserializer)?;
        Ok(match opt.as_deref() {
            None => Ext::None,
            Some("mp4") => Ext::Mp4,
            Some("mkv") => Ext::Mkv,
            Some("ts") => Ext::Ts,
            Some(other) => Ext::Other(other.into()),
        })
    }
}

impl<'de> Deserialize<'de> for FlexId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct FlexVisitor;
        impl<'de> de::Visitor<'de> for FlexVisitor {
            type Value = FlexId;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string, integer, or ignored JSON value")
            }
            fn visit_i64<E>(self, v: i64) -> std::result::Result<FlexId, E> {
                Ok(FlexId::Int(v))
            }
            fn visit_u64<E>(self, v: u64) -> std::result::Result<FlexId, E> {
                Ok(i64::try_from(v).map(FlexId::Int).unwrap_or(FlexId::None))
            }
            fn visit_str<E>(self, v: &str) -> std::result::Result<FlexId, E> {
                Ok(FlexId::Str(v.into()))
            }
            fn visit_string<E>(self, v: String) -> std::result::Result<FlexId, E> {
                Ok(FlexId::Str(v.into_boxed_str()))
            }
            fn visit_bool<E>(self, _: bool) -> std::result::Result<FlexId, E> {
                Ok(FlexId::None)
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<FlexId, E> {
                Ok(FlexId::None)
            }
            fn visit_none<E>(self) -> std::result::Result<FlexId, E> {
                Ok(FlexId::None)
            }
            fn visit_unit<E>(self) -> std::result::Result<FlexId, E> {
                Ok(FlexId::None)
            }
            fn visit_seq<A: de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<FlexId, A::Error> {
                while seq.next_element::<de::IgnoredAny>()?.is_some() {}
                Ok(FlexId::None)
            }
            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<FlexId, A::Error> {
                while map
                    .next_entry::<de::IgnoredAny, de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(FlexId::None)
            }
        }
        deserializer.deserialize_any(FlexVisitor)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FlexI64(Option<i64>);

impl<'de> Deserialize<'de> for FlexI64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct FlexI64Visitor;
        impl<'de> de::Visitor<'de> for FlexI64Visitor {
            type Value = FlexI64;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an integer, numeric string, or ignored JSON value")
            }
            fn visit_i64<E>(self, v: i64) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(Some(v)))
            }
            fn visit_u64<E>(self, v: u64) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(i64::try_from(v).ok()))
            }
            fn visit_str<E>(self, v: &str) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(v.trim().parse::<i64>().ok()))
            }
            fn visit_bool<E>(self, _: bool) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(None))
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(None))
            }
            fn visit_none<E>(self) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(None))
            }
            fn visit_unit<E>(self) -> std::result::Result<FlexI64, E> {
                Ok(FlexI64(None))
            }
            fn visit_seq<A: de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<FlexI64, A::Error> {
                while seq.next_element::<de::IgnoredAny>()?.is_some() {}
                Ok(FlexI64(None))
            }
            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<FlexI64, A::Error> {
                while map
                    .next_entry::<de::IgnoredAny, de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(FlexI64(None))
            }
        }
        deserializer.deserialize_any(FlexI64Visitor)
    }
}

#[derive(Deserialize, Clone, Debug)]
struct XtreamStream {
    #[serde(default)]
    stream_id: FlexId,
    name: Option<Box<str>>,
    #[serde(default)]
    category_id: FlexId,
    stream_icon: Option<Box<str>>,
    #[serde(default)]
    series_id: FlexId,
    cover: Option<Box<str>>,
    #[serde(default)]
    container_extension: Ext,
    #[serde(default)]
    tv_archive: FlexI64,
    #[serde(default)]
    tv_archive_duration: FlexI64,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
struct XtreamSeries {
    seasons: Vec<XtreamSeason>,
    episodes: HashMap<String, Vec<XtreamEpisode>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct XtreamSeason {
    #[serde(default)]
    season_number: serde_json::Value,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    cover: Option<String>,
    #[serde(default)]
    cover_tmdb: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct XtreamEpisode {
    #[serde(default)]
    id: serde_json::Value,
    #[serde(default)]
    title: serde_json::Value,
    #[serde(default)]
    container_extension: serde_json::Value,
    #[serde(default)]
    episode_num: serde_json::Value,
    #[serde(default)]
    season: serde_json::Value,
    #[serde(default)]
    info: serde_json::Value,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
struct XtreamEpisodeInfo {
    movie_image: Option<String>,
}
#[derive(Deserialize, Clone, Debug)]
struct XtreamCategory {
    #[serde(default)]
    category_id: FlexId,
    category_name: String,
}

fn build_xtream_url(source: &mut Source) -> Result<Url> {
    let mut url = Url::parse(source.url.as_ref().context("Missing URL")?)?;
    source.url_origin = Some(url.origin().ascii_serialization());
    url.query_pairs_mut()
        .append_pair(
            "username",
            source.username.as_ref().context("Missing username")?,
        )
        .append_pair(
            "password",
            source.password.as_ref().context("Missing password")?,
        );
    Ok(url)
}

pub async fn get_xtream(mut source: Source, _wipe: bool) -> Result<RefreshStats> {
    source.id = Some(sql::do_tx(|tx| {
        sql::create_or_find_source_by_name(tx, &source)
    })?);
    let url = match build_xtream_url(&mut source) {
        Ok(url) => url,
        Err(e) => return Ok(sql::failed_stats(&source, &e)),
    };
    let user_agent = get_user_agent_from_source(&source)?;
    let source_id = source.id.context("no source id")?;
    let rules = sql::CategoryRules::load(source_id)?;
    // Fetch one large media list at a time to bound JSON buffer peaks;
    // disabled types issue no requests. Category requests remain bounded.
    let mut results = Vec::with_capacity(3);
    for mt in 0..3 {
        results.push(if source.imports(mt) {
            Some(fetch_type(url.clone(), &user_agent, mt, &rules).await)
        } else {
            None
        });
    }
    let mut stats = RefreshStats {
        source_id,
        ..Default::default()
    };
    let secrets: Vec<&str> = [&source.username, &source.password]
        .into_iter()
        .filter_map(|s| s.as_deref())
        .collect();
    let mut conn = sql::get_conn()?;
    let tx = conn.transaction()?;
    let mut state = sql::RefreshState::begin(&tx, source_id)?;
    let mut key_buf = String::with_capacity(32);
    let mut url_buf = String::with_capacity(128);
    let mut cat_id_buf = String::with_capacity(16);
    for (mt, result) in results.into_iter().enumerate() {
        let mt = mt as u8;
        let mut count = crate::generated_proto::MediaTypeStats {
            media_type: mt as u32,
            enabled: source.imports(mt),
            ..Default::default()
        };
        match result {
            None => {
                state.finish_type(&tx, mt)?;
            }
            Some(Err(e)) => {
                count.failed = true;
                count.error = Some(crate::redact::error(&e, &secrets));
            }
            Some(Ok((cats, streams))) => {
                count.categories = cats.len() as u32;
                count.categories_excluded = cats
                    .iter()
                    .filter(|c| !rules.allows(mt, Some(c.category_name.trim())))
                    .count() as u32;
                let names: HashMap<String, String> = cats
                    .iter()
                    .filter_map(|c| {
                        c.category_id
                            .to_trimmed_string()
                            .map(|id| (id, c.category_name.trim().to_owned()))
                    })
                    .collect();
                let mut category_counts: HashMap<&str, u32> = HashMap::new();
                let stream_count = streams.len();
                let mut seen: HashSet<SeenKey> = HashSet::with_capacity(stream_count);
                let mut valid_count = 0usize;

                // Validate and count categories in a borrow pass before writing,
                // avoiding a duplicate 100k-element `Vec<Channel>` allocation.
                let origin = source.url_origin.as_deref();
                let user = source.username.as_deref();
                let pass = source.password.as_deref();
                let mt_str = get_media_type_str(mt);
                for stream in &streams {
                    let id_field = match mt {
                        media_type::SERIE => &stream.series_id,
                        _ => &stream.stream_id,
                    };
                    let Some(seen_key) = SeenKey::from_flex(id_field) else {
                        count.failed = true;
                        count.error = Some("Provider stream is missing its identity".into());
                        break;
                    };
                    if !seen.insert(seen_key) {
                        continue;
                    }
                    count.fetched += 1;
                    cat_id_buf.clear();
                    let category = if stream.category_id.write_trimmed_to(&mut cat_id_buf) {
                        names.get(cat_id_buf.as_str()).map(String::as_str)
                    } else {
                        None
                    };
                    if let Some(name) = category {
                        *category_counts.entry(name).or_default() += 1;
                    }
                    if !rules.allows(mt, category) {
                        count.excluded += 1;
                        continue;
                    }
                    if !stream.name.as_deref().is_some_and(|n| !n.trim().is_empty()) {
                        count.failed = true;
                        count.error = Some(crate::redact::error(&anyhow!("No name"), &secrets));
                        break;
                    }
                    if mt != media_type::SERIE {
                        if stream.stream_id.as_i64().is_none() {
                            count.failed = true;
                            count.error = Some(crate::redact::error(
                                &anyhow!("missing stream id"),
                                &secrets,
                            ));
                            break;
                        }
                        if origin.is_none() || user.is_none() || pass.is_none() || mt_str.is_err() {
                            let err = if origin.is_none() {
                                anyhow!("missing url_origin")
                            } else if user.is_none() {
                                anyhow!("missing username")
                            } else if pass.is_none() {
                                anyhow!("missing password")
                            } else {
                                anyhow!("Invalid stream_type")
                            };
                            count.failed = true;
                            count.error = Some(crate::redact::error(&err, &secrets));
                            break;
                        }
                    }
                    valid_count += 1;
                }

                let intentionally_empty = !cats.is_empty()
                    && cats
                        .iter()
                        .all(|c| !rules.allows(mt, Some(c.category_name.trim())));
                if stream_count == 0 && !intentionally_empty && state.has_media_rows(mt) {
                    count.failed = true;
                    count.error = Some("Provider returned an empty list".into());
                }
                if count.failed || (stream_count > 0 && valid_count == 0 && count.excluded == 0) {
                    count.failed = true;
                    if count.error.is_none() {
                        count.error = Some("Provider returned no valid stream entries".into());
                    }
                } else {
                    let categories = cats
                        .iter()
                        .map(|c| {
                            let name = c.category_name.trim().to_owned();
                            let cnt = rules
                                .allows(mt, Some(&name))
                                .then(|| category_counts.get(name.as_str()).copied().unwrap_or(0));
                            (name, c.category_id.to_trimmed_string(), cnt)
                        })
                        .collect::<Vec<_>>();
                    sql::sync_categories(&tx, source_id, mt, &categories, false)?;

                    let mut groups: HashMap<String, i64> = HashMap::new();
                    seen.clear();
                    let url_prefix = if mt != media_type::SERIE {
                        Some(format!(
                            "{}/{}/{}/{}/",
                            origin.unwrap(),
                            mt_str.unwrap(),
                            user.unwrap(),
                            pass.unwrap()
                        ))
                    } else {
                        None
                    };
                    for (position, stream) in streams.into_iter().enumerate() {
                        let id_field = match mt {
                            media_type::SERIE => &stream.series_id,
                            _ => &stream.stream_id,
                        };
                        let Some(seen_key) = SeenKey::from_flex(id_field) else {
                            break;
                        };
                        if !seen.insert(seen_key) {
                            continue;
                        }
                        key_buf.clear();
                        let _ = write!(key_buf, "{mt}:");
                        id_field.write_trimmed_to(&mut key_buf);
                        cat_id_buf.clear();
                        let category = if stream.category_id.write_trimmed_to(&mut cat_id_buf) {
                            names.get(cat_id_buf.as_str()).map(String::as_str)
                        } else {
                            None
                        };
                        if !rules.allows(mt, category) {
                            continue;
                        }
                        let name = stream.name.as_deref().unwrap().trim();
                        let image = stream
                            .stream_icon
                            .as_deref()
                            .or(stream.cover.as_deref())
                            .map(str::trim);
                        let group_id = sql::get_or_insert_group_cached(
                            &mut groups,
                            category,
                            image,
                            &tx,
                            source_id,
                            mt,
                        )?;
                        let stream_id = stream.stream_id.as_i64();
                        url_buf.clear();
                        let url_opt = if mt == media_type::SERIE {
                            stream
                                .series_id
                                .write_trimmed_to(&mut url_buf)
                                .then_some(url_buf.as_str())
                        } else {
                            let _ = write!(
                                url_buf,
                                "{}{}.{}",
                                url_prefix.as_deref().unwrap(),
                                stream_id.unwrap(),
                                stream.container_extension.as_str()
                            );
                            Some(url_buf.as_str())
                        };
                        let archive_days = if stream.tv_archive.0 == Some(1) {
                            stream
                                .tv_archive_duration
                                .0
                                .and_then(|n| u32::try_from(n).ok())
                                .filter(|n| *n > 0)
                        } else {
                            None
                        };
                        let input = sql::ChannelInput {
                            name,
                            group_id,
                            image,
                            url: url_opt,
                            source_id,
                            media_type: mt,
                            stream_id,
                            tv_archive: stream.tv_archive.0.map(|x| x == 1),
                            archive_days,
                            epg_id: None,
                        };
                        state.upsert(&tx, &input, &key_buf, position)?;
                        count.imported += 1;
                    }
                    state.finish_type(&tx, mt)?;
                }
            }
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

fn actions(mt: u8) -> (&'static str, &'static str) {
    match mt {
        0 => (GET_LIVE_STREAM_CATEGORIES, GET_LIVE_STREAMS),
        1 => (GET_VOD_CATEGORIES, GET_VODS),
        _ => (GET_SERIES_CATEGORIES, GET_SERIES),
    }
}

async fn fetch_type(
    url: Url,
    agent: &String,
    mt: u8,
    rules: &sql::CategoryRules,
) -> Result<(Vec<XtreamCategory>, Vec<XtreamStream>)> {
    let (categories_action, streams_action) = actions(mt);
    let cats: Vec<XtreamCategory> =
        get_xtream_http_data(url.clone(), categories_action, agent).await?;
    let selected: Vec<&XtreamCategory> = cats
        .iter()
        .filter(|c| rules.allows(mt, Some(c.category_name.trim())))
        .collect();
    let streams = if selected.len() <= 20 && selected.len() * 2 < cats.len() {
        let urls: Result<Vec<Url>> = selected
            .iter()
            .map(|c| {
                let mut url = url.clone();
                url.query_pairs_mut().append_pair(
                    "category_id",
                    &c.category_id
                        .to_trimmed_string()
                        .context("missing category id")?,
                );
                Ok(url)
            })
            .collect();
        stream::iter(urls?.into_iter().map(|url| async move {
            get_xtream_http_data::<Vec<XtreamStream>>(url, streams_action, agent).await
        }))
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .flatten()
        .collect()
    } else {
        get_xtream_http_data(url, streams_action, agent).await?
    };
    Ok((cats, streams))
}

/// Categories only: this never requests stream lists.
pub async fn fetch_categories(source_id: i64) -> Result<CategoryList> {
    let mut source = sql::get_source_from_id(source_id)?;
    if source.source_type != crate::source_type::XTREAM {
        return sql::get_source_categories(source_id);
    }
    let result: Result<()> = async {
        let url = build_xtream_url(&mut source)?;
        let agent = get_user_agent_from_source(&source)?;
        let enabled_mts: Vec<u8> = (0..3).filter(|&mt| source.imports(mt)).collect();
        let fetched: Vec<(u8, Vec<XtreamCategory>)> =
            futures::future::try_join_all(enabled_mts.into_iter().map(|mt| {
                let url = url.clone();
                let agent = &agent;
                async move {
                    let cats: Vec<XtreamCategory> =
                        get_xtream_http_data(url, actions(mt).0, agent).await?;
                    Ok::<_, anyhow::Error>((mt, cats))
                }
            }))
            .await?;
        sql::do_tx(|tx| {
            for (mt, cats) in fetched {
                // A category listing has no stream counts. Keep those measured at import.
                let cats = cats
                    .into_iter()
                    .map(|c| {
                        (
                            c.category_name.trim().to_string(),
                            c.category_id.to_trimmed_string(),
                            None,
                        )
                    })
                    .collect::<Vec<_>>();
                sql::sync_categories(tx, source_id, mt, &cats, true)?;
            }
            Ok(())
        })
    }
    .await;
    result.map_err(|e| {
        anyhow!(crate::redact::error(
            &e,
            &[
                source.username.as_deref().unwrap_or(""),
                source.password.as_deref().unwrap_or("")
            ]
        ))
    })?;
    sql::get_source_categories(source_id)
}

async fn get_xtream_http_data<T>(mut url: Url, action: &str, user_agent: &String) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    url.query_pairs_mut().append_pair("action", action);
    // without_url: the request URL carries the credentials.
    let mut response = CLIENT
        .get(url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(crate::utils::provider_error)?;
    let initial = response
        .content_length()
        .map(|n| (n as usize).min(crate::utils::MAX_CATALOG_BYTES))
        .unwrap_or(0);
    let mut body = Vec::with_capacity(initial);
    while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
        anyhow::ensure!(
            body.len() + chunk.len() <= crate::utils::MAX_CATALOG_BYTES,
            "Provider response is too large"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

fn get_url(
    stream_id: String,
    source: &Source,
    stream_type: u8,
    extension: Option<String>,
) -> Result<String> {
    Ok(format!(
        "{}/{}/{}/{}/{}.{}",
        source
            .url_origin
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing url_origin"))?,
        get_media_type_str(stream_type)?,
        source
            .username
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing username"))?,
        source
            .password
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing password"))?,
        stream_id,
        extension.unwrap_or_else(|| LIVE_STREAM_EXTENSION.to_string())
    ))
}

fn get_media_type_str(stream_type: u8) -> Result<&'static str> {
    match stream_type {
        media_type::LIVESTREAM => Ok("live"),
        media_type::MOVIE => Ok("movie"),
        media_type::SERIE => Ok("series"),
        _ => Err(anyhow!("Invalid stream_type")),
    }
}

pub async fn get_episodes(
    series_id: i64,
    source_id: i64,
    fallback_image: Option<String>,
) -> Result<()> {
    let mut source = sql::get_source_from_id(source_id)?;
    let (parent, loaded) = {
        let conn = sql::get_conn()?;
        resolve_series(&conn, &source, series_id)?.context("Series is unavailable or disabled")?
    };
    if loaded {
        return Ok(());
    }
    let mut url = build_xtream_url(&mut source)?;
    let user_agent = get_user_agent_from_source(&source)?;
    url.query_pairs_mut()
        .append_pair("series_id", &series_id.to_string());
    let mut series = get_xtream_http_data::<XtreamSeries>(url, GET_SERIES_INFO, &user_agent)
        .await
        .map_err(|_| anyhow!("Series request failed"))?;
    series
        .seasons
        .sort_by_key(|f| get_serde_json_i64(&f.season_number));
    let seasons: HashMap<i64, XtreamSeason> = series
        .seasons
        .iter()
        .filter_map(|x| get_serde_json_i64(&x.season_number).map(|y| (y, x.clone())))
        .collect();
    // Buckets in key order and a stable sort: the first copy of a duplicated
    // identity always wins, whatever the map's iteration order.
    let mut buckets: Vec<_> = series.episodes.into_iter().collect();
    buckets.sort_by_cached_key(|(key, _)| (key.trim().parse::<i64>().ok(), key.clone()));
    let mut listed: Vec<XtreamEpisode> = buckets.into_iter().flat_map(|(_, list)| list).collect();
    listed.sort_by_cached_key(|e| {
        (
            get_serde_json_i64(&e.season),
            get_serde_json_i64(&e.episode_num),
            get_serde_json_string(&e.id),
        )
    });
    // Skip episodes that can't be keyed or played instead of failing the
    // series. A refreshed listing deletes only the episodes the provider no
    // longer lists, so skipped ones keep their cached rows, and an entry with
    // no identity (it could be any cached episode) turns deletion off.
    let mut valid = std::collections::HashSet::new();
    let mut skipped = std::collections::BTreeSet::new();
    let mut prune = true;
    let mut episodes = Vec::new();
    for mut episode in listed {
        let Some(id) = get_serde_json_string(&episode.id)
            .filter(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id > 0)
        else {
            prune = false;
            continue;
        };
        let extension = get_serde_json_string(&episode.container_extension).unwrap_or_default();
        if extension.is_empty()
            || extension.len() > 10
            || !extension.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            skipped.insert(id);
            continue;
        }
        if valid.insert(id) {
            episode.id = id.into();
            episode.container_extension = extension.into();
            episodes.push(episode);
        }
    }
    // An empty listing must never become destructive cache cleanup.
    if episodes.is_empty() {
        return Err(anyhow!(
            "The provider listed no playable episodes for this series"
        ));
    }
    let kept: Vec<String> = skipped
        .iter()
        .filter(|id| !valid.contains(*id))
        .map(|id| format!("episode:{series_id}:{id}"))
        .collect();
    insert_episodes(
        &source,
        &parent,
        seasons,
        episodes,
        prune.then_some(kept.as_slice()),
        series_id,
        parent.image.clone().or(fallback_image),
    )?;
    Ok(())
}

#[derive(PartialEq)]
struct SeriesParent {
    id: i64,
    name: String,
    url: String,
    image: Option<String>,
}

/// Resolve the saved parent and the exact source inputs used for this request.
/// The same query runs inside the write transaction after the HTTP await.
fn resolve_series(
    conn: &Connection,
    source: &Source,
    series_id: i64,
) -> Result<Option<(SeriesParent, bool)>> {
    Ok(conn.query_row(
        "SELECT c.id,c.name,c.url,c.image,c.episodes_loaded FROM channels c JOIN sources s ON s.id=c.source_id
         WHERE s.id=? AND s.source_type=2 AND s.enabled=1 AND s.import_series=1
         AND s.name=? AND s.url IS ? AND s.username IS ? AND s.password IS ? AND s.user_agent IS ? AND s.last_updated IS ?
         AND c.media_type=2 AND c.series_id IS NULL AND c.ext_key=? AND c.url=? AND c.hidden=0
         AND NOT EXISTS (SELECT 1 FROM groups g WHERE g.id=c.group_id AND g.hidden=1)",
        params![source.id, source.name, source.url, source.username, source.password, source.user_agent, source.last_updated, format!("2:{series_id}"), series_id.to_string()],
        |row| Ok((SeriesParent { id: row.get(0)?, name: row.get(1)?, url: row.get(2)?, image: row.get(3)? }, row.get(4)?)),
    ).optional()?)
}

fn insert_episodes(
    source: &Source,
    parent: &SeriesParent,
    seasons: HashMap<i64, XtreamSeason>,
    episodes: Vec<XtreamEpisode>,
    prune: Option<&[String]>,
    series_id: i64,
    default_season_image: Option<String>,
) -> Result<()> {
    let mut seasons_db: HashMap<i64, i64> = HashMap::new();
    sql::do_tx(|tx| {
        let changed = || anyhow!("The source changed while this series loaded. Try again.");
        let (current, loaded) = resolve_series(tx, source, series_id)?.ok_or_else(changed)?;
        if current != *parent {
            return Err(changed());
        }
        if loaded {
            return Ok(());
        }
        sql::begin_refresh(tx)?;
        for episode in episodes {
            insert_episode(
                episode,
                source,
                tx,
                &mut seasons_db,
                &seasons,
                series_id,
                default_season_image.clone(),
            )
            .context("Failed to insert episode")?;
        }
        // `prune` lists the episodes to keep although they were skipped.
        if let Some(kept) = prune {
            for key in kept {
                tx.execute("INSERT OR IGNORE INTO refresh_seen SELECT id FROM channels WHERE source_id=? AND ext_key=?", rusqlite::params![source.id, key])?;
            }
            tx.execute("DELETE FROM channels WHERE source_id=? AND series_id=? AND id NOT IN (SELECT id FROM refresh_seen)", rusqlite::params![source.id, series_id])?;
        }
        tx.execute("DELETE FROM seasons WHERE source_id=? AND series_id=? AND id NOT IN (SELECT season_id FROM channels WHERE source_id=? AND series_id=?)", rusqlite::params![source.id, series_id, source.id, series_id])?;
        tx.execute("UPDATE channels SET episodes_loaded=1 WHERE source_id=? AND media_type=2 AND ext_key=? AND series_id IS NULL", rusqlite::params![source.id, format!("2:{series_id}")])?;
        Ok(())
    })
}

fn insert_episode(
    episode: XtreamEpisode,
    source: &Source,
    tx: &Transaction,
    seasons_db: &mut HashMap<i64, i64>,
    seasons: &HashMap<i64, XtreamSeason>,
    series_id: i64,
    default_season_image: Option<String>,
) -> Result<()> {
    let season_number = get_serde_json_i64(&episode.season).unwrap_or(NO_SEASON_NUMBER);
    let season_id = seasons_db.get(&season_number);
    let season_id: i64 = match season_id {
        Some(s) => *s,
        None => {
            let season = seasons
                .get(&season_number)
                .and_then(|f| {
                    xtream_season_to_season(f.clone(), source.id.unwrap(), series_id)
                        .with_context(|| "Failed to convert XtreamSeason to Season")
                        .inspect_err(|e| tracing::error!("{}", crate::redact::error(e, &[])))
                        .ok()
                })
                .unwrap_or_else(|| {
                    create_makeshift_season(
                        season_number,
                        series_id,
                        source.id.unwrap(),
                        default_season_image,
                    )
                });
            let id = insert_season(tx, season)?;
            seasons_db.insert(season_number, id);
            id
        }
    };
    let key = format!(
        "episode:{series_id}:{}",
        get_serde_json_string(&episode.id).context("No episode ID")?
    );
    let episode = episode_to_channel(episode, source, series_id, season_id)?;
    // Legacy rows have no provider key; adopt their identity before upsert.
    tx.execute("UPDATE OR IGNORE channels SET ext_key=? WHERE source_id=? AND series_id=? AND url=? AND ext_key IS NULL", rusqlite::params![key, source.id, series_id, episode.url])?;
    sql::upsert_channel(
        tx,
        &episode,
        &key,
        episode.episode_num.unwrap_or(0).max(0) as usize,
    )?;
    Ok(())
}

fn create_makeshift_season(
    number: i64,
    series_id: i64,
    source_id: i64,
    image: Option<String>,
) -> Season {
    Season {
        name: match number == NO_SEASON_NUMBER {
            true => "Uncategorized".to_string(),
            false => format!("Season {number}"),
        },
        series_id,
        season_number: number,
        source_id,
        image,
        ..Default::default()
    }
}

fn get_serde_json_string(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(|cid| cid.to_string())
        .or_else(|| value.as_i64().map(|cid| cid.to_string()))
        .map(|cid| cid.trim().to_string())
}

fn get_serde_json_i64(value: &serde_json::Value) -> Option<i64> {
    value
        .as_str()
        .and_then(|val| val.trim().parse::<i64>().ok())
        .or_else(|| value.as_i64())
}

fn xtream_season_to_season(season: XtreamSeason, source_id: i64, series_id: i64) -> Result<Season> {
    let season_number = get_serde_json_i64(&season.season_number).context("no season number")?;
    Ok(Season {
        season_number,
        series_id,
        source_id,
        image: season.cover_tmdb.or(season.cover).or(season.overview),
        name: format!("Season {season_number}"),
        ..Default::default()
    })
}

fn episode_to_channel(
    episode: XtreamEpisode,
    source: &Source,
    series_id: i64,
    season_id: i64,
) -> Result<Channel> {
    Ok(Channel {
        id: None,
        group: None,
        image: serde_json::from_value::<XtreamEpisodeInfo>(episode.info)
            .map(|e| e.movie_image)
            .unwrap_or_default(),
        media_type: media_type::MOVIE,
        name: get_serde_json_string(&episode.title)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| match get_serde_json_i64(&episode.episode_num) {
                Some(number) => format!("Episode {number}"),
                None => "Episode".to_string(),
            }),
        source_id: source.id,
        url: Some(get_url(
            get_serde_json_string(&episode.id).context("no id")?,
            source,
            media_type::SERIE,
            get_serde_json_string(&episode.container_extension),
        )?),
        series_id: Some(series_id),
        episode_num: get_serde_json_i64(&episode.episode_num),
        quality: 0,
        alt_key: None,
        season_id: Some(season_id),
        stream_id: None,
        group_id: None,
        hidden: false,
        archive_days: None,
        epg_id: None,
        favorite: false,
        tv_archive: None,
    })
}
