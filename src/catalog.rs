//! The channels of one kind from one source, in the order the provider lists
//! them. They stand in a file of plain columns which the system maps into
//! memory, so opening one reads next to nothing. A file is never changed: a
//! new list is a new file, which takes the place of the old one once it is
//! whole and on the disk.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::{Once, OnceLock};

use anyhow::{Result, bail};
use memchr::memmem;

use crate::util::hash;

const MAGIC: u64 = u64::from_le_bytes(*b"brenTV\0\x02");
/// No group.
pub const NONE: u32 = u32::MAX;

/// The columns, in the order they have in the file. One whose values are all
/// zero is left out. New ones go to the end: files without them stay good.
#[derive(Clone, Copy)]
enum Col {
    /// The provider's number, or a hash of what tells playlist entries apart.
    Id,
    /// Place in the provider's list.
    Place,
    /// Where the name ends.
    Name,
    Group,
    /// Where the address begins in the texts, or the kind of file (Xtream).
    Link,
    /// Where the name in an XMLTV guide begins, and one more.
    Guide,
    /// Where the HTTP headers begin, and one more.
    Headers,
    /// Hash of what alternate feeds have in common.
    Alike,
    /// Days of catch-up, with the picture quality in the upper three bits.
    Days,
    Names,
    Texts,
    /// Where the names of the groups begin.
    Groups,
}
const COLS: usize = 12;
/// Numbers before the lengths of the columns: [`MAGIC`], a hash of all that
/// comes after it, the list's mark, how many rows and how many columns.
const HEAD: usize = 5;

struct Map(*const u8, usize);
// Nothing writes to a mapped file: a new one takes its place.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}
impl Drop for Map {
    fn drop(&mut self) {
        MAPPED.iter().for_each(|(at, end)| {
            if at.load(Relaxed) == self.0 as usize {
                end.store(0, Release);
                at.store(0, Release);
            }
        });
        unsafe { libc::munmap(self.0 as *mut _, self.1) };
    }
}

impl Map {
    fn new(file: &fs::File, size: usize) -> Option<Map> {
        static GUARD: Once = Once::new();
        GUARD.call_once(guard);
        let (read, share) = (libc::PROT_READ, libc::MAP_SHARED);
        let at =
            unsafe { libc::mmap(std::ptr::null_mut(), size, read, share, file.as_raw_fd(), 0) };
        if at == libc::MAP_FAILED {
            return None;
        }
        let taken = |(own, _): &&(AtomicUsize, AtomicUsize)| {
            own.compare_exchange(0, at as usize, AcqRel, Relaxed)
                .is_ok()
        };
        if let Some((_, end)) = MAPPED.iter().find(taken) {
            end.store(at as usize + size, Release);
        }
        Some(Map(at as *const u8, size))
    }
}

/// Where the mapped files begin and end. The handler of a signal can use no
/// lock.
static MAPPED: [(AtomicUsize, AtomicUsize); 256] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 256];
static PAGE: AtomicUsize = AtomicUsize::new(0);
/// What the signal did before.
static BEFORE: OnceLock<libc::sigaction> = OnceLock::new();

/// Where the disk cannot read a mapped file the system would end the app. It
/// gets zeros instead, and the list is found damaged and fetched again.
fn guard() {
    unsafe {
        PAGE.store(libc::sysconf(libc::_SC_PAGESIZE) as usize, Release);
        let mut before = std::mem::zeroed();
        libc::sigaction(libc::SIGBUS, std::ptr::null(), &mut before);
        let _ = BEFORE.set(before);
        let mut own: libc::sigaction = std::mem::zeroed();
        own.sa_sigaction = unreadable as *const () as usize;
        own.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigaction(libc::SIGBUS, &own, std::ptr::null_mut());
    }
}

extern "C" fn unreadable(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    unsafe {
        #[cfg(target_os = "linux")]
        let at = (*info).si_addr() as usize;
        #[cfg(not(target_os = "linux"))]
        let at = (*info).si_addr as usize;
        let is_own = MAPPED.iter().any(|(own, end)| {
            let from = own.load(Acquire);
            from != 0 && from <= at && at < end.load(Acquire).next_multiple_of(PAGE.load(Acquire))
        });
        let page = (at & !(PAGE.load(Acquire) - 1)) as *mut libc::c_void;
        let how = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED;
        let zeros = || libc::mmap(page, PAGE.load(Acquire), libc::PROT_READ, how, -1, 0);
        if (!is_own || zeros() == libc::MAP_FAILED)
            && let Some(before) = BEFORE.get()
        {
            // The same happens again, and is not for this one.
            libc::sigaction(libc::SIGBUS, before, std::ptr::null_mut());
        }
    }
}

pub const HIDDEN: u8 = 1;
pub const FAVORITE: u8 = 2;

pub struct Part {
    pub source: u32,
    pub kind: u8,
    pub count: usize,
    /// Tells the provider's list this is from later ones.
    pub mark: u64,
    map: Map,
    cols: [(usize, usize); COLS],
    /// The number of its first row among those of all parts.
    pub base: u32,
    /// [`HIDDEN`] and [`FAVORITE`] per row.
    pub flags: Vec<u8>,
    /// The numbers of its groups among those of all parts.
    pub groups: Vec<u32>,
    lower: OnceCell<Vec<u8>>,
}

/// An entry as it is imported.
#[derive(Default)]
pub struct Row<'a> {
    pub id: u64,
    pub place: u32,
    pub name: &'a str,
    /// A number of the importer's own, and the name.
    pub group: Option<(usize, &'a str)>,
    pub link: &'a str,
    pub guide: &'a str,
    pub headers: &'a str,
    pub alike: u32,
    pub quality: u8,
    pub days: u16,
}

#[derive(Default)]
pub struct Builder {
    id: Vec<u64>,
    /// [`Col::Place`] to [`Col::Alike`].
    numbers: [Vec<u32>; 7],
    days: Vec<u16>,
    names: Vec<u8>,
    texts: Vec<u8>,
    groups: Vec<u32>,
    /// The groups by the importer's numbers.
    known: Vec<u32>,
    /// The kinds of files, which are few.
    links: Vec<(Box<str>, u32)>,
}

impl Builder {
    fn text(texts: &mut Vec<u8>, text: &str) -> u32 {
        let at = texts.len();
        texts.extend_from_slice(text.as_bytes());
        if let Some(bad) = memchr::memchr(b'\n', text.as_bytes()) {
            texts[at + bad..]
                .iter_mut()
                .filter(|b| **b == b'\n')
                .for_each(|b| *b = b' ');
        }
        texts.push(b'\n');
        at as u32
    }

    pub fn len(&self) -> usize {
        self.id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.id.is_empty()
    }

    fn group(&mut self, (number, name): (usize, &str)) -> u32 {
        if self.known.len() <= number {
            self.known.resize(number + 1, NONE);
        }
        if self.known[number] == NONE {
            self.known[number] = self.groups.len() as u32;
            self.groups.push(Self::text(&mut self.texts, name));
        }
        self.known[number]
    }

    pub fn add(&mut self, row: &Row) {
        let group = row.group.map_or(NONE, |g| self.group(g));
        // Kinds of files repeat, whole addresses don't.
        let link = match row.link.len() {
            0..=10 => match self.links.iter().find(|l| *l.0 == *row.link) {
                Some(link) => link.1,
                None => {
                    let at = Self::text(&mut self.texts, row.link);
                    self.links.push((row.link.into(), at));
                    at
                }
            },
            _ => Self::text(&mut self.texts, row.link),
        };
        let mut optional = |text: &str| match text {
            "" => 0,
            text => Self::text(&mut self.texts, text) + 1,
        };
        let (guide, headers) = (optional(row.guide), optional(row.headers));
        self.names.extend_from_slice(plain(row.name).as_bytes());
        let end = self.names.len() as u32;
        self.names.push(b'\n');
        self.id.push(row.id);
        let values = [row.place, end, group, link, guide, headers, row.alike];
        for (column, value) in self.numbers.iter_mut().zip(values) {
            column.push(value);
        }
        self.days
            .push(row.days.min(0x1fff) | (row.quality as u16) << 13);
    }

    /// Adds the rows of the next piece of a list, which is `place` entries
    /// down. `groups` has the number here and the name of each of its groups.
    pub fn append(&mut self, piece: &Builder, place: u32, groups: &[(usize, String)]) {
        let mut own = vec![NONE; piece.groups.len()];
        for (group, (number, name)) in piece.known.iter().zip(groups) {
            if *group != NONE {
                own[*group as usize] = self.group((*number, name));
            }
        }
        let (names, texts) = (self.names.len() as u32, self.texts.len() as u32);
        let optional = |v: u32| if v == 0 { 0 } else { v + texts };
        let moved: [&dyn Fn(u32) -> u32; 7] = [
            &|v| v + place,
            &|v| v + names,
            &|v| own.get(v as usize).copied().unwrap_or(NONE),
            &|v| v + texts,
            &optional,
            &optional,
            &|v| v,
        ];
        for ((to, from), moved) in self.numbers.iter_mut().zip(&piece.numbers).zip(moved) {
            to.extend(from.iter().map(|v| moved(*v)));
        }
        self.id.extend_from_slice(&piece.id);
        self.days.extend_from_slice(&piece.days);
        self.names.extend_from_slice(&piece.names);
        self.texts.extend_from_slice(&piece.texts);
    }

    /// Writes the file, which is on the disk when this ends.
    pub fn write(&self, path: &Path, mark: u64) -> Result<()> {
        fn bytes<T: Copy + PartialEq + Default>(column: &[T], keep: bool) -> &[u8] {
            if !keep && column.iter().all(|v| *v == T::default()) {
                return &[];
            }
            // Numbers without padding, in the byte order of every machine
            // this runs on.
            unsafe { std::slice::from_raw_parts(column.as_ptr().cast(), size_of_val(column)) }
        }
        let mut columns: Vec<&[u8]> = vec![bytes(&self.id, true)];
        columns.extend(self.numbers.iter().map(|c| bytes(c, false)));
        columns.push(bytes(&self.days, false));
        columns.extend([&self.names[..], &self.texts, bytes(&self.groups, true)]);
        let total: usize = columns.iter().map(|c| c.len().next_multiple_of(8)).sum();
        if total > u32::MAX as usize {
            bail!("The list is too large");
        }
        let mut head = vec![mark, self.id.len() as u64, columns.len() as u64];
        head.extend(columns.iter().map(|c| c.len() as u64));
        let head: Vec<u8> = head.iter().flat_map(|n| n.to_le_bytes()).collect();
        let sum = hash(&[&[&head[..]], &columns[..]].concat());
        let mut out = fs::File::create(path)?;
        out.write_all(&[MAGIC, sum].map(u64::to_le_bytes).concat())?;
        out.write_all(&head)?;
        for column in columns {
            out.write_all(column)?;
            out.write_all(&[0; 7][..column.len().next_multiple_of(8) - column.len()])?;
        }
        out.sync_data()?;
        Ok(())
    }
}

/// Where a list is, for another thread to look at it.
pub struct File {
    pub path: PathBuf,
    pub source: u32,
    pub kind: u8,
}

impl File {
    pub fn is_whole(&self) -> bool {
        Part::open(&self.path, self.source, self.kind).is_ok_and(|part| part.is_whole())
    }
}

impl Part {
    pub fn path(folder: &Path, source: u32, kind: u8) -> PathBuf {
        folder.join(format!(
            "{source}-{}",
            ["live", "movies", "series"][kind as usize]
        ))
    }

    pub fn open(path: &Path, source: u32, kind: u8) -> Result<Part> {
        let file = fs::File::open(path)?;
        let size = file.metadata()?.len() as usize;
        if size < HEAD * 8 || !size.is_multiple_of(8) {
            bail!("The list is incomplete");
        }
        let Some(map) = Map::new(&file, size) else {
            bail!("The list cannot be read");
        };
        let head = unsafe { std::slice::from_raw_parts(map.0.cast::<u64>(), size / 8) };
        let (count, columns) = (head[3] as usize, head[4] as usize);
        let Some(lengths) = head.get(HEAD..HEAD + columns.min(size)) else {
            bail!("The list is incomplete");
        };
        if head[0] != MAGIC || count > size {
            bail!("The list is not one of this brenTV");
        }
        let mut cols = [(0, 0); COLS];
        let mut end = (HEAD + columns) * 8;
        for (i, len) in lengths.iter().enumerate() {
            let len = *len as usize;
            let width = match i {
                0 => 8,
                1..=7 => 4,
                8 => 2,
                _ => 0,
            };
            let fits = width == 0 || len == count * width || (len == 0 && i > 0);
            if len > size || !fits {
                bail!("The list is damaged");
            }
            if let Some(col) = cols.get_mut(i) {
                *col = (end, len);
            }
            end = (end + len).next_multiple_of(8);
        }
        if end != size {
            bail!("The list is incomplete");
        }
        Ok(Part {
            source,
            kind,
            count,
            mark: head[2],
            map,
            cols,
            base: 0,
            flags: vec![0; count],
            groups: vec![],
            lower: OnceCell::new(),
        })
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.map.0, self.map.1) }
    }

    /// Whether every byte is as it was written. That reads all of them, so
    /// it is not for the interface.
    pub fn is_whole(&self) -> bool {
        let all = self.bytes();
        let number = |i: usize| u64::from_le_bytes(*all[i * 8..].first_chunk().unwrap_or(&[0; 8]));
        let mut at = (HEAD + number(4) as usize) * 8;
        let mut parts = vec![&all[16..at]];
        // `open` found that they fit.
        for len in (HEAD..at / 8).map(number) {
            parts.push(&all[at..at + len as usize]);
            at = (at + len as usize).next_multiple_of(8);
        }
        hash(&parts) == number(1)
    }

    fn column<T>(&self, col: Col) -> &[T] {
        let (at, len) = self.cols[col as usize];
        // Columns begin at multiples of eight, and `open` checked the ends.
        unsafe { std::slice::from_raw_parts(self.map.0.add(at).cast(), len / size_of::<T>()) }
    }

    fn number(&self, col: Col, row: usize) -> u32 {
        self.column(col).get(row).copied().unwrap_or(0)
    }

    pub fn ids(&self) -> &[u64] {
        self.column(Col::Id)
    }

    pub fn alike(&self) -> &[u32] {
        self.column(Col::Alike)
    }

    pub fn place(&self, row: usize) -> u32 {
        self.number(Col::Place, row)
    }

    fn name_range(&self, row: usize) -> std::ops::Range<usize> {
        let ends: &[u32] = self.column(Col::Name);
        let from = row
            .checked_sub(1)
            .and_then(|r| ends.get(r))
            .map_or(0, |e| *e as usize + 1);
        from..(ends.get(row).map_or(from, |e| *e as usize)).max(from)
    }

    pub fn name_bytes(&self, row: usize) -> &[u8] {
        self.column(Col::Names)
            .get(self.name_range(row))
            .unwrap_or(&[])
    }

    pub fn name(&self, row: usize) -> &str {
        std::str::from_utf8(self.name_bytes(row)).unwrap_or("?")
    }

    fn text(&self, at: u32) -> &str {
        let texts: &[u8] = self.column(Col::Texts);
        let rest = texts.get(at as usize..).unwrap_or(&[]);
        let end = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        std::str::from_utf8(&rest[..end]).unwrap_or("")
    }

    fn optional(&self, col: Col, row: usize) -> &str {
        self.number(col, row)
            .checked_sub(1)
            .map_or("", |at| self.text(at))
    }

    pub fn link(&self, row: usize) -> &str {
        self.text(self.number(Col::Link, row))
    }

    /// The channel's name in an XMLTV guide.
    pub fn guide(&self, row: usize) -> &str {
        self.optional(Col::Guide, row)
    }

    /// Referrer, user agent and origin, with tabs between them.
    pub fn headers(&self, row: usize) -> &str {
        self.optional(Col::Headers, row)
    }

    pub fn days(&self, row: usize) -> u16 {
        self.column::<u16>(Col::Days)
            .get(row)
            .map_or(0, |d| d & 0x1fff)
    }

    pub fn quality(&self, row: usize) -> u8 {
        self.column::<u16>(Col::Days)
            .get(row)
            .map_or(0, |d| (d >> 13) as u8)
    }

    /// The group of a row among those of this part.
    pub fn group(&self, row: usize) -> u32 {
        self.number(Col::Group, row)
    }

    /// The group of a row among those of all parts.
    pub fn whole_group(&self, row: usize) -> u32 {
        self.groups
            .get(self.group(row) as usize)
            .copied()
            .unwrap_or(NONE)
    }

    pub fn group_names(&self) -> impl Iterator<Item = &str> {
        self.column::<u32>(Col::Groups)
            .iter()
            .map(|at| self.text(*at))
    }

    /// Tells `found` of the rows whose names have all `words` in them, which
    /// must be in lower case.
    pub fn search(&self, words: &[&[u8]], mut found: impl FnMut(usize)) {
        let lower = self
            .lower
            .get_or_init(|| self.column::<u8>(Col::Names).to_ascii_lowercase());
        let ends: &[u32] = self.column(Col::Name);
        // Looks for the word that seems the rarest, and for the others only
        // where that is.
        let mut finders: Vec<_> = words.iter().map(memmem::Finder::new).collect();
        let some = &lower[..lower.len().min(1 << 15)];
        finders.sort_by_cached_key(|f| f.find_iter(some).count());
        let Some((finder, others)) = finders.split_first() else {
            return (0..self.count).for_each(found);
        };
        let (mut at, mut row) = (0, 0);
        while let Some(hit) = lower.get(at..).and_then(|rest| finder.find(rest)) {
            let hit = at + hit;
            // Hits are often close together: look near before far.
            row += match ends[row..].iter().take(8).position(|e| *e as usize >= hit) {
                Some(near) => near,
                None => ends[row..].partition_point(|e| (*e as usize) < hit),
            };
            let Some(end) = ends.get(row).map(|e| *e as usize) else {
                return;
            };
            let Some(name) = lower.get(self.name_range(row)) else {
                return;
            };
            if others.iter().all(|f| f.find(name).is_some()) {
                found(row);
            }
            (at, row) = (end + 1, row + 1);
        }
    }
}

/// Tells entries of playlists apart: an address can come under two names.
pub fn playlist_id(url: &str, name: &str) -> u64 {
    hash(&[url.as_bytes(), plain(name).as_bytes()])
}

/// A name as the catalog has it: control characters are spaces.
pub fn plain(name: &str) -> Cow<'_, str> {
    match name.bytes().any(|b| b.is_ascii_control()) {
        true => name.replace(|c: char| c.is_ascii_control(), " ").into(),
        false => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(folder: &Path) -> PathBuf {
        let mut list = Builder::default();
        for i in 0..300u64 {
            let name = format!("Channel {i}");
            list.add(&Row {
                id: i * 3,
                place: i as u32,
                name: &name,
                group: Some((i as usize % 4, ["A", "B", "C", "D"][i as usize % 4])),
                link: "ts",
                guide: if i % 5 == 0 { &name } else { "" },
                ..Default::default()
            });
        }
        let path = folder.join("1-live");
        list.write(&path, 42).unwrap();
        path
    }

    /// Everything one can ask of a list.
    fn walk(part: &Part) -> usize {
        let mut all = part.group_names().map(str::len).sum::<usize>();
        for row in 0..part.count {
            all += part.name(row).len() + part.link(row).len() + part.guide(row).len();
            all += part.headers(row).len() + part.place(row) as usize + part.group(row) as usize;
            all += part.days(row) as usize + part.quality(row) as usize;
        }
        part.search(&[b"channel 2", b"7"], |row| all += row);
        all
    }

    /// What is behind the end of a mapped file cannot be read, as what a
    /// failing disk has lost.
    #[test]
    fn what_the_disk_cannot_read_is_zeros() {
        let folder = std::env::temp_dir().join(format!("brentv-unread-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = list(&folder);
        for left in [4096, 0] {
            list(&folder);
            let part = Part::open(&path, 1, 0).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_len(left).unwrap();
            walk(&part);
            assert!(!part.is_whole());
        }
        fs::remove_dir_all(&folder).unwrap();
        assert!(
            MAPPED
                .iter()
                .all(|(at, end)| (at.load(Relaxed) == 0) == (end.load(Relaxed) == 0))
        );
    }

    #[test]
    fn damage_is_found_and_harms_nobody() {
        let folder = std::env::temp_dir().join(format!("brentv-catalog-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = list(&folder);
        let whole = std::fs::read(&path).unwrap();
        let part = Part::open(&path, 1, 0).unwrap();
        assert!(part.is_whole());
        assert_eq!(
            (part.count, part.mark, part.name(299)),
            (300, 42, "Channel 299")
        );
        let expect = walk(&part);
        let mut seed = 7u64;
        let mut random = |below: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };
        let (mut refused, mut found) = (0, 0);
        for round in 0..4000 {
            let mut bad = whole.clone();
            match round % 4 {
                // Most of what is wrong is in the head.
                0 => bad[random(136)] ^= 1 << random(8),
                1 => bad[random(whole.len())] ^= 1 << random(8),
                2 => bad.truncate(random(whole.len())),
                _ => {
                    let at = random(whole.len());
                    let end = (at + random(4096)).min(whole.len());
                    bad[at..end].fill(if random(2) == 0 { 0 } else { 0xff });
                }
            }
            if bad == whole {
                continue;
            }
            // Another file, as the old one is still mapped.
            let path = folder.join("bad");
            let _ = std::fs::remove_file(&path);
            std::fs::write(&path, &bad).unwrap();
            let Ok(part) = Part::open(&path, 1, 0) else {
                refused += 1;
                continue;
            };
            let same = walk(&part) == expect && part.mark == 42;
            // Only the bytes between columns say nothing.
            assert!(!part.is_whole() || same, "round {round}");
            found += !part.is_whole() as usize;
        }
        assert!(refused > 1000 && found > 1000, "{refused} {found}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// What a later version adds to the end, an earlier one passes over.
    #[test]
    fn other_numbers_of_columns_are_fine() {
        let folder = std::env::temp_dir().join(format!("brentv-columns-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = list(&folder);
        let old = std::fs::read(&path).unwrap();
        let words = |from: usize, to: usize| old[from * 8..to * 8].to_vec();
        // One more column of 16 bytes.
        let mut head = words(2, HEAD + COLS);
        head[16..24].copy_from_slice(&(COLS as u64 + 1).to_le_bytes());
        head.extend(16u64.to_le_bytes());
        let more = [&head[..], &old[(HEAD + COLS) * 8..], &[9; 16]].concat();
        let whole = [&words(0, 2)[..], &more].concat();
        let new = folder.join("more");
        std::fs::write(&new, &whole).unwrap();
        let (a, b) = (
            Part::open(&path, 1, 0).unwrap(),
            Part::open(&new, 1, 0).unwrap(),
        );
        assert_eq!(walk(&a), walk(&b));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
