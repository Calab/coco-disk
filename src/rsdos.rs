//! RS-DOS (Disk BASIC): the file system of the Color Computer's disk
//! controller ROM. The layout is described in [`crate::formats`].
//!
//! A disk is read through its first side only, as sectors of track,
//! sector number (1 to 18): a double-sided image's second side isn't part
//! of the file system.

use std::borrow::Cow;

use crate::error::{Error, Result};
use crate::image::DiskImage;
use crate::names;

/// The directory track, with the FAT and directory on it.
pub(crate) const DIR_TRACK: u32 = 17;
pub(crate) const FAT_SECTOR: u32 = 2;
pub(crate) const FIRST_DIR_SECTOR: u32 = 3;
pub(crate) const DIR_SECTORS: u32 = 9;
const ENTRY_LEN: usize = 32;
const ENTRIES_PER_SECTOR: usize = 256 / ENTRY_LEN;
/// Entries the directory holds.
pub(crate) const MAX_ENTRIES: usize = DIR_SECTORS as usize * ENTRIES_PER_SECTOR;
/// Sectors a granule holds.
pub(crate) const GRANULE_SECTORS: usize = 9;
/// Bytes a granule holds.
pub(crate) const GRANULE_BYTES: usize = GRANULE_SECTORS * 256;
/// Sectors on a track.
pub(crate) const TRACK_SECTORS: u32 = 18;
/// A FAT byte at or above this ends a file's chain.
const FAT_LAST: u8 = 0xC0;
/// The highest FAT byte that ends a chain: `$C0` plus up to 9 sectors.
const FAT_LAST_MAX: u8 = 0xC9;
/// A free granule.
pub(crate) const FAT_FREE: u8 = 0xFF;
/// Most granules a disk is taken to have (what Disk BASIC's FAT holds).
const MAX_GRANULES: u32 = 156;
/// A killed or unused directory entry starts with this...
const ENTRY_KILLED: u8 = 0x00;
/// ...and the end of the directory with this.
const ENTRY_END: u8 = 0xFF;

/// A directory entry, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Which of the 72 slots it is in.
    pub index: usize,
    pub name: [u8; 8],
    pub ext: [u8; 3],
    pub file_type: u8,
    pub ascii: u8,
    pub first_granule: u8,
    /// Bytes used in the file's last sector.
    pub last_bytes: u16,
    /// The entry's 16 spare bytes aren't all zero.
    pub spare_used: bool,
}

impl Entry {
    fn parse(index: usize, bytes: &[u8]) -> Self {
        Self {
            index,
            name: bytes[0..8].try_into().unwrap(),
            ext: bytes[8..11].try_into().unwrap(),
            file_type: bytes[11],
            ascii: bytes[12],
            first_granule: bytes[13],
            last_bytes: u16::from_be_bytes([bytes[14], bytes[15]]),
            spare_used: bytes[16..32].iter().any(|&b| b != 0),
        }
    }

    /// `NAME.EXT`.
    pub fn file_name(&self) -> Vec<u8> {
        names::join(&self.name, &self.ext)
    }
}

/// Why a file's granules can't be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fault {
    /// A granule number the disk doesn't have.
    OffDisk(u8),
    /// The chain goes round in a loop.
    Loop,
    /// The chain reaches a granule the FAT says is free.
    Free(u8),
    /// A FAT byte that is no granule number and no end of chain (granule,
    /// byte).
    BadFat(u8, u8),
    /// More than 9 sectors in the last granule.
    LastSectors(usize),
    /// A last sector holding more than 256 bytes, or bytes in no sector.
    LastBytes(u16),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::OffDisk(g) => write!(f, "granule {g} is off the disk"),
            Fault::Loop => write!(f, "the granules loop"),
            Fault::Free(g) => write!(f, "granule {g} is marked free"),
            Fault::BadFat(g, b) => {
                write!(f, "granule {g} has FAT byte ${b:02X}, which is not valid")
            }
            Fault::LastSectors(n) => write!(f, "{n} sectors in a last granule"),
            Fault::LastBytes(n) => write!(f, "{n} bytes in the last sector"),
        }
    }
}

/// The granules of one file, from the FAT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chain {
    /// In order, from the first.
    pub granules: Vec<u8>,
    /// Sectors used in the last granule (0 to 9).
    pub last_sectors: usize,
    /// Why the chain can't be trusted, if it can't: it ends off the disk,
    /// loops, or runs into a free granule. `granules` is what could be
    /// followed.
    pub fault: Option<Fault>,
}

/// Where a file's data lies and how long it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Extent {
    pub chain: Chain,
    /// Sectors the file takes up.
    pub sectors: usize,
    /// The file's length in bytes.
    pub size: usize,
}

/// A read-only view of the RS-DOS file system on a disk image.
pub(crate) struct RsDos<'a> {
    image: &'a DiskImage,
    /// The side of the image the file system is on (a double-sided disk can
    /// have one on each, each as if it were a disk of its own).
    side: u32,
    /// Granules on the disk: 68 for the usual 35 tracks.
    granules: u32,
    fat: [u8; 256],
}

impl<'a> RsDos<'a> {
    /// Open the file system, for a disk of this many granules (see
    /// [`detect`]). Nothing is checked beyond the FAT being there.
    pub fn open(image: &'a DiskImage, side: u32, granules: u32) -> Result<Self> {
        let sector = track_sector(image, side, DIR_TRACK, FAT_SECTOR)
            .map_err(|_| Error::UnknownFileSystem("no FAT sector on track 17".into()))?;
        let mut fat = [0; 256];
        fat.copy_from_slice(&sector);
        Ok(Self {
            image,
            side,
            granules,
            fat,
        })
    }

    /// The FAT sector.
    pub fn fat(&self) -> &[u8; 256] {
        &self.fat
    }

    /// The granules the FAT table has: the count found when the disk was
    /// opened, less any zeros at the end of a table longer than the 68 of a
    /// standard disk. (Disk BASIC writes the FAT back as the 68 granules of
    /// a 35-track disk followed by zeros, whatever the disk, so on a longer
    /// disk those zeros are padding, not granules in use.)
    pub fn table_granules(&self) -> u32 {
        let mut g = self.granules;
        while g > 68 && self.fat[g as usize - 1] == 0 {
            g -= 1;
        }
        g
    }

    /// Granules not in use by any file, that can be used (see
    /// [`usable_granules`]).
    pub fn free_granules(&self, usable: &Usable) -> u32 {
        (0..self.granules as usize)
            .filter(|&g| self.fat[g] == FAT_FREE && usable[g])
            .count() as u32
    }

    /// Whatever the directory holds past its end marker (the first entry
    /// starting `$FF`), which Disk BASIC never reads: how many 32-byte slots
    /// aren't all `$FF`, and how many of those look like files (a printable
    /// name, a valid ASCII flag, and granules that end properly).
    pub fn after_end(&self) -> Result<(u32, u32)> {
        let (mut used, mut files) = (0, 0);
        let mut ended = false;
        for s in 0..DIR_SECTORS {
            let sector = track_sector(self.image, self.side, DIR_TRACK, FIRST_DIR_SECTOR + s)?;
            for bytes in sector.as_chunks::<ENTRY_LEN>().0 {
                if !ended {
                    ended = bytes[0] == ENTRY_END;
                } else if bytes.iter().any(|&b| b != 0xFF) {
                    used += 1;
                    if entry_is_plausible(bytes)
                        && chain_is_valid(&self.fat, self.granules, bytes[13])
                    {
                        files += 1;
                    }
                }
            }
        }
        Ok((used, files))
    }

    /// Whether the FAT sector has bytes past the table that are neither
    /// `$00` nor `$FF`.
    pub fn fat_beyond_table_used(&self) -> bool {
        self.fat[self.granules as usize..]
            .iter()
            .any(|&b| b != 0x00 && b != 0xFF)
    }

    /// The files in the directory, in order. The directory ends at the
    /// first entry starting `$FF`; killed ones (starting 0) are skipped.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        for s in 0..DIR_SECTORS {
            let sector = track_sector(self.image, self.side, DIR_TRACK, FIRST_DIR_SECTOR + s)?;
            for (i, bytes) in sector.as_chunks::<ENTRY_LEN>().0.iter().enumerate() {
                match bytes[0] {
                    ENTRY_END => return Ok(out),
                    ENTRY_KILLED => {}
                    _ => out.push(Entry::parse(s as usize * ENTRIES_PER_SECTOR + i, bytes)),
                }
            }
        }
        Ok(out)
    }

    /// The entry named `NAME.EXT`.
    pub fn find(&self, path: &[u8]) -> Result<Entry> {
        let (name, ext) = names::split(path)?;
        self.entries()?
            .into_iter()
            .find(|e| e.name == name && e.ext == ext)
            .ok_or_else(|| Error::NotFound(String::from_utf8_lossy(path).into_owned()))
    }

    /// Follow a file's granules through the FAT.
    pub fn chain(&self, first: u8) -> Chain {
        let mut granules = Vec::new();
        let mut granule = first;
        let fault = loop {
            if u32::from(granule) >= self.granules {
                break Some(Fault::OffDisk(granule));
            }
            if granules.len() >= self.granules as usize {
                break Some(Fault::Loop);
            }
            granules.push(granule);
            let next = self.fat[usize::from(granule)];
            if next < FAT_LAST {
                granule = next;
            } else if next <= FAT_LAST_MAX {
                return Chain {
                    granules,
                    last_sectors: usize::from(next & 0x3F),
                    fault: None,
                };
            } else if next == FAT_FREE {
                break Some(Fault::Free(granule));
            } else {
                break Some(Fault::BadFat(granule, next));
            }
        };
        Chain {
            granules,
            last_sectors: 0,
            fault,
        }
    }

    /// Where an entry's file lies and its length. Disk BASIC counts the
    /// sectors of the last granule from the FAT and the bytes of the last
    /// sector from the directory.
    pub fn extent(&self, entry: &Entry) -> Extent {
        let mut chain = self.chain(entry.first_granule);
        let full = chain.granules.len().saturating_sub(1);
        let n = chain.last_sectors;
        if chain.fault.is_none() {
            if n > GRANULE_SECTORS {
                chain.fault = Some(Fault::LastSectors(n));
            } else if entry.last_bytes > 256 || (n == 0 && entry.last_bytes != 0) {
                chain.fault = Some(Fault::LastBytes(entry.last_bytes));
            }
        }
        let sectors = full * GRANULE_SECTORS + n;
        let size = if chain.fault.is_some() && chain.granules.is_empty() {
            0
        } else {
            full * GRANULE_BYTES
                + n.saturating_sub(1) * 256
                + usize::from(entry.last_bytes.min(256))
        };
        // A size past the sectors there are (a damaged chain) can only be
        // what's there.
        Extent {
            size: size.min(sectors * 256),
            sectors,
            chain,
        }
    }

    /// A file's contents.
    pub fn read(&self, entry: &Entry) -> Result<Vec<u8>> {
        let extent = self.extent(entry);
        if let Some(fault) = &extent.chain.fault {
            return Err(Error::Damaged(format!(
                "{}: {fault}",
                names::to_text(&entry.file_name())
            )));
        }
        let mut out = Vec::with_capacity(extent.sectors * 256);
        let last = extent.chain.granules.len().saturating_sub(1);
        for (i, &g) in extent.chain.granules.iter().enumerate() {
            let sectors = if i == last {
                extent.chain.last_sectors
            } else {
                GRANULE_SECTORS
            };
            let (track, first) = granule_position(g);
            for s in 0..sectors as u32 {
                out.extend_from_slice(&track_sector(self.image, self.side, track, first + s)?);
            }
        }
        out.truncate(extent.size);
        Ok(out)
    }
}

/// Where granule `g` starts: its track, and the number of its first
/// sector. Each track holds two granules, and the directory track (17)
/// holds none.
pub(crate) fn granule_position(g: u8) -> (u32, u32) {
    let g = u32::from(g);
    let track = g / 2 + u32::from(g >= 2 * DIR_TRACK);
    (track, (g % 2) * GRANULE_SECTORS as u32 + 1)
}

/// A sector of the disk's first side. RS-DOS sectors are 256 bytes; a
/// protected disk can have sectors of other sizes, which aren't part of the
/// file system.
fn track_sector(image: &DiskImage, side: u32, track: u32, sector: u32) -> Result<Cow<'_, [u8]>> {
    let bytes = image.read_sector(track, side, sector)?;
    if bytes.len() == 256 {
        Ok(bytes)
    } else {
        Err(Error::SectorNotFound {
            cylinder: track,
            side: 0,
            sector,
        })
    }
}

/// Whether the disk holds RS-DOS, and if so, how many granules it has.
///
/// Nothing marks an RS-DOS disk, so this looks for a FAT and a directory
/// on track 17 with nothing wrong in them, the way the Toolshed tools do.
/// Disk BASIC formats 35 tracks (68 granules) whatever the drive, so the
/// FAT is checked as a disk of every track the image has, of 128 granules
/// (ADOS on 80 tracks), of 40 tracks, and of 35.
pub(crate) fn detect(image: &DiskImage, side: u32) -> Option<u32> {
    if image.cylinders() <= DIR_TRACK || image.sectors_per_track() != TRACK_SECTORS {
        return None;
    }
    let fat = sector_array(image, side, DIR_TRACK, FAT_SECTOR).ok()?;
    let every = ((image.cylinders() - 1) * 2).min(MAX_GRANULES);
    // (128: what ADOS keeps on an 80-track disk, with zeros in the rest of the FAT.)
    [every, 128, 78, 68]
        .into_iter()
        .filter(|&g| g <= every)
        .find(|&g| track17_is_rsdos(image, side, &fat, g))
}

/// Whether track 17 holds a FAT and directory for a disk of `granules`.
fn track17_is_rsdos(image: &DiskImage, side: u32, fat: &[u8; 256], granules: u32) -> bool {
    let table = &fat[..granules as usize];
    // FAT bytes that are no granule, end of chain or free mark. A few are
    // damage (for `validate` to report); many mean this isn't a FAT.
    let bad_fat = table
        .iter()
        .filter(|&&b| {
            !(u32::from(b) < granules || (FAT_LAST..=FAT_LAST_MAX).contains(&b) || b == FAT_FREE)
        })
        .count();
    if bad_fat > table.len() / 16 {
        return false;
    }
    let all_ff = fat.iter().all(|&b| b == FAT_FREE);
    let free_only = table.iter().all(|&b| b == FAT_FREE);
    // A disk formatted with the first 34 granules marked used and the rest
    // free ("skitzo" in Toolshed) is still an empty disk.
    let skitzo = table
        .iter()
        .enumerate()
        .all(|(i, &b)| b == if i < 34 { 0x00 } else { FAT_FREE });
    let mut live = 0;
    let mut broken = 0;
    let mut killed = false;
    'sectors: for s in 0..DIR_SECTORS {
        let Ok(sector) = track_sector(image, side, DIR_TRACK, FIRST_DIR_SECTOR + s) else {
            continue;
        };
        for bytes in sector.as_chunks::<ENTRY_LEN>().0 {
            match bytes[0] {
                ENTRY_END => break 'sectors,
                ENTRY_KILLED => killed = true,
                _ => {
                    if !entry_is_plausible(bytes) {
                        return false;
                    }
                    live += 1;
                    broken += usize::from(!chain_is_valid(table, granules, bytes[13]));
                }
            }
        }
    }
    if live > 0 {
        // Real disks have a few files whose granules are wrong (copy
        // protection, or damage). That's for `validate` to report, so a
        // disk is only refused when most of its files are wrong: at least
        // one must be sound, and no more than a quarter (but always one)
        // broken.
        return live > broken && broken <= (live / 4).max(1);
    }
    if bad_fat > 0 {
        return false;
    }
    // With no files, nothing can have put anything in the FAT (KILL frees
    // a file's granules), so it must show every granule free (or the
    // "skitzo" pattern).
    if !(free_only || skitzo) {
        return false;
    }
    // A FAT sector of nothing but $FF with no sign of a file ever having
    // been here is what Disk BASIC's DSKINI writes, but is also an unused
    // track on some other disk. It's a freshly formatted disk only if the
    // whole disk is $FF.
    killed || !all_ff || is_blank(image, side)
}

/// Every byte of the image is `$FF`, as after DSKINI.
fn is_blank(image: &DiskImage, side: u32) -> bool {
    (0..image.cylinders()).all(|c| {
        (image.first_sector()..image.first_sector() + image.sectors_per_track()).all(|s| {
            image
                .read_sector(c, side, s)
                .is_ok_and(|sector| sector.iter().all(|&b| b == 0xFF))
        })
    })
}

/// An entry's name is printable and its ASCII flag is a known one. The
/// file type isn't checked: Disk BASIC doesn't care, and programs use
/// types beyond 0 to 3.
fn entry_is_plausible(bytes: &[u8]) -> bool {
    bytes[..11].iter().all(|b| (0x20..=0x7E).contains(b)) && matches!(bytes[12], 0x00 | 0xFF)
}

/// A chain of granules from `first` ends, in a value that says how much of
/// its last granule is used.
fn chain_is_valid(fat: &[u8], granules: u32, first: u8) -> bool {
    let mut g = u32::from(first);
    for _ in 0..=granules {
        if g >= granules {
            return false;
        }
        let next = fat[g as usize];
        if next >= FAT_LAST {
            return next <= FAT_LAST_MAX;
        }
        g = u32::from(next);
    }
    false
}

// -- Changing a disk ------------------------------------------------------

/// The pair of tracks a new file's search for free granules starts at: the
/// one next to the directory track (granules 32 and 33).
const NEW_FILE_PAIR: u32 = 16;
/// Granules a disk can have for Disk BASIC to write to it (80 tracks'
/// worth are read only, for now).
pub(crate) const MAX_WRITABLE_GRANULES: u32 = 156;

/// A sector of the disk's first side as an array (RS-DOS sectors are 256
/// bytes).
fn sector_array(image: &DiskImage, side: u32, track: u32, sector: u32) -> Result<[u8; 256]> {
    let bytes = track_sector(image, side, track, sector)?;
    Ok(<[u8; 256]>::try_from(&*bytes).expect("a 256-byte sector"))
}

/// Which granules can be used, by granule number: those whose sectors are
/// all in the image. An image file can end part way through a disk, and a
/// protected disk's DMK image can lack sectors anywhere; a granule that
/// isn't all there can't be written, so it isn't free space.
pub(crate) type Usable = [bool; 256];

pub(crate) fn usable_granules(image: &DiskImage, side: u32, granules: u32) -> Usable {
    let mut usable = [false; 256];
    for g in 0..granules.min(256) {
        let (track, first) = granule_position(g as u8);
        usable[g as usize] = (0..GRANULE_SECTORS as u32)
            .all(|s| track_sector(image, side, track, first + s).is_ok());
    }
    usable
}

/// The free granule Disk BASIC would take, searching from the pair of
/// tracks `pair` (granule *g* is in pair *g* / 2): that pair first (lower
/// granule first), then the pair above, the pair below, two above, two
/// below, and so on out to the ends of the disk. Found by running the real
/// ROM on many free maps; see `formats`.
pub(crate) fn find_free(fat: &[u8; 256], granules: u32, pair: u32, usable: &Usable) -> Option<u8> {
    let pairs = granules / 2;
    let probe = |t: u32| -> Option<u8> {
        if t >= pairs {
            return None;
        }
        [2 * t, 2 * t + 1]
            .into_iter()
            .find(|&g| fat[g as usize] == FAT_FREE && usable[g as usize])
            .map(|g| g as u8)
    };
    if let Some(g) = probe(pair) {
        return Some(g);
    }
    for n in 1..=pairs.max(pair) {
        if let Some(g) = probe(pair + n) {
            return Some(g);
        }
        if let Some(g) = pair.checked_sub(n).and_then(probe) {
            return Some(g);
        }
    }
    None
}

/// Sector writes decided on but not yet made. Planning does all the work
/// that can fail; applying it can't, so a change is all or nothing.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    side: u32,
    sectors: Vec<(u32, u32, [u8; 256])>,
}

impl Plan {
    /// A plan for the file system on this side of the image.
    fn new(side: u32) -> Self {
        Self {
            side,
            sectors: Vec::new(),
        }
    }

    fn put(&mut self, track: u32, sector: u32, bytes: [u8; 256]) {
        match self
            .sectors
            .iter_mut()
            .find(|(t, s, _)| (*t, *s) == (track, sector))
        {
            Some(slot) => slot.2 = bytes,
            None => self.sectors.push((track, sector, bytes)),
        }
    }

    /// Make the changes.
    pub fn apply(self, image: &mut DiskImage) -> Result<()> {
        for (track, sector, bytes) in self.sectors {
            image.write_sector(track, self.side, sector, &bytes)?;
        }
        Ok(())
    }
}

/// A file to write.
pub(crate) struct NewFile<'a> {
    pub name: [u8; 8],
    pub ext: [u8; 3],
    pub file_type: u8,
    pub ascii: u8,
    pub data: &'a [u8],
}

/// Format a disk the way DSKINI does: every byte `$FF`. The FAT then shows
/// every granule free and the directory is empty.
pub(crate) fn format(image: &mut DiskImage) {
    image.fill(0xFF);
}

impl RsDos<'_> {
    /// The nine directory sectors.
    fn dir_sectors(&self) -> Result<Vec<[u8; 256]>> {
        (0..DIR_SECTORS)
            .map(|s| sector_array(self.image, self.side, DIR_TRACK, FIRST_DIR_SECTOR + s))
            .collect()
    }

    /// The first entry with exactly this name and extension.
    fn find_padded(&self, name: &[u8; 8], ext: &[u8; 3]) -> Result<Option<Entry>> {
        Ok(self
            .entries()?
            .into_iter()
            .find(|e| &e.name == name && &e.ext == ext))
    }

    /// Granules in the chains of every file but `skip`'s, as far as they
    /// can be followed: what must not be freed when `skip` goes.
    fn used_by_others(&self, skip: usize) -> Result<Vec<bool>> {
        let mut used = vec![false; 256];
        for e in self.entries()?.iter().filter(|e| e.index != skip) {
            for g in self.chain(e.first_granule).granules {
                used[usize::from(g)] = true;
            }
        }
        Ok(used)
    }

    /// Free a file's granules in `fat`, but not any another file uses
    /// (which only a damaged disk has).
    fn release(&self, old: &Entry, fat: &mut [u8; 256]) -> Result<()> {
        let others = self.used_by_others(old.index)?;
        for g in self.chain(old.first_granule).granules {
            if !others[usize::from(g)] {
                fat[usize::from(g)] = FAT_FREE;
            }
        }
        Ok(())
    }
}

fn entry_bytes(file: &NewFile<'_>, first: u8) -> [u8; ENTRY_LEN] {
    let mut e = [0; ENTRY_LEN];
    e[0..8].copy_from_slice(&file.name);
    e[8..11].copy_from_slice(&file.ext);
    e[11] = file.file_type;
    e[12] = file.ascii;
    e[13] = first;
    e[14..16].copy_from_slice(&((file.data.len() % 256) as u16).to_be_bytes());
    e
}

fn set_entry(dir: &mut [[u8; 256]], index: usize, bytes: &[u8]) {
    let at = (index % ENTRIES_PER_SECTOR) * ENTRY_LEN;
    dir[index / ENTRIES_PER_SECTOR][at..at + bytes.len()].copy_from_slice(bytes);
}

fn put_dir(plan: &mut Plan, dir: &[[u8; 256]]) {
    for (s, bytes) in dir.iter().enumerate() {
        plan.put(DIR_TRACK, FIRST_DIR_SECTOR + s as u32, *bytes);
    }
}

/// Plan writing a file, as Disk BASIC would save it. The FAT has `granules`
/// entries; only the `usable` ones (those whose sectors are in the image)
/// can be given to the file. A file that's there
/// already is replaced if `overwrite`, as OPEN and SAVE do: it keeps its
/// directory slot, its old granules are freed, and new ones are chosen;
/// otherwise that's an error.
///
/// The file takes `size / 256 + 1` sectors: the last always holds fewer
/// than 256 bytes of it, even none, as the ROM leaves it. Granules are
/// chosen by [`find_free`]; the directory entry of a new file goes in the first
/// killed or unused slot. The unused rest of the last sector keeps what it held.
pub(crate) fn plan_write(
    image: &DiskImage,
    side: u32,
    granules: u32,
    usable: &Usable,
    file: &NewFile<'_>,
    overwrite: bool,
) -> Result<Plan> {
    let fs = RsDos::open(image, side, granules)?;
    let mut fat = fs.fat;
    let mut dir = fs.dir_sectors()?;
    let shown = names::to_text(&names::join(&file.name, &file.ext));
    // A file of that name already: it's replaced in its own directory slot,
    // with its old granules freed first (as OPEN and SAVE do).
    let mut slot = None;
    if let Some(old) = fs.find_padded(&file.name, &file.ext)? {
        if !overwrite {
            return Err(Error::AlreadyExists(shown));
        }
        if let Some(fault) = fs.chain(old.first_granule).fault {
            return Err(Error::Damaged(format!("{shown}: {fault}")));
        }
        fs.release(&old, &mut fat)?;
        slot = Some(old.index);
    }
    let slot = match slot {
        Some(slot) => slot,
        None => (0..MAX_ENTRIES)
            .find(|&i| {
                matches!(
                    dir[i / ENTRIES_PER_SECTOR][(i % ENTRIES_PER_SECTOR) * ENTRY_LEN],
                    ENTRY_KILLED | ENTRY_END
                )
            })
            .ok_or(Error::DirectoryFull)?,
    };

    let total_sectors = file.data.len() / 256 + 1;
    let needed = total_sectors.div_ceil(GRANULE_SECTORS);
    let last_sectors = total_sectors - (needed - 1) * GRANULE_SECTORS;
    let free = (0..granules as usize)
        .filter(|&g| fat[g] == FAT_FREE && usable[g])
        .count();
    if needed > free {
        return Err(Error::DiskFull {
            needed: needed as u32,
            free: free as u32,
        });
    }
    let mut chain = Vec::with_capacity(needed);
    let mut pair = NEW_FILE_PAIR;
    for _ in 0..needed {
        let g = find_free(&fat, granules, pair, usable).expect("a free granule was counted");
        fat[usize::from(g)] = FAT_LAST; // taken, for the next search
        chain.push(g);
        pair = u32::from(g) / 2;
    }
    for (i, &g) in chain.iter().enumerate() {
        fat[usize::from(g)] = match chain.get(i + 1) {
            Some(&next) => next,
            None => FAT_LAST + last_sectors as u8,
        };
    }

    let mut plan = Plan::new(side);
    for (n, piece) in file.data.chunks(256).enumerate() {
        let (track, first) = granule_position(chain[n / GRANULE_SECTORS]);
        let sector = first + (n % GRANULE_SECTORS) as u32;
        // Only what the file fills is written; the rest of a partly used
        // sector is what the sector held.
        let mut bytes = sector_array(image, side, track, sector)?;
        bytes[..piece.len()].copy_from_slice(piece);
        plan.put(track, sector, bytes);
    }
    // The sectors of the file that hold no data must be there to be read.
    for n in file.data.len().div_ceil(256)..total_sectors {
        let (track, first) = granule_position(chain[n / GRANULE_SECTORS]);
        track_sector(image, side, track, first + (n % GRANULE_SECTORS) as u32)?;
    }
    set_entry(&mut dir, slot, &entry_bytes(file, chain[0]));
    put_dir(&mut plan, &dir);
    plan.put(DIR_TRACK, FAT_SECTOR, fat_to_write(fat, granules));
    Ok(plan)
}

/// The FAT sector as Disk BASIC writes it back: the table, then zeros (a
/// new disk's all-`$FF` sector is zeroed after the table the first time).
fn fat_to_write(mut fat: [u8; 256], granules: u32) -> [u8; 256] {
    fat[granules as usize..].fill(0);
    fat
}

/// Plan deleting a file (KILL): the entry's first byte becomes 0 and its
/// granules are freed in the FAT. The data stays where it was.
pub(crate) fn plan_delete(
    image: &DiskImage,
    side: u32,
    granules: u32,
    name: &[u8; 8],
    ext: &[u8; 3],
) -> Result<Plan> {
    let fs = RsDos::open(image, side, granules)?;
    let old = fs
        .find_padded(name, ext)?
        .ok_or_else(|| Error::NotFound(names::to_text(&names::join(name, ext))))?;
    let mut fat = fs.fat;
    let mut dir = fs.dir_sectors()?;
    fs.release(&old, &mut fat)?;
    dir[old.index / ENTRIES_PER_SECTOR][(old.index % ENTRIES_PER_SECTOR) * ENTRY_LEN] =
        ENTRY_KILLED;
    let mut plan = Plan::new(side);
    put_dir(&mut plan, &dir);
    plan.put(DIR_TRACK, FAT_SECTOR, fat_to_write(fat, granules));
    Ok(plan)
}

/// Plan renaming a file: only the name and extension in its entry change.
pub(crate) fn plan_rename(
    image: &DiskImage,
    side: u32,
    granules: u32,
    old: (&[u8; 8], &[u8; 3]),
    new: (&[u8; 8], &[u8; 3]),
) -> Result<Plan> {
    let fs = RsDos::open(image, side, granules)?;
    let entry = fs
        .find_padded(old.0, old.1)?
        .ok_or_else(|| Error::NotFound(names::to_text(&names::join(old.0, old.1))))?;
    if old != new && fs.find_padded(new.0, new.1)?.is_some() {
        return Err(Error::AlreadyExists(names::to_text(&names::join(
            new.0, new.1,
        ))));
    }
    let mut dir = fs.dir_sectors()?;
    let mut name = [0; 11];
    name[..8].copy_from_slice(new.0);
    name[8..].copy_from_slice(new.1);
    set_entry(&mut dir, entry.index, &name);
    let mut plan = Plan::new(side);
    put_dir(&mut plan, &dir);
    Ok(plan)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image::Container;

    /// A disk built by hand: a 35-track disk with these files, each a
    /// `(name, type, ascii, data)`, in granules taken in order from 0. The
    /// real writer comes later; this keeps the reader honest on its own.
    pub fn build(files: &[(&str, u8, u8, &[u8])]) -> DiskImage {
        let mut image = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        for i in 0..image.sector_count() {
            image.write_sector_at(i, &[0xFF; 256]).unwrap();
        }
        let mut fat = [0xFF_u8; 256];
        fat[68..].fill(0);
        let mut dir = vec![0xFF_u8; 9 * 256];
        let mut next = 0u8;
        for (n, (name, file_type, ascii, data)) in files.iter().enumerate() {
            let granules = data.len().div_ceil(GRANULE_BYTES).max(1);
            let first = next;
            for k in 0..granules {
                let g = next + k as u8;
                let chunk = &data[(k * GRANULE_BYTES).min(data.len())..];
                let chunk = &chunk[..chunk.len().min(GRANULE_BYTES)];
                for (j, bytes) in chunk.chunks(256).enumerate() {
                    let mut sector = [0xFF_u8; 256];
                    sector[..bytes.len()].copy_from_slice(bytes);
                    let (t, s) = granule_position(g);
                    image.write_sector(t, 0, s + j as u32, &sector).unwrap();
                }
                fat[usize::from(g)] = if k + 1 < granules {
                    g + 1
                } else {
                    let sectors = chunk.len().div_ceil(256);
                    FAT_LAST + sectors as u8
                };
            }
            next += granules as u8;
            let rest = data.len() % 256;
            let last_bytes: u16 = if data.is_empty() {
                0
            } else if rest == 0 {
                256
            } else {
                rest as u16
            };
            let (nm, ex) = names::split(name.as_bytes()).unwrap();
            let e = &mut dir[n * ENTRY_LEN..(n + 1) * ENTRY_LEN];
            e.fill(0);
            e[0..8].copy_from_slice(&nm);
            e[8..11].copy_from_slice(&ex);
            e[11] = *file_type;
            e[12] = *ascii;
            e[13] = first;
            e[14..16].copy_from_slice(&last_bytes.to_be_bytes());
        }
        image.write_sector(17, 0, 2, &fat).unwrap();
        for s in 0..9 {
            image
                .write_sector(17, 0, 3 + s, &dir[s as usize * 256..(s as usize + 1) * 256])
                .unwrap();
        }
        image
    }

    #[test]
    fn granule_positions() {
        assert_eq!(granule_position(0), (0, 1));
        assert_eq!(granule_position(1), (0, 10));
        assert_eq!(granule_position(33), (16, 10));
        // Track 17 is skipped.
        assert_eq!(granule_position(34), (18, 1));
        assert_eq!(granule_position(67), (34, 10));
    }

    #[test]
    fn reads_files_of_every_size() {
        let big: Vec<u8> = (0..7000).map(|i| (i % 253) as u8).collect();
        let exact: Vec<u8> = (0..2304).map(|i| (i % 7) as u8).collect();
        let image = build(&[
            ("EMPTY.DAT", 1, 0, b""),
            ("ONE.TXT", 3, 0xFF, b"hello"),
            ("EXACT.BIN", 2, 0, &exact),
            ("BIG.BAS", 0, 0, &big),
        ]);
        let granules = detect(&image, 0).expect("detected");
        assert_eq!(granules, 68);
        let fs = RsDos::open(&image, 0, granules).unwrap();
        let entries = fs.entries().unwrap();
        assert_eq!(entries.len(), 4);
        for (name, data) in [
            ("EMPTY.DAT", &b""[..]),
            ("ONE.TXT", b"hello"),
            ("EXACT.BIN", &exact),
            ("BIG.BAS", &big),
        ] {
            let entry = fs.find(name.as_bytes()).unwrap();
            let extent = fs.extent(&entry);
            assert_eq!(extent.chain.fault, None, "{name}");
            assert_eq!(extent.size, data.len(), "{name}");
            assert_eq!(fs.read(&entry).unwrap(), data, "{name}");
        }
        assert_eq!(fs.free_granules(&all_usable()), 68 - (1 + 1 + 1 + 4));
        assert!(matches!(fs.find(b"NOPE"), Err(Error::NotFound(_))));
    }

    #[test]
    fn killed_entries_are_skipped_and_the_end_stops_the_list() {
        let mut image = build(&[("A.TXT", 3, 0xFF, b"a"), ("B.TXT", 3, 0xFF, b"b")]);
        let mut sector = image.sector(17, 0, 3).unwrap().to_vec();
        sector[0] = 0; // kill A
        image.write_sector(17, 0, 3, &sector).unwrap();
        let fs = RsDos::open(&image, 0, 68).unwrap();
        let names: Vec<_> = fs.entries().unwrap().iter().map(Entry::file_name).collect();
        assert_eq!(names, [b"B.TXT"]);
    }

    #[test]
    fn damaged_chains_are_reported() {
        let mut image = build(&[("LOOP.BIN", 2, 0, &[1; 5000]), ("OFF.BIN", 2, 0, &[1; 10])]);
        let mut fat = image.sector(17, 0, 2).unwrap().to_vec();
        fat[1] = 0; // granule 1 loops back to 0
        fat[3] = 100; // a granule number past the disk's 68
        image.write_sector(17, 0, 2, &fat).unwrap();
        let fs = RsDos::open(&image, 0, 68).unwrap();
        let loops = fs.find(b"LOOP.BIN").unwrap();
        assert!(fs.extent(&loops).chain.fault.is_some());
        assert!(matches!(fs.read(&loops), Err(Error::Damaged(_))));
        let off = fs.find(b"OFF.BIN").unwrap();
        assert!(fs.extent(&off).chain.fault.is_some());
    }

    #[test]
    fn detection() {
        // Blank formatted disk: all $FF but the FAT's own free granules.
        assert_eq!(detect(&build(&[]), 0), Some(68));
        // A disk of nothing but $FF is what DSKINI leaves: a new, empty disk.
        let mut blank = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        blank.fill(0xFF);
        assert_eq!(detect(&blank, 0), Some(68));
        // But track 17 of $FF alone, with other things on the disk, is
        // an unused track of some other file system.
        blank.write_sector(0, 0, 1, &[0x55; 256]).unwrap();
        assert_eq!(detect(&blank, 0), None);
        // Nor is a disk of zeros.
        let zeros = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        assert_eq!(detect(&zeros, 0), None);
        // Too few tracks to have a directory track.
        let small = DiskImage::new(Container::Raw, 10, 1, 18, 256).unwrap();
        assert_eq!(detect(&small, 0), None);
    }

    /// Every granule of a 68-granule disk can be used.
    pub fn all_usable() -> Usable {
        let mut usable = [false; 256];
        usable[..68].fill(true);
        usable
    }

    /// Free granules as a FAT: `used` ones are marked in use.
    fn fat_with(used: &[u8]) -> [u8; 256] {
        let mut fat = [0xFF; 256];
        for &g in used {
            fat[usize::from(g)] = FAT_LAST + 1;
        }
        fat
    }

    /// A file of `k` granules found by repeated searches, as the writer does.
    fn chain_for(used: &[u8], k: usize) -> Vec<u8> {
        let mut fat = fat_with(used);
        let mut chain = Vec::new();
        let mut pair = NEW_FILE_PAIR;
        for _ in 0..k {
            let g = find_free(&fat, 68, pair, &all_usable()).unwrap();
            fat[usize::from(g)] = FAT_LAST;
            chain.push(g);
            pair = u32::from(g) / 2;
        }
        chain
    }

    /// Cases from running the real Disk BASIC 1.1 ROM in XRoar on disks
    /// whose FAT had these granules in use, saving a file of three
    /// granules (see private/tools/oracle.py).
    #[test]
    fn granule_search_matches_the_real_rom() {
        assert_eq!(chain_for(&[], 3), [32, 33, 34]);
        assert_eq!(chain_for(&[32], 3), [33, 34, 35]);
        assert_eq!(chain_for(&[34], 3), [32, 33, 35]);
        assert_eq!(
            chain_for(&[2, 3, 17, 19, 21, 38, 49, 64, 66, 67], 3),
            [32, 33, 34]
        );
        assert_eq!(
            chain_for(
                &[
                    2, 4, 5, 6, 14, 17, 18, 24, 25, 26, 33, 36, 40, 44, 50, 53, 54, 55, 59, 67
                ],
                3
            ),
            [32, 34, 35]
        );
        // Growth can go down: from 31 the pair above (32, 33) is full, so 28.
        let used = [
            2, 4, 5, 7, 12, 15, 17, 20, 22, 23, 25, 27, 32, 33, 34, 35, 37, 38, 40, 41, 43, 44, 45,
            46, 47, 48, 51, 53, 54, 56, 57, 58, 62, 63, 64, 67,
        ];
        assert_eq!(chain_for(&used, 3), [30, 31, 28]);
        // A file of 20 granules on an empty disk, then the next file.
        let twenty = chain_for(&[], 20);
        assert_eq!(twenty, (32..52).collect::<Vec<u8>>());
        assert_eq!(chain_for(&twenty, 1), [30]);
        // Nothing free.
        let all: Vec<u8> = (0..68).collect();
        assert_eq!(
            find_free(&fat_with(&all), 68, NEW_FILE_PAIR, &all_usable()),
            None
        );
        // Only the ends free: pair 0 is 16 pairs from the start, pair 33 is 17.
        let mut ends = all.clone();
        ends.retain(|&g| g != 0 && g != 67);
        assert_eq!(
            find_free(&fat_with(&ends), 68, NEW_FILE_PAIR, &all_usable()),
            Some(0)
        );
    }

    fn blank() -> DiskImage {
        let mut image = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        format(&mut image);
        image
    }

    fn put(image: &mut DiskImage, name: &str, data: &[u8], overwrite: bool) -> Result<()> {
        let (name, ext) = names::split_new(name.as_bytes())?;
        let file = NewFile {
            name,
            ext,
            file_type: 1,
            ascii: 0xFF,
            data,
        };
        let granules = if image.cylinders() == 40 { 78 } else { 68 };
        let usable = usable_granules(image, 0, granules);
        plan_write(image, 0, granules, &usable, &file, overwrite)?.apply(image)
    }

    #[test]
    fn files_end_in_a_partial_sector_like_the_rom() {
        // Real Disk BASIC 1.1: (size, FAT end byte, bytes in last sector,
        // granules in the chain), from files written with PRINT#.
        for (size, end, last, granules) in [
            (16, 0xC1, 16, 1),
            (256, 0xC2, 0, 1),
            (512, 0xC3, 0, 1),
            (2304, 0xC1, 0, 2),
            (2320, 0xC1, 16, 2),
            (4608, 0xC1, 0, 3),
            (0, 0xC1, 0, 1),
        ] {
            let mut image = blank();
            let data = vec![0x41; size];
            put(&mut image, "F.DAT", &data, false).unwrap();
            let fs = RsDos::open(&image, 0, 68).unwrap();
            let e = fs.find(b"F.DAT").unwrap();
            let chain = fs.chain(e.first_granule);
            assert_eq!(chain.granules.len(), granules, "size {size}");
            assert_eq!(FAT_LAST + chain.last_sectors as u8, end, "size {size}");
            assert_eq!(e.last_bytes, last, "size {size}");
            assert_eq!(fs.read(&e).unwrap(), data, "size {size}");
            assert_eq!(fs.extent(&e).size, size);
        }
    }

    #[test]
    fn directory_slots_and_granules_are_reused_like_the_rom() {
        // Real Disk BASIC 1.1: five files, the 2nd and 4th killed, then
        // three more saved: F1=32, F2=33, F3=34, F4=35, F5=30; N1 takes
        // F2's slot and granule, N2 F4's, N3 gets 31.
        let mut image = blank();
        for n in 1..=5 {
            put(&mut image, &format!("F{n}.DAT"), b"x", false).unwrap();
        }
        for n in [2, 4] {
            let (name, ext) = names::split(format!("F{n}.DAT").as_bytes()).unwrap();
            plan_delete(&image, 0, 68, &name, &ext)
                .unwrap()
                .apply(&mut image)
                .unwrap();
        }
        for n in 1..=3 {
            put(&mut image, &format!("N{n}.DAT"), b"x", false).unwrap();
        }
        let fs = RsDos::open(&image, 0, 68).unwrap();
        let got: Vec<_> = fs
            .entries()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e.index,
                    String::from_utf8(e.file_name()).unwrap(),
                    e.first_granule,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (0, "F1.DAT".to_string(), 32),
                (1, "N1.DAT".to_string(), 33),
                (2, "F3.DAT".to_string(), 34),
                (3, "N2.DAT".to_string(), 35),
                (4, "F5.DAT".to_string(), 30),
                (5, "N3.DAT".to_string(), 31),
            ]
        );
    }

    #[test]
    fn overwrite_replaces_and_frees_first() {
        let mut image = blank();
        let big = vec![1; 60 * 2304];
        put(&mut image, "BIG.DAT", &big, false).unwrap();
        assert!(matches!(
            put(&mut image, "BIG.DAT", &big, false),
            Err(Error::AlreadyExists(_))
        ));
        // Only fits once the old copy is gone.
        put(&mut image, "BIG.DAT", &big, true).unwrap();
        let fs = RsDos::open(&image, 0, 68).unwrap();
        assert_eq!(fs.entries().unwrap().len(), 1);
        assert_eq!(fs.free_granules(&all_usable()), 68 - 61);
    }

    #[test]
    fn full_disk_and_full_directory_change_nothing() {
        let mut image = blank();
        put(&mut image, "A.DAT", &vec![7; 60 * 2304], false).unwrap();
        let before = image.clone();
        // 8 granules free; this needs 9.
        let err = put(&mut image, "B.DAT", &vec![1; 8 * 2304], false).unwrap_err();
        assert_eq!(err, Error::DiskFull { needed: 9, free: 7 });
        assert_eq!(image, before);

        // (A 35-track disk has only 68 granules, so too few for 72 files.)
        let mut image = DiskImage::new(Container::Raw, 40, 1, 18, 256).unwrap();
        format(&mut image);
        for n in 0..72 {
            put(&mut image, &format!("F{n}.X"), b"", false).unwrap();
        }
        let before = image.clone();
        assert_eq!(
            put(&mut image, "ONE.MOR", b"", false),
            Err(Error::DirectoryFull)
        );
        assert_eq!(image, before);
    }

    #[test]
    fn rename_and_delete() {
        let mut image = blank();
        put(&mut image, "A.DAT", b"aaa", false).unwrap();
        put(&mut image, "B.DAT", b"bbb", false).unwrap();
        let a = names::split(b"A.DAT").unwrap();
        let b = names::split(b"B.DAT").unwrap();
        let c = names::split(b"C.DAT").unwrap();
        assert_eq!(
            plan_rename(&image, 0, 68, (&a.0, &a.1), (&b.0, &b.1)).unwrap_err(),
            Error::AlreadyExists("B.DAT".into())
        );
        plan_rename(&image, 0, 68, (&a.0, &a.1), (&c.0, &c.1))
            .unwrap()
            .apply(&mut image)
            .unwrap();
        let fs = RsDos::open(&image, 0, 68).unwrap();
        assert_eq!(fs.read(&fs.find(b"C.DAT").unwrap()).unwrap(), b"aaa");
        assert!(fs.find(b"A.DAT").is_err());
        assert!(plan_delete(&image, 0, 68, &a.0, &a.1).is_err());
    }

    #[test]
    fn a_short_image_is_not_written_past_its_end() {
        // The table has 68 granules, but only the first 50 are in the image.
        // Entries for the others must be left as they are, not zeroed as the
        // tail past the table is, and nothing is put in them.
        let mut image = blank();
        let mut fat = image.sector(17, 0, 2).unwrap().to_vec();
        fat[60] = FAT_LAST + 1; // a file's last granule, off the end of the image
        image.write_sector(17, 0, 2, &fat).unwrap();
        let (name, ext) = names::split_new(b"NEW.DAT").unwrap();
        let file = NewFile {
            name,
            ext,
            file_type: 1,
            ascii: 0xFF,
            data: &vec![9; 49 * 2304 - 1],
        };
        let mut fifty = [false; 256];
        fifty[..50].fill(true);
        plan_write(&image, 0, 68, &fifty, &file, false)
            .unwrap()
            .apply(&mut image)
            .unwrap();
        let fat = image.sector(17, 0, 2).unwrap();
        assert_eq!(fat[60], FAT_LAST + 1);
        assert!((50..68).filter(|&g| g != 60).all(|g| fat[g] == FAT_FREE));
        assert!(fat[68..].iter().all(|&b| b == 0));
        // One granule too many for the 50 there are.
        let (name, ext) = names::split_new(b"BIG.DAT").unwrap();
        let big = NewFile {
            name,
            ext,
            data: &vec![9; 50 * 2304],
            ..file
        };
        assert_eq!(
            plan_write(&image, 0, 68, &fifty, &big, false).unwrap_err(),
            Error::DiskFull {
                needed: 51,
                free: 1
            }
        );
        let usable = usable_granules(
            &DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap(),
            0,
            68,
        );
        assert!(usable[..68].iter().all(|&u| u) && !usable[68]);
    }
}
