//! Changing an OS-9 disk: writing, deleting and renaming files, making
//! directories, setting attributes. What OS-9 does when it writes is described
//! in [`crate::formats`] ("What OS-9 does when it writes"), and was found by
//! asking the real OS-9.
//!
//! Every change is planned first, in memory, by an [`Editor`] that reads
//! through its own pending changes, and only a finished [`Plan`] touches the
//! image, so a change either happens entirely or not at all.

use std::collections::BTreeMap;

use crate::error::{Error, Result};
use crate::image::{Container, DiskImage};
use crate::os9::{
    self, ATTR_DIRECTORY, DIR_ENTRY, Fd, MAX_SEGMENTS, NAME_LEN, Os9, SECTOR, Segment,
};

/// The sectors to write to make a change.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    sectors: Vec<(u32, [u8; SECTOR])>,
}

impl Plan {
    /// Make the changes.
    pub fn apply(self, image: &mut DiskImage) -> Result<()> {
        for (lsn, bytes) in self.sectors {
            image.write_sector_at(lsn, &bytes)?;
        }
        Ok(())
    }
}

/// What a name must be: the first character a letter, then letters, digits,
/// `.` and `_`, in all 29 characters at most. (Found by trying names on the
/// real OS-9 Level 1, whose `copy` quietly shortens a longer name, and stops
/// a name at a character it doesn't know; here a name that wouldn't survive
/// that is refused.)
pub(crate) fn check_name(name: &[u8]) -> Result<()> {
    let shown = || String::from_utf8_lossy(name).into_owned();
    let bad = |why: &str| Err(Error::BadName(format!("{:?} {why}", shown())));
    if name.is_empty() {
        return bad("is empty");
    }
    if name.len() > NAME_LEN {
        return bad(&format!("is more than {NAME_LEN} characters"));
    }
    if !name[0].is_ascii_alphabetic() {
        return bad("doesn't start with a letter");
    }
    if let Some(&c) = name
        .iter()
        .find(|&&c| !(c.is_ascii_alphanumeric() || c == b'.' || c == b'_'))
    {
        return bad(&format!(
            "has a character ({}) that isn't a letter, digit, `.` or `_`",
            if (0x20..0x7F).contains(&c) {
                format!("{:?}", c as char)
            } else {
                format!("${c:02X}")
            }
        ));
    }
    Ok(())
}

/// A name in a directory entry: the characters, the last with its top bit
/// set, the rest of the 29 bytes zero.
fn stored_name(name: &[u8]) -> [u8; NAME_LEN] {
    let mut out = [0; NAME_LEN];
    out[..name.len()].copy_from_slice(name);
    out[name.len() - 1] |= 0x80;
    out
}

/// A path split into the directory it is in and its own name.
fn split_path(path: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let parts: Vec<&[u8]> = path
        .split(|&b| b == b'/')
        .filter(|p| !p.is_empty())
        .collect();
    let Some((name, dirs)) = parts.split_last() else {
        return Err(Error::BadName(
            "a name is needed, not the root directory".into(),
        ));
    };
    Ok((dirs.join(&b'/'), name.to_vec()))
}

/// A file or directory to create.
pub(crate) struct New {
    pub attributes: u8,
    pub owner: u16,
    /// Year from 1900, month, day, hour, minute; zeros for no date.
    pub modified: [u8; 5],
    /// Year from 1900, month, day.
    pub created: [u8; 3],
}

/// A directory entry found.
struct Found {
    slot: usize,
    fd: u32,
    name: Vec<u8>,
}

/// Pending changes to a disk, and the allocation bitmap as it would be.
struct Editor<'a> {
    fs: &'a Os9<'a>,
    image: &'a DiskImage,
    changed: BTreeMap<u32, [u8; SECTOR]>,
    bitmap: Vec<u8>,
    original: Vec<u8>,
}

impl<'a> Editor<'a> {
    fn new(fs: &'a Os9<'a>) -> Result<Self> {
        let bitmap = fs.bitmap()?;
        Ok(Self {
            fs,
            image: fs.image(),
            changed: BTreeMap::new(),
            original: bitmap.clone(),
            bitmap,
        })
    }

    fn spc(&self) -> u32 {
        self.fs.lsn0.cluster
    }

    /// A sector as it would be after the changes so far.
    fn sector(&self, lsn: u32) -> Result<[u8; SECTOR]> {
        if let Some(bytes) = self.changed.get(&lsn) {
            return Ok(*bytes);
        }
        Ok(<[u8; SECTOR]>::try_from(&*self.fs.sector(lsn)?).expect("a 256-byte sector"))
    }

    fn put(&mut self, lsn: u32, bytes: [u8; SECTOR]) {
        self.changed.insert(lsn, bytes);
    }

    /// Change a sector in place.
    fn patch(&mut self, lsn: u32, change: impl FnOnce(&mut [u8; SECTOR])) -> Result<()> {
        let mut bytes = self.sector(lsn)?;
        change(&mut bytes);
        self.put(lsn, bytes);
        Ok(())
    }

    // -- The allocation bitmap ------------------------------------------

    fn used(&self, cluster: u32) -> bool {
        self.bitmap[(cluster / 8) as usize] & (0x80 >> (cluster % 8)) != 0
    }

    fn mark(&mut self, cluster: u32, used: bool) {
        let bit = 0x80 >> (cluster % 8);
        let byte = &mut self.bitmap[(cluster / 8) as usize];
        if used {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
    }

    /// Whether every sector of the cluster is in the image: space an image
    /// file lacks (a Becker image holds only the sectors in use) can't be
    /// written to, so isn't free.
    fn usable(&self, cluster: u32) -> bool {
        let first = cluster * self.spc();
        (first..first + self.spc()).all(|s| {
            s < self.image.sector_count()
                && (self.image.container() != Container::Dmk
                    || self.image.read_sector_at(s).is_ok())
        })
    }

    fn is_free(&self, cluster: u32) -> bool {
        !self.used(cluster) && self.usable(cluster)
    }

    /// The runs of free clusters, as `(first, length)`.
    fn runs(&self) -> Vec<(u32, u32)> {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for c in 0..self.fs.mapped_clusters() {
            if self.is_free(c) {
                match runs.last_mut() {
                    Some((first, len)) if *first + *len == c => *len += 1,
                    _ => runs.push((c, 1)),
                }
            }
        }
        runs
    }

    fn free_clusters(&self) -> u32 {
        (0..self.fs.mapped_clusters())
            .filter(|&c| self.is_free(c))
            .count() as u32
    }

    /// The lowest free cluster, which a new file descriptor takes.
    fn take_lowest(&mut self) -> Option<u32> {
        let c = (0..self.fs.mapped_clusters()).find(|&c| self.is_free(c))?;
        self.mark(c, true);
        Some(c)
    }

    /// Space for `clusters` clusters of a file's data, as OS-9 gives it: ask for
    /// the whole of it, taking the first run of free clusters at least as long
    /// as the larger of that and the segment allocation size, and the first
    /// `clusters` of it; if there is no such run, the largest run (the first if
    /// several are), all of it if it's shorter than needed; and so on until it
    /// is all found.
    fn allocate(&mut self, name: &[u8], clusters: u32) -> Result<Vec<Segment>> {
        let spc = self.spc();
        let sas = self.fs.lsn0.sas.div_ceil(spc).max(1);
        let mut runs = self.runs();
        let mut segments = Vec::new();
        let mut left = clusters;
        while left > 0 {
            let want = left.max(sas);
            let pick = runs
                .iter()
                .position(|&(_, len)| len >= want)
                .or_else(|| {
                    let largest = runs.iter().map(|&(_, len)| len).max()?;
                    runs.iter().position(|&(_, len)| len == largest)
                })
                .ok_or(Error::DiskFull {
                    needed: clusters,
                    free: 0,
                })?;
            let (first, len) = runs[pick];
            let take = left.min(len);
            for c in first..first + take {
                self.mark(c, true);
            }
            segments.push(Segment {
                lsn: first * spc,
                count: take * spc,
            });
            if take == len {
                runs.remove(pick);
            } else {
                runs[pick] = (first + take, len - take);
            }
            left -= take;
            if segments.len() > MAX_SEGMENTS {
                return Err(Error::TooFragmented(
                    String::from_utf8_lossy(name).into_owned(),
                ));
            }
        }
        Ok(segments)
    }

    /// A segment for a directory, which isn't trimmed: the segment allocation
    /// size from the first run that long, else the largest run, whole.
    fn allocate_directory_segment(&mut self) -> Result<Segment> {
        let spc = self.spc();
        let sas = self.fs.lsn0.sas.div_ceil(spc).max(1);
        let runs = self.runs();
        let pick = runs
            .iter()
            .position(|&(_, len)| len >= sas)
            .or_else(|| {
                let largest = runs.iter().map(|&(_, len)| len).max()?;
                runs.iter().position(|&(_, len)| len == largest)
            })
            .ok_or(Error::DiskFull {
                needed: sas,
                free: 0,
            })?;
        let (first, len) = runs[pick];
        let take = sas.min(len);
        for c in first..first + take {
            self.mark(c, true);
        }
        let segment = Segment {
            lsn: first * spc,
            count: take * spc,
        };
        // A new directory's sectors start empty.
        for s in segment.lsn..segment.lsn + segment.count {
            self.put(s, [0; SECTOR]);
        }
        Ok(segment)
    }

    fn release(&mut self, lsn: u32, sectors: u32) {
        let spc = self.spc();
        for c in lsn / spc..(lsn + sectors).div_ceil(spc) {
            self.mark(c, false);
        }
    }

    // -- File descriptors ------------------------------------------------

    fn fd(&self, lsn: u32) -> Result<Fd> {
        let b = self.sector(lsn)?;
        Ok(Fd::parse_sector(lsn, &b))
    }

    /// Write a new file descriptor sector.
    fn write_new_fd(
        &mut self,
        lsn: u32,
        new: &New,
        directory: bool,
        size: u32,
        segments: &[Segment],
    ) {
        let mut b = [0; SECTOR];
        b[0] = if directory {
            new.attributes | ATTR_DIRECTORY
        } else {
            new.attributes & !ATTR_DIRECTORY
        };
        b[1..3].copy_from_slice(&new.owner.to_be_bytes());
        b[3..8].copy_from_slice(&new.modified);
        b[8] = 1;
        b[9..13].copy_from_slice(&size.to_be_bytes());
        b[13..16].copy_from_slice(&new.created);
        for (i, seg) in segments.iter().enumerate() {
            b[16 + 5 * i..19 + 5 * i].copy_from_slice(&seg.lsn.to_be_bytes()[1..]);
            b[19 + 5 * i..21 + 5 * i].copy_from_slice(&(seg.count as u16).to_be_bytes());
        }
        self.put(lsn, b);
    }

    /// Write a directory's size and segment list back.
    fn write_dir_fd(&mut self, dir: &Fd) -> Result<()> {
        let (size, segments) = (dir.size, dir.segments.clone());
        self.patch(dir.lsn, |b| {
            b[9..13].copy_from_slice(&size.to_be_bytes());
            b[16..16 + 5 * MAX_SEGMENTS].fill(0);
            for (i, seg) in segments.iter().enumerate() {
                b[16 + 5 * i..19 + 5 * i].copy_from_slice(&seg.lsn.to_be_bytes()[1..]);
                b[19 + 5 * i..21 + 5 * i].copy_from_slice(&(seg.count as u16).to_be_bytes());
            }
        })
    }

    // -- Directories -----------------------------------------------------

    /// The sector and offset in it of byte `at` of a directory's data.
    fn locate(&self, dir: &Fd, at: usize) -> Option<(u32, usize)> {
        let mut base = 0;
        for seg in &dir.segments {
            let bytes = seg.count as usize * SECTOR;
            if at < base + bytes {
                let into = at - base;
                return Some((seg.lsn + (into / SECTOR) as u32, into % SECTOR));
            }
            base += bytes;
        }
        None
    }

    /// A directory's data (its entries), `size` bytes.
    fn dir_data(&self, dir: &Fd) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(dir.size as usize);
        'segments: for seg in &dir.segments {
            for n in 0..seg.count {
                if data.len() >= dir.size as usize {
                    break 'segments;
                }
                data.extend_from_slice(&self.sector(seg.lsn + n)?);
            }
        }
        data.truncate(dir.size as usize);
        Ok(data)
    }

    /// The entry named `name` (without regard to case).
    fn find(&self, dir: &Fd, name: &[u8]) -> Result<Option<Found>> {
        let data = self.dir_data(dir)?;
        for (slot, e) in data.as_chunks::<DIR_ENTRY>().0.iter().enumerate() {
            if e[0] != 0 {
                let found = os9::decode_name(&e[..NAME_LEN]);
                if found.eq_ignore_ascii_case(name) {
                    return Ok(Some(Found {
                        slot,
                        fd: os9::u24_at(e, NAME_LEN),
                        name: found,
                    }));
                }
            }
        }
        Ok(None)
    }

    fn write_entry(&mut self, dir: &Fd, slot: usize, entry: &[u8]) -> Result<()> {
        let (lsn, at) = self.locate(dir, slot * DIR_ENTRY).ok_or_else(|| {
            Error::Damaged("a directory entry lies outside the directory's sectors".into())
        })?;
        let entry = entry.to_vec();
        self.patch(lsn, |b| b[at..at + entry.len()].copy_from_slice(&entry))
    }

    /// Add an entry to a directory: in the first unused slot (one that starts
    /// with a zero byte), else at the end, where the directory is given another
    /// segment if it has no room.
    fn add_entry(&mut self, dir: &mut Fd, name: &[u8], fd: u32) -> Result<()> {
        let data = self.dir_data(dir)?;
        let free = data
            .as_chunks::<DIR_ENTRY>()
            .0
            .iter()
            .position(|e| e[0] == 0);
        let mut entry = [0; DIR_ENTRY];
        entry[..NAME_LEN].copy_from_slice(&stored_name(name));
        entry[NAME_LEN..].copy_from_slice(&fd.to_be_bytes()[1..]);
        if let Some(slot) = free {
            return self.write_entry(dir, slot, &entry);
        }
        let slot = dir.size as usize / DIR_ENTRY;
        if (slot + 1) * DIR_ENTRY > dir.sectors() as usize * SECTOR {
            if dir.segments.len() >= MAX_SEGMENTS {
                return Err(Error::DirectoryFull);
            }
            let segment = self.allocate_directory_segment()?;
            dir.segments.push(segment);
        }
        self.write_entry(dir, slot, &entry)?;
        dir.size += DIR_ENTRY as u32;
        self.write_dir_fd(dir)
    }

    /// Whether a directory has anything in it but `..` and `.`.
    fn has_files(&self, dir: &Fd) -> Result<bool> {
        let data = self.dir_data(dir)?;
        Ok(data
            .as_chunks::<DIR_ENTRY>()
            .0
            .iter()
            .skip(2)
            .any(|e| e[0] != 0))
    }

    // -- Taking a file away -----------------------------------------------

    /// Remove a directory entry, and the file if that was its last name, as
    /// OS-9's `del` does: the entry's first byte is zeroed, which marks it unused (the rest of
    /// the name stays, and the descriptor's sector); a file with other names only has its link count counted down; one
    /// that this was the last link to has its size and segment list emptied (the
    /// first segment keeps its sector) and its sectors freed.
    fn unlink(&mut self, dir: &Fd, found: &Found) -> Result<()> {
        self.write_entry(dir, found.slot, &[0])?;
        let fd = self.fd(found.fd)?;
        match fd.links {
            // A count of 0 isn't one OS-9 counts down to; it frees nothing.
            0 => {}
            1 => {
                self.patch(found.fd, |b| {
                    b[9..13].fill(0);
                    b[19..21].fill(0);
                    b[21..16 + 5 * MAX_SEGMENTS].fill(0);
                })?;
                for seg in &fd.segments {
                    self.release(seg.lsn, seg.count);
                }
                self.release(found.fd, 1);
            }
            n => self.patch(found.fd, |b| b[8] = n - 1)?,
        }
        Ok(())
    }

    fn finish(self) -> Result<Plan> {
        let mut changed = self.changed;
        // The bitmap sectors that changed.
        let first = 1;
        for n in 0..self.fs.bitmap_sectors() {
            let (from, to) = (
                n as usize * SECTOR,
                ((n as usize + 1) * SECTOR).min(self.bitmap.len()),
            );
            if self.bitmap[from..to] != self.original[from..to] {
                let mut sector = match changed.get(&(first + n)) {
                    Some(b) => *b,
                    None => {
                        <[u8; SECTOR]>::try_from(&*self.fs.sector(first + n)?).expect("a sector")
                    }
                };
                sector[..to - from].copy_from_slice(&self.bitmap[from..to]);
                changed.insert(first + n, sector);
            }
        }
        Ok(Plan {
            sectors: changed.into_iter().collect(),
        })
    }
}

/// The directory a path's last name is in.
fn parent_of(fs: &Os9<'_>, ed: &Editor<'_>, dirs: &[u8], path: &[u8]) -> Result<Fd> {
    let shown = || String::from_utf8_lossy(path).into_owned();
    let found = fs.lookup(dirs)?;
    if !found.is_dir() {
        return Err(Error::NotADirectory(shown()));
    }
    ed.fd(found.lsn)
}

/// Plan writing a file. A file of that name already there is deleted first if
/// `overwrite`, else that is an error.
pub(crate) fn plan_write(
    fs: &Os9<'_>,
    path: &[u8],
    data: &[u8],
    new: &New,
    overwrite: bool,
) -> Result<Plan> {
    let (dirs, name) = split_path(path)?;
    check_name(&name)?;
    let mut ed = Editor::new(fs)?;
    let mut parent = parent_of(fs, &ed, &dirs, path)?;
    if let Some(old) = ed.find(&parent, &name)? {
        let shown = String::from_utf8_lossy(&old.name).into_owned();
        if !overwrite {
            return Err(Error::AlreadyExists(shown));
        }
        if ed.fd(old.fd)?.is_dir() {
            return Err(Error::IsDirectory(shown));
        }
        ed.unlink(&parent, &old)?;
    }
    let sectors = data.len().div_ceil(SECTOR) as u32;
    let clusters = sectors.div_ceil(ed.spc());
    let free = ed.free_clusters();
    if free < 1 + clusters {
        return Err(Error::DiskFull {
            needed: 1 + clusters,
            free,
        });
    }
    // As OS-9 does it: the descriptor first, its directory entry (which may
    // make the directory longer), then the data.
    let fd = ed.take_lowest().expect("a free cluster was counted") * ed.spc();
    ed.add_entry(&mut parent, &name, fd)?;
    let segments = ed.allocate(&name, clusters)?;
    let mut written = 0;
    for seg in &segments {
        for s in seg.lsn..seg.lsn + seg.count {
            if written >= data.len() {
                break;
            }
            let piece = &data[written..(written + SECTOR).min(data.len())];
            // The unused end of a last sector keeps what the sector held.
            let mut bytes = ed.sector(s)?;
            bytes[..piece.len()].copy_from_slice(piece);
            ed.put(s, bytes);
            written += piece.len();
        }
    }
    ed.write_new_fd(fd, new, false, data.len() as u32, &segments);
    ed.finish()
}

/// Plan making a directory: a descriptor and a segment of the segment
/// allocation size, holding `..` and `.`.
pub(crate) fn plan_make_dir(fs: &Os9<'_>, path: &[u8], new: &New) -> Result<Plan> {
    let (dirs, name) = split_path(path)?;
    check_name(&name)?;
    let mut ed = Editor::new(fs)?;
    let mut parent = parent_of(fs, &ed, &dirs, path)?;
    if let Some(old) = ed.find(&parent, &name)? {
        return Err(Error::AlreadyExists(
            String::from_utf8_lossy(&old.name).into_owned(),
        ));
    }
    let free = ed.free_clusters();
    if free < 2 {
        return Err(Error::DiskFull { needed: 2, free });
    }
    let fd = ed.take_lowest().expect("a free cluster was counted") * ed.spc();
    let segment = ed.allocate_directory_segment()?;
    ed.add_entry(&mut parent, &name, fd)?;
    let mut first = [0; SECTOR];
    for (slot, (entry_name, target)) in [(&b".."[..], parent.lsn), (&b"."[..], fd)]
        .into_iter()
        .enumerate()
    {
        let at = slot * DIR_ENTRY;
        first[at..at + NAME_LEN].copy_from_slice(&stored_name(entry_name));
        first[at + NAME_LEN..at + DIR_ENTRY].copy_from_slice(&target.to_be_bytes()[1..]);
    }
    ed.put(segment.lsn, first);
    ed.write_new_fd(fd, new, true, 2 * DIR_ENTRY as u32, &[segment]);
    ed.finish()
}

/// Plan deleting a file, or an empty directory.
pub(crate) fn plan_delete(fs: &Os9<'_>, path: &[u8]) -> Result<Plan> {
    let (dirs, name) = split_path(path)?;
    let mut ed = Editor::new(fs)?;
    let parent = parent_of(fs, &ed, &dirs, path)?;
    let found = ed
        .find(&parent, &name)?
        .ok_or_else(|| Error::NotFound(String::from_utf8_lossy(path).into_owned()))?;
    if found.name == b"." || found.name == b".." {
        return Err(Error::BadName("`.` and `..` can't be deleted".into()));
    }
    let fd = ed.fd(found.fd)?;
    if fd.is_dir() && ed.has_files(&fd)? {
        return Err(Error::DirectoryNotEmpty(
            String::from_utf8_lossy(&found.name).into_owned(),
        ));
    }
    ed.unlink(&parent, &found)?;
    ed.finish()
}

/// Plan giving a file or directory a new name in the same directory.
pub(crate) fn plan_rename(fs: &Os9<'_>, path: &[u8], new_name: &[u8]) -> Result<Plan> {
    let (dirs, name) = split_path(path)?;
    check_name(new_name)?;
    let mut ed = Editor::new(fs)?;
    let parent = parent_of(fs, &ed, &dirs, path)?;
    let found = ed
        .find(&parent, &name)?
        .ok_or_else(|| Error::NotFound(String::from_utf8_lossy(path).into_owned()))?;
    if let Some(other) = ed.find(&parent, new_name)?
        && other.slot != found.slot
    {
        return Err(Error::AlreadyExists(
            String::from_utf8_lossy(&other.name).into_owned(),
        ));
    }
    // As the real `rename` does: only the new name's own bytes are written,
    // so the end of a longer old name stays behind, unseen, after the new
    // name's last character.
    ed.write_entry(
        &parent,
        found.slot,
        &stored_name(new_name)[..new_name.len()],
    )?;
    ed.finish()
}

/// Plan setting a file's or directory's attributes (a directory stays one).
pub(crate) fn plan_set_attributes(fs: &Os9<'_>, path: &[u8], attributes: u8) -> Result<Plan> {
    let mut ed = Editor::new(fs)?;
    let fd = fs.lookup(path)?;
    ed.patch(fd.lsn, |b| {
        b[0] = (attributes & !ATTR_DIRECTORY) | (b[0] & ATTR_DIRECTORY)
    })?;
    ed.finish()
}

/// Whether a write of `len` bytes would fit, as a trial of [`plan_write`].
pub(crate) fn fits(fs: &Os9<'_>, path: &[u8], len: usize, overwrite: bool) -> Result<bool> {
    let new = New {
        attributes: 0,
        owner: 0,
        modified: [0; 5],
        created: [0; 3],
    };
    match plan_write(fs, path, &vec![0; len], &new, overwrite) {
        Ok(_) => Ok(true),
        Err(Error::DiskFull { .. } | Error::DirectoryFull | Error::TooFragmented(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os9::tests::{Node, build};
    use crate::{Attributes, FileSystem, Volume, WriteOptions};

    fn vol() -> Volume {
        Volume::open(build(vec![
            ("A", Node::File(vec![1; 300], 0x0B, 1)),
            (
                "DIR",
                Node::Dir(vec![("B", Node::File(vec![2; 10], 0x0B, 1))]),
            ),
        ]))
        .unwrap()
    }

    fn clean(v: &Volume) {
        assert_eq!(v.validate_strict().unwrap(), vec![], "disk not clean");
    }

    #[test]
    fn names_are_checked() {
        for ok in ["A", "file.txt", "a_b.c9", &"x".repeat(29)] {
            check_name(ok.as_bytes()).unwrap();
        }
        for bad in ["", "1a", "a b", "a-b", "a/b", &"x".repeat(30), ".x"] {
            assert!(
                matches!(check_name(bad.as_bytes()), Err(Error::BadName(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn write_read_and_validate() {
        let mut v = vol();
        assert_eq!(v.file_system(), FileSystem::Os9);
        let before = v.free_sectors().unwrap();
        let data: Vec<u8> = (0..1000u32).map(|n| n as u8).collect();
        v.write("NEW", &data, &WriteOptions::new()).unwrap();
        v.write("DIR/DEEP", b"hello", &WriteOptions::new()).unwrap();
        assert_eq!(v.read("new").unwrap(), data);
        assert_eq!(v.read("DIR/DEEP").unwrap(), b"hello");
        // two descriptors, 4 + 1 data sectors
        assert_eq!(v.free_sectors().unwrap(), before - 2 - 5);
        clean(&v);
    }

    #[test]
    fn write_refuses_what_is_there() {
        let mut v = vol();
        let o = WriteOptions::new();
        assert!(matches!(
            v.write("A", b"x", &o),
            Err(Error::AlreadyExists(_))
        ));
        assert!(matches!(
            v.write("DIR", b"x", &o),
            Err(Error::AlreadyExists(_))
        ));
        assert!(matches!(
            v.write("NOPE/X", b"x", &o),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            v.write("A/X", b"x", &o),
            Err(Error::NotADirectory(_))
        ));
        v.set_overwrite(true);
        assert!(matches!(
            v.write("DIR", b"x", &o),
            Err(Error::IsDirectory(_))
        ));
        let before = v.free_sectors().unwrap();
        v.write("A", b"short", &o).unwrap();
        assert_eq!(v.read("A").unwrap(), b"short");
        assert_eq!(v.free_sectors().unwrap(), before + 1); // 2 sectors became 1
        clean(&v);
    }

    #[test]
    fn delete_frees_space_and_keeps_the_descriptor_sector_clean() {
        let mut v = vol();
        let before = v.free_sectors().unwrap();
        v.delete("A").unwrap();
        assert!(!v.exists("A"));
        assert_eq!(v.free_sectors().unwrap(), before + 3); // descriptor + 2
        clean(&v);
        assert!(matches!(v.delete("A"), Err(Error::NotFound(_))));
        assert!(matches!(v.delete("DIR"), Err(Error::DirectoryNotEmpty(_))));
        v.delete("DIR/B").unwrap();
        v.delete("DIR").unwrap();
        assert!(v.delete("DIR/..").is_err());
        clean(&v);
    }

    #[test]
    fn deleted_entry_slot_is_reused() {
        let mut v = vol();
        v.delete("A").unwrap();
        let size = v.entry("").map(|e| e.size).ok();
        v.write("Z", b"z", &WriteOptions::new()).unwrap();
        assert_eq!(v.entry("").map(|e| e.size).ok(), size);
        clean(&v);
    }

    #[test]
    fn make_dir_and_fill_it_past_a_segment() {
        let mut v = vol();
        v.make_dir("SUB", &WriteOptions::new()).unwrap();
        assert!(v.entry("SUB").unwrap().is_dir());
        // 8 sectors of 8 entries, minus `..` and `.`: more than fits
        for n in 0..70 {
            v.write(format!("SUB/F{n}"), b"x", &WriteOptions::new())
                .unwrap();
        }
        assert_eq!(v.list("SUB").unwrap().len(), 70);
        clean(&v);
        assert!(matches!(
            v.make_dir("SUB", &WriteOptions::new()),
            Err(Error::AlreadyExists(_))
        ));
    }

    #[test]
    fn rename_and_attributes() {
        let mut v = vol();
        v.rename("A", "Renamed").unwrap();
        assert!(v.exists("renamed") && !v.exists("A"));
        assert!(matches!(
            v.rename("Renamed", "DIR"),
            Err(Error::AlreadyExists(_))
        ));
        v.set_attributes("Renamed", Attributes::from_byte(0x3F))
            .unwrap();
        assert_eq!(
            v.entry("Renamed").unwrap().attributes.unwrap().to_byte(),
            0x3F
        );
        v.set_attributes("DIR", Attributes::from_byte(0x00))
            .unwrap();
        assert!(v.entry("DIR").unwrap().is_dir());
        clean(&v);
    }

    #[test]
    fn disk_full_changes_nothing() {
        let mut v = vol();
        let before = v.image().clone();
        let big = vec![0; 700 * 256];
        assert!(matches!(
            v.write("BIG", &big, &WriteOptions::new()),
            Err(Error::DiskFull { .. })
        ));
        assert!(!v.fits("BIG", big.len()).unwrap());
        assert!(v.fits("SMALL", 10).unwrap());
        assert_eq!(v.image(), &before);
    }

    #[test]
    fn fragmented_disks_still_write() {
        let mut v = vol();
        // Leave single-sector holes: write many files, delete every other one.
        for n in 0..100 {
            v.write(format!("F{n}"), &[n as u8; 256], &WriteOptions::new())
                .unwrap();
        }
        for n in (0..100).step_by(2) {
            v.delete(format!("F{n}")).unwrap();
        }
        let data = vec![7; 20 * 256];
        v.write("WIDE", &data, &WriteOptions::new()).unwrap();
        assert_eq!(v.read("WIDE").unwrap(), data);
        clean(&v);
    }

    #[test]
    fn dates_and_owner_are_recorded() {
        let mut v = vol();
        let when = crate::Timestamp::new(1999, 12, 31, 23, 59, 0).unwrap();
        v.write("D", b"x", &WriteOptions::new().when(when).owner(5))
            .unwrap();
        let e = v.entry("D").unwrap();
        assert_eq!(e.owner, Some(5));
        assert_eq!(
            e.modified
                .map(|t| (t.year, t.month, t.day, t.hour, t.minute)),
            Some((1999, 12, 31, 23, 59))
        );
        clean(&v);
    }
}
