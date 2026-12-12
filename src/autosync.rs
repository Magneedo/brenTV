//! Optional automatic sync through a server the user chooses.
//!
//! The server keeps one encrypted copy of the shared activity per sync
//! number, at `<server>/<mailbox>`. The mailbox name is derived from the
//! number, so the server never sees the number, titles or activity. A device
//! downloads the copy, merges it, and uploads the result when it differs.
//! A plain PUT can race another device. Local activity is retained so the
//! device whose upload was overwritten can contribute it on its next run.
use crate::generated_proto::AutoSync;
use crate::sql;
use crate::sync::{self, State};
use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{OptionalExtension, Transaction};
use std::collections::HashMap;
use std::time::Duration;

const SERVER: &str = "autoSyncServer";
const CODE: &str = "autoSyncCode";
const LAST: &str = "autoSyncLast";
const ERROR: &str = "autoSyncError";
const HEADER: &[u8] = b"brenTV-mailbox-1";
// Bounds both directions; the sync file uses the same limit.
const MAX: usize = 8 * 1024 * 1024;
const PAD: usize = 4096;

static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn mailbox(code: &[u8; 16]) -> String {
    sync::key(code, b"brenTV mailbox v1").as_ref()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn seal(code: &[u8; 16], state: &State) -> Result<Vec<u8>> {
    let id = mailbox(code);
    let key = sync::cipher(code, b"brenTV mailbox key v1");
    sync::seal(&key, HEADER, &[HEADER, id.as_bytes()].concat(), state, PAD)
}

fn open(code: &[u8; 16], data: &mut [u8]) -> Result<State> {
    let id = mailbox(code);
    let key = sync::cipher(code, b"brenTV mailbox key v1");
    sync::open(&key, HEADER, &[HEADER, id.as_bytes()].concat(), data)
}

/// HTTPS only, apart from loopback for local testing. No credentials,
/// query or fragment; the address names a folder.
fn server_url(raw: &str) -> Result<reqwest::Url> {
    let raw = raw.trim();
    ensure!(raw.len() <= 512, "Server address is too long");
    let mut url = reqwest::Url::parse(raw).map_err(|_| anyhow!("Enter a full https:// address"))?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "The server address must start with https://"
    );
    ensure!(
        !host.is_empty()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter the server address without a password, query or #"
    );
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn client(url: &reqwest::Url) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder();
    if url.scheme() == "http" {
        // Never send a loopback test request through an external proxy.
        builder = builder.no_proxy();
    }
    Ok(builder
        .user_agent("brenTV")
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .https_only(url.scheme() == "https")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()?)
}

pub fn status() -> Result<AutoSync> {
    // Avoid loading the entire DVR and download queues on every sync.
    let conn = sql::get_conn()?;
    let map = conn
        .prepare_cached(
            "SELECT key,value FROM settings WHERE key IN (?1,?2,?3,?4) AND value IS NOT NULL",
        )?
        .query_map([SERVER, CODE, LAST, ERROR], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(AutoSync {
        server: map.get(SERVER).cloned().unwrap_or_default(),
        code: map.get(CODE).cloned().unwrap_or_default(),
        last_sync: map.get(LAST).and_then(|s| s.parse().ok()).unwrap_or(0),
        error: map.get(ERROR).cloned(),
        ..Default::default()
    })
}

/// Reads the setup, or saves a new one. Changing it clears the last result.
pub async fn setup(request: AutoSync) -> Result<AutoSync> {
    if request.update {
        // After this returns, no old exchange can write to SQLite or PUT.
        let _guard = RUNNING.lock().await;
        let values = if request.server.trim().is_empty() {
            ensure!(
                !request.new_code && request.code.is_empty(),
                "Enter the sync server address"
            );
            [None, None]
        } else {
            let server = server_url(&request.server)?;
            let code = if request.new_code {
                sync::new_code()?
            } else {
                sync::parse_code(request.code.trim())
                    .map_err(|_| anyhow!("Enter the 39-digit sync number"))?
            };
            [Some(server.to_string()), Some(sync::show_code(&code))]
        };
        let [server, code] = values;
        sql::update_settings(HashMap::from([
            (SERVER.to_string(), server),
            (CODE.to_string(), code),
            (LAST.to_string(), None),
            (ERROR.to_string(), None),
            (sql::SYNC_UNMATCHED.to_string(), None),
        ]))?;
    }
    status()
}

/// Syncs once if set up and records the result. Never fails for a network or
/// server problem; those are reported in `error`.
pub async fn run() -> Result<AutoSync> {
    let _one_at_a_time = RUNNING.lock().await;
    let setup = status()?;
    if setup.server.is_empty() {
        return Ok(setup);
    }
    let server = server_url(&setup.server)?;
    let code = sync::parse_code(&setup.code)?;
    let mut changed = false;
    let outcome = exchange(&server, &code, &mut changed).await;
    let mut values = HashMap::new();
    match &outcome {
        Ok(_) => {
            let now = chrono::Utc::now().timestamp().to_string();
            values.insert(LAST.to_string(), Some(now));
            values.insert(ERROR.to_string(), None);
        }
        Err(e) => {
            values.insert(ERROR.to_string(), Some(e.to_string()));
        }
    }
    sql::update_settings(values)?;
    let mut result = status()?;
    result.changed = changed;
    Ok(result)
}

async fn exchange(server: &reqwest::Url, code: &[u8; 16], changed: &mut bool) -> Result<()> {
    let url = server.join(&mailbox(code))?;
    let client = client(server)?;
    let reply = client
        .get(url.clone())
        .send()
        .await
        .map_err(|e| anyhow!("Could not reach the sync server: {}", e.without_url()))?;
    let remote = match reply.status() {
        reqwest::StatusCode::NOT_FOUND => None,
        status if status.is_success() => {
            let mut data = body(reply).await?;
            Some(open(code, &mut data).map_err(|_| {
                anyhow!(
                    "The server's copy could not be read. Check the sync number on each device."
                )
            })?)
        }
        status => bail!("The sync server answered {}", status.as_u16()),
    };
    let code_copy = *code;
    let (upload, merged) = tokio::task::spawn_blocking(move || {
        sql::do_tx(|tx| {
            let (combined, changed) = reconcile(tx, &code_copy, remote.as_ref())?;
            let upload = (remote.as_ref() != Some(&combined))
                .then(|| seal(&code_copy, &combined))
                .transpose()?;
            Ok((upload, changed))
        })
    })
    .await
    .context("Sync stopped")??;
    // The database transaction has committed even if the network now fails.
    *changed = merged;
    if let Some(upload) = upload {
        let status = client
            .put(url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(upload)
            .send()
            .await
            .map_err(|e| anyhow!("Could not reach the sync server: {}", e.without_url()))?
            .status();
        if matches!(status.as_u16(), 403 | 404) {
            bail!(
                "The sync server refused the upload ({}). Check the address and whether this sync number is allowed.",
                status.as_u16()
            );
        }
        ensure!(
            status.is_success(),
            "The sync server refused the upload ({})",
            status.as_u16()
        );
    }
    Ok(())
}

fn activity(tx: &rusqlite::Transaction, code: &[u8; 16]) -> Result<State> {
    let mut state = sync::snapshot(tx, code)?;
    // Favorite order belongs to each device. Different local ranks must not
    // keep replacing an otherwise identical server copy.
    for entry in state.values_mut() {
        entry.favorite = i64::from(entry.favorite > 0);
    }
    Ok(state)
}

// Keep one digest of the shared records that a full pass could not apply.
// The sorted, already keyed identities do not reveal titles or source details.
// Include their activity so even a new save on an unmatched item is retried.
fn unmatched(remote: &State, local: &State) -> Result<Option<String>> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use ring::digest::{SHA256, digest};
    let missing: Vec<_> = remote
        .iter()
        .filter(|(k, _)| !local.contains_key(*k))
        .collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let hash = digest(&SHA256, &serde_json::to_vec(&missing)?);
    Ok(Some(URL_SAFE_NO_PAD.encode(hash.as_ref())))
}

fn needs_merge(tx: &Transaction, remote: &State, local: &State) -> Result<bool> {
    if remote.iter().any(|(k, item)| {
        local
            .get(k)
            .is_some_and(|existing| existing != item && existing.resolved(item) != *existing)
    }) {
        return Ok(true);
    }
    let Some(missing) = unmatched(remote, local)? else {
        return Ok(false);
    };
    let cached: Option<String> = tx
        .query_row(
            "SELECT value FROM settings WHERE key=? AND value IS NOT NULL",
            [sql::SYNC_UNMATCHED],
            |r| r.get(0),
        )
        .optional()?;
    Ok(cached.as_ref() != Some(&missing))
}

fn reconcile(
    tx: &rusqlite::Transaction,
    code: &[u8; 16],
    remote: Option<&State>,
) -> Result<(State, bool)> {
    let before = activity(tx, code)?;
    let Some(remote) = remote else {
        return Ok((combine(State::new(), before), false));
    };
    if remote == &before {
        return Ok((before, false));
    }
    let mut changed = false;
    let local = if needs_merge(tx, remote, &before)? {
        sync::merge(tx, code, remote, true)?;
        let after = activity(tx, code)?;
        if let Some(missing) = unmatched(remote, &after)? {
            tx.execute(
                "INSERT INTO settings(key,value) VALUES(?,?)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value
                 WHERE value IS NOT excluded.value",
                [sql::SYNC_UNMATCHED, &missing],
            )?;
        }
        changed = after != before;
        after
    } else {
        before
    };
    Ok((combine(remote.clone(), local), changed))
}

/// Everything this device shares, plus what other devices shared that this
/// device can't match (another source, or episodes not loaded here yet).
fn combine(mut remote: State, local: State) -> State {
    remote.extend(local);
    // Bound History even for items with a saved position or favorite.
    // Stable sorting preserves the shared key order on equal timestamps.
    let mut watched: Vec<_> = remote
        .values_mut()
        .filter(|e| e.watched.is_some())
        .collect();
    if watched.len() > sql::HISTORY_LIMIT {
        watched.sort_by_key(|e| std::cmp::Reverse(e.watched));
        for e in watched.into_iter().skip(sql::HISTORY_LIMIT) {
            e.watched = None;
        }
        remote.retain(|_, e| {
            e.watched.is_some()
                || e.favorite > 0
                || e.favorite_at.is_some()
                || e.unwatched.is_some()
                || e.seconds.is_some()
        });
    }
    remote
}

async fn body(mut reply: reqwest::Response) -> Result<Vec<u8>> {
    let too_big = || anyhow!("The server's copy is too large");
    if reply.content_length().is_some_and(|n| n > MAX as u64) {
        return Err(too_big());
    }
    let mut out = Vec::new();
    while let Some(chunk) = reply
        .chunk()
        .await
        .map_err(|e| anyhow!("Could not reach the sync server: {}", e.without_url()))?
    {
        if out.len() + chunk.len() > MAX {
            return Err(too_big());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::Entry;
    use rusqlite::params;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn entry(watched: Option<i64>) -> Entry {
        Entry {
            favorite: 0,
            watched,
            seconds: None,
            position_at: None,
            favorite_at: None,
            unwatched: None,
        }
    }

    #[test]
    fn server_addresses() {
        let ok = |s: &str| server_url(s).unwrap().to_string();
        assert_eq!(
            ok(" https://example.com/tv-sync "),
            "https://example.com/tv-sync/"
        );
        assert_eq!(ok("http://127.0.0.1:8080/s/"), "http://127.0.0.1:8080/s/");
        assert_eq!(ok("http://[::1]/s"), "http://[::1]/s/");
        for bad in [
            "http://example.com/s",
            "ftp://example.com/",
            "https://user:pw@example.com/",
            "https://example.com/?a=1",
            "https://example.com/#x",
            "example.com",
            "",
        ] {
            assert!(server_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn copies_are_bound_to_the_number() {
        let (code, other) = ([1; 16], [2; 16]);
        let mut state = State::new();
        state.insert(
            "k".into(),
            Entry {
                favorite: 1,
                favorite_at: Some(4),
                ..entry(Some(5))
            },
        );
        let blob = seal(&code, &state).unwrap();
        assert_eq!((blob.len() - HEADER.len() - 12 - 16) % PAD, 0);
        assert!(open(&code, &mut blob.clone()).unwrap() == state);
        assert!(open(&other, &mut blob.clone()).is_err());
        // A sync file is not a server copy, even with the same number.
        let file_key = sync::cipher(&code, b"brenTV file v1");
        let file = sync::seal(&file_key, b"brenTV-sync-1", b"brenTV-sync-1", &state, 1).unwrap();
        assert!(open(&code, &mut file.clone()).is_err());
        assert_eq!(mailbox(&code).len(), 32);
        assert_ne!(mailbox(&code), mailbox(&other));
    }

    #[test]
    fn combine_keeps_other_devices_items() {
        let mut remote = State::new();
        remote.insert("theirs".into(), entry(Some(10)));
        remote.insert("both".into(), entry(Some(1)));
        let mut local = State::new();
        local.insert("both".into(), entry(Some(2)));
        let combined = combine(remote, local);
        assert_eq!(combined["theirs"].watched, Some(10));
        assert_eq!(combined["both"].watched, Some(2));

        // Watch-only entries older than the 36 most recent are dropped.
        let mut many = State::new();
        for i in 0..40 {
            many.insert(format!("h{i:02}"), entry(Some(100 + i)));
        }
        many.insert(
            "position".into(),
            Entry {
                seconds: Some(60),
                ..entry(Some(1))
            },
        );
        let pruned = combine(many, State::new());
        assert_eq!(pruned.len(), 37);
        assert!(pruned.contains_key("position") && pruned.contains_key("h04"));
        assert!(!pruned.contains_key("h03"));
        assert_eq!(pruned["position"].watched, None);
        assert_eq!(pruned["position"].seconds, Some(60));
        let tied: State = (0..40)
            .map(|id| (format!("h{id:02}"), entry(Some(1))))
            .collect();
        let pruned = combine(tied.clone(), State::new());
        assert_eq!(pruned.len(), sql::HISTORY_LIMIT);
        assert!(combine(pruned.clone(), tied) == pruned);
    }

    #[test]
    fn two_libraries_keep_all_positions_and_only_the_latest_history() -> Result<()> {
        two_libraries(false)?;
        two_libraries(true)
    }

    fn two_libraries(tied: bool) -> Result<()> {
        let code = [42; 16];
        let mut a = sql::memory_db();
        let mut b = sql::memory_db();
        let a = a.transaction()?;
        let b = b.transaction()?;
        for (device, tx) in [&a, &b].into_iter().enumerate() {
            tx.execute(
                "INSERT INTO sources(id,name,source_type) VALUES(1,'movies',0)",
                [],
            )?;
            for i in 1..=40 {
                // Different local IDs. Each device watched half of the same catalog.
                let id = if device == 0 { i } else { 101 - i };
                let own = (i <= 20) == (device == 0);
                tx.execute(
                    "INSERT INTO channels(id,source_id,ext_key,name,media_type,last_watched,favorite)
                     VALUES(?1,1,?2,'Movie',1,?3,?4)",
                    params![id,format!("1:{i}"),own.then_some(if tied { 1 } else { i }),own && i==1],
                )?;
                if own {
                    tx.execute(
                        "INSERT INTO movie_positions(channel_id,position,updated_at) VALUES(?,?,?)",
                        params![id, 1800 + i, i * 1000],
                    )?;
                }
            }
        }
        let (one, _) = reconcile(&a, &code, None)?;
        let (combined, changed) = reconcile(&b, &code, Some(&one))?;
        assert!(changed);
        assert_eq!(combined.len(), 40);
        assert_eq!(
            combined.values().filter(|e| e.watched.is_some()).count(),
            sql::HISTORY_LIMIT
        );
        assert!(combined.values().all(|e| e.seconds.is_some()));
        let (other, changed) = reconcile(&a, &code, Some(&combined))?;
        assert!(changed && other == combined);
        for tx in [&a, &b] {
            let counts: (i64, i64, i64, i64) = tx.query_row(
                "SELECT COUNT(last_watched), MIN(last_watched), SUM(favorite), COUNT(movie_positions.position)
                 FROM channels JOIN movie_positions ON channels.id=movie_positions.channel_id
                 WHERE movie_positions.position=1800+CAST(SUBSTR(ext_key,3) AS INT)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(counts, (36, if tied { 1 } else { 5 }, 1, 40));
            let changes = tx.total_changes();
            let (again, changed) = reconcile(tx, &code, Some(&combined))?;
            assert!(!changed && again == combined);
            assert_eq!(tx.total_changes(), changes);
        }
        // Importing an older manual snapshot must not resurrect those four.
        sync::merge(&b, &code, &one, true)?;
        assert!(activity(&b, &code)? == combined);
        Ok(())
    }

    #[test]
    fn local_edits_do_not_need_a_catalog_scan() {
        let mut db = sql::memory_db();
        let tx = db.transaction().unwrap();
        let needs_merge =
            |remote: &State, local: &State| super::needs_merge(&tx, remote, local).unwrap();
        let first = Entry {
            favorite: 1,
            favorite_at: Some(100),
            seconds: Some(1800),
            position_at: Some(100),
            ..entry(Some(10))
        };
        let later = Entry {
            favorite_at: Some(200),
            seconds: Some(300),
            position_at: Some(200),
            unwatched: Some(30),
            ..entry(None)
        };
        let old = State::from([("known".into(), first)]);
        let new = State::from([("known".into(), later)]);
        assert!(!needs_merge(&old, &new));
        assert!(!needs_merge(&old, &old));
        assert!(!needs_merge(&State::new(), &new));
        assert!(needs_merge(&new, &old));
        assert!(needs_merge(&old, &State::new()));
        // A device can have a newer position but still need a favorite update.
        let mut mixed = new.clone();
        mixed.get_mut("known").unwrap().favorite_at = None;
        assert!(needs_merge(&old, &mixed));
    }

    #[test]
    fn missing_episodes_are_rechecked_on_catalog_change() -> Result<()> {
        let code = [9; 16];
        let mut a = sql::memory_db();
        let mut b = sql::memory_db();
        let a = a.transaction()?;
        let b = b.transaction()?;
        for tx in [&a, &b] {
            tx.execute(
                "INSERT INTO sources(id,name,source_type) VALUES(1,'TV',0)",
                [],
            )?;
        }
        let add = "INSERT INTO channels(id,source_id,ext_key,name,media_type,favorite)
                 VALUES(10,1,'ep:7','Episode',1,?)";
        a.execute(add, [1])?;
        let (remote, _) = reconcile(&a, &code, None)?;
        let (copy, changed) = reconcile(&b, &code, Some(&remote))?;
        assert!(!changed && copy == remote);
        assert!(!needs_merge(&b, &remote, &State::new())?);
        let mut edited = remote.clone();
        edited.values_mut().next().unwrap().watched = Some(200);
        assert!(needs_merge(&b, &edited, &State::new())?);
        let writes = b.total_changes();
        let (copy, changed) = reconcile(&b, &code, Some(&remote))?;
        assert!(!changed && copy == remote);
        assert_eq!(writes, b.total_changes());
        sql::begin_refresh(&b)?;
        b.execute(add, [0])?;
        assert!(needs_merge(&b, &remote, &State::new())?);
        let (copy, changed) = reconcile(&b, &code, Some(&remote))?;
        assert!(changed && copy == remote);
        assert!(activity(&b, &code)? == remote);
        Ok(())
    }

    #[derive(Default)]
    struct Server {
        blob: Option<Vec<u8>>,
        gets: usize,
        puts: usize,
        fail: Option<u16>,
        refuse_put: bool,
        path: Option<String>,
    }

    async fn serve() -> (String, Arc<Mutex<Server>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/tv-sync", listener.local_addr().unwrap());
        let server = Arc::new(Mutex::new(Server::default()));
        let shared = server.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let shared = shared.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = [0; 8192];
                    let end = loop {
                        let n = socket.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buf[..n]);
                        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse().unwrap());
                    while data.len() < end + length {
                        let n = socket.read(&mut buf).await.unwrap();
                        data.extend_from_slice(&buf[..n]);
                    }
                    let mut words = head.split_whitespace();
                    let (method, path) = (words.next().unwrap(), words.next().unwrap());
                    let (status, body) = {
                        let mut s = shared.lock().unwrap();
                        s.path = Some(path.to_string());
                        if let Some(code) = s.fail {
                            (code, Vec::new())
                        } else if method == "get" {
                            s.gets += 1;
                            s.blob.clone().map_or((404, Vec::new()), |b| (200, b))
                        } else {
                            s.puts += 1;
                            if s.refuse_put {
                                (403, Vec::new())
                            } else {
                                s.blob = Some(data[end..].to_vec());
                                (201, Vec::new())
                            }
                        }
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(&body).await.unwrap();
                });
            }
        });
        (url, server)
    }

    fn movie() -> i64 {
        sql::do_tx(|tx| {
            tx.execute(
                "INSERT INTO sources(name,enabled,source_type) VALUES ('autosync',1,0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO channels(source_id,ext_key,name,url,media_type,favorite) VALUES (?,'1:901','Auto movie','http://localhost/a',1,0)",
                [tx.last_insert_rowid()],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
    }

    type Row = (i64, Option<i64>, Option<i64>, Option<i64>);

    fn set(id: i64, (favorite, favorite_at, watched, unwatched): Row) {
        sql::get_conn()
            .unwrap()
            .execute(
                "UPDATE channels SET favorite=?,favorite_at=?,last_watched=?,unwatched_at=? WHERE id=?",
                params![favorite, favorite_at, watched, unwatched, id],
            )
            .unwrap();
    }

    fn row(id: i64) -> Row {
        sql::get_conn()
            .unwrap()
            .query_row(
                "SELECT favorite,favorite_at,last_watched,unwatched_at FROM channels WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn syncs_through_a_server() {
        let _db_guard = sql::test_lock_async().await;
        sql::test_db();
        let (url, server) = serve().await;
        let id = movie();
        let on = setup(AutoSync {
            update: true,
            server: url.clone(),
            new_code: true,
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(on.server, format!("{url}/"));
        let code = sync::parse_code(&on.code).unwrap();

        for new_code in [true, false] {
            let invalid = AutoSync {
                update: true,
                new_code,
                server: "   ".into(),
                code: if new_code {
                    String::new()
                } else {
                    on.code.clone()
                },
                ..Default::default()
            };
            assert!(setup(invalid).await.is_err());
            assert_eq!(status().unwrap().code, on.code);
        }

        // The first device finds nothing on the server and uploads.
        set(id, (1, Some(100), Some(200), None));
        let first = run().await.unwrap();
        assert!(first.error.is_none() && first.last_sync > 0 && !first.changed);
        {
            let s = server.lock().unwrap();
            assert_eq!((s.gets, s.puts), (1, 1));
            assert_eq!(s.path, Some(format!("/tv-sync/{}", mailbox(&code))));
        }
        // Nothing new: nothing uploaded.
        run().await.unwrap();
        assert_eq!(server.lock().unwrap().puts, 1);

        // Another device later unfavorited it and removed it from History.
        set(id, (0, Some(300), None, Some(400)));
        let theirs = sql::do_tx(|tx| activity(tx, &code)).unwrap();
        let mut copy = server.lock().unwrap().blob.clone().unwrap();
        let blob = seal(&code, &combine(open(&code, &mut copy).unwrap(), theirs)).unwrap();
        server.lock().unwrap().blob = Some(blob);
        set(id, (1, Some(100), Some(200), None));
        let merged = run().await.unwrap();
        assert!(merged.changed && merged.error.is_none());
        assert_eq!(row(id), (0, Some(300), None, Some(400)));
        assert_eq!(
            server.lock().unwrap().puts,
            1,
            "the server already had it all"
        );

        // A local watch must upload. The incoming removal has already
        // committed and needs a catalog notification even when PUT fails.
        set(id, (1, Some(100), Some(500), None));
        server.lock().unwrap().refuse_put = true;
        let refused = run().await.unwrap();
        assert!(refused.changed && refused.error.unwrap().contains("403"));
        assert_eq!(row(id), (0, Some(300), Some(500), Some(400)));
        assert_eq!(refused.last_sync, merged.last_sync);
        server.lock().unwrap().refuse_put = false;

        // Server trouble is reported, not raised, and keeps the last success.
        server.lock().unwrap().fail = Some(500);
        let failed = run().await.unwrap();
        assert_eq!(
            failed.error.as_deref(),
            Some("The sync server answered 500")
        );
        assert_eq!(failed.last_sync, merged.last_sync);
        {
            let mut s = server.lock().unwrap();
            s.fail = None;
            s.blob = Some(b"brenTV-mailbox-1 not a copy".to_vec());
        }
        let unreadable = run().await.unwrap();
        assert!(unreadable.error.unwrap().contains("could not be read"));
        assert_eq!(server.lock().unwrap().puts, 2, "an unreadable copy is kept");

        // Turning it off must wait for a running exchange. No writes
        // belonging to the old setup are allowed after it returns.
        let exchange = RUNNING.lock().await;
        let off = setup(AutoSync {
            update: true,
            ..Default::default()
        });
        tokio::pin!(off);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut off)
                .await
                .is_err()
        );
        assert_eq!(status().unwrap().server, on.server);
        drop(exchange);
        let off = off.await.unwrap();
        assert!(off.server.is_empty() && off.code.is_empty() && off.error.is_none());
        assert_eq!(run().await.unwrap().last_sync, 0);
    }
}
