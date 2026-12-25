//! Imports from a made-up provider, and what the library does with them.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use brentv::gzip;
use brentv::jobs;
use brentv::refresh::{Refresh, refresh, show};
use brentv::state::*;
use brentv::store::{Id, Query, Store, View};

/// Answers by the `action` of the request, or by its path.
#[derive(Clone, Default)]
struct Provider {
    answers: Arc<Mutex<HashMap<String, (u16, String)>>>,
    asked: Arc<Mutex<Vec<String>>>,
    address: String,
}

impl Provider {
    fn new() -> Provider {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let provider = Provider {
            address,
            ..Default::default()
        };
        let own = provider.clone();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut request = [0; 8192];
                let n = socket.read(&mut request).unwrap_or(0);
                let text = String::from_utf8_lossy(&request[..n]).into_owned();
                let path = text.split(' ').nth(1).unwrap_or("").to_string();
                let action = path.split("action=").nth(1).unwrap_or(&path);
                let action = action.split(['&', '?']).next().unwrap_or("");
                let answer = own.answers.lock().unwrap().get(action).cloned();
                let (status, body) = answer.unwrap_or((404, String::new()));
                own.asked.lock().unwrap().push(path);
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        provider
    }

    fn say(&self, action: &str, body: &str) {
        self.fail(action, 200, body);
    }

    fn fail(&self, action: &str, status: u16, body: &str) {
        self.answers
            .lock()
            .unwrap()
            .insert(action.into(), (status, body.into()));
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    /// Two categories with a channel each, a movie and a series.
    fn full() -> Provider {
        let p = Provider::new();
        p.say(
            "get_live_categories",
            r#"[{"category_id":"1","category_name":"News"},{"category_id":2,"category_name":"Sports"}]"#,
        );
        p.say(
            "get_live_streams",
            r#"[{"stream_id":10,"name":"BBC News HD","category_id":"1","tv_archive":1,"tv_archive_duration":"3"},
                {"stream_id":"11","name":"ESPN","category_id":2},
                {"stream_id":11,"name":"ESPN again","category_id":2}]"#,
        );
        p.say(
            "get_vod_categories",
            r#"[{"category_id":"5","category_name":"Movies"}]"#,
        );
        p.say(
            "get_vod_streams",
            r#"[{"stream_id":20,"name":"A \"Film\"","category_id":"5","container_extension":"mkv"}]"#,
        );
        p.say(
            "get_series_categories",
            r#"[{"category_id":"7","category_name":"Shows"}]"#,
        );
        p.say(
            "get_series",
            r#"[{"series_id":30,"name":"A Show","category_id":"7"}]"#,
        );
        p
    }

    fn source(&self) -> Source {
        Source {
            name: "Provider".into(),
            url: format!("{}/player_api.php", self.address),
            username: "someone".into(),
            password: "secret-word".into(),
            ..Source::new(SourceKind::Xtream)
        }
    }
}

struct Library(Store, PathBuf, u32);
impl Drop for Library {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

impl Library {
    fn new(source: Source) -> Library {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("brentv-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut store = Store::open(&folder);
        let id = store.add_source(source);
        Library(store, folder, id)
    }

    fn fetch(&self) -> Refresh {
        let has = self.0.lists(self.2);
        refresh(self.0.source(self.2).unwrap().clone(), has, &self.1)
    }

    fn refresh(&mut self) -> Stats {
        let new = self.fetch();
        assert!(self.0.apply(new));
        self.0.source(self.2).unwrap().stats.clone().unwrap()
    }

    fn ids(&self, view: View, kind: usize, text: &str) -> Vec<Id> {
        let mut kinds = [false; 3];
        kinds[kind] = true;
        let sort = Sort::Provider;
        self.0.list(&Query {
            view,
            kinds,
            group: None,
            text: text.into(),
            words: false,
            sort,
            hidden: false,
        })
    }

    fn names(&self, view: View, kind: usize) -> Vec<String> {
        self.ids(view, kind, "")
            .into_iter()
            .map(|id| self.0.name(id).to_string())
            .collect()
    }

    fn rule(&mut self, kind: usize, only: bool, listed: &[&str]) {
        let listed: Vec<String> = listed.iter().map(|l| l.to_string()).collect();
        self.0.source_mut(self.2).unwrap().rules[kind].list(only, &listed);
    }
}

#[test]
fn an_import_brings_everything_once() {
    let provider = Provider::full();
    let mut library = Library::new(provider.source());
    let stats = library.refresh();
    assert_eq!(stats.error, None);
    assert_eq!(library.names(View::All, 0), ["BBC News HD", "ESPN"]);
    assert_eq!(library.names(View::All, 1), ["A \"Film\""]);
    assert_eq!(library.names(View::All, 2), ["A Show"]);
    assert_eq!((stats.kinds[0].fetched, stats.kinds[0].imported), (2, 2));
    let (channel, movie) = (
        library.ids(View::All, 0, "")[0],
        library.ids(View::All, 1, "")[0],
    );
    let item = library.0.item(channel).unwrap();
    assert_eq!(
        item.url,
        format!("{}/live/someone/secret-word/10.ts", provider.address)
    );
    assert_eq!(item.days, 3);
    let item = library.0.item(movie).unwrap();
    assert_eq!(
        item.url,
        format!("{}/movie/someone/secret-word/20.mkv", provider.address)
    );
    assert!(library.0.is_series(library.ids(View::All, 2, "")[0]));
    // The same lists again: nothing to do, and the numbers stay.
    let again = library.fetch();
    assert!(again.files.iter().all(Option::is_none));
    assert!(library.0.apply(again));
    let stats = library.0.source(library.2).unwrap().stats.clone().unwrap();
    assert_eq!(stats.kinds.map(|k| k.imported), [2, 1, 1]);
}

#[test]
fn what_the_person_did_survives_refreshes() {
    let provider = Provider::full();
    let mut library = Library::new(provider.source());
    library.refresh();
    let [bbc, espn] = library.ids(View::All, 0, "")[..] else {
        panic!()
    };
    let (bbc, espn) = (library.0.item(bbc).unwrap(), library.0.item(espn).unwrap());
    library.0.set_favorite(&espn, true);
    library.0.set_favorite(&bbc, true);
    library.0.watched(&espn);
    let movie = library.0.item(library.ids(View::All, 1, "")[0]).unwrap();
    library.0.set_position(&movie, 90);
    let sports = library
        .0
        .find_group(&Key {
            source: library.2,
            key: "Sports".into(),
        })
        .unwrap();
    library.0.set_favorite_group(sports, true);
    // New places, a new name, and ESPN is gone for now.
    provider.say(
        "get_live_streams",
        r#"[{"stream_id":12,"name":"New"},{"stream_id":10,"name":"BBC News","category_id":"1"}]"#,
    );
    library.refresh();
    assert_eq!(library.names(View::All, 0), ["New", "BBC News"]);
    assert_eq!(library.names(View::Favorites, 0), ["BBC News"]);
    assert!(library.names(View::History, 0).is_empty());
    assert_eq!(library.names(View::FavoriteCategories, 0), ["Sports"]);
    assert_eq!(library.0.position(&movie.key), Some(90));
    provider.say(
        "get_live_streams",
        r#"[{"stream_id":10,"name":"BBC","category_id":"1"},{"stream_id":11,"name":"ESPN","category_id":"2"}]"#,
    );
    library.refresh();
    assert_eq!(library.names(View::Favorites, 0), ["ESPN", "BBC"]);
    assert_eq!(library.names(View::History, 0), ["ESPN"]);
    let [a, b] = library.ids(View::Favorites, 0, "")[..] else {
        panic!()
    };
    library.0.swap_favorites(a, b);
    assert_eq!(library.names(View::Favorites, 0), ["BBC", "ESPN"]);
    library.0.hide(&bbc, true);
    assert_eq!(library.names(View::Favorites, 0), ["ESPN"]);
    assert_eq!(library.names(View::All, 0), ["ESPN"]);
    library.0.hide_group(sports, true);
    assert!(library.names(View::All, 0).is_empty());
    library.0.show_all_hidden();
    assert_eq!(library.names(View::All, 0), ["BBC", "ESPN"]);
}

#[test]
fn a_kind_that_fails_keeps_its_list() {
    let provider = Provider::full();
    let mut library = Library::new(provider.source());
    library.refresh();
    let missing = r#"[{"stream_id":40,"name":"B"},{"name":"No number"}]"#;
    for bad in [
        "",
        "[]",
        "{}",
        "null",
        r#"[{"stream_id":1,"name":"Cut"#,
        missing,
    ] {
        provider.say("get_vod_streams", bad);
        let stats = library.refresh();
        assert!(stats.kinds[1].error.is_some(), "{bad}");
        assert_eq!(stats.error, None);
        assert_eq!(library.names(View::All, 1), ["A \"Film\""], "{bad}");
        assert_eq!(library.names(View::All, 0).len(), 2);
    }
    for action in ["get_live_streams", "get_vod_categories", "get_series"] {
        provider.fail(action, 500, "");
    }
    let stats = library.refresh();
    assert_eq!(
        stats.error.as_deref(),
        Some("All enabled media types failed")
    );
    assert_eq!(library.names(View::All, 0).len(), 2);
    // An error never tells the password.
    let url = format!("{}/nowhere/secret-word", provider.address);
    library.0.source_mut(library.2).unwrap().url = url;
    let stats = library.refresh();
    assert!(!format!("{:?}", stats.kinds.map(|k| k.error)).contains("secret-word"));
}

#[test]
fn an_empty_list_is_fine_at_first_or_when_nothing_is_wanted() {
    let provider = Provider::full();
    provider.say("get_vod_streams", "[]");
    provider.say("get_vod_categories", "[]");
    let mut library = Library::new(provider.source());
    let stats = library.refresh();
    assert_eq!(stats.kinds[1].error, None);
    assert_eq!(library.names(View::All, 0).len(), 2);
    library.rule(0, true, &[]);
    let stats = library.refresh();
    assert_eq!(stats.kinds[0].error, None);
    assert!(library.names(View::All, 0).is_empty());
}

#[test]
fn rules_choose_categories() {
    let provider = Provider::full();
    let many: Vec<String> = (1..9)
        .map(|i| format!(r#"{{"category_id":"{i}","category_name":"C{i}"}}"#))
        .collect();
    provider.say("get_live_categories", &format!("[{}]", many.join(",")));
    let mut library = Library::new(provider.source());
    // Few categories are asked for one by one.
    library.rule(0, true, &["C1", "C2"]);
    let stats = library.refresh();
    let asked = provider.asked();
    let live: Vec<_> = asked
        .iter()
        .filter(|a| a.contains("get_live_streams"))
        .collect();
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(|a| a.contains("category_id=")));
    assert_eq!(library.names(View::All, 0).len(), 2);
    assert_eq!(
        (
            stats.kinds[0].categories,
            stats.kinds[0].categories_excluded
        ),
        (8, 6)
    );
    library.rule(0, false, &["C1"]);
    let stats = library.refresh();
    assert_eq!(library.names(View::All, 0), ["ESPN"]);
    assert_eq!((stats.kinds[0].fetched, stats.kinds[0].excluded), (2, 1));
    let rule = &library.0.source(library.2).unwrap().rules[0];
    let find = |n: &str| rule.categories.iter().find(|c| c.name == n).unwrap();
    assert_eq!(
        (find("C1").count, find("C2").count, find("C3").count),
        (None, Some(1), Some(0))
    );
    // A kind that isn't imported is neither asked for nor kept.
    library.0.source_mut(library.2).unwrap().imports[1] = false;
    provider.asked();
    library.refresh();
    assert!(!provider.asked().iter().any(|a| a.contains("get_vod")));
    assert!(library.names(View::All, 1).is_empty());
}

const LIST: &str = "\u{feff}#EXTM3U x-tvg-url=\"http://guide.example/a.xml\"\r
#EXTINF:-1 tvg-id=\"news.uk\" tvg-name=\"Sky News\" group-title=\"News\",Other name\r
#EXTVLCOPT:http-user-agent=Player/1\r
http://a.example/1\r
#EXTINF:-1 group-title=\"News\",A, B\thidden\r
http://a.example/2.ts\r
#EXTINF:-1 tvg-id=\"only.id\",\r
http://a.example/3.m3u8\r
#EXTINF:-1 group-title=\"Films\",Film\r
http://a.example/film.MKV?x=1\r
#EXTINF:-1,Part\r
http://a.example/series/u/p/4.mp4\r
#EXTINF:-1 group-title=\"News\",A, B\r
http://a.example/2.ts\r
";

#[test]
fn a_playlist_has_all_kinds() {
    let mut library = Library::new(Source::new(SourceKind::File));
    let path = library.1.join("list.m3u");
    std::fs::write(&path, LIST).unwrap();
    library.0.source_mut(library.2).unwrap().url = path.to_str().unwrap().into();
    let stats = library.refresh();
    assert_eq!(stats.error, None);
    assert_eq!(library.names(View::All, 0), ["Sky News", "A, B", "only.id"]);
    assert_eq!(library.names(View::All, 1), ["Film"]);
    assert_eq!(library.names(View::All, 2), ["Part"]);
    assert_eq!(
        library.0.source(library.2).unwrap().guide,
        "http://guide.example/a.xml"
    );
    let first = library.ids(View::All, 0, "")[0];
    let item = library.0.item(first).unwrap();
    assert_eq!(item.url, "http://a.example/1");
    assert_eq!(library.0.headers(&item)[1], "Player/1");
    let Id::Row(row) = first else { panic!() };
    assert_eq!(library.0.guide_of(row).2, "news.uk");
    // A series in a playlist plays at once.
    assert!(!library.0.is_series(library.ids(View::All, 2, "")[0]));
    library.0.set_favorite(&item, true);
    // Lists that say nothing new or nothing at all.
    for bad in [
        "",
        "<html></html>",
        "#EXTM3U\n#EXTINF:-1,No address\n#EXTINF:-1,B\nhttp://b\n",
    ] {
        std::fs::write(&path, bad).unwrap();
        assert!(library.refresh().error.is_some(), "{bad}");
        assert_eq!(library.names(View::Favorites, 0), ["Sky News"]);
    }
    std::fs::write(&path, "#EXTM3U\n").unwrap();
    let stats = library.refresh();
    assert_eq!(
        stats.kinds[0].error.as_deref(),
        Some("Provider returned an empty list")
    );
    assert_eq!(library.names(View::Favorites, 0), ["Sky News"]);
    std::fs::remove_file(&path).unwrap();
    assert!(
        library
            .refresh()
            .error
            .unwrap()
            .starts_with("Failed to open the playlist")
    );
}

/// A list from the net can't have files of this machine opened; one that is a
/// file here can.
#[test]
fn a_list_from_the_net_opens_no_files() {
    let list = "#EXTM3U url-tvg=\"/tmp/guide.xml\"\n#EXTINF:-1,A\nfile:///tmp/a.ts\n\
        #EXTINF:-1,B\n/tmp/b.ts\n#EXTINF:-1,C\nrtmp://a.example/c\n";
    let provider = Provider::new();
    provider.say("/list.m3u", list);
    let urls = |library: &Library| -> Vec<String> {
        let all = library.ids(View::All, 0, "");
        let urls = all.into_iter().map(|id| library.0.item(id).unwrap().url);
        urls.collect()
    };

    let mut library = Library::new(Source {
        url: format!("{}/list.m3u", provider.address),
        ..Source::new(SourceKind::Link)
    });
    assert_eq!(library.refresh().error, None);
    assert_eq!(library.0.source(library.2).unwrap().guide, "");
    assert_eq!(library.names(View::All, 0), ["A", "B", "C"]);
    assert_eq!(urls(&library), ["", "", "rtmp://a.example/c"]);

    let mut library = Library::new(Source::new(SourceKind::File));
    let path = library.1.join("list.m3u");
    std::fs::write(&path, list).unwrap();
    library.0.source_mut(library.2).unwrap().url = path.to_str().unwrap().into();
    assert_eq!(library.refresh().error, None);
    let source = library.0.source(library.2).unwrap();
    assert_eq!(source.guide, "/tmp/guide.xml");
    let own = ["file:///tmp/a.ts", "/tmp/b.ts", "rtmp://a.example/c"];
    assert_eq!(urls(&library), own);
}

/// A login may have any letters.
#[test]
fn streams_have_the_login_in_their_address() {
    let provider = Provider::full();
    for (name, password, whole) in [
        ("me@a.example", "s3cret", "me@a.example/s3cret"),
        ("u/name", "p?#w%rd", "u%2Fname/p%3F%23w%25rd"),
    ] {
        let mut library = Library::new(Source {
            username: name.into(),
            password: password.into(),
            ..provider.source()
        });
        assert_eq!(library.refresh().error, None);
        let first = library.ids(View::All, 0, "")[0];
        let url = library.0.item(first).unwrap().url;
        let start = format!("{}/live/{whole}/", provider.address);
        assert!(url.starts_with(&start), "{url}");
    }
}

#[test]
fn pieces_of_a_long_list_make_the_same_list() {
    let entry = |i: usize| {
        format!(
            r#"{{"stream_id":{i},"name":"Channel {i} HD","category_id":"{}"}}"#,
            i % 2 + 1
        )
    };
    let provider = Provider::full();
    let whole = |entries: Vec<String>| format!("[{}]", entries.join(","));
    let mut library = Library::new(provider.source());
    let expect: Vec<String> = (0..40_000).map(|i| format!("Channel {i} HD")).collect();
    provider.say("get_live_streams", &whole((0..40_000).map(entry).collect()));
    library.refresh();
    assert!(library.names(View::All, 0) == expect);
    let last = *library.ids(View::All, 0, "").last().unwrap();
    assert_eq!(
        library
            .0
            .group_of(&library.0.item(last).unwrap())
            .unwrap()
            .name[..],
        *"Sports"
    );
    // Entries that come again far down, and a name like the end of an entry.
    let mut entries: Vec<String> = (0..40_000).map(entry).collect();
    entries.extend((0..10).map(entry));
    for entry in &mut entries[..40_000] {
        *entry = entry.replace(" HD\"", "},{\"");
    }
    provider.say("get_live_streams", &whole(entries));
    let stats = library.refresh();
    assert_eq!(stats.kinds[0].error, None);
    assert_eq!(stats.kinds[0].fetched, 40_000);
    let names = library.names(View::All, 0);
    assert_eq!(
        (names.len(), &names[39_999][..]),
        (40_000, "Channel 39999},{")
    );
    // And playlists.
    let mut library = Library::new(Source::new(SourceKind::File));
    let path = library.1.join("list.m3u");
    library.0.source_mut(library.2).unwrap().url = path.to_str().unwrap().into();
    let line = |i: usize| {
        let end = if i.is_multiple_of(3) { "mp4" } else { "ts" };
        format!(
            "#EXTINF:-1 group-title=\"G{}\",Channel {i}\nhttp://a.example/{i}.{end}\n",
            i % 7
        )
    };
    let mut list = String::from("#EXTM3U\n");
    (0..40_000)
        .chain(0..5)
        .for_each(|i| list.push_str(&line(i)));
    std::fs::write(&path, &list).unwrap();
    let stats = library.refresh();
    assert_eq!(
        stats.kinds.each_ref().map(|k| k.imported),
        [26_666, 13_334, 0]
    );
    let both = Query {
        view: View::All,
        kinds: [true; 3],
        group: None,
        text: String::new(),
        words: false,
        sort: Sort::Provider,
        hidden: false,
    };
    let names: Vec<String> = library
        .0
        .list(&both)
        .into_iter()
        .map(|id| library.0.name(id).to_string())
        .collect();
    assert!(
        names
            == (0..40_000)
                .map(|i| format!("Channel {i}"))
                .collect::<Vec<_>>()
    );
}

#[test]
fn searches_find_words_in_any_order() {
    let provider = Provider::full();
    provider.say(
        "get_live_streams",
        r#"[{"stream_id":1,"name":"Sky Sports News"},{"stream_id":2,"name":"News 100%"},
            {"stream_id":3,"name":"Caf\u00e9 SPORTS"},{"stream_id":4,"name":"a_b"}]"#,
    );
    let mut library = Library::new(provider.source());
    library.refresh();
    let find = |text: &str, words| {
        let kinds = [true, false, false];
        let sort = Sort::Provider;
        let q = Query {
            view: View::All,
            kinds,
            group: None,
            text: text.into(),
            words,
            sort,
            hidden: false,
        };
        let found = library.0.list(&q).into_iter();
        found
            .map(|id| library.0.name(id).to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(find("news sky", true), ["Sky Sports News"]);
    assert!(find("news sky", false).is_empty());
    assert_eq!(find("SPORTS", false), ["Sky Sports News", "Café SPORTS"]);
    assert_eq!(find("100%", false), ["News 100%"]);
    assert_eq!(find("a_b", false), ["a_b"]);
    assert!(find("a%b", false).is_empty());
    assert_eq!(find("  ", true).len(), 4);
}

#[test]
fn episodes_are_kept_when_they_are_listed_badly() {
    let provider = Provider::full();
    let source = Source {
        id: 1,
        ..provider.source()
    };
    let say = |entries: &str| {
        provider.say(
            "get_series_info",
            &format!(r#"{{"episodes":{{"1":[{entries}]}}}}"#),
        );
    };
    let entry = |id: i64, n: i64| {
        format!(
            r#"{{"id":"{id}","episode_num":{n},"title":"E{n}","season":1,"container_extension":"mkv"}}"#
        )
    };
    say(&[entry(2, 2), entry(1, 1)].join(","));
    let first = show(&source, 30, "A Show", None).unwrap();
    let names = |s: &brentv::store::Show| {
        s.episodes
            .iter()
            .map(|e| e.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&first), ["E1", "E2"]);
    // The second has no file type any more, so what is known of it stays.
    say(&[entry(1, 1), r#"{"id":"2","episode_num":2}"#.into()].join(","));
    assert_eq!(
        names(&show(&source, 30, "A Show", Some(first.clone())).unwrap()),
        ["E1", "E2"]
    );
    say(&entry(1, 1));
    assert_eq!(
        names(&show(&source, 30, "A Show", Some(first.clone())).unwrap()),
        ["E1"]
    );
    for bad in [r#"{"episodes":null}"#, "[]", "", r#"{"episodes":{"1":[]}}"#] {
        provider.say("get_series_info", bad);
        assert!(
            show(&source, 30, "A Show", Some(first.clone())).is_err(),
            "{bad}"
        );
    }
}

/// `1.0.0.sqlite.gz` has what brenTV 1.0.0 itself stored, in tables without
/// indexes, from a made-up provider and a playlist.
#[test]
fn everything_of_1_0_is_taken_over() {
    let library = Library::new(Source::default());
    let folder = library.1.join("old");
    std::fs::create_dir(&folder).unwrap();
    let mut old = gzip::unpack(include_bytes!("1.0.0.sqlite.gz"), 1 << 20).unwrap();
    // With a log, as 1.0 has it, though there is none now.
    old[18..20].fill(2);
    std::fs::write(folder.join("db_rust.sqlite"), &old).unwrap();
    let path = folder.join("db_rust.sqlite");
    let year = std::time::Duration::from_secs(365 * 24 * 3600);
    let long_ago = std::time::SystemTime::now() - year;
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(long_ago).unwrap();
    let mut store = Store::open(&folder);
    assert_eq!(store.broken, None);
    let names = |store: &Store, view| -> Vec<String> {
        let all = Query {
            view,
            kinds: [true; 3],
            group: None,
            text: "".into(),
            words: false,
            sort: Sort::Provider,
            hidden: false,
        };
        store
            .list(&all)
            .into_iter()
            .map(|id| store.name(id).to_string())
            .collect()
    };

    let sources = &store.state.sources;
    let provider = &sources[0];
    assert_eq!(
        [&sources[0].name, &sources[1].name],
        ["Provider", "Own list"]
    );
    assert_eq!(
        [sources[0].kind, sources[1].kind],
        [SourceKind::Xtream, SourceKind::File]
    );
    assert_eq!([&provider.username, &provider.password], ["me", "secret"]);
    assert_eq!(
        [&provider.agent, &provider.stream_agent],
        ["Api/1", "Stream/1"]
    );
    assert_eq!(provider.guide, "http://a.example/guide.xml");
    assert_eq!(
        provider
            .stats
            .as_ref()
            .unwrap()
            .kinds
            .each_ref()
            .map(|k| k.imported),
        [24, 8, 4]
    );
    assert_eq!(sources[1].url, "/tmp/list.m3u");

    assert_eq!(
        names(&store, View::Favorites),
        ["Kids 1 SD", "News 1 HD", "Own Two", "Movie 3 (1982)"]
    );
    assert_eq!(names(&store, View::FavoriteCategories), ["Sport"]);
    let mut watched = names(&store, View::History);
    watched.sort();
    assert_eq!(
        watched,
        [
            "Movie 2 (1981)",
            "News 1 HD",
            "Own One",
            "Series - S01E03 - Part 3"
        ]
    );
    // 39 without the hidden channel and the four of the hidden category.
    let all = names(&store, View::All);
    assert_eq!(all.len(), 34);
    assert!(
        !all.iter()
            .any(|n| n == "Docs 1 HD" || n.starts_with("Music"))
    );
    let key = |source, key: &str| Key {
        source,
        key: key.into(),
    };
    assert_eq!(store.position(&key(1, "1:5001")), Some(1234));
    assert_eq!(store.position(&key(1, "episode:9001:20103")), Some(600));
    assert_eq!(
        store.position(&key(2, "http://a.example/film.mkv\tOwn Film")),
        Some(77)
    );
    let two = store
        .find(&key(2, "http://a.example/live/two.ts\tOwn Two"))
        .unwrap();
    assert_eq!(store.headers(&two), ["http://ref.example/", "Test/1", ""]);
    let movie = store.find(&key(1, "1:5003")).unwrap();
    assert_eq!(movie.url, "http://127.0.0.1:8770/movie/me/secret/5003.mp4");
    assert_eq!(store.state.overrides.len(), 1);

    let s = &store.state.settings;
    assert_eq!((s.start, s.sort, s.scale), (Page::Favorites, Sort::Up, 125));
    assert_eq!(s.start_group, Some(key(1, "Sport")));
    assert_eq!(
        s.bar[..3],
        [
            (Page::Favorites, true),
            (Page::All, true),
            (Page::History, false)
        ]
    );
    assert_eq!(
        (s.square, s.embedded, s.low_latency, s.refresh_on_start),
        (true, true, true, true)
    );
    assert_eq!(
        (&s.mpv_options[..], &s.decoder[..], s.cache_seconds),
        ("--mute=yes", "no", 20)
    );
    assert_eq!(s.shows, [true, true, false]);
    let media = &store.state.media;
    assert_eq!(
        (media.at_once, media.streams, media.before, media.after),
        (3, 2, 5, 10)
    );
    assert_eq!(
        (&media.recordings[..], &media.relayed[..]),
        ("/tmp/rec", &[key(1, "0:1000")][..])
    );
    let recording = &store.state.recordings[0];
    assert_eq!(
        (&recording.title[..], recording.start),
        ("The news", 1_900_000_000_000)
    );
    assert_eq!(
        (&recording.key, recording.state),
        (&key(1, "0:1000"), Recorded::Scheduled)
    );
    let download = &store.state.downloads[0];
    assert_eq!(
        (download.state, download.bytes, download.total),
        (Loaded::Paused, 1000, 5000)
    );
    assert_eq!(
        (&download.file[..], download.etag.as_deref()),
        ("/tmp/Movie 4 (1983).mp4", Some("\"x\""))
    );
    assert_eq!(store.state.sync.server, "https://sync.example/box/");
    assert_eq!(
        (&store.state.sync.code[..], store.state.sync.last),
        ("0123456789abcdef", 1_790_000_000)
    );

    // The old library is not looked at again, and stays as it was for good.
    store.state.settings.scale = 90;
    store.touch();
    store.save();
    jobs::begin();
    jobs::finish();
    assert_eq!(Store::open(&folder).state.settings.scale, 90);
    assert_eq!(std::fs::read(&path).unwrap(), old);
    let modified = path.metadata().unwrap().modified().unwrap();
    assert_eq!(modified, long_ago);
    for beside in ["db_rust.sqlite-wal", "db_rust.sqlite-shm", "db_rust.copy"] {
        assert!(!folder.join(beside).exists(), "{beside}");
    }
}
