use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, OnceLock};
use std::vec;

use crate::sort_type;
use crate::types::Season;
use crate::{
    media_type,
    types::{Channel, ChannelHttpHeaders, Filters, Source},
    view_type,
};
use anyhow::{Context, Result, anyhow};
use r2d2::{Pool, PooledConnection};
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{OptionalExtension, Row, Transaction, params, params_from_iter};
use rusqlite_migration::{M, Migrations};

const PAGE_SIZE: u8 = 36;
pub(crate) const SYNC_UNMATCHED: &str = "autoSyncUnmatched";
pub(crate) const HISTORY_LIMIT: usize = 36;
pub const DB_NAME: &str = "db_rust.sqlite";
pub const LAST_SEEN_VERSION_KEY: &str = "last_seen_version";
pub static DB_PATH_OVERRIDE: OnceLock<String> = OnceLock::new();
static CONN: LazyLock<Result<Pool<SqliteConnectionManager>>> =
    LazyLock::new(create_connection_pool);

pub fn get_conn() -> Result<PooledConnection<SqliteConnectionManager>> {
    CONN.as_ref()
        .map_err(|e| anyhow!("{e}"))?
        .get_timeout(std::time::Duration::from_secs(5))
        .context("SQLite connection pool is busy")
}

fn create_connection_pool() -> Result<Pool<SqliteConnectionManager>> {
    let manager = SqliteConnectionManager::file(database_path().context("Cannot access the private database files")?).with_init(|conn| {
        conn.execute_batch("PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA journal_size_limit=16777216; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-8192;")
    });
    r2d2::Pool::builder()
        .max_size(8)
        .min_idle(Some(1))
        .build(manager)
        .context("Cannot open the library database")
}

fn database_path() -> Result<PathBuf> {
    let dir = PathBuf::from(DB_PATH_OVERRIDE.get().context("No library directory")?);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    // Do this once, before SQLite takes any locks. Existing sidecars can
    // contain provider credentials and predate the private file mode.
    #[cfg(unix)]
    for suffix in ["", "-wal", "-shm", "-journal"] {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let file = std::fs::OpenOptions::new()
            .create(suffix.is_empty())
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(format!("{DB_NAME}{suffix}")));
        let file = match file {
            Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => continue,
            file => file?,
        };
        let meta = file.metadata()?;
        anyhow::ensure!(meta.is_file() && meta.nlink() == 1, "Invalid database file");
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(dir.join(DB_NAME))
}

pub fn apply_migrations() -> Result<()> {
    let mut sql = get_conn()?;
    migrations().to_latest(&mut sql)?;
    Ok(())
}

fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up(
            r#"
CREATE TABLE "sources" (
  "id"                INTEGER PRIMARY KEY,
  "name"              varchar(100),
  "source_type"       integer,
  "url"               varchar(500),
  "username"          varchar(100),
  "password"          varchar(100),
  "enabled"           integer DEFAULT 1,
  "user_agent"        varchar(500),
  "stream_user_agent" varchar(500),
  "last_updated"      integer
);

CREATE TABLE "groups" (
  "id"          INTEGER PRIMARY KEY,
  "name"        varchar(100),
  "image"       varchar(500),
  "source_id"   integer,
  "media_type"  integer,
  FOREIGN KEY (source_id) REFERENCES sources(id)
);

CREATE TABLE "channels" (
  "id"           INTEGER PRIMARY KEY,
  "name"         varchar(100),
  "image"        varchar(500),
  "url"          varchar(500),
  "media_type"   integer,
  "source_id"    integer,
  "favorite"     integer,
  "series_id"    integer,
  "group_id"     integer,
  "stream_id"    integer,
  "last_watched" integer,
  "tv_archive"   integer,
  "season_id"    integer,
  "episode_num"  integer,
  FOREIGN KEY (source_id) REFERENCES sources(id),
  FOREIGN KEY (group_id) REFERENCES groups(id)
);

CREATE TABLE "channel_http_headers" (
  "id"           INTEGER PRIMARY KEY,
  "channel_id"   integer,
  "referrer"     varchar(500),
  "user_agent"   varchar(500),
  "http_origin"  varchar(500),
  "ignore_ssl"   integer DEFAULT 0,
  FOREIGN KEY (channel_id) REFERENCES channels(id) ON DELETE CASCADE
);

CREATE TABLE "movie_positions" (
  "id"         INTEGER PRIMARY KEY,
  "channel_id" integer,
  "position"   integer,
  FOREIGN KEY (channel_id) REFERENCES channels(id) ON DELETE CASCADE
);

CREATE TABLE "seasons" (
  "id"            INTEGER PRIMARY KEY,
  "name"          VARCHAR(50),
  "season_number" integer,
  "series_id"     integer,
  "source_id"     integer,
  "image"         varchar(200),
  FOREIGN KEY (source_id) REFERENCES sources(id) ON DELETE CASCADE
);

CREATE TABLE "settings" (
  "key"   VARCHAR(50) PRIMARY KEY,
  "value" VARCHAR(100)
);

CREATE INDEX index_channel_name ON channels(name);
CREATE UNIQUE INDEX channels_unique ON channels(name, source_id, url, series_id, season_id);

CREATE UNIQUE INDEX index_source_name ON sources(name);
CREATE INDEX index_source_enabled ON sources(enabled);

CREATE UNIQUE INDEX index_group_unique ON groups(name, source_id);
CREATE INDEX index_group_name ON groups(name);

CREATE INDEX index_channel_source_id ON channels(source_id);
CREATE INDEX index_channel_favorite ON channels(favorite);
CREATE INDEX index_channel_series_id ON channels(series_id);
CREATE INDEX index_channel_group_id ON channels(group_id);
CREATE INDEX index_channel_media_type ON channels(media_type);
CREATE INDEX index_channels_stream_id ON channels(stream_id);
CREATE INDEX index_channels_last_watched ON channels(last_watched);
CREATE INDEX index_channels_tv_archive ON channels(tv_archive);
CREATE INDEX index_channels_season_id ON channels(season_id);
CREATE INDEX index_channels_episode_num ON channels(episode_num);

CREATE INDEX index_group_source_id ON groups(source_id);
CREATE INDEX index_groups_media_type ON groups(media_type);

CREATE UNIQUE INDEX index_channel_http_headers_channel_id ON channel_http_headers(channel_id);
CREATE UNIQUE INDEX index_movie_positions_channel_id ON movie_positions(channel_id);
CREATE UNIQUE INDEX unique_seasons ON seasons(season_number, series_id, source_id);

ANALYZE;
"#,
        ),
        M::up(MIGRATION_2),
        M::up("CREATE INDEX channels_source_type_position ON channels(source_id, media_type, position, id);
CREATE INDEX channels_source_type_name ON channels(source_id, media_type, name);
CREATE INDEX channels_favorites ON channels(source_id, media_type, name) WHERE favorite = 1;
CREATE INDEX channels_history ON channels(last_watched DESC) WHERE last_watched IS NOT NULL;"),
        M::up("ALTER TABLE channels ADD COLUMN episodes_loaded INTEGER NOT NULL DEFAULT 0;
CREATE INDEX channels_source_position ON channels(source_id, position, id) WHERE url IS NOT NULL;
CREATE INDEX channels_source_name ON channels(source_id, name, id) WHERE url IS NOT NULL;
DROP INDEX index_channel_source_id;
DROP INDEX index_channel_name;
DROP INDEX index_channels_stream_id;
DROP INDEX index_channels_tv_archive;
DROP INDEX index_channels_last_watched;
DROP INDEX channels_unique;
DROP INDEX index_channel_media_type;
DROP INDEX index_channel_favorite;
DROP INDEX index_channels_episode_num;"),
        M::up("ALTER TABLE groups ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;"),
        M::up("ALTER TABLE channels ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE groups ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channels ADD COLUMN archive_days INTEGER;
ALTER TABLE channels ADD COLUMN epg_id TEXT;
ALTER TABLE sources ADD COLUMN epg_url TEXT;"),
        // favorite holds the user's order (1, 2, …); 0 means not a favorite.
        M::up("DROP INDEX channels_favorites;
CREATE INDEX channels_favorites ON channels(favorite) WHERE favorite > 0;"),
        // Favorite choices and position saves have independent millisecond
        // clocks. History keeps the original last_watched unit (seconds).
        M::up("ALTER TABLE channels ADD COLUMN favorite_at INTEGER;
ALTER TABLE groups ADD COLUMN favorite_at INTEGER;
ALTER TABLE channels ADD COLUMN unwatched_at INTEGER;
ALTER TABLE movie_positions ADD COLUMN updated_at INTEGER;
CREATE INDEX channels_activity ON channels(id) WHERE favorite>0 OR last_watched IS NOT NULL
    OR favorite_at IS NOT NULL OR unwatched_at IS NOT NULL;"),
        // Partial episode/season indexes skip NULLs. Covering visible-catalog
        // indexes filter and skip pages without table lookups; (group_id,
        // position, id) avoids a sort when browsing a category.
        M::up(MIGRATION_9),
    ])
}

const MIGRATION_9: &str = r#"
DROP INDEX index_channel_series_id;
DROP INDEX index_channels_season_id;
DROP INDEX index_channel_group_id;
DROP INDEX channels_source_position;
DROP INDEX channels_source_name;
DROP INDEX channels_source_type_position;
DROP INDEX channels_source_type_name;

CREATE INDEX index_channel_series_id ON channels(series_id) WHERE series_id IS NOT NULL;
CREATE INDEX index_channels_season_id ON channels(season_id) WHERE season_id IS NOT NULL;
CREATE INDEX index_channel_group_id ON channels(group_id, position, id);
CREATE INDEX channels_source_position ON channels(source_id, position, id, group_id, media_type) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_source_name ON channels(source_id, name, id, group_id, media_type, position) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_source_type_position ON channels(source_id, media_type, position, id, group_id) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_source_type_name ON channels(source_id, media_type, name, id, group_id) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_hidden ON channels(source_id, name, id) WHERE hidden = 1;
ANALYZE channels;
"#;

const DEFERRED_INDEX_DROPS: &str = r#"
DROP INDEX index_channels_ext_key;
DROP INDEX index_channels_alt_key;
DROP INDEX index_channel_group_id;
DROP INDEX channels_source_position;
DROP INDEX channels_source_name;
DROP INDEX channels_source_type_position;
DROP INDEX channels_source_type_name;
"#;

const DEFERRED_INDEX_CREATES: &str = r#"
CREATE UNIQUE INDEX index_channels_ext_key ON channels(source_id, ext_key) WHERE ext_key IS NOT NULL;
CREATE INDEX index_channels_alt_key ON channels(alt_key) WHERE alt_key IS NOT NULL;
CREATE INDEX index_channel_group_id ON channels(group_id, position, id);
CREATE INDEX channels_source_position ON channels(source_id, position, id, group_id, media_type) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_source_name ON channels(source_id, name, id, group_id, media_type, position) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_source_type_position ON channels(source_id, media_type, position, id, group_id) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
CREATE INDEX channels_source_type_name ON channels(source_id, media_type, name, id, group_id) WHERE url IS NOT NULL AND series_id IS NULL AND hidden = 0;
"#;

/// brenTV schema: selective import, category filters, refresh statistics,
/// stable provider identity for incremental refresh, and alternate feeds.
const MIGRATION_2: &str = r#"
ALTER TABLE sources ADD COLUMN import_live INTEGER NOT NULL DEFAULT 1;
ALTER TABLE sources ADD COLUMN import_movies INTEGER NOT NULL DEFAULT 1;
ALTER TABLE sources ADD COLUMN import_series INTEGER NOT NULL DEFAULT 1;
ALTER TABLE sources ADD COLUMN category_mode_live INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sources ADD COLUMN category_mode_movies INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sources ADD COLUMN category_mode_series INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sources ADD COLUMN last_refresh_stats BLOB;

CREATE TABLE source_categories (
  "id"           INTEGER PRIMARY KEY,
  "source_id"    integer NOT NULL,
  "media_type"   integer NOT NULL,
  "name"         varchar(200) NOT NULL,
  "ext_id"       varchar(50),
  "listed"       integer NOT NULL DEFAULT 0,
  "stream_count" integer,
  FOREIGN KEY (source_id) REFERENCES sources(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX index_source_categories_unique ON source_categories(source_id, media_type, name);

ALTER TABLE channels ADD COLUMN ext_key varchar(100);
ALTER TABLE channels ADD COLUMN position integer;
ALTER TABLE channels ADD COLUMN alt_key varchar(100);
ALTER TABLE channels ADD COLUMN quality integer NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX index_channels_ext_key ON channels(source_id, ext_key) WHERE ext_key IS NOT NULL;
CREATE INDEX index_channels_alt_key ON channels(alt_key) WHERE alt_key IS NOT NULL;

-- Overrides name feeds by their provider identity (source_id, ext_key), so
-- they survive refreshes and same-named feeds stay distinct. kind: 0 unlink,
-- 1 link (to the target feed's group), 2 preferred. A feed has at most one
-- of unlink/link.
CREATE TABLE alt_overrides (
  "id"               INTEGER PRIMARY KEY,
  "source_id"        integer NOT NULL,
  "ext_key"          varchar(100) NOT NULL,
  "kind"             integer NOT NULL,
  "target_source_id" integer,
  "target_ext_key"   varchar(100),
  FOREIGN KEY (source_id) REFERENCES sources(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX index_alt_overrides_unique ON alt_overrides(source_id, ext_key, kind);

-- Adopt upstream rows: give them the ext_key a refresh computes, so the first
-- incremental refresh keeps their ids (favourites, history, positions).
-- Xtream live/movie "<media_type>:<stream_id>", Xtream series "2:<series_id>"
-- (upstream stores the series id in url), M3U "<url>\t<name>". Episodes keep
-- NULL (re-fetched on demand). Duplicates stay NULL (OR IGNORE) and are
-- replaced by the refresh.
UPDATE OR IGNORE channels SET ext_key = media_type || ':' || stream_id
WHERE ext_key IS NULL AND series_id IS NULL AND media_type IN (0, 1) AND stream_id IS NOT NULL
  AND source_id IN (SELECT id FROM sources WHERE source_type = 2);
UPDATE OR IGNORE channels SET ext_key = '2:' || url
WHERE ext_key IS NULL AND series_id IS NULL AND media_type = 2 AND url IS NOT NULL
  AND source_id IN (SELECT id FROM sources WHERE source_type = 2);
UPDATE OR IGNORE channels SET ext_key = url || char(9) || name
WHERE ext_key IS NULL AND series_id IS NULL AND url IS NOT NULL
  AND source_id IN (SELECT id FROM sources WHERE source_type IN (0, 1));
UPDATE channels SET position = id WHERE position IS NULL;
"#;

/// Creates a new source without importing and returns the stored row; see
/// `save_source` FFI. An existing name is an error (the unique index makes
/// this atomic), so cancelling a draft only ever deletes a source it created.
pub fn save_source(source: Source) -> Result<Source> {
    let id = do_tx(|tx| insert_source(tx, &source)).map_err(|e| {
        match e.downcast_ref::<rusqlite::Error>() {
            Some(rusqlite::Error::SqliteFailure(f, _))
                if f.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                anyhow!("A source named \"{}\" already exists", source.name)
            }
            _ => e,
        }
    })?;
    get_source_from_id(id)
}

fn insert_source(tx: &Transaction, source: &Source) -> Result<i64> {
    tx.execute(
        r#"
        INSERT INTO sources (name, source_type, url, username, password, enabled, user_agent,
            stream_user_agent, last_updated, import_live, import_movies, import_series, epg_url)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
        params![
            source.name,
            source.source_type,
            source.url,
            source.username,
            source.password,
            source.enabled,
            source.user_agent,
            source.stream_user_agent,
            chrono::Utc::now().timestamp(),
            source.import_live,
            source.import_movies,
            source.import_series,
            source.epg_url
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

pub fn create_or_find_source_by_name(tx: &Transaction, source: &Source) -> Result<i64> {
    let id: Option<i64> = tx
        .query_row(
            "SELECT id FROM sources WHERE name = ?1",
            params![source.name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        return Ok(id);
    }
    insert_source(tx, source)
}

pub fn insert_season(tx: &Transaction, season: Season) -> Result<i64> {
    tx.execute(
        r#"
        INSERT INTO seasons (name, image, series_id, season_number, source_id)
        VALUES (?, ?, ?, ?, ?)
        ON CONFLICT (series_id, season_number, source_id)
        DO UPDATE SET
          image = excluded.image,
          name = excluded.name
        "#,
        params![
            season.name,
            season.image,
            season.series_id,
            season.season_number,
            season.source_id,
        ],
    )?;
    Ok(tx.query_row(
        r#"
        SELECT id
        FROM seasons
        WHERE series_id = ?
        AND season_number = ?
        AND source_id = ?
      "#,
        params![season.series_id, season.season_number, season.source_id],
        |r| r.get(0),
    )?)
}

pub fn insert_channel_headers(tx: &Transaction, headers: ChannelHttpHeaders) -> Result<()> {
    tx.execute(
        r#"
INSERT OR IGNORE INTO channel_http_headers (channel_id, referrer, user_agent, http_origin, ignore_ssl)
VALUES (?, ?, ?, ?, ?);
"#,
        params![
            headers.channel_id,
            headers.referrer,
            headers.user_agent,
            headers.http_origin,
            headers.ignore_ssl
        ],
    )?;
    Ok(())
}

pub fn get_or_insert_group_cached(
    groups: &mut HashMap<String, i64>,
    group: Option<&str>,
    image: Option<&str>,
    tx: &Transaction,
    source_id: i64,
    media_type: u8,
) -> Result<Option<i64>> {
    let Some(name) = group else {
        return Ok(None);
    };
    if let Some(&id) = groups.get(name) {
        return Ok(Some(id));
    }
    let id: i64 = tx
        .prepare_cached("INSERT INTO groups(name,image,source_id,media_type) VALUES (?,?,?,?) ON CONFLICT(name,source_id) DO UPDATE SET image=COALESCE(excluded.image,groups.image), media_type=CASE WHEN groups.media_type=excluded.media_type THEN groups.media_type ELSE NULL END RETURNING id")?
        .query_row(params![name, image, source_id, media_type], |r| r.get(0))?;
    groups.insert(name.to_owned(), id);
    Ok(Some(id))
}

pub fn get_channel_headers_by_id(id: i64) -> Result<Option<ChannelHttpHeaders>> {
    Ok(get_conn()?.prepare_cached(
        "SELECT h.id,c.id,h.referrer,COALESCE(NULLIF(h.user_agent,''),NULLIF(s.stream_user_agent,''),NULLIF(s.user_agent,'')),h.http_origin,COALESCE(h.ignore_ssl,0) FROM channels c JOIN sources s ON s.id=c.source_id LEFT JOIN channel_http_headers h ON h.channel_id=c.id WHERE c.id=? AND (h.id IS NOT NULL OR NULLIF(s.stream_user_agent,'') IS NOT NULL OR NULLIF(s.user_agent,'') IS NOT NULL)",
    )?.query_row([id], row_to_channel_headers).optional()?)
}

fn row_to_channel_headers(row: &Row) -> Result<ChannelHttpHeaders, rusqlite::Error> {
    Ok(ChannelHttpHeaders {
        id: row.get(0)?,
        channel_id: row.get(1)?,
        referrer: row.get(2)?,
        user_agent: row.get(3)?,
        http_origin: row.get(4)?,
        ignore_ssl: row.get(5)?,
    })
}

pub fn get_settings() -> Result<HashMap<String, String>> {
    let sql = get_conn()?;
    // A failed read must not look like an empty table: the next save would
    // write every default over the user's settings.
    let rows = sql
        .prepare("SELECT key, value FROM Settings WHERE key NOT GLOB 'autoSync*'")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect())
}

pub fn update_settings(map: HashMap<String, Option<String>>) -> Result<()> {
    let mut sql: PooledConnection<SqliteConnectionManager> = get_conn()?;
    let tx = sql.transaction()?;
    for (key, value) in map {
        tx.execute(
            r#"
            INSERT INTO Settings (key, value)
            VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = ?2
            "#,
            params![key, value],
        )?;
    }
    tx.commit()?;
    Ok(())
}

const CHANNEL_COLS: &str = "id, name, group_id, image, url, media_type, source_id, hidden, archive_days, epg_id, favorite, episode_num, series_id, stream_id, tv_archive, season_id, quality, alt_key";
const GROUP_COLS: &str = "id, name, image, hidden, favorite, source_id";
const SEASON_COLS: &str = "id, image, name, series_id, source_id";
const SOURCE_COLS: &str = "id, name, username, password, url, source_type, epg_url, enabled, user_agent, stream_user_agent, last_updated, import_live, import_movies, import_series, last_refresh_stats";

fn load_enabled_sources(conn: &rusqlite::Connection) -> Result<Vec<(i64, u8)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, import_live, import_movies, import_series FROM sources WHERE enabled = 1",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let live: bool = r.get(1)?;
        let movies: bool = r.get(2)?;
        let series: bool = r.get(3)?;
        let mask = u8::from(live) | (u8::from(movies) << 1) | (u8::from(series) << 2);
        out.push((id, mask));
    }
    Ok(out)
}

fn load_hidden_groups(conn: &rusqlite::Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached("SELECT id FROM groups WHERE hidden = 1")?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(r.get(0)?);
    }
    Ok(out)
}

fn query_terms(query: &str, use_keywords: bool) -> Vec<&str> {
    if use_keywords {
        query.split(' ').filter(|s| !s.is_empty()).collect()
    } else if query.is_empty() {
        Vec::new()
    } else {
        vec![query]
    }
}

pub fn search(filters: Filters) -> Result<Vec<Channel>> {
    if (filters.favorite_groups || filters.view_type == view_type::CATEGORIES)
        && filters.group_id.is_none()
        && filters.series_id.is_none()
    {
        return search_group(filters);
    }
    if filters.series_id.is_some() && filters.season.is_none() {
        return search_series(filters);
    }
    if filters.source_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = get_conn()?;
    let offset = page_offset(filters.page);
    let mut media_types = match filters.series_id.is_some() {
        true => vec![1],
        false => filters.media_types.clone().unwrap_or_default(),
    };
    if media_types.is_empty() {
        return Ok(Vec::new());
    }
    // Episodes are stored as movies but follow Series. Outside their series
    // only Favorites and History list them; elsewhere the series tile does.
    let episodes = filters.series_id.is_none()
        && media_types.contains(&media_type::SERIE)
        && (filters.view_type == view_type::FAVORITES || filters.view_type == view_type::HISTORY);
    let episodes_only = episodes && !media_types.contains(&media_type::MOVIE);
    if episodes_only {
        media_types.push(media_type::MOVIE);
    }

    let enabled_sources = load_enabled_sources(&sql)?;
    let requested_mt_mask: u8 = media_types
        .iter()
        .filter(|&&m| m < 3)
        .fold(0u8, |acc, &m| acc | (1u8 << m));

    let raw_query = filters.query.as_deref().unwrap_or("");
    let terms = query_terms(raw_query, filters.use_keywords);

    // Fast path for non-episode catalog queries (browse, pagination, category browse,
    // favorites/history without episodes, and text search).
    if filters.series_id.is_none() && !episodes {
        let mut allowed: Vec<(i64, u8)> = Vec::new();
        for &(sid, smask) in &enabled_sources {
            if filters.source_ids.contains(&sid) {
                let effective = smask & requested_mt_mask;
                if effective != 0 {
                    allowed.push((sid, effective));
                }
            }
        }
        if allowed.is_empty() {
            return Ok(Vec::new());
        }
        let hidden_groups = if !filters.include_hidden || filters.hidden_only {
            load_hidden_groups(&sql)?
        } else {
            Vec::new()
        };
        if !filters.include_hidden
            && !filters.hidden_only
            && let Some(gid) = filters.group_id
            && hidden_groups.contains(&gid)
        {
            return Ok(Vec::new());
        }

        let favorites = filters.view_type == view_type::FAVORITES;
        let history = filters.view_type == view_type::HISTORY;

        let same_mask = allowed.iter().all(|&(_, m)| m == allowed[0].1);
        let common_mts: Vec<u8> = if same_mask {
            (0..3u8)
                .filter(|&m| (allowed[0].1 & (1 << m)) != 0)
                .collect()
        } else {
            Vec::new()
        };
        let ordered_index = if allowed.len() == 1
            && !history
            && !favorites
            && filters.group_id.is_none()
            && !filters.include_hidden
            && !filters.hidden_only
        {
            if common_mts.len() > 1 {
                if filters.sort == sort_type::PROVIDER {
                    " INDEXED BY channels_source_position"
                } else {
                    " INDEXED BY channels_source_name"
                }
            } else if filters.sort == sort_type::PROVIDER {
                " INDEXED BY channels_source_type_position"
            } else {
                " INDEXED BY channels_source_type_name"
            }
        } else {
            ""
        };

        let mut sql_query = format!(
            "SELECT {CHANNEL_COLS} FROM channels{ordered_index} WHERE url IS NOT NULL AND series_id IS NULL"
        );
        let mut like_patterns: Vec<String> = Vec::with_capacity(terms.len());
        if !terms.is_empty() {
            for t in &terms {
                like_patterns.push(format!("%{t}%"));
            }
            sql_query += " AND (";
            sql_query += &get_keywords_sql(like_patterns.len());
            sql_query.push(')');
        }

        let mut int_params: Vec<i64> = Vec::new();
        if same_mask {
            if allowed.len() == 1 {
                sql_query += " AND source_id = ?";
                int_params.push(allowed[0].0);
            } else {
                sql_query += &format!(
                    " AND source_id IN ({})",
                    generate_placeholders(allowed.len())
                );
                for &(sid, _) in &allowed {
                    int_params.push(sid);
                }
            }
            if common_mts.len() == 1 {
                sql_query += " AND media_type = ?";
                int_params.push(common_mts[0] as i64);
            } else if common_mts.len() < 3 {
                sql_query += &format!(
                    " AND media_type IN ({})",
                    generate_placeholders(common_mts.len())
                );
                for &m in &common_mts {
                    int_params.push(m as i64);
                }
            }
        } else {
            sql_query += " AND (";
            for (i, &(sid, mask)) in allowed.iter().enumerate() {
                if i > 0 {
                    sql_query += " OR ";
                }
                let mts: Vec<u8> = (0..3u8).filter(|&m| (mask & (1 << m)) != 0).collect();
                sql_query += &format!(
                    "(source_id = ? AND media_type IN ({}))",
                    generate_placeholders(mts.len())
                );
                int_params.push(sid);
                for m in mts {
                    int_params.push(m as i64);
                }
            }
            sql_query.push(')');
        }

        if filters.hidden_only {
            if hidden_groups.is_empty() {
                sql_query += " AND hidden = 1";
            } else {
                sql_query += &format!(
                    " AND (hidden = 1 OR group_id IN ({}))",
                    generate_placeholders(hidden_groups.len())
                );
                int_params.extend_from_slice(&hidden_groups);
            }
        } else if !filters.include_hidden {
            sql_query += " AND hidden = 0";
            if filters.group_id.is_none() && !hidden_groups.is_empty() {
                sql_query += &format!(
                    " AND (group_id IS NULL OR group_id NOT IN ({}))",
                    generate_placeholders(hidden_groups.len())
                );
                int_params.extend_from_slice(&hidden_groups);
            }
        }

        if favorites {
            sql_query += " AND favorite > 0";
        }
        if let Some(group) = filters.group_id {
            sql_query += " AND group_id = ?";
            int_params.push(group);
        }
        if let Some(season) = filters.season {
            sql_query += " AND season_id = ?";
            int_params.push(season);
        }
        let order = match filters.sort {
            sort_type::ALPHABETICAL_DESC => "DESC",
            _ => "ASC",
        };
        if history {
            sql_query += " AND last_watched IS NOT NULL ORDER BY last_watched DESC";
        } else if filters.season.is_some() {
            sql_query += &format!(" ORDER BY episode_num {0}, name {0}", order);
        } else if filters.sort != sort_type::PROVIDER {
            sql_query += &format!(" ORDER BY name {order}");
        } else if favorites {
            sql_query += " ORDER BY favorite, position, id";
        } else {
            sql_query += " ORDER BY position, id";
        }
        sql_query += " LIMIT ?, ?";

        let mut params: Vec<&dyn rusqlite::ToSql> =
            Vec::with_capacity(like_patterns.len() + int_params.len() + 2);
        params.extend(to_to_sql(&like_patterns));
        params.extend(to_to_sql(&int_params));
        params.push(&offset);
        params.push(&PAGE_SIZE);
        let channels: Vec<Channel> = sql
            .prepare_cached(&sql_query)?
            .query_map(params_from_iter(params), row_to_channel_indexed)?
            .filter_map(Result::ok)
            .collect();
        return Ok(channels);
    }

    // Episode-capable path (`series_id` set, or Favorites/History with Series enabled).
    let active_sources: Vec<i64> = enabled_sources
        .iter()
        .filter(|&&(sid, smask)| {
            filters.source_ids.contains(&sid)
                && (filters.series_id.is_none() || (smask & (1 << media_type::SERIE)) != 0)
        })
        .map(|&(sid, _)| sid)
        .collect();
    if active_sources.is_empty() {
        return Ok(Vec::new());
    }
    let like_patterns: Vec<String> = terms.iter().map(|t| format!("%{t}%")).collect();
    let mut sql_query = format!(
        "SELECT {CHANNEL_COLS} FROM channels WHERE media_type IN ({}) AND source_id IN ({}) AND url IS NOT NULL",
        generate_placeholders(media_types.len()),
        generate_placeholders(active_sources.len()),
    );
    if !like_patterns.is_empty() {
        sql_query += " AND (";
        sql_query += &get_keywords_sql(like_patterns.len());
        sql_query.push(')');
    }
    if episodes {
        sql_query += " AND EXISTS (SELECT 1 FROM sources s WHERE s.id=channels.source_id AND s.enabled=1 AND CASE WHEN channels.series_id IS NOT NULL THEN s.import_series WHEN channels.media_type=0 THEN s.import_live WHEN channels.media_type=1 THEN s.import_movies WHEN channels.media_type=2 THEN s.import_series ELSE 1 END=1)";
        if episodes_only {
            sql_query += " AND (media_type!=1 OR series_id IS NOT NULL)";
        }
    }
    sql_query += &visibility(&filters, false);
    let favorites = filters.view_type == view_type::FAVORITES && filters.series_id.is_none();
    if favorites {
        sql_query += "\nAND favorite > 0";
    }
    if filters.series_id.is_some() {
        sql_query += "\nAND series_id = ?";
    } else if filters.group_id.is_some() {
        sql_query += "\nAND group_id = ?";
    }
    if filters.season.is_some() {
        sql_query += "\nAND season_id = ?";
    }
    let order = match filters.sort {
        sort_type::ALPHABETICAL_DESC => "DESC",
        _ => "ASC",
    };
    if filters.view_type == view_type::HISTORY {
        sql_query += "\nAND last_watched IS NOT NULL";
        sql_query += "\nORDER BY last_watched DESC";
    } else if filters.season.is_some() {
        sql_query += &format!("\nORDER BY episode_num {0}, name {0}", order)
    } else if filters.sort != sort_type::PROVIDER {
        sql_query += &format!("\nORDER BY name {}", order);
    } else if favorites {
        sql_query += "\nORDER BY favorite, position, id";
    } else {
        sql_query += "\nORDER BY position, id";
    }
    sql_query += "\nLIMIT ?, ?";
    let mut params: Vec<&dyn rusqlite::ToSql> =
        Vec::with_capacity(4 + media_types.len() + active_sources.len() + like_patterns.len());
    params.extend(to_to_sql(&media_types));
    params.extend(to_to_sql(&active_sources));
    params.extend(to_to_sql(&like_patterns));
    if let Some(ref series_id) = filters.series_id {
        params.push(series_id);
    } else if let Some(ref group) = filters.group_id {
        params.push(group);
    }
    if let Some(ref season) = filters.season {
        params.push(season);
    }
    params.push(&offset);
    params.push(&PAGE_SIZE);
    let channels: Vec<Channel> = sql
        .prepare_cached(&sql_query)?
        .query_map(params_from_iter(params), row_to_channel_indexed)?
        .filter_map(Result::ok)
        .collect();
    Ok(channels)
}

fn search_series(filters: Filters) -> Result<Vec<Channel>> {
    let sql = get_conn()?;
    let offset = page_offset(filters.page);
    let source_id = *filters.source_ids.first().context("no source ids")?;
    let series_id = *filters.series_id.as_ref().context("no series id")?;
    let enabled: bool = sql
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sources WHERE id=?1 AND enabled=1 AND import_series=1)",
        )?
        .query_row([source_id], |r| r.get(0))?;
    if !enabled {
        return Ok(Vec::new());
    }
    if !filters.include_hidden || filters.hidden_only {
        let parent_hidden: bool = sql
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM channels p WHERE p.source_id=?1 AND p.ext_key='2:'||?2 AND (p.hidden=1 OR EXISTS(SELECT 1 FROM groups g WHERE g.id=p.group_id AND g.hidden=1)))")?
            .query_row(params![source_id, series_id], |r| r.get(0))?;
        if parent_hidden != filters.hidden_only {
            return Ok(Vec::new());
        }
    }
    let raw_query = filters.query.as_deref().unwrap_or("");
    let terms = query_terms(raw_query, filters.use_keywords);
    let like_patterns: Vec<String> = terms.iter().map(|t| format!("%{t}%")).collect();
    let mut sql_query =
        format!("SELECT {SEASON_COLS} FROM seasons WHERE source_id = ? AND series_id = ?");
    if !like_patterns.is_empty() {
        sql_query += " AND (";
        sql_query += &get_keywords_sql(like_patterns.len());
        sql_query.push(')');
    }
    let order = match filters.sort {
        sort_type::ALPHABETICAL_DESC => "DESC",
        _ => "ASC",
    };
    sql_query += &format!("\nORDER BY season_number {order}\nLIMIT ?, ?");
    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(4 + like_patterns.len());
    params.push(&source_id);
    params.push(&series_id);
    params.extend(to_to_sql(&like_patterns));
    params.push(&offset);
    params.push(&PAGE_SIZE);
    let channels: Vec<Channel> = sql
        .prepare_cached(&sql_query)?
        .query_map(params_from_iter(params), season_row_to_channel)?
        .filter_map(Result::ok)
        .collect();
    Ok(channels)
}

fn season_row_to_channel(row: &Row) -> std::result::Result<Channel, rusqlite::Error> {
    Ok(Channel {
        id: row.get(0)?,
        image: row.get(1)?,
        hidden: false,
        archive_days: None,
        epg_id: None,
        favorite: false,
        group: None,
        group_id: None,
        media_type: media_type::SEASON,
        name: row.get(2)?,
        series_id: row.get(3)?,
        season_id: None,
        source_id: row.get(4)?,
        stream_id: None,
        tv_archive: None,
        url: None,
        episode_num: None,
        quality: 0,
        alt_key: None,
    })
}

/// Row offset of a 1-based page, in i64 so deep pages can't overflow.
fn page_offset(page: u32) -> i64 {
    (page.max(1) as i64 - 1) * PAGE_SIZE as i64
}

fn to_to_sql<T: rusqlite::ToSql>(values: &[T]) -> Vec<&dyn rusqlite::ToSql> {
    values.iter().map(|x| x as &dyn rusqlite::ToSql).collect()
}

fn get_keywords_sql(size: usize) -> String {
    std::iter::repeat_n("name LIKE ?", size)
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn generate_placeholders(size: usize) -> String {
    std::iter::repeat_n("?", size).collect::<Vec<_>>().join(",")
}

#[cfg(test)]
pub fn series_has_episodes(series_id: i64, source_id: i64) -> Result<bool> {
    Ok(get_conn()?.query_row(
        "SELECT episodes_loaded FROM channels WHERE source_id=? AND media_type=2 AND ext_key=? AND series_id IS NULL LIMIT 1",
        params![source_id, format!("2:{series_id}")], |r| r.get::<_, bool>(0),
    ).optional()?.unwrap_or(false))
}

pub fn search_group(filters: Filters) -> Result<Vec<Channel>> {
    if filters.source_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = get_conn()?;
    let offset = page_offset(filters.page);
    let media_types = filters.media_types.clone().unwrap_or_default();
    let enabled_sources = load_enabled_sources(&sql)?;
    let requested_mt_mask: u8 = media_types
        .iter()
        .filter(|&&m| m < 3)
        .fold(0u8, |acc, &m| acc | (1u8 << m));
    let mut allowed: Vec<(i64, u8)> = Vec::new();
    for &(sid, smask) in &enabled_sources {
        if filters.source_ids.contains(&sid) && smask != 0 {
            allowed.push((sid, smask & requested_mt_mask));
        }
    }
    if allowed.is_empty() {
        return Ok(Vec::new());
    }

    let raw_query = filters.query.as_deref().unwrap_or("");
    let terms = query_terms(raw_query, filters.use_keywords);
    let like_patterns: Vec<String> = terms.iter().map(|t| format!("%{t}%")).collect();
    let mut sql_query = format!("SELECT {GROUP_COLS} FROM groups WHERE 1=1");
    if !like_patterns.is_empty() {
        sql_query += " AND (";
        sql_query += &get_keywords_sql(like_patterns.len());
        sql_query.push(')');
    }
    let mut int_params: Vec<i64> = Vec::new();
    let same_mask = allowed.iter().all(|&(_, m)| m == allowed[0].1);
    if same_mask {
        if allowed.len() == 1 {
            sql_query += " AND source_id = ?";
            int_params.push(allowed[0].0);
        } else {
            sql_query += &format!(
                " AND source_id IN ({})",
                generate_placeholders(allowed.len())
            );
            for &(sid, _) in &allowed {
                int_params.push(sid);
            }
        }
        let mts: Vec<u8> = (0..3u8)
            .filter(|&m| (allowed[0].1 & (1 << m)) != 0)
            .collect();
        if mts.is_empty() {
            sql_query += " AND media_type IS NULL";
        } else {
            sql_query += &format!(
                " AND (media_type IS NULL OR media_type IN ({}))",
                generate_placeholders(mts.len())
            );
            for m in mts {
                int_params.push(m as i64);
            }
        }
    } else {
        sql_query += " AND (";
        for (i, &(sid, mask)) in allowed.iter().enumerate() {
            if i > 0 {
                sql_query += " OR ";
            }
            let mts: Vec<u8> = (0..3u8).filter(|&m| (mask & (1 << m)) != 0).collect();
            int_params.push(sid);
            if mts.is_empty() {
                sql_query += "(source_id = ? AND media_type IS NULL)";
            } else {
                sql_query += &format!(
                    "(source_id = ? AND (media_type IS NULL OR media_type IN ({})))",
                    generate_placeholders(mts.len())
                );
                for m in mts {
                    int_params.push(m as i64);
                }
            }
        }
        sql_query.push(')');
    }
    sql_query += &visibility(&filters, true);
    if filters.favorite_groups {
        sql_query += "\nAND favorite > 0";
    }
    // Empty categories kept only to remember a removal stay out of the list.
    if !filters.favorite_groups {
        sql_query += " AND (favorite>0 OR hidden=1 OR favorite_at IS NULL OR EXISTS (SELECT 1 FROM channels WHERE group_id=groups.id))";
    }
    // Favorite categories first, then the chosen order.
    sql_query += match filters.sort {
        sort_type::ALPHABETICAL_ASC => "\nORDER BY favorite = 0, name ASC",
        sort_type::ALPHABETICAL_DESC => "\nORDER BY favorite = 0, name DESC",
        _ => "\nORDER BY favorite = 0, favorite, id",
    };
    sql_query += "\nLIMIT ?, ?";
    let mut params: Vec<&dyn rusqlite::ToSql> =
        Vec::with_capacity(like_patterns.len() + int_params.len() + 2);
    params.extend(to_to_sql(&like_patterns));
    params.extend(to_to_sql(&int_params));
    params.push(&offset);
    params.push(&PAGE_SIZE);
    let channels: Vec<Channel> = sql
        .prepare_cached(&sql_query)?
        .query_map(params_from_iter(params), row_to_group)?
        .filter_map(Result::ok)
        .collect();
    Ok(channels)
}

fn row_to_group(row: &Row) -> std::result::Result<Channel, rusqlite::Error> {
    Ok(Channel {
        id: row.get(0)?,
        name: row.get(1)?,
        group: None,
        image: row.get(2)?,
        media_type: media_type::GROUP,
        url: None,
        series_id: None,
        group_id: None,
        hidden: row.get(3)?,
        archive_days: None,
        epg_id: None,
        favorite: row.get(4)?,
        source_id: row.get(5)?,
        stream_id: None,
        tv_archive: None,
        season_id: None,
        episode_num: None,
        quality: 0,
        alt_key: None,
    })
}

fn row_to_channel_indexed(row: &Row) -> std::result::Result<Channel, rusqlite::Error> {
    Ok(Channel {
        id: row.get(0)?,
        name: row.get(1)?,
        group_id: row.get(2)?,
        image: row.get(3)?,
        url: row.get(4)?,
        media_type: row.get(5)?,
        source_id: row.get(6)?,
        hidden: row.get(7)?,
        archive_days: row.get(8)?,
        epg_id: row.get(9)?,
        favorite: row.get::<_, Option<bool>>(10)?.unwrap_or(false),
        episode_num: row.get(11)?,
        series_id: row.get(12)?,
        group: None,
        stream_id: row.get(13)?,
        tv_archive: row.get(14)?,
        season_id: row.get(15)?,
        quality: row.get(16)?,
        alt_key: row.get(17)?,
    })
}

pub(crate) fn row_to_channel(row: &Row) -> std::result::Result<Channel, rusqlite::Error> {
    let channel = Channel {
        id: row.get("id")?,
        name: row.get("name")?,
        group_id: row.get("group_id")?,
        image: row.get("image")?,
        media_type: row.get("media_type")?,
        source_id: row.get("source_id")?,
        url: row.get("url")?,
        hidden: row.get("hidden")?,
        archive_days: row.get("archive_days")?,
        epg_id: row.get("epg_id")?,
        favorite: row.get("favorite")?,
        episode_num: row.get("episode_num")?,
        series_id: row.get("series_id")?,
        group: None,
        stream_id: row.get("stream_id")?,
        tv_archive: row.get("tv_archive")?,
        season_id: row.get("season_id")?,
        quality: row.get("quality")?,
        alt_key: row.get("alt_key")?,
    };
    Ok(channel)
}

pub fn delete_source(id: i64) -> Result<()> {
    do_tx(|tx| {
        for table in ["channel_http_headers", "movie_positions"] {
            tx.execute(&format!("DELETE FROM {table} WHERE channel_id IN (SELECT id FROM channels WHERE source_id = ?)"), [id])?;
        }
        for table in [
            "channels",
            "groups",
            "seasons",
            "source_categories",
            "alt_overrides",
        ] {
            tx.execute(&format!("DELETE FROM {table} WHERE source_id = ?"), [id])?;
        }
        if tx.execute("DELETE FROM sources WHERE id = ?", [id])? != 1 {
            return Err(anyhow!("No sources were deleted"));
        }
        invalidate_matches(tx)
    })
}

pub fn source_name_exists(name: &str) -> Result<bool> {
    let sql = get_conn()?;
    Ok(sql
        .query_row(
            r#"
    SELECT 1
    FROM sources
    WHERE name = ?1
    "#,
            [name],
            |row| row.get::<_, u8>(0),
        )
        .optional()?
        .is_some())
}

pub fn favorite_group(group_id: i64, favorite: bool) -> Result<()> {
    set_favorite("groups", group_id, favorite)
}

pub fn favorite_channel(channel_id: i64, favorite: bool) -> Result<()> {
    set_favorite("channels", channel_id, favorite)
}

/// A new favorite goes last; starring an existing one keeps its place.
fn set_favorite(table: &str, id: i64, favorite: bool) -> Result<()> {
    get_conn()?
        .prepare_cached(&format!(
            "UPDATE {table} SET favorite = CASE WHEN NOT ?1 THEN 0 WHEN favorite > 0 THEN favorite
            ELSE (SELECT COALESCE(MAX(favorite), 0) + 1 FROM {table} WHERE favorite > 0) END,
            favorite_at = CASE WHEN favorite_at BETWEEN ?3 AND ?3+86400000
                               THEN favorite_at+1 ELSE ?3 END WHERE id = ?2"
        ))?
        .execute(params![favorite, id, chrono::Utc::now().timestamp_millis()])?;
    Ok(())
}

/// Swaps two favorites' places. Renumbers all favorites 1..n in their shown
/// order first, so favorites saved before ordering existed (all 1) keep it.
pub fn swap_favorites(id: i64, other: i64, group: bool) -> Result<()> {
    let (table, order) = match group {
        true => ("groups", "favorite, id"),
        false => ("channels", "favorite, position, id"),
    };
    do_tx(|tx| {
        let mut ids: Vec<i64> = tx
            .prepare(&format!(
                "SELECT id FROM {table} WHERE favorite > 0 ORDER BY {order}"
            ))?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let find = |x| ids.iter().position(|&y| y == x).context("not a favorite");
        let (a, b) = (find(id)?, find(other)?);
        ids.swap(a, b);
        let mut set = tx.prepare(&format!(
            "UPDATE {table} SET favorite = ?1 WHERE id = ?2 AND favorite != ?1"
        ))?;
        for (rank, id) in ids.iter().enumerate() {
            set.execute(params![rank as i64 + 1, id])?;
        }
        Ok(())
    })
}

pub fn get_sources() -> Result<Vec<Source>> {
    let sql = get_conn()?;
    let sources: Vec<Source> = sql
        .prepare_cached(&format!("SELECT {SOURCE_COLS} FROM sources"))?
        .query_map([], row_to_source)?
        .filter_map(Result::ok)
        .collect();
    Ok(sources)
}

pub fn get_enabled_sources_minimal() -> Result<Vec<i64>> {
    let sql = get_conn()?;
    Ok(sql
        .prepare_cached("SELECT id FROM sources WHERE enabled = 1")?
        .query_map([], |row| row.get(0))?
        .filter_map(Result::ok)
        .collect())
}

fn row_to_source(row: &Row) -> std::result::Result<Source, rusqlite::Error> {
    Ok(Source {
        id: row.get(0)?,
        name: row.get(1)?,
        username: row.get(2)?,
        password: row.get(3)?,
        url: row.get(4)?,
        source_type: row.get(5)?,
        url_origin: None,
        epg_url: row.get(6)?,
        enabled: row.get(7)?,
        user_agent: row.get(8)?,
        stream_user_agent: row.get(9)?,
        last_updated: row.get(10)?,
        import_live: row.get(11)?,
        import_movies: row.get(12)?,
        import_series: row.get(13)?,
        last_refresh_stats: row
            .get::<_, Option<Vec<u8>>>(14)?
            .and_then(|b| prost::Message::decode(b.as_slice()).ok()),
    })
}

pub fn get_source_from_id(source_id: i64) -> Result<Source> {
    let sql = get_conn()?;
    Ok(sql
        .prepare_cached(&format!("SELECT {SOURCE_COLS} FROM sources WHERE id = ?1"))?
        .query_row([source_id], row_to_source)?)
}

pub fn set_source_enabled(value: bool, source_id: i64) -> Result<()> {
    let sql = get_conn()?;
    sql.execute(
        r#"
        UPDATE sources
        SET enabled = ?
        WHERE id = ?
    "#,
        params![value, source_id],
    )?;
    Ok(())
}

pub fn do_tx<F, T>(f: F) -> Result<T>
where
    F: FnOnce(&Transaction) -> Result<T>,
{
    let mut sql = get_conn()?;
    let tx = sql.transaction()?;
    let result = f(&tx)?;
    tx.commit()?;
    Ok(result)
}

pub fn update_source(source: Source) -> Result<()> {
    do_tx(|tx| {
        tx.execute(
            r#"
        UPDATE sources
        SET username = ?, password = ?, url = ?, user_agent = ?, stream_user_agent = ?,
            import_live = ?, import_movies = ?, import_series = ?, epg_url = ?
        WHERE id = ?"#,
            params![
                source.username,
                source.password,
                source.url,
                source.user_agent,
                source.stream_user_agent,
                source.import_live,
                source.import_movies,
                source.import_series,
                source.epg_url,
                source.id
            ],
        )?;
        invalidate_matches(tx)
    })
}

// Playback trims at most one extra row. During a merge, two devices
// can have different SQLite IDs for the same titles, so break ties using
// the same keyed identities as the shared copy.
pub(crate) fn trim_history(tx: &Transaction, keys: &HashMap<i64, String>) -> Result<()> {
    let mut recent = tx
        .prepare_cached(
            "SELECT id,last_watched FROM channels WHERE last_watched IS NOT NULL
         ORDER BY last_watched DESC,id",
        )?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if recent.len() <= HISTORY_LIMIT {
        return Ok(());
    }
    if !keys.is_empty() {
        recent
            .sort_unstable_by_key(|(id, watched)| (std::cmp::Reverse(*watched), keys.get(id), *id));
    }
    let mut trim = tx.prepare_cached("UPDATE channels SET last_watched=NULL WHERE id=?")?;
    for (id, _) in recent.into_iter().skip(HISTORY_LIMIT) {
        trim.execute([id])?;
    }
    Ok(())
}

pub fn add_last_watched(id: i64) -> Result<()> {
    do_tx(|tx| {
        tx.execute(
            "UPDATE channels
             SET last_watched = CASE WHEN unwatched_at BETWEEN unixepoch() AND unixepoch()+86400
                                     THEN unwatched_at+1 ELSE unixepoch() END,
                 unwatched_at = CASE WHEN unwatched_at <= unixepoch()+86400 THEN unwatched_at END
             WHERE id = ?",
            [id],
        )?;
        trim_history(tx, &HashMap::new())
    })
}

/// Removes one channel from History.
pub fn remove_last_watched(id: i64) -> Result<()> {
    let sql = get_conn()?;
    sql.execute(
        "UPDATE channels SET last_watched = NULL, unwatched_at = CASE
            WHEN last_watched BETWEEN unixepoch() AND unixepoch()+86400 THEN last_watched
            ELSE unixepoch() END
         WHERE id = ? AND last_watched IS NOT NULL",
        params![id],
    )?;
    Ok(())
}

pub fn clear_history() -> Result<()> {
    let sql = get_conn()?;
    sql.execute(
        r#"
          UPDATE channels
          SET last_watched = NULL, unwatched_at = CASE
            WHEN last_watched BETWEEN unixepoch() AND unixepoch()+86400 THEN last_watched
            ELSE unixepoch() END
          WHERE last_watched IS NOT NULL
        "#,
        params![],
    )?;
    Ok(())
}

pub fn update_source_last_updated(source_id: i64) -> Result<()> {
    let sql = get_conn()?;
    sql.execute(
        "UPDATE sources SET last_updated = ? WHERE id = ?",
        params![chrono::Utc::now().timestamp(), source_id],
    )?;
    Ok(())
}

pub fn set_movie_position(channel_id: i64, movie_position: i64) -> Result<()> {
    let sql = get_conn()?;
    sql.execute(
        r#"
        INSERT INTO movie_positions (channel_id, position, updated_at)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(channel_id) DO UPDATE SET position = excluded.position,
            updated_at = CASE WHEN updated_at BETWEEN ?3 AND ?3+86400000
                              THEN updated_at+1 ELSE ?3 END
        "#,
        params![
            channel_id,
            movie_position,
            chrono::Utc::now().timestamp_millis()
        ],
    )?;
    Ok(())
}

pub fn get_movie_position(channel_id: i64) -> Result<Option<i64>> {
    let sql = get_conn()?;
    let position: Option<i64> = sql
        .query_row(
            r#"
        SELECT position
        FROM movie_positions
        WHERE channel_id = ?
        LIMIT 1
    "#,
            params!(channel_id),
            |row| row.get(0),
        )
        .optional()?;
    Ok(position)
}

pub fn get_whats_new() -> Result<Option<String>> {
    let sql = get_conn()?;
    let version: Option<String> = sql
        .query_row(
            r#"
        SELECT value 
        FROM settings
        WHERE key = ?
        LIMIT 1
    "#,
            params![LAST_SEEN_VERSION_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(version)
}

pub fn has_sources() -> Result<bool> {
    let sql = get_conn()?;
    Ok(sql
        .query_row("SELECT 1 FROM sources LIMIT 1", [], |row| {
            row.get::<_, u8>(0)
        })
        .optional()?
        .is_some())
}

pub fn set_refresh_stats(stats: &crate::generated_proto::RefreshStats) -> Result<()> {
    let sql = get_conn()?;
    sql.execute(
        "UPDATE sources SET last_refresh_stats = ? WHERE id = ?",
        params![prost::Message::encode_to_vec(stats), stats.source_id],
    )?;
    Ok(())
}

fn category_mode_column(media_type: u8) -> Result<&'static str> {
    match media_type {
        media_type::LIVESTREAM => Ok("category_mode_live"),
        media_type::MOVIE => Ok("category_mode_movies"),
        media_type::SERIE => Ok("category_mode_series"),
        _ => Err(anyhow!("invalid media type for categories")),
    }
}

pub fn get_source_categories(source_id: i64) -> Result<crate::generated_proto::CategoryList> {
    let sql = get_conn()?;
    let (live_mode, movies_mode, series_mode) = sql.query_row(
        "SELECT category_mode_live, category_mode_movies, category_mode_series FROM sources WHERE id = ?",
        params![source_id],
        |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i32>(1)?, r.get::<_, i32>(2)?)),
    )?;
    let categories = sql
        .prepare(
            "SELECT id, media_type, name, listed, stream_count FROM source_categories WHERE source_id = ? ORDER BY media_type, name",
        )?
        .query_map(params![source_id], |r| {
            Ok(crate::generated_proto::Category {
                id: r.get(0)?,
                media_type: r.get(1)?,
                name: r.get(2)?,
                listed: r.get(3)?,
                stream_count: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(crate::generated_proto::CategoryList {
        categories,
        live_mode,
        movies_mode,
        series_mode,
    })
}

/// Replaces the list and mode of one media type. Names not yet known are
/// stored too, so a list can be prepared before the first import (after
/// `save_source`).
pub fn set_source_categories(msg: crate::generated_proto::SetCategories) -> Result<()> {
    let media_type = msg.media_type as u8;
    let column = category_mode_column(media_type)?;
    do_tx(|tx| {
        tx.execute(
            &format!("UPDATE sources SET {column} = ? WHERE id = ?"),
            params![msg.mode, msg.source_id],
        )?;
        tx.execute(
            "UPDATE source_categories SET listed = 0 WHERE source_id = ? AND media_type = ?",
            params![msg.source_id, media_type],
        )?;
        let mut stmt = tx.prepare_cached(
            r#"
            INSERT INTO source_categories (source_id, media_type, name, listed)
            VALUES (?, ?, ?, 1)
            ON CONFLICT (source_id, media_type, name) DO UPDATE SET listed = 1
            "#,
        )?;
        for name in &msg.listed {
            stmt.execute(params![msg.source_id, media_type, name.trim()])?;
        }
        Ok(())
    })
}

#[cfg(test)]
pub(crate) fn memory_db() -> rusqlite::Connection {
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    migrations().to_latest(&mut db).unwrap();
    db
}

/// Tests: one migrated database (and temp dir) per test process.
#[cfg(test)]
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[cfg(test)]
pub fn test_lock() -> tokio::sync::MutexGuard<'static, ()> {
    TEST_LOCK.blocking_lock()
}
#[cfg(test)]
pub async fn test_lock_async() -> tokio::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().await
}

#[cfg(test)]
pub fn test_db() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let dir = std::env::temp_dir().join(format!("brentv-test-{}", std::process::id()));
        let _ = DB_PATH_OVERRIDE.set(dir.to_string_lossy().into_owned());
        let _ = crate::utils::TEMP_PATH.set(dir.to_string_lossy().into_owned());
        apply_migrations().unwrap();
    });
}

/// A source's category rules, loaded once per refresh for per-stream checks.
pub struct CategoryRules {
    include: [bool; 3],
    listed: [std::collections::HashSet<String>; 3],
}

impl CategoryRules {
    pub fn load(source_id: i64) -> Result<Self> {
        let list = get_source_categories(source_id)?;
        let mut listed: [std::collections::HashSet<String>; 3] = Default::default();
        for c in list.categories {
            if c.listed && c.media_type < 3 {
                listed[c.media_type as usize].insert(c.name);
            }
        }
        let include = [list.live_mode, list.movies_mode, list.series_mode].map(|m| m == 1);
        Ok(Self { include, listed })
    }

    /// Whether a stream of media type `mt` in category `name` is imported:
    /// include mode takes listed names only, exclude mode skips them.
    pub fn allows(&self, mt: u8, name: Option<&str>) -> bool {
        let listed = name.is_some_and(|n| self.listed[mt as usize].contains(n));
        listed == self.include[mt as usize]
    }
}

pub fn sync_categories(
    tx: &Transaction,
    source: i64,
    mt: u8,
    categories: &[(String, Option<String>, Option<u32>)],
    preserve_counts: bool,
) -> Result<()> {
    tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS seen_categories(name TEXT PRIMARY KEY); DELETE FROM seen_categories;")?;
    let mut upsert = tx.prepare_cached(
        "INSERT INTO source_categories(source_id, media_type, name, ext_id, stream_count)
         VALUES (?, ?, ?, ?, ?) ON CONFLICT(source_id, media_type, name) DO UPDATE SET
         ext_id=excluded.ext_id, stream_count=CASE WHEN ?6 THEN stream_count ELSE excluded.stream_count END
         WHERE ext_id IS NOT excluded.ext_id OR (NOT ?6 AND stream_count IS NOT excluded.stream_count)"
    )?;
    let mut seen = tx.prepare_cached("INSERT OR IGNORE INTO seen_categories VALUES (?)")?;
    for (name, id, count) in categories {
        upsert.execute(params![source, mt, name, id, count, preserve_counts])?;
        seen.execute([name])?;
    }
    // Keep absent categories only when the user has an explicit rule for them.
    tx.execute("DELETE FROM source_categories WHERE source_id=? AND media_type=? AND listed=0 AND name NOT IN (SELECT name FROM seen_categories)", params![source,mt])?;
    tx.execute("UPDATE source_categories SET ext_id=NULL, stream_count=NULL
                WHERE source_id=? AND media_type=? AND listed=1 AND (ext_id IS NOT NULL OR stream_count IS NOT NULL)
                AND name NOT IN (SELECT name FROM seen_categories)", params![source,mt])?;
    Ok(())
}

fn invalidate_matches(tx: &Transaction) -> Result<()> {
    tx.execute("DELETE FROM settings WHERE key=?", [SYNC_UNMATCHED])?;
    Ok(())
}

pub struct ChannelInput<'a> {
    pub name: &'a str,
    pub group_id: Option<i64>,
    pub image: Option<&'a str>,
    pub url: Option<&'a str>,
    pub source_id: i64,
    pub media_type: u8,
    pub stream_id: Option<i64>,
    pub tv_archive: Option<bool>,
    pub archive_days: Option<u32>,
    pub epg_id: Option<&'a str>,
}

struct Fingerprint {
    h1: u64,
    h2: u64,
}

impl Fingerprint {
    fn new() -> Self {
        Self {
            h1: 0xcbf2_9ce4_8422_2325,
            h2: 0x9e37_79b9_7f4a_7c15,
        }
    }

    #[inline]
    fn mix_byte(&mut self, b: u8) {
        self.h1 ^= b as u64;
        self.h1 = self.h1.wrapping_mul(0x0000_0100_0000_01b3);
        self.h2 = self.h2.rotate_left(7) ^ (b as u64);
        self.h2 = self.h2.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }

    #[inline]
    fn feed_slice(&mut self, bytes: &[u8]) {
        for &b in &(bytes.len() as u64).to_le_bytes() {
            self.mix_byte(b);
        }
        for &b in bytes {
            self.mix_byte(b);
        }
    }

    #[inline]
    fn feed_opt_bytes(&mut self, v: Option<&[u8]>) {
        match v {
            None => self.mix_byte(0),
            Some(b) => {
                self.mix_byte(1);
                self.feed_slice(b);
            }
        }
    }

    #[inline]
    fn feed_val_text(&mut self, v: rusqlite::types::ValueRef<'_>) {
        match v {
            rusqlite::types::ValueRef::Null => self.mix_byte(0),
            rusqlite::types::ValueRef::Text(b) => {
                self.mix_byte(1);
                self.feed_slice(b);
            }
            _ => self.mix_byte(2),
        }
    }

    #[inline]
    fn feed_opt_i64(&mut self, v: Option<i64>) {
        match v {
            None => self.mix_byte(0),
            Some(n) => {
                self.mix_byte(1);
                for &b in &n.to_le_bytes() {
                    self.mix_byte(b);
                }
            }
        }
    }

    #[inline]
    fn finish(self) -> u128 {
        ((self.h1 as u128) << 64) | (self.h2 as u128)
    }
}

fn fingerprint_input(
    input: &ChannelInput<'_>,
    position: i64,
    quality: u8,
    alt_key: Option<&str>,
) -> u128 {
    let mut fp = Fingerprint::new();
    fp.feed_opt_bytes(Some(input.name.as_bytes()));
    fp.feed_opt_i64(input.group_id);
    fp.feed_opt_bytes(input.image.map(str::as_bytes));
    fp.feed_opt_bytes(input.url.map(str::as_bytes));
    fp.mix_byte(input.media_type);
    fp.feed_opt_i64(input.stream_id);
    fp.feed_opt_i64(input.tv_archive.map(i64::from));
    fp.feed_opt_i64(Some(position));
    fp.feed_opt_i64(Some(quality as i64));
    fp.feed_opt_bytes(alt_key.map(str::as_bytes));
    fp.feed_opt_i64(input.archive_days.map(i64::from));
    fp.feed_opt_bytes(input.epg_id.map(str::as_bytes));
    fp.finish()
}

fn fingerprint_sqlite_row(r: &Row<'_>, media_type: u8) -> rusqlite::Result<u128> {
    let mut fp = Fingerprint::new();
    fp.feed_val_text(r.get_ref(3)?);
    fp.feed_opt_i64(r.get(4)?);
    fp.feed_val_text(r.get_ref(5)?);
    fp.feed_val_text(r.get_ref(6)?);
    fp.mix_byte(media_type);
    fp.feed_opt_i64(r.get(7)?);
    fp.feed_opt_i64(r.get(8)?);
    fp.feed_opt_i64(r.get(9)?);
    fp.feed_opt_i64(r.get(10)?);
    fp.feed_val_text(r.get_ref(11)?);
    fp.feed_opt_i64(r.get(12)?);
    fp.feed_val_text(r.get_ref(13)?);
    Ok(fp.finish())
}

struct ExistingRow {
    id: i64,
    media_type: u8,
    fingerprint: u128,
    seen: bool,
}

/// Diff-based catalog refresh state: avoids SQL writes for unchanged rows,
/// defers secondary index creation on an empty catalog, and skips redundant
/// `ANALYZE` and empty-table header/override work.
pub struct RefreshState {
    source_id: i64,
    empty_catalog: bool,
    existing: HashMap<String, ExistingRow>,
    existing_headers: HashSet<i64>,
    legacy_by_mt: [bool; 3],
    legacy_ids: [Vec<i64>; 3],
    loaded_series: Vec<i64>,
    has_rows: [bool; 3],
    seen_by_mt: [Vec<i64>; 3],
    dirty: bool,
    deleted_any: bool,
    alt_buf: String,
    alt_spans: Vec<(usize, usize)>,
}

impl RefreshState {
    pub fn begin(tx: &Transaction, source_id: i64) -> Result<Self> {
        invalidate_matches(tx)?;
        let empty_catalog: bool = tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM channels LIMIT 1)",
            [],
            |r| r.get(0),
        )?;
        let mut state = Self {
            source_id,
            empty_catalog,
            existing: HashMap::new(),
            existing_headers: HashSet::new(),
            legacy_by_mt: [false; 3],
            legacy_ids: Default::default(),
            loaded_series: Vec::new(),
            has_rows: [false; 3],
            seen_by_mt: Default::default(),
            dirty: false,
            deleted_any: false,
            alt_buf: String::with_capacity(64),
            alt_spans: Vec::with_capacity(8),
        };
        if empty_catalog {
            tx.execute_batch(DEFERRED_INDEX_DROPS)?;
            return Ok(state);
        }
        {
            let mut hstmt = tx.prepare_cached(
                "SELECT h.channel_id FROM channel_http_headers h JOIN channels c ON c.id = h.channel_id WHERE c.source_id = ?1",
            )?;
            let mut hrows = hstmt.query([source_id])?;
            while let Some(r) = hrows.next()? {
                state.existing_headers.insert(r.get(0)?);
            }
        }
        {
            let mut stmt = tx.prepare_cached(
                "SELECT id, ext_key, media_type, name, group_id, image, url, stream_id,
                        tv_archive, position, quality, alt_key, archive_days, epg_id, episodes_loaded
                 FROM channels
                 WHERE source_id = ?1 AND series_id IS NULL",
            )?;
            let mut rows = stmt.query([source_id])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let mt: u8 = r.get(2)?;
                if mt < 3 {
                    state.has_rows[mt as usize] = true;
                }
                if mt == media_type::SERIE && r.get::<_, i64>(14)? != 0 {
                    state.loaded_series.push(id);
                }
                match r.get_ref(1)? {
                    rusqlite::types::ValueRef::Text(b) => {
                        let key = std::str::from_utf8(b)?.to_owned();
                        let fingerprint = fingerprint_sqlite_row(r, mt)?;
                        state.existing.insert(
                            key,
                            ExistingRow {
                                id,
                                media_type: mt,
                                fingerprint,
                                seen: false,
                            },
                        );
                    }
                    _ => {
                        if mt < 3 {
                            state.legacy_by_mt[mt as usize] = true;
                            state.legacy_ids[mt as usize].push(id);
                        }
                    }
                }
            }
        }
        Ok(state)
    }

    pub fn has_media_rows(&self, mt: u8) -> bool {
        (mt as usize) < 3 && self.has_rows[mt as usize]
    }

    pub fn upsert(
        &mut self,
        tx: &Transaction,
        input: &ChannelInput<'_>,
        key: &str,
        position: usize,
    ) -> Result<i64> {
        let (quality, alt_key) = if input.media_type == media_type::LIVESTREAM {
            crate::alt::alt_info_with_scratch(input.name, &mut self.alt_buf, &mut self.alt_spans)
        } else {
            (0, None)
        };
        let pos_i64 = position as i64;

        if self.empty_catalog {
            self.dirty = true;
            let mut stmt = tx.prepare_cached(
                "INSERT INTO channels(name,group_id,image,url,source_id,media_type,stream_id,tv_archive,favorite,ext_key,position,quality,alt_key,series_id,season_id,episode_num,archive_days,epg_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9,?10,?11,?12,NULL,NULL,NULL,?13,?14)",
            )?;
            stmt.execute(params![
                input.name,
                input.group_id,
                input.image,
                input.url,
                input.source_id,
                input.media_type,
                input.stream_id,
                input.tv_archive,
                key,
                pos_i64,
                quality,
                alt_key,
                input.archive_days,
                input.epg_id,
            ])?;
            return Ok(tx.last_insert_rowid());
        }

        let fp = fingerprint_input(input, pos_i64, quality, alt_key.as_deref());
        if let Some(ex) = self.existing.get_mut(key) {
            ex.seen = true;
            let id = ex.id;
            if (input.media_type as usize) < 3 && self.legacy_by_mt[input.media_type as usize] {
                self.seen_by_mt[input.media_type as usize].push(id);
            }
            if ex.fingerprint == fp && ex.media_type == input.media_type {
                return Ok(id);
            }
            ex.fingerprint = fp;
            ex.media_type = input.media_type;
            self.dirty = true;
            let mut stmt = tx.prepare_cached(
                "UPDATE channels
                 SET name=?1, group_id=?2, image=?3, url=?4, media_type=?5, stream_id=?6,
                     tv_archive=?7, position=?8, quality=?9, alt_key=?10, archive_days=?11, epg_id=?12
                 WHERE id=?13",
            )?;
            stmt.execute(params![
                input.name,
                input.group_id,
                input.image,
                input.url,
                input.media_type,
                input.stream_id,
                input.tv_archive,
                pos_i64,
                quality,
                alt_key,
                input.archive_days,
                input.epg_id,
                id,
            ])?;
            return Ok(id);
        }

        self.dirty = true;
        let mut stmt = tx.prepare_cached(
            "INSERT INTO channels(name,group_id,image,url,source_id,media_type,stream_id,tv_archive,favorite,ext_key,position,quality,alt_key,series_id,season_id,episode_num,archive_days,epg_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9,?10,?11,?12,NULL,NULL,NULL,?13,?14)",
        )?;
        stmt.execute(params![
            input.name,
            input.group_id,
            input.image,
            input.url,
            input.source_id,
            input.media_type,
            input.stream_id,
            input.tv_archive,
            key,
            pos_i64,
            quality,
            alt_key,
            input.archive_days,
            input.epg_id,
        ])?;
        let id = tx.last_insert_rowid();
        if (input.media_type as usize) < 3 && self.legacy_by_mt[input.media_type as usize] {
            self.seen_by_mt[input.media_type as usize].push(id);
        }
        Ok(id)
    }

    pub fn sync_channel_headers(
        &mut self,
        tx: &Transaction,
        id: i64,
        headers: Option<ChannelHttpHeaders>,
    ) -> Result<()> {
        if self.existing_headers.remove(&id) {
            tx.prepare_cached("DELETE FROM channel_http_headers WHERE channel_id = ?1")?
                .execute([id])?;
        }
        if let Some(mut headers) = headers {
            headers.channel_id = Some(id);
            insert_channel_headers(tx, headers)?;
        }
        Ok(())
    }

    pub fn finish_type(&mut self, tx: &Transaction, mt: u8) -> Result<()> {
        if self.empty_catalog {
            return Ok(());
        }
        let mt_idx = mt as usize;
        if mt_idx < 3 && self.legacy_by_mt[mt_idx] {
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS refresh_seen(id INTEGER PRIMARY KEY); DELETE FROM refresh_seen;",
            )?;
            {
                let mut ins =
                    tx.prepare_cached("INSERT OR IGNORE INTO refresh_seen VALUES (?1)")?;
                for &id in &self.seen_by_mt[mt_idx] {
                    ins.execute([id])?;
                }
            }
            adopt_legacy_duplicates(tx, self.source_id, mt)?;
        }

        let mut del_stmt = None;
        let mut deleted_this_mt = false;
        if mt_idx < 3 {
            for &id in &self.legacy_ids[mt_idx] {
                if del_stmt.is_none() {
                    del_stmt = Some(tx.prepare_cached("DELETE FROM channels WHERE id = ?1")?);
                }
                del_stmt.as_mut().unwrap().execute([id])?;
                deleted_this_mt = true;
            }
        }
        for ex in self.existing.values() {
            if !ex.seen && ex.media_type == mt {
                if del_stmt.is_none() {
                    del_stmt = Some(tx.prepare_cached("DELETE FROM channels WHERE id = ?1")?);
                }
                del_stmt.as_mut().unwrap().execute([ex.id])?;
                deleted_this_mt = true;
            }
        }
        if deleted_this_mt {
            self.dirty = true;
            self.deleted_any = true;
        }

        if mt == media_type::SERIE {
            if !self.loaded_series.is_empty() {
                let mut reset =
                    tx.prepare_cached("UPDATE channels SET episodes_loaded = 0 WHERE id = ?1")?;
                for &sid in &self.loaded_series {
                    reset.execute([sid])?;
                }
            }
            let has_episodes: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM channels WHERE series_id IS NOT NULL LIMIT 1)",
                [],
                |r| r.get(0),
            )?;
            if has_episodes {
                let n = tx.execute("DELETE FROM channels AS e WHERE source_id=? AND series_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM channels s WHERE s.source_id=e.source_id AND s.media_type=2 AND s.ext_key='2:'||e.series_id)", [self.source_id])?;
                if n > 0 {
                    self.deleted_any = true;
                    self.dirty = true;
                }
            }
            let has_seasons: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM seasons WHERE source_id = ?1 LIMIT 1)",
                [self.source_id],
                |r| r.get(0),
            )?;
            if has_seasons {
                tx.execute("DELETE FROM seasons AS e WHERE source_id=? AND NOT EXISTS (SELECT 1 FROM channels s WHERE s.source_id=e.source_id AND s.media_type=2 AND s.ext_key='2:'||e.series_id)", [self.source_id])?;
            }
        }
        Ok(())
    }

    pub fn finish_refresh(self, tx: &Transaction) -> Result<()> {
        if self.empty_catalog {
            tx.execute_batch(DEFERRED_INDEX_CREATES)?;
        }
        // Keep dated removals too. Otherwise an old sync could restore the
        // star when the provider lists this category again.
        tx.execute("DELETE FROM groups WHERE source_id=? AND favorite=0 AND favorite_at IS NULL AND hidden=0 AND NOT EXISTS (SELECT 1 FROM channels WHERE group_id=groups.id)", [self.source_id])?;
        if self.deleted_any {
            for table in ["movie_positions", "channel_http_headers"] {
                tx.execute(&format!("DELETE FROM {table} WHERE NOT EXISTS (SELECT 1 FROM channels WHERE id={table}.channel_id)"), [])?;
            }
        }
        if self.dirty || self.empty_catalog {
            tx.execute_batch("ANALYZE channels; ANALYZE groups;")?;
        }
        crate::alt::apply_overrides(tx, self.source_id)
    }
}

fn adopt_legacy_duplicates(tx: &Transaction, source: i64, mt: u8) -> Result<()> {
    // Include the adopted row in each comparison, so an older duplicate
    // cannot undo a removal or replace a more recent rewind.
    tx.execute(
        "WITH candidates AS (
            SELECT c.id, COALESCE(d.favorite,0) AS fav, d.favorite_at,
                MAX(d.last_watched) OVER (PARTITION BY c.id) AS watched,
                MAX(d.unwatched_at) OVER (PARTITION BY c.id) AS removed,
                ROW_NUMBER() OVER (PARTITION BY c.id ORDER BY d.favorite_at DESC,
                    (d.favorite_at IS NOT NULL AND COALESCE(d.favorite,0)=0) DESC,
                    d.favorite DESC) AS choice
            FROM channels c JOIN channels d
              ON d.source_id=c.source_id AND d.media_type=c.media_type AND d.name=c.name
            WHERE c.source_id=? AND c.media_type=? AND c.id IN (SELECT id FROM refresh_seen)
              AND (d.id=c.id OR (d.ext_key IS NULL AND d.series_id IS NULL)))
         UPDATE channels AS c SET favorite=x.fav, favorite_at=x.favorite_at,
             last_watched=CASE WHEN x.removed IS NULL OR x.watched>x.removed THEN x.watched END,
             unwatched_at=x.removed
         FROM candidates x WHERE c.id=x.id AND x.choice=1",
        params![source, mt],
    )?;
    tx.execute(
        "INSERT INTO movie_positions(channel_id,position,updated_at)
         SELECT c.id,p.position,p.updated_at FROM channels c
         JOIN channels d ON d.source_id=c.source_id AND d.media_type=c.media_type AND d.name=c.name
         JOIN movie_positions p ON p.channel_id=d.id
         WHERE c.source_id=? AND c.media_type=? AND c.id IN (SELECT id FROM refresh_seen)
           AND d.ext_key IS NULL AND d.series_id IS NULL
         ON CONFLICT(channel_id) DO UPDATE SET position=excluded.position, updated_at=excluded.updated_at
         WHERE (COALESCE(excluded.updated_at,0),excluded.position) >
               (COALESCE(movie_positions.updated_at,0),movie_positions.position)",
        params![source, mt],
    )?;
    Ok(())
}

pub fn begin_refresh(tx: &Transaction) -> Result<()> {
    // The same transaction covers M3U, Xtream and lazy episode imports.
    invalidate_matches(tx)?;
    tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS refresh_seen(id INTEGER PRIMARY KEY); DELETE FROM refresh_seen;")?;
    Ok(())
}

pub fn upsert_channel(
    tx: &Transaction,
    channel: &Channel,
    key: &str,
    position: usize,
) -> Result<i64> {
    let mut stmt = tx.prepare_cached("INSERT INTO channels(name,group_id,image,url,source_id,media_type,stream_id,tv_archive,favorite,ext_key,position,quality,alt_key,series_id,season_id,episode_num,archive_days,epg_id) VALUES (?,?,?,?,?,?,?,?,0,?,?,?,?,?,?,?,?,?) ON CONFLICT(source_id,ext_key) WHERE ext_key IS NOT NULL DO UPDATE SET name=excluded.name,group_id=excluded.group_id,image=excluded.image,url=excluded.url,media_type=excluded.media_type,stream_id=excluded.stream_id,tv_archive=excluded.tv_archive,position=excluded.position,quality=excluded.quality,alt_key=excluded.alt_key,series_id=excluded.series_id,season_id=excluded.season_id,episode_num=excluded.episode_num,archive_days=excluded.archive_days,epg_id=excluded.epg_id WHERE (channels.name,channels.group_id,channels.image,channels.url,channels.media_type,channels.stream_id,channels.tv_archive,channels.position,channels.quality,channels.alt_key,channels.series_id,channels.season_id,channels.episode_num,channels.archive_days,channels.epg_id) IS NOT (excluded.name,excluded.group_id,excluded.image,excluded.url,excluded.media_type,excluded.stream_id,excluded.tv_archive,excluded.position,excluded.quality,excluded.alt_key,excluded.series_id,excluded.season_id,excluded.episode_num,excluded.archive_days,excluded.epg_id) RETURNING id")?;
    let (quality, alt_key) = if channel.media_type == media_type::LIVESTREAM {
        crate::alt::alt_info(&channel.name)
    } else {
        (0, None)
    };
    let id = stmt
        .query_row(
            params![
                channel.name,
                channel.group_id,
                channel.image,
                channel.url,
                channel.source_id,
                channel.media_type,
                channel.stream_id,
                channel.tv_archive,
                key,
                position as i64,
                quality,
                alt_key,
                channel.series_id,
                channel.season_id,
                channel.episode_num,
                channel.archive_days,
                channel.epg_id,
            ],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    // A no-op conflict returns no row; retain the existing identity without
    // rewriting every secondary index on an unchanged catalogue refresh.
    let id = match id {
        Some(id) => id,
        None => tx
            .prepare_cached("SELECT id FROM channels WHERE source_id=? AND ext_key=?")?
            .query_row(params![channel.source_id, key], |r| r.get(0))?,
    };
    tx.prepare_cached("INSERT OR IGNORE INTO refresh_seen VALUES (?)")?
        .execute([id])?;
    Ok(id)
}

pub fn failed_stats(
    source: &Source,
    error: &anyhow::Error,
) -> crate::generated_proto::RefreshStats {
    let secrets: Vec<&str> = [&source.username, &source.password]
        .into_iter()
        .filter_map(|s| s.as_deref())
        .collect();
    let error = crate::redact::error(error, &secrets);
    crate::generated_proto::RefreshStats {
        source_id: source.id.unwrap_or_default(),
        error: Some(error.clone()),
        types: (0..3)
            .map(|mt| crate::generated_proto::MediaTypeStats {
                media_type: mt as u32,
                enabled: source.imports(mt),
                failed: source.imports(mt),
                error: source.imports(mt).then(|| error.clone()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "../tests/refresh/mod.rs"]
mod refresh_tests;

fn visibility(filters: &Filters, group: bool) -> String {
    let hidden = if group {
        "hidden=1"
    } else {
        "(hidden=1 OR EXISTS (SELECT 1 FROM groups g WHERE g.id=channels.group_id AND g.hidden=1) OR EXISTS (SELECT 1 FROM channels parent WHERE parent.source_id=channels.source_id AND parent.ext_key='2:'||channels.series_id AND (parent.hidden=1 OR EXISTS (SELECT 1 FROM groups g WHERE g.id=parent.group_id AND g.hidden=1))))"
    };
    if filters.hidden_only {
        format!(" AND {hidden}")
    } else if filters.include_hidden {
        String::new()
    } else {
        format!(" AND NOT ({hidden})")
    }
}
pub fn set_hidden(id: i64, hidden: bool, group: bool) -> Result<()> {
    get_conn()?.execute(
        if group {
            "UPDATE groups SET hidden=? WHERE id=?"
        } else {
            "UPDATE channels SET hidden=? WHERE id=?"
        },
        params![hidden, id],
    )?;
    Ok(())
}
pub fn restore_all_hidden() -> Result<()> {
    do_tx(|tx| {
        tx.execute("UPDATE channels SET hidden=0 WHERE hidden=1", [])?;
        tx.execute("UPDATE groups SET hidden=0 WHERE hidden=1", [])?;
        Ok(())
    })
}
