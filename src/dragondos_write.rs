//! Changing a DragonDOS disk: writing, deleting and renaming files and
//! protecting them. Space is given out as the real DragonDOS gives it
//! (Toolshed's `libdragondos` transcribes the ROM's routines, which this
//! follows; see [`crate::formats`]).
//!
//! Every change is planned in memory first and only a finished [`Plan`]
//! touches the image, so a change either happens entirely or not at all.

use std::collections::BTreeMap;

use crate::dragondos::{
    self, BACKUP_TRACKS_BACK, BITMAP_LSNS, DragonDos, ENTRIES_PER_SECTOR, ENTRY, FLAG_CONTINUATION,
    FLAG_CONTINUED, FLAG_DELETED, FLAG_PROTECTED, MAX_ENTRIES, SECTOR, TRACK_SECTORS,
};
use crate::error::{Error, Result};
use crate::image::DiskImage;

/// Bytes of a bitmap sector that are bitmap.
const BITMAP_BYTES: u32 = 180;
/// The most sectors an extent holds.
const MAX_EXTENT: u32 = 255;
/// The highest sector number the bitmap can hold, and "no sector in mind".
const MAX_LSN: u32 = 2880;
const NO_HINT: u32 = 0xFFFF;

/// The sectors to write to make a change.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// Sectors of the directory track, by their number there (0 to 17), which
    /// are written to the track and its copy.
    track: BTreeMap<u32, [u8; SECTOR]>,
    /// Other sectors, by LSN.
    data: BTreeMap<u32, [u8; SECTOR]>,
    dir_lsn: u32,
    backup_lsn: u32,
}

impl Plan {
    /// Make the changes. (A DMK image may lack a sector; every sector to be
    /// written is checked for first, so a refusal changes nothing. The copy of
    /// the directory track may be missing sectors if the original has them.)
    pub fn apply(self, image: &mut DiskImage) -> Result<()> {
        for &lsn in self.data.keys() {
            image.read_sector_at(lsn)?;
        }
        for &n in self.track.keys() {
            if image.read_sector_at(self.dir_lsn + n).is_err() {
                image.read_sector_at(self.backup_lsn + n)?;
            }
        }
        for (lsn, bytes) in self.data {
            image.write_sector_at(lsn, &bytes)?;
        }
        for (n, bytes) in self.track {
            let first = image.write_sector_at(self.dir_lsn + n, &bytes);
            let second = image.write_sector_at(self.backup_lsn + n, &bytes);
            if first.is_err() && second.is_err() {
                return first;
            }
        }
        Ok(())
    }
}

/// Pending changes to a disk.
struct Editor<'a> {
    fs: &'a DragonDos<'a>,
    /// The directory track's sectors as they would be.
    track: Vec<[u8; SECTOR]>,
    dirty: [bool; TRACK_SECTORS as usize],
    data: BTreeMap<u32, [u8; SECTOR]>,
    /// Sectors taken for the file being written and not yet used (given back
    /// at the end, as when the file is closed).
    spare_lsn: u32,
    spare_count: u32,
}

impl<'a> Editor<'a> {
    fn new(fs: &'a DragonDos<'a>) -> Result<Self> {
        let mut track = Vec::new();
        for n in 0..TRACK_SECTORS {
            track.push(<[u8; SECTOR]>::try_from(&*fs.track_sector(n)?).expect("a sector"));
        }
        Ok(Self {
            fs,
            track,
            dirty: [false; TRACK_SECTORS as usize],
            data: BTreeMap::new(),
            spare_lsn: 0,
            spare_count: 0,
        })
    }

    // -- The bitmap -------------------------------------------------------

    /// A byte of the bitmap (of the bitmap sector at `base`), without the bits
    /// of sectors past the end of the disk.
    fn bitmap_byte(&self, base: u32, offset: u32) -> u8 {
        let first = base + offset * 8;
        if first >= self.fs.total || offset >= BITMAP_BYTES {
            return 0;
        }
        let mut value = self.track[(base / BITMAP_LSNS) as usize][offset as usize];
        if first + 8 > self.fs.total {
            value &= ((1u32 << (self.fs.total - first)) - 1) as u8;
        }
        value
    }

    fn is_free(&self, lsn: u32) -> bool {
        let base = lsn - lsn % BITMAP_LSNS;
        let value = self.bitmap_byte(base, (lsn - base) / 8);
        value >> (lsn % 8) & 1 != 0
    }

    fn set_free(&mut self, lsn: u32, free: bool) {
        let (index, offset) = ((lsn / BITMAP_LSNS) as usize, (lsn % BITMAP_LSNS) as usize);
        let byte = &mut self.track[index][offset / 8];
        if free {
            *byte |= 1 << (offset % 8);
        } else {
            *byte &= !(1 << (offset % 8));
        }
        self.dirty[index] = true;
    }

    /// Take the free run starting at `lsn`: up to 255 sectors, and not past
    /// the end of the bitmap sector it began in.
    fn take_run(&mut self, lsn: u32) -> u32 {
        let mut taken = 0;
        let mut free = true;
        while free && taken < MAX_EXTENT {
            self.set_free(lsn + taken, false);
            taken += 1;
            free = !(lsn + taken).is_multiple_of(BITMAP_LSNS) && self.is_free(lsn + taken);
        }
        taken
    }

    /// The longest run of bytes in a bitmap sector that begins with any
    /// non-zero byte and carries on through `$FF` bytes: its length in bytes,
    /// and the sector to allocate from (a run of more than one byte gives the
    /// free sectors joining its first byte to the next; one of one byte gives
    /// the free sectors reaching that byte's highest set bit).
    fn scan_bitmap(&self, base: u32) -> (u32, u32) {
        let (mut best, mut best_offset) = (0, 0);
        let mut offset = 0;
        while offset < BITMAP_BYTES {
            let start = offset;
            let mut length = 1;
            let value = self.bitmap_byte(base, offset);
            offset += 1;
            if value == 0 {
                continue;
            }
            while self.bitmap_byte(base, offset) == 0xFF {
                length += 1;
                offset += 1;
            }
            if length > best {
                best = length;
                best_offset = start;
            }
        }
        if best == 0 {
            return (0, base + BITMAP_LSNS);
        }
        let value = self.bitmap_byte(base, best_offset);
        let mut bit: i32 = 7;
        let mut position = base + best_offset * 8 + 8;
        if best == 1 {
            while value >> bit & 1 == 0 {
                bit -= 1;
                position -= 1;
            }
        }
        while bit >= 0 && value >> bit & 1 != 0 {
            bit -= 1;
            position -= 1;
        }
        (best, position)
    }

    /// Allocate a run of sectors for a file, as the ROM does: `hint` is the
    /// sector that would continue the file, or [`NO_HINT`] for a file with no
    /// sectors yet.
    fn allocate(&mut self, hint: u32) -> Result<(u32, u32)> {
        let full = || Error::DiskFull { needed: 1, free: 0 };
        let dir = self.fs.dir_lsn;
        let mut position = dir;
        let mut look_down = true;
        let take = |ed: &mut Self, position: u32| (position, ed.take_run(position));
        if hint != NO_HINT {
            if self.is_free(hint) {
                return Ok(take(self, hint));
            }
            if hint >= BITMAP_LSNS {
                position = BITMAP_LSNS - TRACK_SECTORS;
                look_down = false;
            }
        }
        if look_down {
            let (mut found, mut candidate) = (false, 0);
            while position >= TRACK_SECTORS {
                position -= TRACK_SECTORS;
                if !self.is_free(position) {
                    found = false;
                    continue;
                }
                if found {
                    return Ok(take(self, position));
                }
                found = true;
                candidate = position;
            }
            if found {
                return Ok(take(self, candidate));
            }
            position = dir;
        }
        position += TRACK_SECTORS;
        while position <= MAX_LSN {
            if self.is_free(position) {
                return Ok(take(self, position));
            }
            position += TRACK_SECTORS;
        }
        let (second_run, second_lsn) = self.scan_bitmap(BITMAP_LSNS);
        position = second_lsn;
        if second_run < 2 {
            let (run, first_lsn) = self.scan_bitmap(0);
            position = first_lsn;
            if run < 2 && run <= second_run {
                position = second_lsn;
                if !self.is_free(position) {
                    return Err(full());
                }
            }
        }
        Ok(take(self, position))
    }

    /// Free a run of sectors. One off the disk, or on the directory track or
    /// its copy, can only come from a damaged entry, and freeing it would let
    /// those sectors be given to a file.
    fn release(&mut self, lsn: u32, count: u32) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let backup = self.fs.backup_lsn();
        let overlaps = |track: u32| lsn < track + TRACK_SECTORS && track < lsn + count;
        if lsn >= self.fs.total
            || count > self.fs.total - lsn
            || overlaps(self.fs.dir_lsn)
            || overlaps(backup)
        {
            return Err(Error::Damaged(
                "a file has sectors off the disk or on the directory track".into(),
            ));
        }
        for s in lsn..lsn + count {
            self.set_free(s, true);
        }
        Ok(())
    }

    // -- Directory entries ---------------------------------------------------

    fn entry_mut(&mut self, index: usize) -> &mut [u8] {
        let sector = 2 + index / ENTRIES_PER_SECTOR;
        self.dirty[sector] = true;
        let at = index % ENTRIES_PER_SECTOR * ENTRY;
        &mut self.track[sector][at..at + ENTRY]
    }

    fn entry(&self, index: usize) -> dragondos::Entry {
        let sector = 2 + index / ENTRIES_PER_SECTOR;
        let at = index % ENTRIES_PER_SECTOR * ENTRY;
        dragondos::Entry::parse_bytes(index, &self.track[sector][at..at + ENTRY])
    }

    /// The first entry from `first` on that is marked deleted (which an unused
    /// entry at the end of the directory is too).
    fn find_free_entry(&self, first: usize) -> Result<usize> {
        (first..MAX_ENTRIES)
            .find(|&i| self.entry(i).flags & FLAG_DELETED != 0)
            .ok_or(Error::DirectoryFull)
    }

    fn find(&self, name: &[u8; 8], ext: &[u8; 3]) -> Option<dragondos::Entry> {
        for index in 0..MAX_ENTRIES {
            let e = self.entry(index);
            if e.flags & (FLAG_DELETED | FLAG_CONTINUATION) == 0 && &e.name == name && &e.ext == ext
            {
                return Some(e);
            }
            if e.is_end() {
                break;
            }
        }
        None
    }

    /// Chain a new continuation entry onto a file's last entry.
    fn add_continuation(&mut self, last: usize) -> Result<usize> {
        let index = self.find_free_entry(1)?;
        let e = self.entry_mut(last);
        e[0] |= FLAG_CONTINUED;
        e[24] = index as u8;
        let added = self.entry_mut(index);
        added.fill(0);
        added[0] = FLAG_CONTINUATION;
        Ok(index)
    }

    /// The offset in an entry's bytes of extent `i`, and how many extents it
    /// holds.
    fn extent_at(&self, entry: usize, i: usize) -> usize {
        let continuation = self.entry(entry).is_continuation();
        (if continuation { 1 } else { 12 }) + 3 * i
    }

    /// Give a new, empty file (one entry, no extents) `size` bytes of sectors,
    /// as the ROM extends a file: runs of free sectors from the allocator, in as
    /// many extents and continuation entries as that takes.
    fn grow_new_file(&mut self, header: usize, size: u32) -> Result<()> {
        let needed = (256 + size - 1) / 256;
        let mut need = needed;
        if need != 0 {
            let mut last = header;
            let mut extent_count = 4;
            let mut extent_index: i32 = -1;
            let (lsn, count) = self.allocate(NO_HINT)?;
            self.spare_lsn = lsn;
            self.spare_count = count;
            let mut new_extent = true;
            loop {
                if new_extent {
                    if (extent_index + 1) as usize >= extent_count {
                        last = self.add_continuation(last)?;
                        extent_count = 7;
                        extent_index = -1;
                    }
                    extent_index += 1;
                    let at = self.extent_at(last, extent_index as usize);
                    let lsn = self.spare_lsn as u16;
                    let e = self.entry_mut(last);
                    e[at..at + 2].copy_from_slice(&lsn.to_be_bytes());
                    e[at + 2] = 0;
                }
                let used = need.min(self.spare_count);
                let at = self.extent_at(last, extent_index as usize);
                let current = u32::from(self.entry(last).raw_byte(at + 2));
                if current + used > MAX_EXTENT {
                    // A run that would overflow the extent goes in a new one.
                    new_extent = true;
                    continue;
                }
                self.entry_mut(last)[at + 2] = (current + used) as u8;
                self.spare_count -= used;
                self.spare_lsn += used;
                need -= used;
                if need == 0 {
                    break;
                }
                // More is needed: the sector that would continue the file
                // (the one after its last extent) is the one to look at first.
                let e = self.entry(last);
                let lsn = u32::from(u16::from_be_bytes([e.raw_byte(at), e.raw_byte(at + 1)]));
                let hint = lsn + current + used;
                let (lsn, count) = self.allocate(hint)?;
                self.spare_lsn = lsn;
                self.spare_count = count;
                // (A run that begins where the file left off goes in the same
                // extent, except across the end of a bitmap sector: the real
                // ROMs start a new extent at LSN 1,440.)
                new_extent = lsn != hint || hint.is_multiple_of(BITMAP_LSNS);
            }
            self.entry_mut(last)[24] = size as u8;
        } else {
            self.entry_mut(header)[24] = size as u8;
        }
        // The file is closed: sectors taken and not used are given back.
        let (lsn, count) = (self.spare_lsn, self.spare_count);
        self.spare_count = 0;
        self.release(lsn, count)
    }

    fn finish(self) -> Plan {
        let mut track = BTreeMap::new();
        for (n, bytes) in self.track.into_iter().enumerate() {
            if self.dirty[n] {
                track.insert(n as u32, bytes);
            }
        }
        Plan {
            track,
            data: self.data,
            dir_lsn: self.fs.dir_lsn,
            backup_lsn: self.fs.dir_lsn - BACKUP_TRACKS_BACK * self.fs.spt,
        }
    }

    /// Put `data` in the sectors of the file whose header entry is `header`.
    fn write_data(&mut self, header: usize, data: &[u8]) -> Result<()> {
        let e = self.entry(header);
        let mut chain = Vec::new();
        let mut index = e.index;
        for _ in 0..MAX_ENTRIES {
            let e = self.entry(index);
            chain.extend(e.extents.iter().copied().filter(|x| x.count > 0));
            if !e.is_continued() {
                break;
            }
            index = usize::from(e.last_or_next);
        }
        let mut written = 0;
        for x in chain {
            for lsn in x.lsn..x.lsn + x.count {
                if written >= data.len() {
                    break;
                }
                let piece = &data[written..(written + SECTOR).min(data.len())];
                // The unused end of a last sector keeps what the sector held.
                let mut bytes = match self.data.get(&lsn) {
                    Some(b) => *b,
                    None => <[u8; SECTOR]>::try_from(&*self.fs.sector(lsn)?).expect("a sector"),
                };
                bytes[..piece.len()].copy_from_slice(piece);
                self.data.insert(lsn, bytes);
                written += piece.len();
            }
        }
        Ok(())
    }

    /// Delete a file as the ROM does: each of its entries is marked deleted
    /// (and continuation, which leaves a name that is never found again) and
    /// its sectors freed.
    fn kill(&mut self, header: usize) -> Result<()> {
        let mut index = header;
        for _ in 0..MAX_ENTRIES {
            let e = self.entry(index);
            for x in e.extents.iter() {
                self.release(x.lsn, x.count)?;
            }
            let more = e.is_continued();
            let next = usize::from(e.last_or_next);
            self.entry_mut(index)[0] = FLAG_DELETED | FLAG_CONTINUATION;
            if !more {
                return Ok(());
            }
            if next >= MAX_ENTRIES {
                return Err(Error::Damaged(
                    "a continuation entry is out of range".into(),
                ));
            }
            index = next;
        }
        Err(Error::Damaged("a file's entries loop".into()))
    }
}

fn shown(name: &[u8; 8], ext: &[u8; 3]) -> String {
    String::from_utf8_lossy(&dragondos::display(name, ext)).into_owned()
}

/// Whether the disk can be changed: DragonDOS's geometries, 21 to 80 tracks
/// of 18 sectors a side, one side or two.
pub(crate) fn check_writable(fs: &DragonDos<'_>) -> Result<()> {
    if !matches!(fs.spt, 18 | 36)
        || !(21..=80).contains(&fs.tracks)
        || fs.total != fs.tracks * fs.spt
    {
        return Err(Error::Unsupported(
            "changing a DragonDOS disk of that size (the image holds less than the disk, or the disk is outside 21 to 80 tracks)".into(),
        ));
    }
    Ok(())
}

/// Plan writing a file. One of that name already there is deleted first if
/// `overwrite`, else that is an error.
pub(crate) fn plan_write(
    fs: &DragonDos<'_>,
    path: &[u8],
    data: &[u8],
    overwrite: bool,
) -> Result<Plan> {
    check_writable(fs)?;
    let (name, ext) = dragondos::parse_name(path)?;
    let mut ed = Editor::new(fs)?;
    if !overwrite {
        if ed.find(&name, &ext).is_some() {
            return Err(Error::AlreadyExists(shown(&name, &ext)));
        }
    } else {
        // As the real DragonDOS does when it opens a file for output: a file
        // named NAME.BAK is deleted (whether or not NAME.EXT exists), and an
        // existing NAME.EXT is renamed NAME.BAK, so the old version is kept.
        const BAK: [u8; 3] = *b"BAK";
        if let Some(bak) = ed.find(&name, &BAK) {
            if bak.is_protected() {
                return Err(Error::Protected(shown(&name, &BAK)));
            }
            ed.kill(bak.index)?;
        }
        if let Some(old) = ed.find(&name, &ext) {
            if old.is_protected() {
                return Err(Error::Protected(shown(&name, &ext)));
            }
            ed.entry_mut(old.index)[9..12].copy_from_slice(&BAK);
        }
    }
    // As the ROM's create does: the first deleted entry, cleared.
    let index = ed.find_free_entry(0)?;
    let e = ed.entry_mut(index);
    e.fill(0);
    e[1..9].copy_from_slice(&name);
    e[9..12].copy_from_slice(&ext);
    let free = (0..fs.total).filter(|&s| ed.is_free(s)).count() as u32;
    let needed = (data.len() as u32).div_ceil(SECTOR as u32);
    if ed.grow_new_file(index, data.len() as u32).is_err() || needed > free {
        return Err(Error::DiskFull { needed, free });
    }
    ed.write_data(index, data)?;
    Ok(ed.finish())
}

/// Plan deleting a file.
pub(crate) fn plan_delete(fs: &DragonDos<'_>, path: &[u8]) -> Result<Plan> {
    check_writable(fs)?;
    let (name, ext) = dragondos::parse_name(path)?;
    let mut ed = Editor::new(fs)?;
    let e = ed
        .find(&name, &ext)
        .ok_or_else(|| Error::NotFound(shown(&name, &ext)))?;
    if e.is_protected() {
        return Err(Error::Protected(shown(&name, &ext)));
    }
    ed.kill(e.index)?;
    Ok(ed.finish())
}

/// Plan giving a file a new name.
pub(crate) fn plan_rename(fs: &DragonDos<'_>, path: &[u8], new_name: &[u8]) -> Result<Plan> {
    check_writable(fs)?;
    let (name, ext) = dragondos::parse_name(path)?;
    let (new, new_ext) = dragondos::parse_name(new_name)?;
    let mut ed = Editor::new(fs)?;
    let e = ed
        .find(&name, &ext)
        .ok_or_else(|| Error::NotFound(shown(&name, &ext)))?;
    if e.is_protected() {
        return Err(Error::Protected(shown(&name, &ext)));
    }
    if ed.find(&new, &new_ext).is_some() {
        return Err(Error::AlreadyExists(shown(&new, &new_ext)));
    }
    let b = ed.entry_mut(e.index);
    b[1..9].copy_from_slice(&new);
    b[9..12].copy_from_slice(&new_ext);
    Ok(ed.finish())
}

/// Plan protecting a file against changes, or unprotecting it.
pub(crate) fn plan_protect(fs: &DragonDos<'_>, path: &[u8], protected: bool) -> Result<Plan> {
    check_writable(fs)?;
    let (name, ext) = dragondos::parse_name(path)?;
    let mut ed = Editor::new(fs)?;
    let e = ed
        .find(&name, &ext)
        .ok_or_else(|| Error::NotFound(shown(&name, &ext)))?;
    let b = ed.entry_mut(e.index);
    if protected {
        b[0] |= FLAG_PROTECTED;
    } else {
        b[0] &= !FLAG_PROTECTED;
    }
    Ok(ed.finish())
}

/// Whether a write of `len` bytes would fit, as a trial of [`plan_write`].
pub(crate) fn fits(fs: &DragonDos<'_>, path: &[u8], len: usize, overwrite: bool) -> Result<bool> {
    match plan_write(fs, path, &vec![0; len], overwrite) {
        Ok(_) => Ok(true),
        Err(Error::DiskFull { .. } | Error::DirectoryFull) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use crate::{Container, Error, Layout, Volume, WriteOptions};

    fn vol() -> Volume {
        Volume::format(Layout::DragonDos40, Container::Raw).unwrap()
    }

    fn clean(v: &Volume) {
        assert_eq!(v.validate_strict().unwrap(), [], "disk not clean");
    }

    fn o() -> WriteOptions {
        WriteOptions::new()
    }

    #[test]
    fn a_blank_disk_is_clean_and_empty() {
        let v = vol();
        clean(&v);
        assert!(v.list("").unwrap().is_empty());
        assert_eq!(v.free_sectors().unwrap(), 720 - 36);
    }

    #[test]
    fn first_file_goes_where_the_rom_put_it() {
        let mut v = vol();
        v.write("TEST.BAS", &[1; 20], &o()).unwrap();
        // Found on the real ROM: the first file on a blank disk is on track 18.
        let map = v.sector_map().unwrap();
        assert_eq!(map[324], crate::SectorUse::File(b"TEST.BAS".to_vec()));
        assert_eq!(map[323], crate::SectorUse::Free);
        clean(&v);
    }

    #[test]
    fn write_read_delete_rename_protect() {
        let mut v = vol();
        let data: Vec<u8> = (0..3000u32).map(|n| (n * 7) as u8).collect();
        let free = v.free_sectors().unwrap();
        v.write("A.DAT", &data, &o()).unwrap();
        v.write("b", b"x", &o()).unwrap();
        assert_eq!(v.read("a.dat").unwrap(), data);
        assert_eq!(v.read("B").unwrap(), b"x");
        assert_eq!(v.free_sectors().unwrap(), free - 12 - 1);
        clean(&v);
        // an exact multiple of 256 ends in a full sector
        v.write("FULL", &[2; 512], &o()).unwrap();
        assert_eq!(v.entry("FULL").unwrap().size, 512);
        // the same name is refused, until allowed
        assert!(matches!(
            v.write("A.DAT", b"y", &o()),
            Err(Error::AlreadyExists(_))
        ));
        v.set_overwrite(true);
        v.write("A.DAT", b"short", &o()).unwrap();
        assert_eq!(v.read("A.DAT").unwrap(), b"short");
        // as the real DragonDOS does, the old one is kept as A.BAK
        assert_eq!(v.read("A.BAK").unwrap(), data);
        // and a third write deletes that to make room for the second
        v.write("A.DAT", b"third", &o()).unwrap();
        assert_eq!(v.read("A.BAK").unwrap(), b"short");
        assert_eq!(v.read("A.DAT").unwrap(), b"third");
        v.set_overwrite(false);
        v.delete("A.BAK").unwrap();
        clean(&v);
        // rename
        v.rename("A.DAT", "z.txt").unwrap();
        assert!(!v.exists("A.DAT") && v.exists("Z.TXT"));
        assert!(matches!(
            v.rename("Z.TXT", "B"),
            Err(Error::AlreadyExists(_))
        ));
        assert!(matches!(v.rename("NOPE", "Q"), Err(Error::NotFound(_))));
        // protect
        v.set_locked("Z.TXT", true).unwrap();
        assert_eq!(v.entry("Z.TXT").unwrap().locked, Some(true));
        assert!(matches!(v.delete("Z.TXT"), Err(Error::Protected(_))));
        assert!(matches!(v.rename("Z.TXT", "Y"), Err(Error::Protected(_))));
        v.set_overwrite(true);
        assert!(matches!(
            v.write("Z.TXT", b"q", &o()),
            Err(Error::Protected(_))
        ));
        v.set_overwrite(false);
        v.set_locked("Z.TXT", false).unwrap();
        // delete frees the space, and the slot is used again
        let before = v.free_sectors().unwrap();
        v.delete("Z.TXT").unwrap();
        assert_eq!(v.free_sectors().unwrap(), before + 1);
        v.write("NEW", b"n", &o()).unwrap();
        assert!(v.exists("NEW"));
        clean(&v);
        // the copy of the directory track is kept in step
        let b = v.image().to_bytes();
        assert_eq!(&b[360 * 256..378 * 256], &b[288 * 256..306 * 256]);
    }

    #[test]
    fn empty_files_and_big_files() {
        let mut v = vol();
        v.write("EMPTY", b"", &o()).unwrap();
        assert_eq!(v.read("EMPTY").unwrap().len(), 0);
        assert_eq!(v.entry("EMPTY").unwrap().sectors, 0);
        // more than 255 sectors needs more than one extent
        let big: Vec<u8> = (0..300 * 256 + 5).map(|n| (n % 251) as u8).collect();
        v.write("BIG", &big, &o()).unwrap();
        assert_eq!(v.read("BIG").unwrap(), big);
        clean(&v);
    }

    #[test]
    fn disk_full_changes_nothing() {
        let mut v = vol();
        let before = v.image().clone();
        let big = vec![0; 700 * 256];
        assert!(matches!(
            v.write("BIG", &big, &o()),
            Err(Error::DiskFull { .. })
        ));
        assert!(!v.fits("BIG", big.len()).unwrap());
        assert!(v.fits("SMALL", 10).unwrap());
        assert_eq!(v.image(), &before);
        // fill it exactly
        v.write("ALL", &vec![1; 684 * 256], &o()).unwrap();
        assert_eq!(v.free_sectors().unwrap(), 0);
        let again = v.image().clone();
        assert!(matches!(
            v.write("ONE", b"x", &o()),
            Err(Error::DiskFull { .. })
        ));
        assert_eq!(v.image(), &again);
        clean(&v);
    }

    #[test]
    fn the_directory_holds_160_files() {
        let mut v = vol();
        for n in 0..160 {
            v.write(format!("F{n}"), b"x", &o()).unwrap();
        }
        let before = v.image().clone();
        assert!(matches!(
            v.write("ONE-MORE", b"x", &o()),
            Err(Error::DirectoryFull)
        ));
        assert!(!v.fits("ONE-MORE", 1).unwrap());
        assert_eq!(v.image(), &before);
        assert_eq!(v.list("").unwrap().len(), 160);
        clean(&v);
    }

    #[test]
    fn fragmented_files_use_continuation_entries() {
        let mut v = vol();
        // 1-sector files with 1-sector holes between them, then a file that must fill the holes
        for n in 0..60 {
            v.write(format!("F{n}"), &[1; 10], &o()).unwrap();
        }
        for n in (0..60).step_by(2) {
            v.delete(format!("F{n}")).unwrap();
        }
        let data: Vec<u8> = (0..40 * 256).map(|n| (n % 253) as u8).collect();
        v.write("WIDE", &data, &o()).unwrap();
        assert_eq!(v.read("WIDE").unwrap(), data);
        clean(&v);
    }

    #[test]
    fn bad_names() {
        let mut v = vol();
        assert!(matches!(v.write("a b", b"x", &o()), Err(Error::BadName(_))));
        assert!(v.check_name("FINE.TXT").is_ok());
        assert!(v.check_name("TOOLONGNAME").is_err());
    }

    #[test]
    fn every_geometry_formats_clean_and_takes_files() {
        for (layout, container, sectors) in [
            (Layout::DragonDos40, Container::Raw, 720),
            (Layout::DragonDos80, Container::Jvc, 1440),
            (Layout::DragonDosDs40, Container::Jvc, 1440),
            (Layout::DragonDosDs80, Container::Jvc, 2880),
            (Layout::DragonDosDs80, Container::Dmk, 2880),
            (Layout::DragonDosDs40, Container::Sdf, 1440),
        ] {
            let mut v = Volume::format(layout, container).unwrap();
            assert_eq!(v.file_system(), crate::FileSystem::DragonDos, "{layout:?}");
            assert_eq!(v.image().sector_count(), sectors, "{layout:?}");
            assert_eq!(v.validate_strict().unwrap(), [], "{layout:?}");
            assert_eq!(v.free_sectors().unwrap(), sectors - 36, "{layout:?}");
            // enough data to go past the first bitmap sector's 1,440 sectors
            let big: Vec<u8> = (0..(sectors as usize - 60) * 256)
                .map(|n| (n % 251) as u8)
                .collect();
            v.write("BIG", &big, &o())
                .unwrap_or_else(|e| panic!("{layout:?}: {e}"));
            v.write("SMALL.TXT", b"hello", &o()).unwrap();
            assert_eq!(v.read("BIG").unwrap(), big, "{layout:?}");
            assert_eq!(v.validate_strict().unwrap(), [], "{layout:?} after");
            v.delete("BIG").unwrap();
            assert_eq!(v.free_sectors().unwrap(), sectors - 36 - 1, "{layout:?}");
            let again =
                Volume::open(crate::DiskImage::from_bytes(&v.image().to_bytes()).unwrap()).unwrap();
            assert_eq!(again.read("SMALL.TXT").unwrap(), b"hello", "{layout:?}");
        }
    }
}
