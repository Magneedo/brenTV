//! The channels of one kind from one source, in the order the provider lists
//! them. They stand in a file of plain columns which the system maps into
//! memory, so opening one reads next to nothing.

use std::cell::OnceCell;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use memchr::memmem;

use crate::util::hash;

const MAGIC: u64 = u64::from_le_bytes(*b"brenTV\0\x01");
/// No group.
pub const NONE: u32 = u32::MAX;

/// The columns, in the order they have in the file. One whose values are all
/// zero is left out.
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
const HEAD: usize = 2 + COLS;

struct Map(*const u8, usize);
// Nothing writes to a mapped file: a new one takes its place.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}
impl Drop for Map {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.0 as *mut _, self.1) };
    }
}

pub const HIDDEN: u8 = 1;
pub const FAVORITE: u8 = 2;

pub struct Part {
    pub source: u32,
    pub kind: u8,
    pub count: usize,
    map: Map,
    cols: [(usize, usize); COLS],
    /// The number of its first row among those of all parts.
    pub base: u32,
    /// [`HIDDEN`] and [`FAVORITE`] per row.
    pub flags: Vec<u8>,
    /// The numbers of its groups among those of all parts.
    pub groups: Vec<u32>,
    lower: OnceCell<Vec<u8>>,
    by_name: OnceCell<Vec<u32>>,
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
        let from = self.names.len();
        self.names.extend_from_slice(row.name.as_bytes());
        for b in &mut self.names[from..] {
            if b.is_ascii_control() {
                *b = b' ';
            }
        }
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

    /// Writes the file. Its size is all that must be right before it is used:
    /// what is lost to a power failure can be fetched again.
    pub fn write(&self, path: &Path) -> Result<()> {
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
        let mut head = vec![MAGIC, self.id.len() as u64];
        head.extend(columns.iter().map(|c| c.len() as u64));
        let mut out = File::create(path)?;
        out.write_all(
            &head
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>(),
        )?;
        for column in columns {
            out.write_all(column)?;
            out.write_all(&[0; 7][..column.len().next_multiple_of(8) - column.len()])?;
        }
        Ok(())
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
        let file = File::open(path)?;
        let size = file.metadata()?.len() as usize;
        if size < HEAD * 8 {
            bail!("The list is incomplete");
        }
        let (read, share) = (libc::PROT_READ, libc::MAP_SHARED);
        let at =
            unsafe { libc::mmap(std::ptr::null_mut(), size, read, share, file.as_raw_fd(), 0) };
        if at == libc::MAP_FAILED {
            bail!("The list cannot be read");
        }
        let map = Map(at as *const u8, size);
        let head = unsafe { std::slice::from_raw_parts(map.0.cast::<u64>(), HEAD) };
        let count = head[1] as usize;
        let mut cols = [(0, 0); COLS];
        let mut end = HEAD * 8;
        for (i, (col, len)) in cols.iter_mut().zip(&head[2..]).enumerate() {
            let len = *len as usize;
            let width = match i {
                0 => 8,
                1..=7 => 4,
                8 => 2,
                _ => 0,
            };
            let fits = width == 0 || len == count.saturating_mul(width) || (len == 0 && i > 0);
            if head[0] != MAGIC || len > size || count > size || !fits {
                bail!("The list is not one of brenTV");
            }
            *col = (end, len);
            end = (end + len).next_multiple_of(8);
        }
        if end != size {
            bail!("The list is incomplete");
        }
        Ok(Part {
            source,
            kind,
            count,
            map,
            cols,
            base: 0,
            flags: vec![0; count],
            groups: vec![],
            lower: OnceCell::new(),
            by_name: OnceCell::new(),
        })
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.map.0, self.map.1) }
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

    fn name_bytes(&self, row: usize) -> &[u8] {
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

    /// Rows in the order of their names, byte by byte.
    pub fn by_name(&self) -> &[u32] {
        self.by_name.get_or_init(|| {
            let mut all: Vec<(u64, u32)> = (0..self.count)
                .map(|row| {
                    let mut first = [0; 8];
                    let name = self.name_bytes(row);
                    let n = name.len().min(8);
                    first[..n].copy_from_slice(&name[..n]);
                    (u64::from_be_bytes(first), row as u32)
                })
                .collect();
            all.sort_unstable_by(|a, b| {
                let rest = || {
                    self.name_bytes(a.1 as usize)
                        .cmp(self.name_bytes(b.1 as usize))
                };
                a.0.cmp(&b.0).then_with(rest).then(a.1.cmp(&b.1))
            });
            all.into_iter().map(|(_, row)| row).collect()
        })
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
    hash(&[url.as_bytes(), name.as_bytes()])
}
