//! Imports 160,000 made-up entries and asks for lists of them. Use it with
//! `cargo run --release --example bench [m3u|xtream]`.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Instant;

use brentv::refresh::refresh;
use brentv::state::{Sort, Source, SourceKind};
use brentv::store::{Query, Store, View};

fn milliseconds(from: Instant) -> f64 {
    from.elapsed().as_secs_f64() * 1000.0
}

fn time(label: &str, mut work: impl FnMut() -> usize) {
    let mut times = vec![];
    let mut found = 0;
    for _ in 0..31 {
        let from = Instant::now();
        found = work();
        times.push(milliseconds(from));
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{label}: median={:.3}ms p95={:.3}ms ({found} entries)",
        times[15], times[29]
    );
}

fn memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = status.lines().find_map(|l| l.strip_prefix("VmHWM:"));
    peak.unwrap_or("unknown").trim().into()
}

fn main() {
    let kind = std::env::args().nth(1).unwrap_or("m3u".into());
    let folder = std::env::temp_dir().join(format!("brentv-bench-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut m3u = String::from("#EXTM3U\n");
    let mut lists = vec![];
    for (kind, total) in [(0, 100_000), (1, 50_000), (2, 10_000)] {
        let mut list = vec![];
        for i in 0..total {
            let topic = match i {
                i if i % 10 == 0 => "News",
                i if i % 7 == 0 => "Sport HD",
                _ => "Entertainment",
            };
            let name = format!("{} {topic} {i:06}", ["Live", "Movie", "Series"][kind]);
            let path = ["live", "movie", "series"][kind];
            let end = if kind == 1 { ".mp4" } else { ".ts" };
            m3u.push_str(&format!(
                "#EXTINF:-1 group-title=\"Category {}\",{name}\nhttp://127.0.0.1/{path}/{i}{end}\n",
                i % 100
            ));
            list.push(format!(
                r#"{{"category_id":"{}","container_extension":"mp4","name":"{name}","series_id":{},"stream_id":{}}}"#,
                i % 100, i + 1, i + 1
            ));
        }
        lists.push(format!("[{}]", list.join(",")));
    }
    let categories: Vec<String> = (0..100)
        .map(|i| format!(r#"{{"category_id":"{i}","category_name":"Category {i}"}}"#))
        .collect();
    let categories = format!("[{}]", categories.join(","));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let answers = Arc::new((lists, categories));
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let (mut socket, answers) = (socket.unwrap(), answers.clone());
            std::thread::spawn(move || {
                let mut request = [0; 8192];
                let n = socket.read(&mut request).unwrap();
                let text = String::from_utf8_lossy(&request[..n]);
                let body = match &text {
                    t if t.contains("categories") => &answers.1,
                    t if t.contains("get_vod") => &answers.0[1],
                    t if t.contains("get_series") => &answers.0[2],
                    _ => &answers.0[0],
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(body.as_bytes());
            });
        }
    });
    let mut source = match kind.as_str() {
        "xtream" => Source {
            url: format!("http://{address}/player_api.php"),
            username: "user".into(),
            password: "pass".into(),
            ..Source::new(SourceKind::Xtream)
        },
        _ => {
            let path = folder.join("list.m3u");
            std::fs::write(&path, &m3u).unwrap();
            Source {
                url: path.to_str().unwrap().into(),
                ..Source::new(SourceKind::File)
            }
        }
    };
    brentv::jobs::begin();
    let data = folder.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut store = Store::open(&data);
    source.id = store.add_source(source.clone());
    let labels = [
        "first import",
        "refresh",
        "refresh",
        "refresh with a new entry",
    ];
    // The server above always answers the same.
    let known = if kind == "xtream" { 3 } else { 4 };
    for label in &labels[..known] {
        if label.ends_with("new entry") {
            m3u.push_str("#EXTINF:-1 group-title=\"Category 1\",New\nhttp://127.0.0.1/new.ts\n");
            std::fs::write(&source.url, &m3u).unwrap();
        }
        let from = Instant::now();
        let has = [0, 1, 2].map(|k| store.has(source.id, k));
        let new = refresh(store.source(source.id).unwrap().clone(), has, &data);
        let read = milliseconds(from);
        if let Some(e) = &new.stats.error {
            panic!("{e}");
        }
        let imported: u32 = new.stats.kinds.iter().map(|k| k.imported).sum();
        assert!(store.apply(new));
        store.save();
        println!(
            "{label}: {:.1}ms, {read:.1}ms of it reading ({imported} entries)",
            milliseconds(from)
        );
    }
    let size = |folder: &std::path::Path| -> u64 {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|f| f.unwrap().metadata().unwrap().len())
            .sum()
    };
    println!("files: {:.1} MiB", size(&data) as f64 / 1048576.0);
    println!("peak memory: {}", memory());
    let query = |view, text: &str, words| Query {
        view,
        kinds: [true; 3],
        group: None,
        text: text.into(),
        words,
        sort: Sort::Provider,
        hidden: false,
    };
    time("open the library", || Store::open(&data).groups.len());
    time("all", || store.list(&query(View::All, "", false)).len());
    time("categories", || {
        store.list(&query(View::Categories, "", false)).len()
    });
    time("search \"news\"", || {
        store.list(&query(View::All, "news", false)).len()
    });
    time("search \"0999\"", || {
        store.list(&query(View::All, "0999", false)).len()
    });
    time("words \"news live\"", || {
        store.list(&query(View::All, "news live", true)).len()
    });
    time("category", || {
        store
            .list(&Query {
                group: Some(5),
                ..query(View::All, "", false)
            })
            .len()
    });
    time("by name", || {
        store
            .list(&Query {
                sort: Sort::Up,
                ..query(View::All, "", false)
            })
            .len()
    });
    for id in store
        .list(&query(View::All, "", false))
        .into_iter()
        .step_by(3000)
        .take(50)
    {
        let item = store.item(id).unwrap();
        store.set_favorite(&item, true);
        store.watched(&item);
    }
    time("favorites", || {
        store.list(&query(View::Favorites, "", false)).len()
    });
    time("history", || {
        store.list(&query(View::History, "", false)).len()
    });
    println!("peak memory: {}", memory());
    std::fs::remove_dir_all(&folder).unwrap();
}
