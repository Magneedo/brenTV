//! Everything brenTV remembers besides the providers' lists: sources,
//! favorites, history, settings, recordings and downloads. All of it is in
//! memory; [`crate::save`] keeps it on the disk.

use std::ops::Deref;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    pub sources: Vec<Source>,
    /// The number the next source gets. Numbers are never used again.
    pub next: u32,
    /// Saved one by one, not with the rest.
    #[serde(skip)]
    pub marks: Marks,
    /// The same for categories, by their names.
    pub groups: Vec<Mark>,
    pub overrides: Vec<Override>,
    pub settings: Settings,
    pub media: Media,
    pub recordings: Vec<Recording>,
    pub downloads: Vec<Download>,
    pub sync: Sync,
    /// Where files of the person's own were left, and when: seconds and
    /// milliseconds since 1970.
    pub local: Vec<(String, i64, i64)>,
    /// The version whose news were shown.
    pub seen: String,
    /// Width, height and scale of the window.
    pub window: Option<(u32, u32, f32)>,
    /// Where the system keeps the fonts, as the interface remembers it.
    pub fonts: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    #[default]
    File,
    Link,
    Xtream,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Source {
    pub id: u32,
    pub name: String,
    pub kind: SourceKind,
    /// Address or path.
    pub url: String,
    pub username: String,
    pub password: String,
    pub enabled: bool,
    pub agent: String,
    pub stream_agent: String,
    pub guide: String,
    /// What to import: live channels, movies, series.
    pub imports: [bool; 3],
    pub rules: [Rule; 3],
    /// Seconds since 1970.
    pub updated: i64,
    pub stats: Option<Stats>,
}

/// Which categories of a kind to import.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Rule {
    /// Only the listed ones; otherwise all but the listed ones.
    pub only: bool,
    pub categories: Vec<Category>,
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
#[derive(Debug)]
pub struct Category {
    pub name: String,
    pub listed: bool,
    pub count: Option<u32>,
}

impl Rule {
    pub fn allows(&self, category: Option<&str>) -> bool {
        let listed = |name| self.categories.iter().any(|c| c.listed && c.name == name);
        category.is_some_and(listed) == self.only
    }

    /// Takes over what the provider has now. Categories it no longer has stay
    /// if there is a rule for them.
    pub fn update(&mut self, now: Vec<(String, Option<u32>)>, counted: bool) {
        let mut all: Vec<Category> = now
            .into_iter()
            .map(|(name, count)| {
                let old = self.categories.iter().find(|c| c.name == name);
                Category {
                    listed: old.is_some_and(|c| c.listed),
                    count: if counted {
                        count
                    } else {
                        old.and_then(|c| c.count)
                    },
                    name,
                }
            })
            .collect();
        for old in self.categories.drain(..).filter(|c| c.listed) {
            if !all.iter().any(|c| c.name == old.name) {
                all.push(Category { count: None, ..old });
            }
        }
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all.dedup_by(|a, b| a.name == b.name);
        self.categories = all;
    }

    /// Makes `listed` the whole list, also with names nobody knows yet.
    pub fn list(&mut self, only: bool, listed: &[String]) {
        self.only = only;
        for c in &mut self.categories {
            c.listed = false;
        }
        for name in listed.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            match self.categories.iter_mut().find(|c| c.name == name) {
                Some(c) => c.listed = true,
                None => self.categories.push(Category {
                    name: name.into(),
                    listed: true,
                    count: None,
                }),
            }
        }
        self.categories.sort_by(|a, b| a.name.cmp(&b.name));
    }
}

impl Source {
    pub fn new(kind: SourceKind) -> Source {
        Source {
            kind,
            enabled: true,
            imports: [true; 3],
            ..Default::default()
        }
    }

    pub fn secrets(&self) -> [&str; 2] {
        [&self.username, &self.password]
    }

    /// Whether `other` asks the provider for the same things.
    pub fn asks_like(&self, other: &Source) -> bool {
        (
            self.id,
            &self.url,
            &self.username,
            &self.password,
            &self.agent,
            self.enabled,
        ) == (
            other.id,
            &other.url,
            &other.username,
            &other.password,
            &other.agent,
            other.enabled,
        )
    }
}

/// How an import went.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Stats {
    pub error: Option<String>,
    pub milliseconds: u32,
    pub finished: i64,
    pub kinds: [KindStats; 3],
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct KindStats {
    pub enabled: bool,
    pub error: Option<String>,
    pub fetched: u32,
    pub imported: u32,
    pub excluded: u32,
    pub categories: u32,
    pub categories_excluded: u32,
}

/// Names a channel, movie, series, episode or category for good. The second
/// part is the same on all devices, see [`crate::sync`].
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub source: u32,
    pub key: String,
}

impl Key {
    /// Live, movie or series; episodes are movies. Not for categories.
    pub fn kind(&self) -> u8 {
        match self.key.split_once('\t') {
            Some((url, _)) => crate::refresh::kind_of(url),
            None => {
                let kind = self.key.split(':').next().unwrap_or("");
                kind.parse().unwrap_or(crate::kind::MOVIE)
            }
        }
    }
}

/// What the person did with an entry.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Mark {
    #[serde(flatten)]
    pub key: Key,
    /// Place among the favorites, from 1; 0 for none.
    #[serde(skip_serializing_if = "is_default")]
    pub favorite: i64,
    /// When that was chosen, in milliseconds.
    #[serde(skip_serializing_if = "is_default")]
    pub favorite_at: Option<i64>,
    #[serde(skip_serializing_if = "is_default")]
    pub hidden: bool,
    /// Last watched and taken from the history, in seconds.
    #[serde(skip_serializing_if = "is_default")]
    pub watched: Option<i64>,
    #[serde(skip_serializing_if = "is_default")]
    pub unwatched: Option<i64>,
    /// Where it was left, in seconds, and when that was, in milliseconds.
    #[serde(skip_serializing_if = "is_default")]
    pub position: Option<i64>,
    #[serde(skip_serializing_if = "is_default")]
    pub position_at: Option<i64>,
    /// Episodes are not in the catalog.
    #[serde(skip_serializing_if = "is_default")]
    pub episode: Option<Episode>,
    /// What a category holds; nothing for several kinds.
    #[serde(skip_serializing_if = "is_default")]
    pub kind: Option<u8>,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Mark {
    /// Whether it says anything.
    pub fn is_used(&self) -> bool {
        self.favorite > 0
            || self.hidden
            || self.position.is_some()
            || [
                self.favorite_at,
                self.watched,
                self.unwatched,
                self.position_at,
            ]
            .iter()
            .any(Option::is_some)
    }
}

/// Marks which know what is not saved yet: there is no other way to change
/// one than [`Marks::edit`].
#[derive(Default)]
pub struct Marks {
    all: Vec<Mark>,
    changed: Vec<usize>,
}

impl Deref for Marks {
    type Target = [Mark];
    fn deref(&self) -> &[Mark] {
        &self.all
    }
}

impl Marks {
    pub fn push(&mut self, mark: Mark) {
        self.changed.push(self.all.len());
        self.all.push(mark);
    }

    pub fn edit(&mut self, i: usize) -> &mut Mark {
        self.changed.push(i);
        &mut self.all[i]
    }

    /// Forgets those of a source. The places of the others change, so what
    /// was changed before has to be saved.
    pub fn remove(&mut self, source: u32) {
        self.all.retain(|m| m.key.source != source);
        self.changed.clear();
    }

    pub fn is_saved(&self) -> bool {
        self.changed.is_empty()
    }

    /// These come from where they are saved.
    pub fn read(all: Vec<Mark>) -> Marks {
        Marks {
            all,
            changed: vec![],
        }
    }

    /// Those that changed since they were saved, which they are now.
    pub fn saved(&mut self) -> Vec<Mark> {
        let mut changed = std::mem::take(&mut self.changed);
        changed.sort_unstable();
        changed.dedup();
        changed.into_iter().map(|i| self.all[i].clone()).collect()
    }
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Episode {
    pub series: i64,
    pub id: i64,
    pub name: String,
    /// [`NO_SEASON`] for those without one.
    pub season: i64,
    pub number: Option<i64>,
    /// The kind of file, as in "mkv".
    pub file: String,
}
pub const NO_SEASON: i64 = -9999;

/// A choice about alternate feeds that differs from what the names say.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Override {
    #[serde(flatten)]
    pub key: Key,
    pub what: Choice,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Alone,
    With(Key),
    Preferred,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Page {
    #[default]
    All,
    Categories,
    Favorites,
    History,
    Downloads,
    Recordings,
    Settings,
}
pub const PAGES: [Page; 7] = [
    Page::All,
    Page::Categories,
    Page::Favorites,
    Page::History,
    Page::Downloads,
    Page::Recordings,
    Page::Settings,
];

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Provider,
    Up,
    Down,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub start: Page,
    /// The category shown at the start, when `start` is the categories.
    pub start_group: Option<Key>,
    /// The bar at the bottom: pages in order, and whether they are shown.
    pub bar: Vec<(Page, bool)>,
    pub sort: Sort,
    pub refresh_on_start: bool,
    pub shows: [bool; 3],
    pub tv: bool,
    pub square: bool,
    /// Percent.
    pub scale: u32,
    pub shortcuts: bool,
    /// Milliseconds.
    pub search_delay: u32,

    pub guide: bool,
    pub guide_tiles: bool,
    pub guide_titles: bool,
    pub full_guide: bool,
    pub catch_up: bool,
    pub xmltv: bool,

    pub embedded: bool,
    pub mpv: String,
    /// mpv's `hwdec`; empty leaves it to mpv.conf.
    pub decoder: String,
    pub cache_seconds: u32,
    pub cache_megabytes: u32,
    pub mpv_options: String,
    pub reuse_window: bool,
    pub low_latency: bool,
    pub number_keys: bool,
    pub find_qualities: bool,

    pub prefer_hls: bool,
    pub background_audio: bool,
    pub auto_pip: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            start: Page::All,
            start_group: None,
            bar: vec![],
            sort: Sort::Provider,
            refresh_on_start: false,
            shows: [true; 3],
            tv: false,
            square: false,
            scale: 100,
            shortcuts: true,
            search_delay: 0,
            guide: true,
            guide_tiles: true,
            guide_titles: true,
            full_guide: true,
            catch_up: true,
            xmltv: false,
            embedded: false,
            mpv: "mpv".into(),
            decoder: "auto-safe".into(),
            cache_seconds: 10,
            cache_megabytes: 150,
            mpv_options: String::new(),
            reuse_window: true,
            low_latency: false,
            number_keys: false,
            find_qualities: true,
            prefer_hls: true,
            background_audio: true,
            auto_pip: true,
        }
    }
}

const LINUX: bool = cfg!(not(target_os = "ios"));

impl Settings {
    /// Puts the bar in order: every page once, the settings last, and one
    /// more page at least.
    pub fn arrange(&mut self) {
        let mut bar: Vec<(Page, bool)> = vec![];
        for (page, shown) in self.bar.drain(..) {
            if page != Page::Settings && !bar.iter().any(|p| p.0 == page) {
                bar.push((page, shown));
            }
        }
        for page in &PAGES[..6] {
            if !bar.iter().any(|p| p.0 == *page) {
                bar.push((*page, *page != Page::Recordings));
            }
        }
        if !bar.iter().any(|p| p.1)
            && let Some(all) = bar.iter_mut().find(|p| p.0 == Page::All)
        {
            all.1 = true;
        }
        bar.push((Page::Settings, true));
        self.bar = bar;
        self.scale = self.scale.clamp(75, 200);
        self.search_delay = self.search_delay.min(1000);
    }

    /// The pages in the bar. There are no recordings on a phone.
    pub fn pages(&self) -> Vec<Page> {
        let shown = self
            .bar
            .iter()
            .filter(|p| p.1 && (LINUX || p.0 != Page::Recordings));
        let mut pages: Vec<Page> = shown.map(|p| p.0).collect();
        if pages == [Page::Settings] {
            pages.insert(0, Page::All);
        }
        pages
    }

    pub fn first_page(&self) -> Page {
        let pages = self.pages();
        match pages.contains(&self.start) {
            true => self.start,
            false => pages.first().copied().unwrap_or_default(),
        }
    }
}

/// Choices about recordings and downloads.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Media {
    /// Empty for the usual ones, see [`Media::folder`].
    pub recordings: String,
    pub movies: String,
    pub series: String,
    pub at_once: usize,
    /// Streams the provider really allows at once; 0 trusts what it says.
    pub streams: u32,
    /// Minutes.
    pub before: i64,
    pub after: i64,
    /// iPhone: repackage every live channel, not only those that need it.
    pub relay_always: bool,
    /// iPhone: live channels that failed in Apple's player as provided. The
    /// newest are last.
    pub relayed: Vec<Key>,
    /// Hints that were shown, and pages that were used.
    pub hints: Vec<String>,
}

impl Default for Media {
    fn default() -> Media {
        Media {
            recordings: String::new(),
            movies: String::new(),
            series: String::new(),
            at_once: 1,
            streams: 0,
            before: 2,
            after: 5,
            relay_always: false,
            relayed: vec![],
            hints: vec![],
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Recorded {
    Scheduled,
    Recording,
    Finishing,
    Completed,
    Missed,
    Failed,
    Canceled,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Recording {
    pub id: u64,
    pub key: Key,
    pub channel: String,
    pub title: String,
    /// Changes with the source and the channel's address.
    pub identity: u64,
    pub start: i64,
    pub stop: i64,
    pub state: Recorded,
    /// Saved by the player from the stream it shows, so it needs no
    /// connection of its own.
    pub by_player: bool,
    pub file: Option<String>,
    pub note: Option<String>,
    pub began: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Loaded {
    Queued,
    Loading,
    Paused,
    Completed,
    Failed,
    Converting,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Download {
    pub id: u64,
    /// Nothing for a file of the person's own that is only converted.
    pub key: Option<Key>,
    pub title: String,
    pub identity: u64,
    /// Where it will stand.
    pub file: String,
    pub state: Loaded,
    pub bytes: i64,
    pub total: i64,
    pub attempts: u32,
    pub retry_at: i64,
    /// How many bytes there were at most when the connection was lost.
    #[serde(default)]
    pub furthest: i64,
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub note: Option<String>,
    /// iPhone: the complete file the MP4 is made from.
    #[serde(default)]
    pub original: Option<String>,
    /// Whether that file is only there for this: a download, not a file the
    /// person had before.
    #[serde(default)]
    pub throwaway: bool,
    /// The number the file system gave the finished MP4, noted before it gets
    /// its name.
    #[serde(default)]
    pub made: Option<u64>,
}

impl Download {
    pub fn part(&self) -> String {
        format!("{}.part", self.file)
    }

    /// A file that can be played.
    pub fn ready(&self) -> Option<&str> {
        match self.state {
            Loaded::Completed => Some(&self.file),
            _ => self.original.as_deref().filter(|_| !self.throwaway),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Sync {
    pub server: String,
    /// The 39 digits.
    pub code: String,
    pub last: i64,
    pub error: Option<String>,
    /// Digest of what the last full pass could not match here.
    pub unmatched: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_is_put_in_order() {
        let mut s = Settings::default();
        s.arrange();
        assert_eq!(s.pages().len(), 6);
        assert_eq!(s.pages().last(), Some(&Page::Settings));
        s.bar = vec![
            (Page::Settings, false),
            (Page::History, false),
            (Page::History, true),
        ];
        s.arrange();
        assert_eq!(s.bar[0], (Page::History, false));
        assert_eq!(s.bar.len(), 7);
        s.bar.iter_mut().for_each(|p| p.1 = false);
        s.arrange();
        assert_eq!(s.pages(), [Page::All, Page::Settings]);
        s.start = Page::Recordings;
        assert_eq!(s.first_page(), Page::All);
    }

    #[test]
    fn rules_follow_the_provider() {
        let mut rule = Rule::default();
        assert!(rule.allows(Some("News")) && rule.allows(None));
        rule.list(false, &["Sport".into(), " Old ".into()]);
        rule.update(vec![("News".into(), Some(3)), ("Sport".into(), None)], true);
        let names: Vec<_> = rule
            .categories
            .iter()
            .map(|c| (&c.name[..], c.listed))
            .collect();
        assert_eq!(names, [("News", false), ("Old", true), ("Sport", true)]);
        assert!(!rule.allows(Some("Sport")) && rule.allows(Some("News")) && rule.allows(None));
        rule.only = true;
        assert!(rule.allows(Some("Sport")) && !rule.allows(Some("News")) && !rule.allows(None));
        rule.list(true, &[]);
        rule.update(vec![("News".into(), None)], false);
        assert_eq!(
            rule.categories,
            [Category {
                name: "News".into(),
                listed: false,
                count: Some(3)
            }]
        );
    }

    #[test]
    fn marks_are_short_in_the_file() {
        let key = Key {
            source: 1,
            key: "0:7".into(),
        };
        let mark = Mark {
            key,
            favorite: 2,
            ..Default::default()
        };
        let text = serde_json::to_string(&mark).unwrap();
        assert_eq!(text, r#"{"source":1,"key":"0:7","favorite":2}"#);
        assert_eq!(serde_json::from_str::<Mark>(&text).unwrap().favorite, 2);
    }
}
