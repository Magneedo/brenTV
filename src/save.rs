//! Keeps the [`State`] in an SQLite database: a row for each mark, because
//! they become many over the years, and one for each other part, as JSON. A
//! change is one transaction, which is on the disk when it ends: after a crash
//! or a power failure all of it is there, or nothing. A copy of the last day
//! stands beside the database, for when the disk itself fails.

use std::fs::{File, Permissions, copy, rename};
use std::io::ErrorKind;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::sqlite::{Cells, Db, Mode, Trouble, Value};
use crate::state::{Key, Mark, Marks, State};
use crate::util::now;

const FILE: &str = "state.sqlite";
const COPY: &str = "state.backup";
/// Counted up when an older brenTV cannot read what a newer one writes.
const VERSION: i64 = 1;

const TABLES: &str = "
CREATE TABLE part(name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE mark(
    source INTEGER NOT NULL, key TEXT NOT NULL,
    favorite INTEGER NOT NULL, favorite_at INTEGER, hidden INTEGER NOT NULL,
    watched INTEGER, unwatched INTEGER, position INTEGER, position_at INTEGER,
    episode TEXT, PRIMARY KEY(source, key)
) WITHOUT ROWID;";

/// What of the state is written.
#[derive(Default)]
pub struct Changes {
    /// These are all there is; what stands there now goes.
    pub whole: bool,
    /// Lists came into the folder or left it.
    pub lists: bool,
    /// Sources whose marks go.
    pub gone: Vec<u32>,
    /// Parts by name, as JSON.
    pub parts: Vec<(String, String)>,
    pub marks: Vec<Mark>,
}

pub struct Save {
    db: Db,
    folder: PathBuf,
    /// All that was to be written is.
    pub good: bool,
    /// The database turned out damaged. It stays until all there is comes
    /// from memory.
    pub damaged: bool,
    /// A new database took the place of a damaged one.
    renewed: bool,
    /// When a copy was last tried.
    tried: Option<Instant>,
}

/// What was there.
pub struct Found {
    pub save: Save,
    /// Nothing in a new library.
    pub state: Option<State>,
    /// What the person should know about it.
    pub notice: Option<String>,
}

impl Save {
    pub fn open(folder: &Path) -> Result<Found> {
        let from = folder.join(COPY);
        let error = match Save::read(folder) {
            // There was one, or there would be no copy.
            Ok((_, None)) if from.exists() => anyhow!(Damage("it was empty".into())),
            Ok((save, state)) => {
                let lost = damaged(folder).filter(|_| state.is_none()).map(|file| {
                    format!(
                        "Your library was damaged on the disk, and there was no copy of it yet. \
                        What is left of it is in {}.",
                        file.display()
                    )
                });
                return Ok(Found {
                    save,
                    state,
                    notice: lost,
                });
            }
            Err(e) => e,
        };
        if !is_damage(&error) || !from.exists() {
            return Err(error);
        }
        let days = age(&from).map_or(0, |age| age.as_secs() / 86_400);
        put_aside(folder)?;
        let new = folder.join("state.new");
        copy(&from, &new)?;
        File::open(&new)?.sync_all()?;
        rename(&new, folder.join(FILE))?;
        let (save, state) = Save::read(folder)?;
        let when = match days {
            0 => "less than a day ago".into(),
            1 => "yesterday".into(),
            n => format!("{n} days ago"),
        };
        Ok(Found {
            save,
            state,
            notice: Some(format!(
                "Your library was damaged on the disk ({error}). It is back to how it was {when}."
            )),
        })
    }

    fn connect(folder: &Path) -> Result<Save> {
        let path = folder.join(FILE);
        // A new iPhone app has none.
        std::fs::create_dir_all(folder)?;
        // It has passwords in it.
        create(&path).context("It cannot be written")?;
        let open = |first: &str| {
            let db = Db::open(&path, Mode::Create)?;
            // Readers never wait, and a change is one write. The log stays short.
            db.run(&format!(
                "PRAGMA busy_timeout = 5000; {first}; PRAGMA journal_mode = WAL;
                PRAGMA synchronous = FULL; PRAGMA wal_autocheckpoint = 100"
            ))?;
            anyhow::Ok(db)
        };
        let db = open("").or_else(|e| match is_damage(&e) {
            true => Err(e),
            // On a full disk there is no room for the file by which several
            // programs share the log.
            false => open("PRAGMA locking_mode = EXCLUSIVE").map_err(|_| e),
        })?;
        Ok(Save {
            db,
            folder: folder.into(),
            good: true,
            damaged: false,
            renewed: false,
            tried: None,
        })
    }

    fn read(folder: &Path) -> Result<(Save, Option<State>)> {
        let save = Save::connect(folder)?;
        let db = &save.db;
        match db.number("PRAGMA user_version")? {
            0 => return Ok((save, None)),
            VERSION => {}
            _ => bail!("It was made by a newer version of brenTV"),
        }
        let mut parts = vec![];
        db.each("SELECT name, value FROM part", |c| {
            parts.push(format!("{:?}:{}", c.text(0), c.text(1)));
        })?;
        let mut state: State = serde_json::from_str(&format!("{{{}}}", parts.join(",")))?;
        let (mut marks, mut trouble) = (vec![], None);
        db.each(
            "SELECT source, key, favorite, favorite_at, hidden, watched, unwatched, position,
            position_at, episode FROM mark",
            |c| match mark(&c) {
                Ok(mark) => marks.push(mark),
                Err(e) => trouble = Some(e),
            },
        )?;
        if let Some(e) = trouble {
            return Err(e);
        }
        state.marks = Marks::read(marks);
        Ok((save, Some(state)))
    }

    /// Writes a change. If that finds the database damaged, a new one takes
    /// its place with the next change that is whole.
    pub fn write(&mut self, changes: &Changes) -> Result<()> {
        if self.damaged && changes.whole && !self.renewed {
            // Closed first: SQLite removes the log by its name then.
            self.db = Db::open(Path::new(":memory:"), Mode::Create)?;
            put_aside(&self.folder)?;
            *self = Save::connect(&self.folder)?;
            self.renewed = true;
        }
        let done = self.put(changes);
        if done.is_err() {
            let _ = self.db.run("ROLLBACK");
        }
        self.good = done.is_ok() && (self.good || changes.whole);
        self.damaged |= done.as_ref().is_err_and(is_damage);
        done
    }

    /// Copies the database once a day, if it is whole.
    pub fn back_up(&mut self) -> Result<()> {
        let done = self.copy();
        self.damaged |= done.as_ref().is_err_and(is_damage);
        done
    }

    fn put(&self, changes: &Changes) -> Result<()> {
        let db = &self.db;
        if changes.lists {
            // They are on the disk before what is written about them.
            let _ = File::open(&self.folder).and_then(|f| f.sync_all());
        }
        db.run("BEGIN IMMEDIATE")?;
        if db.number("PRAGMA user_version")? == 0 {
            db.run(TABLES)?;
            db.run(&format!("PRAGMA user_version = {VERSION}"))?;
        }
        if changes.whole {
            db.run("DELETE FROM part; DELETE FROM mark")?;
        }
        for source in &changes.gone {
            db.run(&format!("DELETE FROM mark WHERE source = {source}"))?;
        }
        let put = db.prepare("REPLACE INTO part VALUES(?, ?)")?;
        for (name, value) in &changes.parts {
            put.run(&[name[..].into(), value[..].into()])?;
        }
        let put = db.prepare("REPLACE INTO mark VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")?;
        let remove = db.prepare("DELETE FROM mark WHERE source = ? AND key = ?")?;
        for m in &changes.marks {
            let (source, key) = (i64::from(m.key.source), &m.key.key[..]);
            if !m.is_used() || key.is_empty() {
                remove.run(&[source.into(), key.into()])?;
                continue;
            }
            let episode = m.episode.as_ref().map(serde_json::to_string).transpose()?;
            put.run(&[
                source.into(),
                key.into(),
                m.favorite.into(),
                m.favorite_at.into(),
                i64::from(m.hidden).into(),
                m.watched.into(),
                m.unwatched.into(),
                m.position.into(),
                m.position_at.into(),
                Value::Text(episode.as_deref()),
            ])?;
        }
        db.run("COMMIT")
    }

    fn copy(&mut self) -> Result<()> {
        let path = self.folder.join(COPY);
        let (hour, day) = (Duration::from_secs(3600), Duration::from_secs(86_400));
        if self.tried.is_some_and(|at| at.elapsed() < hour)
            || age(&path).is_some_and(|age| age < day)
            || self.db.number("PRAGMA user_version")? == 0
        {
            return Ok(());
        }
        self.tried = Some(Instant::now());
        let mut answer = String::new();
        self.db
            .each("PRAGMA quick_check", |c| answer = c.string(0))?;
        if answer != "ok" {
            bail!(Damage(answer));
        }
        let new = self.folder.join("state.new");
        let _ = std::fs::remove_file(&new);
        let name = new.to_string_lossy();
        let copy = self.db.prepare("VACUUM INTO ?")?;
        copy.run(&[name[..].into()])?;
        // Nobody else gets into the folder, but the file may be taken elsewhere.
        std::fs::set_permissions(&new, Permissions::from_mode(0o600))?;
        File::open(&new)?.sync_all()?;
        rename(&new, &path)?;
        Ok(())
    }
}

/// The database can be read, but not all that is in it.
#[derive(Debug)]
struct Damage(String);
impl std::fmt::Display for Damage {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Damage {}

pub fn is_damage(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Trouble>().is_some_and(Trouble::is_damage)
        || e.is::<Damage>()
        || e.is::<serde_json::Error>()
}

fn mark(c: &Cells) -> Result<Mark> {
    // SQLite reads what is missing at the end of a file as zeros.
    let missing = || anyhow!(Damage("a part of it is missing".into()));
    let never_empty = |i| c.number(i).ok_or_else(missing);
    let text = |i| std::str::from_utf8(c.blob(i)).map_err(|_| missing());
    let key = Some(text(1)?).filter(|k| !k.is_empty());
    let episode = Some(text(9)?).filter(|e| !e.is_empty());
    Ok(Mark {
        key: Key {
            source: never_empty(0)? as u32,
            key: key.ok_or_else(missing)?.into(),
        },
        favorite: never_empty(2)?,
        favorite_at: c.number(3),
        hidden: never_empty(4)? == 1,
        watched: c.number(5),
        unwatched: c.number(6),
        position: c.number(7),
        position_at: c.number(8),
        episode: episode.map(serde_json::from_str).transpose()?,
        kind: None,
    })
}

/// Makes a file that only the person can read, unless it is there.
fn create(path: &Path) -> std::io::Result<()> {
    let mut options = File::options();
    let made = options.write(true).create_new(true).mode(0o600).open(path);
    match made {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Keeps a damaged database under another name: somebody may still get
/// something out of it.
fn put_aside(folder: &Path) -> Result<()> {
    let mut names = (now()..).map(|time| format!("state.damaged-{time}"));
    let damaged = names.find(|n| !folder.join(n).exists());
    let damaged = damaged.unwrap_or_default();
    for end in ["", "-wal", "-shm"] {
        let from = folder.join(format!("{FILE}{end}"));
        if from.exists() {
            rename(from, folder.join(format!("{damaged}{end}")))?;
        }
    }
    Ok(())
}

/// The last database that was put aside.
fn damaged(folder: &Path) -> Option<PathBuf> {
    let all = std::fs::read_dir(folder).ok()?.flatten().map(|f| f.path());
    let is = |path: &PathBuf| {
        let name = path.file_name().map(|n| n.to_string_lossy());
        name.is_some_and(|n| n.starts_with("state.damaged-") && !n.ends_with("-shm"))
    };
    all.filter(is).max()
}

fn age(path: &Path) -> Option<Duration> {
    path.metadata().ok()?.modified().ok()?.elapsed().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Builder, Part, Row};
    use crate::jobs;
    use crate::state::{Choice, Episode, Override, Source, SourceKind};
    use crate::store::{Id, Item, Query, Show, Store, View};
    use crate::sync::Target;

    /// A folder that goes with the test.
    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Folder {
            let name = format!("brentv-save-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&path);
            Folder(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join(FILE)
        }

        fn damaged(&self) -> usize {
            let all = std::fs::read_dir(&self.0).unwrap().flatten();
            let names = all.map(|f| f.file_name().to_string_lossy().into_owned());
            let is = |name: &String| name.starts_with("state.damaged") && !name.ends_with('m');
            names.filter(|n| is(n) && !n.ends_with('l')).count()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mark(source: u32, key: &str, position: i64) -> Mark {
        Mark {
            key: Key {
                source,
                key: key.into(),
            },
            position: Some(position),
            ..Default::default()
        }
    }

    fn write(save: &mut Save, marks: Vec<Mark>) {
        let changes = Changes {
            marks,
            parts: vec![("seen".into(), "\"1\"".into())],
            ..Default::default()
        };
        save.write(&changes).unwrap();
    }

    /// All of the state as text, whatever the order of the marks.
    fn all(state: &State) -> (String, Vec<String>) {
        let marks = state.marks.iter().filter(|m| m.is_used());
        let mut marks: Vec<_> = marks.map(|m| serde_json::to_string(m).unwrap()).collect();
        marks.sort();
        (serde_json::to_string(state).unwrap(), marks)
    }

    /// A store with 40 movies and 10 series from each of two sources.
    fn library(folder: &Folder) -> Store {
        let mut store = Store::open(&folder.0);
        for _ in 0..2 {
            let id = store.add_source(Source {
                url: "http://a.example".into(),
                ..Source::new(SourceKind::Xtream)
            });
            for (kind, count) in [(1, 40), (2, 10)] {
                let mut list = Builder::default();
                for i in 0..count {
                    let name = format!("{kind} {i}");
                    list.add(&Row {
                        id: i,
                        place: i as u32,
                        name: &name,
                        group: Some((i as usize % 5, ["A", "B", "C", "D", "E"][i as usize % 5])),
                        ..Default::default()
                    });
                }
                let path = Part::path(&folder.0, id, kind);
                list.write(&path, 7).unwrap();
            }
        }
        store.load();
        store
    }

    #[test]
    fn whatever_changes_is_saved() {
        let folder = Folder::new("all");
        let mut store = library(&folder);
        jobs::begin();
        let mut seed = 1u64;
        let mut random = |below: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };
        let query = |view, kind: usize| Query {
            view,
            kinds: [false, kind == 1, kind == 2],
            group: None,
            text: String::new(),
            words: false,
            sort: Default::default(),
            hidden: false,
        };
        let episode = |n: i64, name: &str| Episode {
            series: 3,
            id: n,
            name: name.into(),
            season: 1,
            number: Some(n),
            file: "mkv".into(),
        };
        for round in 0..1500 {
            let movies = store.list(&query(View::All, 1));
            let item: Item = match (random(4), movies.is_empty()) {
                (0, _) => store
                    .episode_item(1, &episode(random(9) as i64, "E"))
                    .unwrap_or_default(),
                (_, true) => Item::default(),
                _ => store.item(movies[random(movies.len())]).unwrap(),
            };
            let group = random(store.groups.len()) as u32;
            match random(17) {
                _ if item.key.key.is_empty() => store.show_all_hidden(),
                0..3 => store.set_position(&item, random(9000) as i64),
                3 => store.set_favorite(&item, true),
                4 => store.set_favorite(&item, false),
                5 => store.watched(&item),
                6 => store.forget_watched(&item),
                7 => store.hide(&item, random(2) == 0),
                8 => store.hide_group(group, random(2) == 0),
                9 => store.set_favorite_group(group, random(2) == 0),
                10 => {
                    let all = store.list(&query(View::Favorites, 1));
                    if all.len() > 1 {
                        let place = random(all.len() - 1);
                        store.swap_favorites(all[place], all[place + 1]);
                    }
                }
                11 if round % 5 == 0 => store.clear_history(),
                12 if round % 5 == 0 => store.show_all_hidden(),
                13 => {
                    store.adjust(Target::Entry(Box::new(item)), |m| m.watched = Some(5));
                    store.trim_history(|_, _| std::cmp::Ordering::Equal);
                    store.show_marks();
                }
                14 => {
                    store.append_favorite(Target::Entry(Box::new(item)));
                    store.show_marks();
                }
                15 => {
                    let episodes = (0..9).map(|n| episode(n, &format!("E {round}")));
                    let show = Show {
                        source: 1,
                        series: 3,
                        episodes: episodes.collect(),
                        ..Default::default()
                    };
                    store.save_show(&show).unwrap();
                }
                16 => {
                    store.state.overrides.push(Override {
                        key: item.key.clone(),
                        what: Choice::Alone,
                    });
                    store.touch();
                }
                _ => {}
            }
            if round == 900 {
                store.remove_source(2);
            }
            if round == 1200 {
                // A change that got lost comes with the next.
                store.state.marks.saved();
                store.not_saved();
                store.touch();
            }
            if random(3) == 0 {
                store.save();
            }
            if round % 100 == 99 {
                store.save();
                jobs::finish();
                let there = Save::open(&folder.0).unwrap().state.unwrap();
                assert!(all(&there) == all(&store.state), "after {round}");
            }
        }
        assert!(store.state.marks.len() > 30);
        // And the store shows the same after a new start.
        let again = Store::open(&folder.0);
        for (view, kind) in [(View::All, 1), (View::Favorites, 1), (View::History, 1)] {
            let names = |s: &Store| -> Vec<String> {
                let all = s.list(&query(view, kind)).into_iter();
                all.map(|id: Id| s.name(id).to_string()).collect()
            };
            let (mut a, mut b) = (names(&store), names(&again));
            if view == View::History {
                // Many are of the same second.
                a.sort();
                b.sort();
            }
            assert_eq!(a, b);
        }
    }

    #[test]
    fn a_change_is_there_or_not() {
        let folder = Folder::new("whole");
        let mut save = Save::open(&folder.0).unwrap().save;
        assert!(Save::open(&folder.0).unwrap().state.is_none());
        write(&mut save, vec![mark(1, "a", 1), mark(1, "b", 2)]);
        // The third is no JSON, so none of the change comes.
        let changes = Changes {
            whole: true,
            parts: vec![("next".into(), "2".into())],
            marks: vec![mark(1, "c", 3)],
            ..Default::default()
        };
        save.db.run("CREATE TRIGGER t BEFORE INSERT ON mark WHEN NEW.key = 'c' BEGIN SELECT raise(ABORT, 'no'); END").unwrap();
        assert!(save.write(&changes).is_err());
        let state = Save::open(&folder.0).unwrap().state.unwrap();
        assert_eq!(
            (state.marks.len(), state.next, &state.seen[..]),
            (2, 0, "1")
        );
        save.db.run("DROP TRIGGER t").unwrap();
        save.write(&changes).unwrap();
        let state = Save::open(&folder.0).unwrap().state.unwrap();
        assert_eq!((state.marks.len(), state.next, &state.seen[..]), (1, 2, ""));
        // Nobody else can read the passwords in it.
        save.back_up().unwrap();
        let wal = format!("{FILE}-wal");
        for file in [FILE, &wal, COPY] {
            let file = folder.0.join(file);
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    /// Overwrites the file and drops the log of changes.
    fn damage(folder: &Folder) {
        let size = folder.file().metadata().unwrap().len() as usize;
        std::fs::write(folder.file(), vec![0x5a; size]).unwrap();
        for end in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(folder.0.join(format!("{FILE}{end}")));
        }
    }

    #[test]
    fn a_damaged_library_comes_back() {
        let folder = Folder::new("damaged");
        let mut save = Save::open(&folder.0).unwrap().save;
        save.back_up().unwrap();
        assert!(!folder.0.join(COPY).exists(), "nothing is in it yet");
        write(&mut save, vec![mark(1, "a", 1)]);
        save.back_up().unwrap();
        write(&mut save, vec![mark(1, "b", 2)]);
        // Once a day is enough.
        save.back_up().unwrap();
        drop(save);
        damage(&folder);
        let found = Save::open(&folder.0).unwrap();
        assert!(found.notice.unwrap().contains("damaged"));
        assert_eq!(found.state.unwrap().marks.len(), 1);
        assert_eq!(folder.damaged(), 1);
        assert!(Save::open(&folder.0).unwrap().notice.is_none());
        // Cut off within a page, which SQLite does not always notice.
        for cut in [42, 83, 500, 1000, 3000] {
            let mut save = Save::open(&folder.0).unwrap().save;
            let many = (0..90).map(|i| mark(1, &format!("0:{i}"), i));
            write(&mut save, many.collect());
            save.db.run("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
            drop(save);
            let size = std::fs::metadata(folder.file()).unwrap().len();
            let file = File::options().write(true).open(folder.file()).unwrap();
            file.set_len(size - cut).unwrap();
            assert!(Save::open(&folder.0).unwrap().notice.is_some(), "{cut}");
        }
        // As when brenTV ends after the damaged one is away.
        std::fs::remove_file(folder.file()).unwrap();
        let found = Save::open(&folder.0).unwrap();
        assert!(found.notice.is_some());
        assert_eq!(found.state.unwrap().marks.len(), 1);
        drop(found.save);
        // Without the copy nothing is written over it.
        std::fs::remove_file(folder.0.join(COPY)).unwrap();
        damage(&folder);
        let before = std::fs::read(folder.file()).unwrap();
        let store = Store::open(&folder.0);
        assert!(store.broken.is_some());
        assert_eq!(std::fs::read(folder.file()).unwrap(), before);
    }

    #[test]
    fn a_value_that_makes_no_sense_is_damage() {
        let folder = Folder::new("value");
        let mut save = Save::open(&folder.0).unwrap().save;
        write(&mut save, vec![mark(1, "a", 1)]);
        save.back_up().unwrap();
        drop(save);
        for change in [
            "UPDATE part SET value = '{'",
            "UPDATE mark SET key = CAST(x'61ff' AS TEXT)",
            "UPDATE mark SET key = ''",
        ] {
            let save = Save::open(&folder.0).unwrap().save;
            save.db.run(change).unwrap();
            drop(save);
            let found = Save::open(&folder.0).unwrap();
            assert!(found.notice.is_some(), "{change}");
            let state = found.state.unwrap();
            assert_eq!((state.marks.len(), &state.seen[..]), (1, "1"));
        }
        // One from the future is none, and is left alone.
        let folder = Folder::new("future");
        let save = Save::open(&folder.0).unwrap().save;
        save.db.run("PRAGMA user_version = 99").unwrap();
        let Err(e) = Save::open(&folder.0) else {
            panic!()
        };
        assert!(e.to_string().contains("newer"));
        assert_eq!(folder.damaged(), 0);
    }

    #[test]
    fn damage_found_at_the_end_is_mended_too() {
        let folder = Folder::new("end");
        let mut store = library(&folder);
        for row in store.list(&Query {
            view: View::All,
            kinds: [false, true, false],
            group: None,
            text: String::new(),
            words: false,
            sort: Default::default(),
            hidden: false,
        }) {
            let item = store.item(row).unwrap();
            store.set_position(&item, 60);
        }
        store.finish();
        assert!(
            folder.0.join(COPY).exists(),
            "copied after the first change"
        );
        {
            let save = store.save.as_ref().unwrap().lock().unwrap();
            save.db.run("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
            let mut file = std::fs::read(folder.file()).unwrap();
            file[4096..].fill(0x5a);
            std::fs::write(folder.file(), &file).unwrap();
            save.db.run("PRAGMA shrink_memory").unwrap();
        }
        store.state.next = 9;
        // Its file stays: nothing says yet that it is not needed.
        let kept = folder.0.join("original.ts");
        std::fs::write(&kept, "").unwrap();
        store.remove_later(vec![kept.clone()]);
        store.finish();
        assert!(kept.exists());
        assert_eq!(folder.damaged(), 1);
        let again = Save::open(&folder.0).unwrap().state.unwrap();
        assert!(all(&again) == all(&store.state));
        store.remove_later(vec![kept.clone()]);
        jobs::finish();
        assert!(!kept.exists());
        // A database that is gone with no copy of it is told.
        drop(store);
        jobs::replies();
        std::fs::remove_file(folder.0.join(COPY)).unwrap();
        std::fs::remove_file(folder.file()).unwrap();
        let notice = Save::open(&folder.0).unwrap().notice.unwrap();
        assert!(notice.contains("state.damaged-"));
    }

    #[test]
    fn what_a_source_left_is_not_the_next_ones() {
        let folder = Folder::new("left");
        let mut store = library(&folder);
        assert_eq!(store.lists(2), [None, Some(7), Some(7)]);
        // What is damaged is fetched again, and shown until then.
        store.damaged.insert((2, 1));
        store.load();
        assert_eq!(store.lists(2), [None, None, Some(7)]);
        assert_eq!(store.files().len(), 4);
        // As after a restored copy, which knows only the first.
        store.state.sources.pop();
        store.state.next = 2;
        assert_eq!(store.add_source(Source::new(SourceKind::Xtream)), 2);
        store.load();
        assert_eq!(store.files().len(), 2);
    }

    #[test]
    fn damage_found_later_is_mended_from_memory() {
        let folder = Folder::new("later");
        let mut save = Save::open(&folder.0).unwrap().save;
        let many: Vec<Mark> = (0..500).map(|i| mark(1, &format!("0:{i}"), i)).collect();
        write(&mut save, many.clone());
        save.db.run("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        // The disk forgets all but the first page, and SQLite the rest.
        let mut file = std::fs::read(folder.file()).unwrap();
        file[4096..].fill(0x5a);
        std::fs::write(folder.file(), &file).unwrap();
        save.db.run("PRAGMA shrink_memory").unwrap();
        let one = Changes {
            marks: vec![mark(1, "0:250", 7)],
            ..Default::default()
        };
        assert!(save.write(&one).is_err_and(|e| is_damage(&e)));
        assert!(save.damaged && !save.good);
        assert_eq!(folder.damaged(), 0, "it stays until there is a new one");
        // The app answers with all it has.
        let all = Changes {
            whole: true,
            marks: many,
            ..Default::default()
        };
        save.write(&all).unwrap();
        // The log is there too, had the app ended here.
        let there = Save::open(&folder.0).unwrap().state.unwrap();
        assert_eq!(there.marks.len(), 500);
        drop(save);
        let found = Save::open(&folder.0).unwrap();
        assert!(found.notice.is_none());
        assert_eq!(found.state.unwrap().marks.len(), 500);
        assert_eq!(folder.damaged(), 1);
    }
}
