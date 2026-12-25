//! Favorites, history and positions, shared between devices: as an encrypted
//! file, or through a server of the person's own that keeps one encrypted
//! copy. Neither holds a name or an address. What brenTV 1.0 and later
//! write can be read here and the other way around.

use std::collections::{BTreeMap, HashMap};
use std::net::Ipv4Addr;

use anyhow::{Result, anyhow, bail, ensure};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::net::{self, Request};
use crate::state::{Episode, Key, Mark, SourceKind};
use crate::store::{HISTORY, Item, Store};
use crate::util::{from_base64, now, random, to_base64};
use crate::{address, util};

const FILE: &[u8] = b"brenTV-sync-1";
const MAILBOX: &[u8] = b"brenTV-mailbox-1";
const MAX: usize = 8 << 20;
/// The server's copy comes in steps of this size, which tells it less.
const PAD: usize = 4096;
const DAY: i64 = 86_400;

/// What is shared of an entry. Dates of the history are in seconds, the
/// others in milliseconds.
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, Debug)]
pub struct Entry {
    favorite: i64,
    watched: Option<i64>,
    seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    favorite_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unwatched: Option<i64>,
}

/// By the entries' tags.
pub type Shared = BTreeMap<String, Entry>;
type Code = [u8; 16];

impl Entry {
    fn of(mark: &Mark) -> Entry {
        let mut e = Entry {
            favorite: mark.favorite,
            watched: mark.watched,
            seconds: mark.position,
            position_at: mark.position_at,
            favorite_at: mark.favorite_at,
            unwatched: mark.unwatched,
        };
        e.limit_dates();
        e
    }

    /// Forgets dates a clock that was wrong has made, but not the choices.
    fn limit_dates(&mut self) {
        let last = now() + DAY;
        self.watched = self.watched.filter(|t| *t <= last);
        self.unwatched = self.unwatched.filter(|t| *t <= last);
        self.favorite_at = self.favorite_at.filter(|t| *t <= last * 1000);
        self.position_at = self.position_at.filter(|t| *t <= last * 1000);
    }

    /// What both devices should have.
    fn resolved(&self, other: &Entry) -> Entry {
        let mut next = self.clone();
        // Of two choices at the same moment the removal counts. One without
        // a date can only add.
        let wins = other.favorite_at > self.favorite_at
            || other.favorite_at == self.favorite_at
                && (other.favorite > 0) == other.favorite_at.is_none();
        if wins {
            if (other.favorite > 0) != (self.favorite > 0) {
                next.favorite = other.favorite;
            }
            next.favorite_at = other.favorite_at;
        }
        next.unwatched = other.unwatched.max(self.unwatched);
        let watched = other.watched.max(self.watched);
        next.watched = watched.filter(|w| next.unwatched.is_none_or(|u| *w > u));
        let any = other
            .seconds
            .is_some_and(|s| s > 0 || other.position_at.is_some());
        if any && other.has_newer_position(self) {
            next.seconds = other.seconds;
            next.position_at = other.position_at;
        }
        next
    }

    fn has_newer_position(&self, old: &Entry) -> bool {
        if old.seconds.is_none() {
            return true;
        }
        match (self.position_at, old.position_at) {
            (Some(a), Some(b)) => (a, self.seconds) > (b, old.seconds),
            // The first versions only knew when it was last started.
            _ => {
                (self.watched, self.position_at, self.seconds)
                    > (old.watched, old.position_at, old.seconds)
            }
        }
    }

    fn is_sound(&self) -> bool {
        let dates = [
            self.watched,
            self.favorite_at,
            self.unwatched,
            self.position_at,
        ];
        self.favorite >= 0
            && dates.iter().all(|t| t.is_none_or(|t| t >= 0))
            && self.seconds.is_none_or(|s| (0..=31_536_000).contains(&s))
    }
}

fn hmac(key: &[u8], text: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any length will do");
    mac.update(text);
    mac.finalize().into_bytes().into()
}

/// Header, nonce and the encrypted JSON.
fn seal(
    code: &Code,
    purpose: &[u8],
    header: &[u8],
    aad: &[u8],
    all: &Shared,
    pad: usize,
) -> Result<Vec<u8>> {
    let mut msg = serde_json::to_vec(all)?;
    msg.resize(msg.len().next_multiple_of(pad), b' ');
    ensure!(
        msg.len() + header.len() + 28 <= MAX,
        "There is too much to share"
    );
    let nonce: [u8; 12] = random();
    let cipher = ChaCha20Poly1305::new(&hmac(code, purpose).into());
    let sealed = cipher.encrypt(&nonce.into(), Payload { msg: &msg, aad });
    Ok([
        header,
        &nonce,
        &sealed.map_err(|_| anyhow!("Encryption failed"))?,
    ]
    .concat())
}

fn open(code: &Code, purpose: &[u8], header: &[u8], aad: &[u8], data: &[u8]) -> Result<Shared> {
    let rest = data
        .strip_prefix(header)
        .filter(|r| r.len() >= 28 && data.len() <= MAX);
    let (nonce, msg) = rest.ok_or_else(|| anyhow!("not a sync file"))?.split_at(12);
    let nonce: [u8; 12] = nonce.try_into()?;
    let cipher = ChaCha20Poly1305::new(&hmac(code, purpose).into());
    let text = cipher.decrypt(&nonce.into(), Payload { msg, aad });
    let mut all: Shared = serde_json::from_slice(&text.map_err(|_| anyhow!("wrong number"))?)?;
    all.values_mut().for_each(Entry::limit_dates);
    ensure!(all.values().all(Entry::is_sound), "unusable values");
    Ok(all)
}

const FILE_KEY: &[u8] = b"brenTV file v1";

pub fn open_file(code: &Code, data: &[u8]) -> Result<Shared> {
    open(code, FILE_KEY, FILE, FILE, data)
}

/// A new number, the file it opens, and how many entries that has.
pub fn make_file(store: &Store) -> Result<(String, Vec<u8>, usize)> {
    let code = random();
    let all = snapshot(store, &code);
    Ok((
        show_code(&code),
        seal(&code, FILE_KEY, FILE, FILE, &all, 1)?,
        all.len(),
    ))
}

pub fn show_code(code: &Code) -> String {
    format!("{:039}", u128::from_be_bytes(*code))
}

pub fn read_code(code: &str) -> Option<Code> {
    let good = code.len() == 39 && code.bytes().all(|c| c.is_ascii_digit());
    Some(code.parse::<u128>().ok().filter(|_| good)?.to_be_bytes())
}

/// Names entries the same way on all devices, for those who know the number.
struct Tags {
    mac: Hmac<Sha256>,
    /// The beginnings of the names, by source, category or not, and kind.
    begun: HashMap<(u32, bool, Option<u8>), Option<Hmac<Sha256>>>,
    text: Vec<u8>,
}

impl Tags {
    fn new(code: &Code) -> Tags {
        let secret = hmac(code, b"brenTV catalog v1");
        let mac = <Hmac<Sha256> as Mac>::new_from_slice(&secret).expect("any length will do");
        Tags {
            mac,
            begun: HashMap::new(),
            text: vec![],
        }
    }

    fn tag(
        &mut self,
        store: &Store,
        id: u32,
        group: bool,
        kind: Option<u8>,
        item: &str,
    ) -> Option<[u8; 32]> {
        let begin = || {
            let source = store.source(id)?;
            // A file is on another path elsewhere, so its name must do.
            let (number, place) = match source.kind {
                SourceKind::File => (0, &source.name),
                SourceKind::Link => (1, &source.url),
                SourceKind::Xtream => (2, &source.url),
            };
            let user = Some(&source.username).filter(|u| !u.is_empty());
            let all = serde_json::to_string(&(number, place, user, group as u8, kind)).ok()?;
            let mut mac = self.mac.clone();
            mac.update(all.trim_end_matches(']').as_bytes());
            mac.update(b",");
            Some(mac)
        };
        let mut mac = self
            .begun
            .entry((id, group, kind))
            .or_insert_with(begin)
            .clone()?;
        self.text.clear();
        serde_json::to_writer(&mut self.text, item).ok()?;
        self.text.push(b']');
        mac.update(&self.text);
        Some(mac.finalize().into_bytes().into())
    }

    fn of(&mut self, store: &Store, mark: &Mark) -> Option<[u8; 32]> {
        self.tag(
            store,
            mark.key.source,
            false,
            Some(mark.key.kind()),
            &mark.key.key,
        )
    }
}

/// What this device has to share. Entries that cannot be told apart are left
/// out.
fn snapshot(store: &Store, code: &Code) -> Shared {
    let mut tags = Tags::new(code);
    let mut all: BTreeMap<String, Option<Entry>> = BTreeMap::new();
    let mut add = |tag: Option<[u8; 32]>, e: Entry| {
        if let Some(tag) = tag {
            let twice = all.entry(to_base64(&tag));
            twice.and_modify(|e| *e = None).or_insert(Some(e));
        }
    };
    for mark in store.state.marks.iter() {
        let shared = mark.favorite > 0
            || mark.position.is_some_and(|p| p > 0)
            || [
                mark.watched,
                mark.unwatched,
                mark.favorite_at,
                mark.position_at,
            ]
            .iter()
            .any(Option::is_some);
        if shared {
            add(tags.of(store, mark), Entry::of(mark));
        }
    }
    for mark in &store.state.groups {
        if mark.favorite > 0 || mark.favorite_at.is_some() {
            let tag = tags.tag(store, mark.key.source, true, mark.kind, &mark.key.key);
            add(tag, Entry::of(mark));
        }
    }
    all.into_iter()
        .filter_map(|(tag, e)| Some((tag, e?)))
        .collect()
}

/// Something here that others share, too.
#[derive(Clone)]
enum Found {
    Entry(Key, Option<Episode>),
    Group(u32),
}

/// What of `all` this library has.
fn find(store: &Store, code: &Code, all: &Shared) -> HashMap<[u8; 32], Option<Found>> {
    let mut wanted: HashMap<[u8; 32], Option<Found>> = HashMap::new();
    for tag in all.keys() {
        let bytes: Option<[u8; 32]> = from_base64(tag).and_then(|b| b.try_into().ok());
        if let Some(bytes) = bytes.filter(|b| to_base64(b) == *tag) {
            wanted.insert(bytes, None);
        }
    }
    let mut tags = Tags::new(code);
    let mut twice = vec![];
    let mut found = |tag: Option<[u8; 32]>, what: &dyn Fn() -> Found| {
        let Some(tag) = tag else { return };
        if let Some(place) = wanted.get_mut(&tag) {
            match place {
                None => *place = Some(what()),
                Some(_) => twice.push(tag),
            }
        }
    };
    let mut seen = std::collections::HashSet::new();
    store.each_key(|source, kind, key, episode| {
        let tag = tags.tag(store, source.id, false, Some(kind), key);
        let entry = || {
            let key = Key {
                source: source.id,
                key: key.into(),
            };
            Found::Entry(key, episode.cloned())
        };
        found(tag, &entry);
        if episode.is_some() {
            seen.insert((source.id, key.to_string()));
        }
    });
    // Marks tell of episodes whose list is not here, and of what is gone.
    for (i, mark) in store.state.marks.iter().enumerate() {
        let known = seen.contains(&(mark.key.source, mark.key.key.clone()));
        if !known && (mark.episode.is_some() || !store.is_here(i)) {
            let entry = || Found::Entry(mark.key.clone(), mark.episode.clone());
            found(tags.of(store, mark), &entry);
        }
    }
    for (i, g) in store.groups.iter().enumerate() {
        let tag = tags.tag(store, g.source, true, g.kind, &g.name);
        found(tag, &|| Found::Group(i as u32));
    }
    for tag in twice {
        wanted.remove(&tag);
    }
    wanted
}

/// How many entries of `all` the library has.
pub fn count(store: &Store, code: &Code, all: &Shared) -> usize {
    find(store, code, all).values().flatten().count()
}

/// Takes over what is newer in `all`.
pub fn merge(store: &mut Store, code: &Code, all: &Shared) -> usize {
    let found = find(store, code, all);
    let (mut matched, mut favorites) = (0, vec![]);
    for (tag, other) in all {
        let bytes: Option<[u8; 32]> = from_base64(tag).and_then(|b| b.try_into().ok());
        let Some(Some(what)) = bytes.and_then(|b| found.get(&b)) else {
            continue;
        };
        matched += 1;
        let old = match what {
            Found::Entry(key, _) => store.mark(key),
            Found::Group(g) => store.group_mark_of(*g),
        };
        let own = old.map(Entry::of).unwrap_or_default();
        let next = own.resolved(other);
        if next == own {
            continue;
        }
        let ranked = old.map_or(0, |m| m.favorite);
        if next.favorite > 0 && ranked == 0 {
            favorites.push((next.favorite, what.clone()));
        }
        let movie = matches!(what, Found::Entry(key, _) if key.kind() == crate::kind::MOVIE);
        store.adjust(what.target(), |m| {
            // New favorites get their place below.
            m.favorite = if next.favorite > 0 { ranked } else { 0 };
            m.favorite_at = next.favorite_at;
            m.watched = next.watched;
            m.unwatched = next.unwatched;
            if movie && next.seconds.is_some() {
                m.position = next.seconds;
                m.position_at = next.position_at;
            }
        });
    }
    favorites.sort_by_key(|f| f.0);
    for (_, what) in favorites {
        store.append_favorite(what.target());
    }
    if matched > 0 {
        let mut tags = Tags::new(code);
        let all = store.state.marks.iter().filter(|m| m.watched.is_some());
        let names: HashMap<Key, _> = all
            .map(|m| (m.key.clone(), tags.of(store, m).map(|t| to_base64(&t))))
            .collect();
        store.trim_history(|a, b| names.get(&a.key).cmp(&names.get(&b.key)));
        store.show_marks();
    }
    matched
}

/// What [`Store::adjust`] changes.
pub enum Target {
    Entry(Box<Item>),
    Group(u32),
}

impl Found {
    fn target(&self) -> Target {
        match self {
            Found::Group(g) => Target::Group(*g),
            Found::Entry(key, episode) => Target::Entry(Box::new(Item {
                key: key.clone(),
                episode: episode.clone(),
                ..Default::default()
            })),
        }
    }
}

/// The order of the favorites is each device's own.
fn activity(store: &Store, code: &Code) -> Shared {
    let mut all = snapshot(store, code);
    all.values_mut()
        .for_each(|e| e.favorite = (e.favorite > 0) as i64);
    all
}

/// A digest of what others share and this library doesn't have.
fn unmatched(remote: &Shared, own: &Shared) -> Option<String> {
    let missing: Vec<_> = remote
        .iter()
        .filter(|(tag, _)| !own.contains_key(*tag))
        .collect();
    let text = serde_json::to_vec(&missing)
        .ok()
        .filter(|_| !missing.is_empty())?;
    Some(to_base64(&Sha256::digest(text)))
}

/// Brings the server's copy and the library together. Returns the new copy
/// for the server if it needs one, and whether anything changed here.
pub fn reconcile(
    store: &mut Store,
    code: &Code,
    remote: Option<&Shared>,
) -> Result<(Option<Vec<u8>>, bool)> {
    let before = activity(store, code);
    let Some(remote) = remote else {
        return Ok((Some(seal_copy(code, &before)?), false));
    };
    let newer = remote.iter().any(|(tag, e)| {
        before
            .get(tag)
            .is_some_and(|own| own != e && own.resolved(e) != *own)
    });
    // Looking for strangers among all entries takes a moment: only once.
    let missing = unmatched(remote, &before);
    let mut own = before;
    let mut changed = false;
    if newer || missing.is_some() && missing != store.state.sync.unmatched {
        merge(store, code, remote);
        let after = activity(store, code);
        store.state.sync.unmatched = unmatched(remote, &after);
        store.touch();
        changed = own != after;
        own = after;
    }
    let all = combine(remote.clone(), own);
    let copy = (all != *remote)
        .then(|| seal_copy(code, &all))
        .transpose()?;
    Ok((copy, changed))
}

/// All of this device, and what others share that it doesn't know.
fn combine(mut all: Shared, own: Shared) -> Shared {
    all.extend(own);
    let mut watched: Vec<_> = all.values_mut().filter(|e| e.watched.is_some()).collect();
    if watched.len() > HISTORY {
        watched.sort_by_key(|e| std::cmp::Reverse(e.watched));
        watched
            .into_iter()
            .skip(HISTORY)
            .for_each(|e| e.watched = None);
        all.retain(|_, e| {
            e.favorite > 0
                || e.seconds.is_some()
                || [e.watched, e.favorite_at, e.unwatched]
                    .iter()
                    .any(Option::is_some)
        });
    }
    all
}

/// The name of the copy on the server. It tells nothing about the number.
fn mailbox(code: &Code) -> String {
    util::hex(&hmac(code, b"brenTV mailbox v1")[..16])
}

const MAILBOX_KEY: &[u8] = b"brenTV mailbox key v1";

fn seal_copy(code: &Code, all: &Shared) -> Result<Vec<u8>> {
    let aad = [MAILBOX, mailbox(code).as_bytes()].concat();
    seal(code, MAILBOX_KEY, MAILBOX, &aad, all, PAD)
}

fn open_copy(code: &Code, data: &[u8]) -> Result<Shared> {
    let aad = [MAILBOX, mailbox(code).as_bytes()].concat();
    open(code, MAILBOX_KEY, MAILBOX, &aad, data)
}

/// The folder on a server the person typed. Only this machine may do without
/// encryption.
pub fn server(typed: &str) -> Result<String> {
    let typed = typed.trim();
    ensure!(typed.len() <= 512, "Server address is too long");
    let url = address::join(typed, "").filter(|u| address::origin(u).is_some());
    let url = url.ok_or_else(|| anyhow!("Enter a full https:// address"))?;
    let (https, host, _) = address::origin(&url).unwrap_or_default();
    let here = matches!(&host[..], "localhost" | "[::1]")
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback());
    ensure!(https || here, "The server address must start with https://");
    let extras = typed.contains(['?', '#', '@']);
    ensure!(
        !extras,
        "Enter the server address without a password, query or #"
    );
    Ok(if url.ends_with('/') { url } else { url + "/" })
}

fn request(url: &str) -> Request<'_> {
    Request {
        redirects: 0,
        total: 30,
        limit: MAX as u64,
        ..Request::new(url)
    }
}

fn unreachable(e: anyhow::Error) -> anyhow::Error {
    anyhow!("Could not reach the sync server: {e}")
}

/// The server's copy, if it has one.
pub fn download(server: &str, code: &Code) -> Result<Option<Shared>> {
    let mut body = vec![];
    let url = server.to_string() + &mailbox(code);
    let answer = net::send(&request(&url), &mut |answer, part| {
        body.extend_from_slice(part);
        Ok(answer.is_good())
    });
    match answer.map_err(unreachable)?.status {
        404 => Ok(None),
        200..300 => match open_copy(code, &body) {
            Ok(all) => Ok(Some(all)),
            Err(_) => {
                bail!("The server's copy could not be read. Check the sync number on each device.")
            }
        },
        n => bail!("The sync server answered {n}"),
    }
}

pub fn upload(server: &str, code: &Code, copy: &[u8]) -> Result<()> {
    let url = server.to_string() + &mailbox(code);
    let headers = vec![("Content-Type", "application/octet-stream")];
    let request = Request {
        put: Some(copy),
        headers,
        ..request(&url)
    };
    match net::send(&request, &mut |_, _| Ok(true))
        .map_err(unreachable)?
        .status
    {
        200..300 => Ok(()),
        n @ (403 | 404) => bail!(
            "The sync server refused the upload ({n}). Check the address and whether this sync number is allowed."
        ),
        n => bail!("The sync server refused the upload ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        favorite: i64,
        favorite_at: Option<i64>,
        watched: Option<i64>,
        unwatched: Option<i64>,
    ) -> Entry {
        Entry {
            favorite,
            favorite_at,
            watched,
            unwatched,
            ..Default::default()
        }
    }

    #[test]
    fn the_latest_choice_counts() {
        let removed = entry(0, Some(200), None, Some(500));
        assert_eq!(
            entry(3, Some(150), Some(400), None).resolved(&removed),
            removed
        );
        let later = entry(1, Some(250), Some(600), None).resolved(&removed);
        assert_eq!(later, entry(1, Some(250), Some(600), Some(500)));
        let again = entry(0, None, None, Some(650)).resolved(&entry(0, None, Some(700), None));
        assert_eq!(again, entry(0, None, Some(700), Some(650)));
        // Without a date it only adds.
        let old = entry(1, None, None, None);
        assert_eq!(entry(0, Some(300), None, None).resolved(&old).favorite, 0);
        assert_eq!(entry(0, None, None, None).resolved(&old).favorite, 1);
        // At the same moment the removal counts, on both devices.
        let (a, b) = (entry(1, Some(9), None, None), entry(0, Some(9), None, None));
        assert_eq!((a.resolved(&b).favorite, b.resolved(&a).favorite), (0, 0));
    }

    #[test]
    fn later_positions_count_even_after_going_back() {
        let at = |seconds, position_at| Entry {
            seconds: Some(seconds),
            position_at,
            watched: Some(100),
            ..Default::default()
        };
        assert_eq!(
            at(1800, Some(2)).resolved(&at(300, Some(3))).seconds,
            Some(300)
        );
        assert_eq!(
            at(300, Some(3)).resolved(&at(1800, Some(2))).seconds,
            Some(300)
        );
        assert_eq!(at(60, None).resolved(&at(90, None)).seconds, Some(90));
        assert_eq!(Entry::default().resolved(&at(0, None)).seconds, None);
        assert_eq!(Entry::default().resolved(&at(0, Some(1))).seconds, Some(0));
    }

    #[test]
    fn copies_open_with_their_number_only() {
        let code = [7; 16];
        let mut all = Shared::new();
        all.insert("a".into(), entry(1, Some(5), None, None));
        all.insert("b".into(), entry(1, Some(now() * 2000), Some(1), None));
        let copy = seal_copy(&code, &all).unwrap();
        assert_eq!((copy.len() - MAILBOX.len() - 28) % PAD, 0);
        let opened = open_copy(&code, &copy).unwrap();
        // The date is from a clock that was wrong.
        assert_eq!(opened["b"], entry(1, None, Some(1), None));
        assert_eq!(opened["a"], all["a"]);
        assert!(open_copy(&[8; 16], &copy).is_err());
        assert!(open_file(&code, &copy).is_err());
        assert_eq!(read_code(&show_code(&code)), Some(code));
        for bad in ["", "1", &"9".repeat(39), &"a".repeat(39)] {
            assert_eq!(read_code(bad), None);
        }
    }

    #[test]
    fn servers_must_be_safe() {
        assert_eq!(
            server(" https://a.example/x ").unwrap(),
            "https://a.example/x/"
        );
        assert_eq!(
            server("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080/"
        );
        for bad in [
            "",
            "a.example",
            "http://a.example",
            "http://127.a.example",
            "http://127.0.0.1.a.example",
            "ftp://a.example",
            "https://u:p@a.example/",
            "https://a.example/?q",
            "https://a.example/#f",
            "file:///etc",
        ] {
            assert!(server(bad).is_err(), "{bad}");
        }
    }
}
