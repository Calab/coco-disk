//! DragonDOS: the directory track, the allocation bitmap and the files'
//! extents. What the format is, and what the real DragonDOS does, is in
//! [`crate::formats`] ("DragonDOS").

use std::borrow::Cow;
use std::collections::HashSet;

use crate::error::{Error, Result};
use crate::image::DiskImage;

/// Bytes in a sector.
pub(crate) const SECTOR: usize = 256;
/// Sectors on a side of a track.
pub(crate) const TRACK_SECTORS: u32 = 18;
/// The track the directory is on, and (four tracks before it) its copy.
pub(crate) const DIR_TRACK: u32 = 20;
pub(crate) const BACKUP_TRACKS_BACK: u32 = 4;
/// Bytes in a directory entry, entries in a sector, and in all.
pub(crate) const ENTRY: usize = 25;
pub(crate) const ENTRIES_PER_SECTOR: usize = 10;
pub(crate) const MAX_ENTRIES: usize = 160;
/// Sectors a bitmap sector covers, and the bytes of it that are bitmap.
pub(crate) const BITMAP_LSNS: u32 = 1440;

pub(crate) const FLAG_DELETED: u8 = 0x80;
pub(crate) const FLAG_CONTINUED: u8 = 0x20;
pub(crate) const FLAG_END: u8 = 0x08;
pub(crate) const FLAG_PROTECTED: u8 = 0x02;
pub(crate) const FLAG_CONTINUATION: u8 = 0x01;

/// Some of a file's sectors: `count` from `lsn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    pub lsn: u32,
    pub count: u32,
}

/// A directory entry as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The slot, 0 to 159.
    pub index: usize,
    pub flags: u8,
    /// Eight and three bytes, NUL-filled (header entries).
    pub name: [u8; 8],
    pub ext: [u8; 3],
    /// Four extents in a header entry, seven in a continuation.
    pub extents: Vec<Extent>,
    /// The bytes in the file's last sector (0 for all 256) in the file's last
    /// entry; the next entry's slot in one that is continued.
    pub last_or_next: u8,
    /// The 25 bytes as stored.
    raw: [u8; ENTRY],
}

impl Entry {
    pub(crate) fn parse_bytes(index: usize, b: &[u8]) -> Self {
        Self::parse(index, b)
    }

    /// Byte `at` of the entry as stored (an extent's count, say).
    pub(crate) fn raw_byte(&self, at: usize) -> u8 {
        self.raw[at]
    }

    fn parse(index: usize, b: &[u8]) -> Self {
        let flags = b[0];
        let extent = |at: usize| Extent {
            lsn: u32::from(u16::from_be_bytes([b[at], b[at + 1]])),
            count: u32::from(b[at + 2]),
        };
        let mut name = [0; 8];
        let mut ext = [0; 3];
        let extents = if flags & FLAG_CONTINUATION != 0 {
            (0..7).map(|i| extent(1 + 3 * i)).collect()
        } else {
            name.copy_from_slice(&b[1..9]);
            ext.copy_from_slice(&b[9..12]);
            (0..4).map(|i| extent(12 + 3 * i)).collect()
        };
        Self {
            index,
            flags,
            name,
            ext,
            extents,
            last_or_next: b[24],
            raw: <[u8; ENTRY]>::try_from(&b[..ENTRY]).expect("an entry"),
        }
    }

    pub fn is_deleted(&self) -> bool {
        self.flags & FLAG_DELETED != 0
    }
    pub fn is_continuation(&self) -> bool {
        self.flags & FLAG_CONTINUATION != 0
    }
    pub fn is_end(&self) -> bool {
        self.flags & FLAG_END != 0
    }
    pub fn is_continued(&self) -> bool {
        self.flags & FLAG_CONTINUED != 0
    }
    pub fn is_protected(&self) -> bool {
        self.flags & FLAG_PROTECTED != 0
    }

    /// The name as shown: the name's bytes up to the first zero, then `.` and
    /// the extension's if it has one.
    pub fn file_name(&self) -> Vec<u8> {
        let mut out: Vec<u8> = self.name.iter().copied().take_while(|&b| b != 0).collect();
        if self.ext[0] != 0 {
            out.push(b'.');
            out.extend(self.ext.iter().copied().take_while(|&b| b != 0));
        }
        out
    }
}

/// A file followed through its entries.
#[derive(Debug, Clone, Default)]
pub(crate) struct Chain {
    /// The extents in order, those with no sectors left out.
    pub extents: Vec<Extent>,
    /// Slots of the entries, the header first.
    pub entries: Vec<usize>,
    /// The bytes of the last sector in use.
    pub last: u8,
    /// Something that doesn't add up (a loop, a slot past the directory, a
    /// continuation entry that isn't one).
    pub fault: bool,
}

impl Chain {
    pub fn sectors(&self) -> u32 {
        self.extents.iter().map(|e| e.count).sum()
    }
    /// The length in bytes: whole sectors, the last cut to the bytes used.
    pub fn size(&self) -> u32 {
        let sectors = self.sectors();
        if sectors == 0 {
            return 0;
        }
        let mut size = sectors * SECTOR as u32;
        if self.last != 0 {
            size -= SECTOR as u32 - u32::from(self.last);
        }
        size
    }
}

/// A DragonDOS disk, read.
pub(crate) struct DragonDos<'a> {
    pub image: &'a DiskImage,
    pub tracks: u32,
    /// 18, or 36 on a double-sided disk.
    pub spt: u32,
    /// Sectors the bitmap and the image can both address.
    pub total: u32,
    pub dir_lsn: u32,
}

impl<'a> DragonDos<'a> {
    /// Open a disk: the directory track's first sector says how big it is.
    pub fn open(image: &'a DiskImage) -> Result<Self> {
        let not = |why: &str| Error::UnknownFileSystem(format!("not a DragonDOS disk: {why}"));
        if image.sector_size() != SECTOR {
            return Err(not("sectors aren't 256 bytes"));
        }
        let spt = TRACK_SECTORS * image.sides();
        let dir_lsn = DIR_TRACK * spt;
        let b = image
            .read_sector_at(dir_lsn)
            .map_err(|_| not("no directory track"))?;
        let (tracks, sectors, ntracks, nsectors) =
            (u32::from(b[0xFC]), u32::from(b[0xFD]), b[0xFE], b[0xFF]);
        if b[0xFC] ^ ntracks != 0xFF
            || b[0xFD] ^ nsectors != 0xFF
            || sectors != spt
            || tracks <= DIR_TRACK
        {
            return Err(not("the geometry bytes are wrong"));
        }
        let total = (tracks * spt)
            .min(image.sector_count())
            .min(2 * BITMAP_LSNS);
        Ok(Self {
            image,
            tracks,
            spt,
            total,
            dir_lsn,
        })
    }

    pub fn sector(&self, lsn: u32) -> Result<Cow<'a, [u8]>> {
        self.image.read_sector_at(lsn)
    }

    /// The sector of the directory track's copy.
    pub fn backup_lsn(&self) -> u32 {
        self.dir_lsn - BACKUP_TRACKS_BACK * self.spt
    }

    /// The directory track's sector `n` (0 and 1 the bitmap, 2 to 17 the
    /// entries), from its copy if the track's own can't be read.
    pub fn track_sector(&self, n: u32) -> Result<Cow<'a, [u8]>> {
        self.sector(self.dir_lsn + n)
            .or_else(|e| self.sector(self.backup_lsn() + n).map_err(|_| e))
    }

    /// Whether sector `lsn` is free in the bitmap (a set bit is free).
    pub fn is_free(&self, lsn: u32) -> Result<bool> {
        if lsn >= self.total {
            return Ok(false);
        }
        let sector = self.track_sector(lsn / BITMAP_LSNS)?;
        let at = (lsn % BITMAP_LSNS) as usize;
        Ok(sector[at / 8] >> (at % 8) & 1 != 0)
    }

    /// Sectors the bitmap shows free (those the image holds).
    pub fn free_sectors(&self) -> Result<u32> {
        let mut free = 0;
        for n in 0..=((self.total.max(1) - 1) / BITMAP_LSNS) {
            let sector = self.track_sector(n)?;
            for at in 0..BITMAP_LSNS.min(self.total - n * BITMAP_LSNS) as usize {
                free += u32::from(sector[at / 8] >> (at % 8) & 1);
            }
        }
        Ok(free)
    }

    /// Entry `index` (0 to 159).
    pub fn entry(&self, index: usize) -> Result<Entry> {
        let sector = self.track_sector(2 + (index / ENTRIES_PER_SECTOR) as u32)?;
        let at = index % ENTRIES_PER_SECTOR * ENTRY;
        Ok(Entry::parse(index, &sector[at..at + ENTRY]))
    }

    /// The files' header entries, in directory order: not deleted, not
    /// continuations, up to the entry that ends the directory.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        for index in 0..MAX_ENTRIES {
            let e = self.entry(index)?;
            if e.is_end() {
                break;
            }
            if !e.is_deleted() && !e.is_continuation() {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// The entry with this name and extension (as NUL-filled bytes).
    pub fn find(&self, name: &[u8; 8], ext: &[u8; 3]) -> Result<Entry> {
        self.entries()?
            .into_iter()
            .find(|e| &e.name == name && &e.ext == ext)
            .ok_or_else(|| {
                Error::NotFound(String::from_utf8_lossy(&display(name, ext)).into_owned())
            })
    }

    /// Follow a file from its header entry.
    pub fn chain(&self, header: &Entry) -> Chain {
        let mut chain = Chain::default();
        let mut seen = HashSet::new();
        let mut e = header.clone();
        loop {
            if !seen.insert(e.index) {
                chain.fault = true;
                break;
            }
            chain.entries.push(e.index);
            chain
                .extents
                .extend(e.extents.iter().copied().filter(|x| x.count > 0));
            if !e.is_continued() {
                chain.last = e.last_or_next;
                break;
            }
            let next = usize::from(e.last_or_next);
            match (next < MAX_ENTRIES).then(|| self.entry(next)) {
                Some(Ok(n)) if n.is_continuation() && !n.is_deleted() => e = n,
                _ => {
                    chain.fault = true;
                    break;
                }
            }
        }
        // (A file may start at LSN 0, the boot sector, as SDCX.BAS does.)
        if chain.extents.iter().any(|x| x.lsn + x.count > self.total) {
            chain.fault = true;
        }
        chain
    }

    /// A file's bytes.
    pub fn read(&self, header: &Entry) -> Result<Vec<u8>> {
        let chain = self.chain(header);
        if chain.fault {
            return Err(Error::Damaged(format!(
                "{} has entries or sectors that don't add up",
                String::from_utf8_lossy(&header.file_name())
            )));
        }
        let mut data = Vec::with_capacity(chain.size() as usize);
        for x in &chain.extents {
            for lsn in x.lsn..x.lsn + x.count {
                data.extend_from_slice(&self.sector(lsn)?);
            }
        }
        data.truncate(chain.size() as usize);
        Ok(data)
    }
}

/// `NAME.EXT` from the stored, NUL-filled name and extension.
pub(crate) fn display(name: &[u8; 8], ext: &[u8; 3]) -> Vec<u8> {
    let mut out: Vec<u8> = name.iter().copied().take_while(|&b| b != 0).collect();
    if ext[0] != 0 {
        out.push(b'.');
        out.extend(ext.iter().copied().take_while(|&b| b != 0));
    }
    out
}

/// Format `image` as DragonDOS's DSKINIT does: $E5 in every sector, then the
/// directory track and its copy on track 16: the bitmap with both tracks in
/// use, a second bitmap sector of zeros, and sixteen sectors of unused
/// entries.
pub(crate) fn format(image: &mut DiskImage) -> Result<()> {
    debug_assert_eq!(image.sectors_per_track(), TRACK_SECTORS);
    let (spt, cylinders) = (TRACK_SECTORS * image.sides(), image.cylinders());
    let total = spt * cylinders;
    image.fill(0xE5);
    let dir = DIR_TRACK * spt;
    let backup = dir - BACKUP_TRACKS_BACK * spt;
    // The bitmap: one sector for each 1,440 sectors, in its first 180 bytes.
    let mut maps = [[0u8; SECTOR]; 2];
    for lsn in 0..total.min(2 * BITMAP_LSNS) {
        let reserved = (dir..dir + TRACK_SECTORS).contains(&lsn)
            || (backup..backup + TRACK_SECTORS).contains(&lsn);
        if !reserved {
            let at = (lsn % BITMAP_LSNS) as usize;
            maps[(lsn / BITMAP_LSNS) as usize][at / 8] |= 1 << (at % 8);
        }
    }
    maps[0][0xFC..].copy_from_slice(&[
        cylinders as u8,
        spt as u8,
        !(cylinders as u8),
        !(spt as u8),
    ]);
    let mut entries = [0u8; SECTOR];
    for i in 0..ENTRIES_PER_SECTOR {
        entries[i * ENTRY] = FLAG_DELETED | FLAG_END | FLAG_CONTINUATION;
    }
    for base in [dir, backup] {
        image.write_sector_at(base, &maps[0])?;
        image.write_sector_at(base + 1, &maps[1])?;
        for n in 2..TRACK_SECTORS {
            image.write_sector_at(base + n, &entries)?;
        }
    }
    Ok(())
}

/// What a file's header says, if it starts with one: `$55`, a type, the load
/// address, the length, the execution address and `$AA`, nine bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub kind: u8,
    pub load: u16,
    pub length: u16,
    pub exec: u16,
}

pub(crate) fn header(data: &[u8]) -> Option<Header> {
    (data.len() >= 9 && data[0] == 0x55 && data[8] == 0xAA).then(|| Header {
        kind: data[1],
        load: u16::from_be_bytes([data[2], data[3]]),
        length: u16::from_be_bytes([data[4], data[5]]),
        exec: u16::from_be_bytes([data[6], data[7]]),
    })
}

/// A name for a new file, or to look one up: up to 8 of `A-Z`, `0-9` and `-`,
/// then `.` or `/` and up to 3 more. Lower case is made upper case, as the
/// ROM does.
pub(crate) fn parse_name(name: &[u8]) -> Result<([u8; 8], [u8; 3])> {
    let shown = || String::from_utf8_lossy(name).into_owned();
    let bad = |why: &str| Err(Error::BadName(format!("{:?} {why}", shown())));
    let (mut base, mut ext) = ([0u8; 8], [0u8; 3]);
    let (mut at, mut in_ext) = (0, false);
    for &c in name {
        if c == b'.' || c == b'/' {
            if at == 0 && !in_ext {
                return bad("starts with a dot");
            }
            if in_ext {
                return bad("has more than one extension");
            }
            in_ext = true;
            at = 0;
            continue;
        }
        let c = c.to_ascii_uppercase();
        if !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'-') {
            return bad("has a character that isn't a letter, digit or `-`");
        }
        if in_ext {
            if at == 3 {
                return bad("has an extension of more than 3 characters");
            }
            ext[at] = c;
        } else {
            if at == 8 {
                return bad("has a name of more than 8 characters");
            }
            base[at] = c;
        }
        at += 1;
    }
    if base[0] == 0 {
        return bad("is empty");
    }
    Ok((base, ext))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image::Container;
    use crate::{FileSystem, Volume};

    /// A 40-track single-sided disk as DragonDOS's DSKINIT leaves it (E5
    /// everywhere, a bitmap with the directory track and its copy in use, empty
    /// entries) holding these files: `(name, extension, flags, data)`. A file's
    /// data goes in sectors from LSN 0 upward, one extent of up to `max_extent`
    /// sectors at a time, in as many entries as that takes.
    pub fn build(files: &[(&str, &str, u8, &[u8])], max_extent: u32) -> DiskImage {
        let mut image = DiskImage::new(Container::Raw, 40, 1, 18, 256).unwrap();
        image.fill(0xE5);
        let mut free = vec![true; 720];
        for lsn in (288..306).chain(360..378) {
            free[lsn] = false;
        }
        let mut next = 0u32;
        let mut entries: Vec<[u8; ENTRY]> = Vec::new();
        for (name, ext, flags, data) in files {
            let sectors = data.len().div_ceil(SECTOR) as u32;
            let mut extents = Vec::new();
            let mut left = sectors;
            while left > 0 {
                while !free[next as usize] {
                    next += 1;
                }
                let mut count = 0;
                while count < left.min(max_extent) && free[(next + count) as usize] {
                    count += 1;
                }
                for s in next..next + count {
                    free[s as usize] = false;
                }
                extents.push((next, count));
                next += count;
                left -= count;
            }
            for (n, &(lsn, count)) in extents.iter().enumerate() {
                let mut piece = vec![0xE5; count as usize * SECTOR];
                let from = extents[..n].iter().map(|e| e.1 as usize).sum::<usize>() * SECTOR;
                let end = (from + piece.len()).min(data.len());
                if from < end {
                    piece[..end - from].copy_from_slice(&data[from..end]);
                }
                for k in 0..count {
                    image
                        .write_sector_at(lsn + k, &piece[k as usize * SECTOR..][..SECTOR])
                        .unwrap();
                }
            }
            // The entries: a header holding 4 extents, then continuations of 7.
            let first = entries.len();
            let groups: Vec<&[(u32, u32)]> = {
                let (head, rest) = extents.split_at(extents.len().min(4));
                let mut g = vec![head];
                g.extend(rest.chunks(7));
                g
            };
            for (n, group) in groups.iter().enumerate() {
                let mut e = [0u8; ENTRY];
                let at = if n == 0 { 12 } else { 1 };
                if n == 0 {
                    e[0] = *flags;
                    for (i, c) in format!("{name:\0<8}").bytes().take(8).enumerate() {
                        e[1 + i] = c;
                    }
                    for (i, c) in format!("{ext:\0<3}").bytes().take(3).enumerate() {
                        e[9 + i] = c;
                    }
                } else {
                    e[0] = FLAG_CONTINUATION;
                }
                for (i, &(lsn, count)) in group.iter().enumerate() {
                    e[at + 3 * i..at + 3 * i + 2].copy_from_slice(&(lsn as u16).to_be_bytes());
                    e[at + 3 * i + 2] = count as u8;
                }
                if n + 1 < groups.len() {
                    e[0] |= FLAG_CONTINUED;
                    // continuations go after all the headers' own entries: fixed up below
                }
                entries.push(e);
            }
            let last = entries.len() - 1;
            entries[last][24] = (data.len() % SECTOR) as u8;
            // chain: header -> continuations, which sit in the slots right after
            for (i, e) in entries.iter_mut().enumerate().take(last).skip(first) {
                e[24] = (i + 1) as u8;
            }
        }
        for (i, e) in entries.iter().enumerate() {
            let (sector, at) = (362 + i / 10, i % 10 * ENTRY);
            let mut b = image.read_sector_at(sector as u32).unwrap().into_owned();
            b[at..at + ENTRY].copy_from_slice(e);
            image.write_sector_at(sector as u32, &b).unwrap();
        }
        // Blank entries: deleted, and the first of them ends the directory.
        for i in entries.len()..MAX_ENTRIES {
            let (sector, at) = (362 + i / 10, i % 10 * ENTRY);
            let mut b = image.read_sector_at(sector as u32).unwrap().into_owned();
            b[at..at + ENTRY].fill(0);
            b[at] = if i == entries.len() { 0x89 } else { 0x88 };
            image.write_sector_at(sector as u32, &b).unwrap();
        }
        // The bitmap, and the geometry in its last four bytes.
        let mut map = [0u8; SECTOR];
        for (lsn, &f) in free.iter().enumerate() {
            if f {
                map[lsn / 8] |= 1 << (lsn % 8);
            }
        }
        map[0xFC..].copy_from_slice(&[40, 18, !40, !18]);
        image.write_sector_at(360, &map).unwrap();
        image.write_sector_at(361, &[0; SECTOR]).unwrap();
        // The copy of the directory track.
        for n in 0..18 {
            let b = image.read_sector_at(360 + n).unwrap().into_owned();
            image.write_sector_at(288 + n, &b).unwrap();
        }
        image
    }

    fn header(kind: u8, load: u16, len: u16, exec: u16) -> Vec<u8> {
        let mut h = vec![0x55, kind];
        h.extend(load.to_be_bytes());
        h.extend(len.to_be_bytes());
        h.extend(exec.to_be_bytes());
        h.push(0xAA);
        h
    }

    #[test]
    fn lists_and_reads() {
        let mut basic = header(1, 0x2401, 5, 0x8B8D);
        basic.extend(b"HELLO");
        let big: Vec<u8> = (0..3000u32).map(|n| n as u8).collect();
        let vol = Volume::open(build(
            &[
                ("HELLO", "BAS", 0, &basic),
                ("DATA", "", FLAG_PROTECTED, b"plain"),
                ("BIG", "BIN", 0, &big),
            ],
            255,
        ))
        .unwrap();
        assert_eq!(vol.file_system(), FileSystem::DragonDos);
        let list = vol.list("").unwrap();
        let names: Vec<_> = list.iter().map(|e| e.name_text()).collect();
        assert_eq!(names, ["HELLO.BAS", "DATA", "BIG.BIN"]);
        assert_eq!(list[0].size, 14);
        assert_eq!(list[0].load_address, Some(0x2401));
        assert_eq!(list[0].exec_address, Some(0x8B8D));
        assert_eq!(list[0].file_type, Some(crate::FileType::Basic));
        assert_eq!(list[1].locked, Some(true));
        assert_eq!(list[1].file_type, None);
        assert_eq!(list[2].sectors, 12);
        assert_eq!(vol.read("hello.bas").unwrap(), basic);
        assert_eq!(vol.read("DATA").unwrap(), b"plain");
        assert_eq!(vol.read("BIG.BIN").unwrap(), big);
        assert!(matches!(vol.read("NOPE"), Err(Error::NotFound(_))));
        assert!(matches!(vol.read("bad name"), Err(Error::BadName(_))));
        // 720 sectors, less 36 for the directory track and its copy and 1 + 1 + 12
        assert_eq!(vol.free_sectors().unwrap(), 720 - 36 - 14);
        assert_eq!(vol.free_bytes().unwrap(), (720 - 36 - 14) * 256);
    }

    #[test]
    fn files_in_many_extents_and_continuation_entries() {
        let big: Vec<u8> = (0..20 * 256 + 17).map(|n| (n * 3) as u8).collect();
        // extents of 2 sectors: 11 of them, so a header and a continuation
        let vol = Volume::open(build(&[("SPREAD", "DAT", 0, &big)], 2)).unwrap();
        let e = vol.entry("SPREAD.DAT").unwrap();
        assert_eq!(e.size as usize, big.len());
        assert_eq!(e.sectors, 21);
        assert!(!e.damaged);
        assert_eq!(vol.read("SPREAD.DAT").unwrap(), big);
        // exact multiples of 256 end in a full sector (last byte 0)
        let full = vec![9u8; 512];
        let vol = Volume::open(build(&[("FULL", "", 0, &full)], 255)).unwrap();
        assert_eq!(vol.entry("FULL").unwrap().size, 512);
        // a file with no sectors has no bytes
        let vol = Volume::open(build(&[("EMPTY", "", 0, b"")], 255)).unwrap();
        assert_eq!(vol.read("EMPTY").unwrap().len(), 0);
    }

    #[test]
    fn broken_chains_are_damage_not_panics() {
        let mut image = build(&[("A", "", 0, &[1; 600])], 255);
        // point the file past the end of the disk
        let mut b = image.read_sector_at(362).unwrap().into_owned();
        b[12..14].copy_from_slice(&1000u16.to_be_bytes());
        image.write_sector_at(362, &b).unwrap();
        let vol = Volume::open(image).unwrap();
        assert!(vol.entry("A").unwrap().damaged);
        assert!(matches!(vol.read("A"), Err(Error::Damaged(_))));
        // a chain that loops
        let mut image = build(&[("A", "", 0, &[1; 600])], 255);
        let mut b = image.read_sector_at(362).unwrap().into_owned();
        b[0] |= FLAG_CONTINUED;
        b[24] = 0;
        image.write_sector_at(362, &b).unwrap();
        let vol = Volume::open(image).unwrap();
        assert!(vol.entry("A").unwrap().damaged);
    }

    #[test]
    fn names() {
        assert_eq!(
            parse_name(b"hello.bas").unwrap(),
            (*b"HELLO\0\0\0", *b"BAS")
        );
        assert_eq!(
            parse_name(b"A-1/B").unwrap(),
            (*b"A-1\0\0\0\0\0", *b"B\0\0")
        );
        for bad in [
            "",
            ".X",
            "A.B.C",
            "TOOLONGNAME",
            "A.TOOL",
            "A B",
            "A_B",
            "A:B",
        ] {
            assert!(parse_name(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    fn problems(image: DiskImage) -> Vec<crate::Problem> {
        Volume::open(image).unwrap().validate_strict().unwrap()
    }

    #[test]
    fn a_sound_disk_is_clean_and_the_map_says_what_is_where() {
        let image = build(&[("A", "", 0, &[1; 600]), ("B", "BIN", 0, b"x")], 255);
        let vol = Volume::open(image).unwrap();
        assert_eq!(vol.validate_strict().unwrap(), []);
        let map = vol.sector_map().unwrap();
        assert_eq!(map.len(), 720);
        use crate::SectorUse::*;
        assert_eq!(map[0], File(b"A".to_vec()));
        assert_eq!(map[2], File(b"A".to_vec()));
        assert_eq!(map[3], File(b"B.BIN".to_vec()));
        assert_eq!(map[4], Free);
        assert_eq!(map[360], System);
        assert_eq!(map[362], Directory(vec![]));
        assert_eq!(map[288], System); // the copy
        assert_eq!(map[305], Directory(vec![]));
    }

    #[test]
    fn what_validate_finds() {
        use crate::Problem::*;
        // a file's sector marked free
        let mut image = build(&[("A", "", 0, &[1; 600])], 255);
        let mut map = image.read_sector_at(360).unwrap().into_owned();
        map[0] |= 0b10; // LSN 1
        image.write_sector_at(360, &map).unwrap();
        image.write_sector_at(288, &map).unwrap();
        let p = problems(image);
        assert!(
            matches!(
                p.as_slice(),
                [SectorsMarkedFree {
                    first: 1,
                    count: 1,
                    ..
                }]
            ),
            "{p:?}"
        );
        // sectors marked in use that nothing uses
        let mut image = build(&[("A", "", 0, &[1; 600])], 255);
        let mut map = image.read_sector_at(360).unwrap().into_owned();
        map[1] &= !0b11; // LSN 8, 9
        image.write_sector_at(360, &map).unwrap();
        let p = problems(image);
        assert!(p.contains(&SectorsUnowned { first: 8, count: 2 }), "{p:?}");
        assert!(p.contains(&Odd {
            path: vec![],
            oddity: crate::Oddity::DirectoryCopyDiffers
        }));
        // two files on the same sectors, and two of the same name
        let mut image = build(&[("A", "", 0, &[1; 300]), ("A", "", 0, &[2; 300])], 255);
        let mut e = image.read_sector_at(362).unwrap().into_owned();
        let first: Vec<u8> = e[12..15].to_vec();
        e[25 + 12..25 + 15].copy_from_slice(&first);
        image.write_sector_at(362, &e).unwrap();
        let p = problems(image);
        assert!(
            p.iter().any(|x| matches!(
                x,
                SectorsShared {
                    first: 0,
                    count: 2,
                    ..
                }
            )),
            "{p:?}"
        );
        assert!(p.contains(&DuplicateName {
            name: b"A".to_vec()
        }));
        // a broken chain
        let mut image = build(&[("A", "", 0, &[1; 600])], 255);
        let mut e = image.read_sector_at(362).unwrap().into_owned();
        e[12..14].copy_from_slice(&5000u16.to_be_bytes());
        image.write_sector_at(362, &e).unwrap();
        assert!(problems(image).iter().any(|x| matches!(x, Damaged { .. })));
        // an entry after the end marker, which the machine never sees
        let mut image = build(&[("A", "", 0, b"a")], 255);
        let mut e = image.read_sector_at(362).unwrap().into_owned();
        e[3 * 25..3 * 25 + 4].copy_from_slice(&[0, b'Z', 0, 0]);
        image.write_sector_at(362, &e).unwrap();
        assert!(problems(image).iter().any(|x| matches!(
            x,
            Odd {
                oddity: crate::Oddity::DataAfterEndMarker { .. },
                ..
            }
        )));
    }
}
