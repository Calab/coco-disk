//! RS-DOS (Disk BASIC): the file system of the Color Computer's disk
//! controller ROM. The layout is described in [`crate::formats`].
//!
//! A disk is read through its first side only, as sectors of track,
//! sector number (1 to 18): a double-sided image's second side isn't part
//! of the file system.

use crate::error::{Error, Result};
use crate::image::DiskImage;
use crate::names;

/// The directory track, with the FAT and directory on it.
pub(crate) const DIR_TRACK: u32 = 17;
const FAT_SECTOR: u32 = 2;
const FIRST_DIR_SECTOR: u32 = 3;
const DIR_SECTORS: u32 = 9;
const ENTRY_LEN: usize = 32;
const ENTRIES_PER_SECTOR: usize = 256 / ENTRY_LEN;
/// Sectors a granule holds.
const GRANULE_SECTORS: usize = 9;
/// Bytes a granule holds.
pub(crate) const GRANULE_BYTES: usize = GRANULE_SECTORS * 256;
/// Sectors on a track.
const TRACK_SECTORS: u32 = 18;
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
        }
    }

    /// `NAME.EXT`.
    pub fn file_name(&self) -> Vec<u8> {
        names::join(&self.name, &self.ext)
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
    pub fault: Option<String>,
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
    /// Granules on the disk: 68 for the usual 35 tracks.
    granules: u32,
    fat: [u8; 256],
}

impl<'a> RsDos<'a> {
    /// Open the file system, for a disk of this many granules (see
    /// [`detect`]). Nothing is checked beyond the FAT being there.
    pub fn open(image: &'a DiskImage, granules: u32) -> Result<Self> {
        let sector = track_sector(image, DIR_TRACK, FAT_SECTOR)
            .map_err(|_| Error::UnknownFileSystem("no FAT sector on track 17".into()))?;
        let mut fat = [0; 256];
        fat.copy_from_slice(sector);
        Ok(Self {
            image,
            granules,
            fat,
        })
    }

    /// Granules not in use by any file.
    pub fn free_granules(&self) -> u32 {
        self.fat[..self.granules as usize]
            .iter()
            .filter(|&&b| b == FAT_FREE)
            .count() as u32
    }

    /// The files in the directory, in order. The directory ends at the
    /// first entry starting `$FF`; killed ones (starting 0) are skipped.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        for s in 0..DIR_SECTORS {
            let sector = track_sector(self.image, DIR_TRACK, FIRST_DIR_SECTOR + s)?;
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
                break Some(format!("granule {granule} is off the disk"));
            }
            if granules.len() >= self.granules as usize {
                break Some("the granules loop".into());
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
            } else {
                break Some(format!("granule {granule} is not in use"));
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
                chain.fault = Some(format!("{n} sectors in a last granule"));
            } else if entry.last_bytes > 256 || (n == 0 && entry.last_bytes != 0) {
                chain.fault = Some(format!("{} bytes in the last sector", entry.last_bytes));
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
                out.extend_from_slice(track_sector(self.image, track, first + s)?);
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

/// A sector of the disk's first side.
fn track_sector(image: &DiskImage, track: u32, sector: u32) -> Result<&[u8]> {
    image.sector(track, 0, sector)
}

/// Whether the disk holds RS-DOS, and if so, how many granules it has.
///
/// Nothing marks an RS-DOS disk, so this looks for a FAT and a directory
/// on track 17 with nothing wrong in them, the way the Toolshed tools do.
/// Disk BASIC formats 35 tracks (68 granules) whatever the drive, so the
/// FAT is checked as a disk of every track the image has, of 40 tracks,
/// and of 35.
pub(crate) fn detect(image: &DiskImage) -> Option<u32> {
    if image.cylinders() <= DIR_TRACK || image.sectors_per_track() != TRACK_SECTORS {
        return None;
    }
    let fat: [u8; 256] = track_sector(image, DIR_TRACK, FAT_SECTOR)
        .ok()?
        .try_into()
        .ok()?;
    let every = ((image.cylinders() - 1) * 2).min(MAX_GRANULES);
    [every, 78, 68]
        .into_iter()
        .filter(|&g| g <= every)
        .find(|&g| track17_is_rsdos(image, &fat, g))
}

/// Whether track 17 holds a FAT and directory for a disk of `granules`.
fn track17_is_rsdos(image: &DiskImage, fat: &[u8; 256], granules: u32) -> bool {
    let table = &fat[..granules as usize];
    if !table.iter().all(|&b| {
        u32::from(b) < granules || (FAT_LAST..=FAT_LAST_MAX).contains(&b) || b == FAT_FREE
    }) {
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
    'sectors: for s in 0..DIR_SECTORS {
        let Ok(sector) = track_sector(image, DIR_TRACK, FIRST_DIR_SECTOR + s) else {
            continue;
        };
        for bytes in sector.as_chunks::<ENTRY_LEN>().0 {
            match bytes[0] {
                ENTRY_END => break 'sectors,
                ENTRY_KILLED => {}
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
        // disk is only refused when most of its files are wrong.
        return broken * 4 <= live;
    }
    // With no files, nothing can have put anything in the FAT (KILL frees
    // a file's granules); and a FAT sector of nothing but $FF is an unused
    // track, not an empty disk.
    !all_ff && (free_only || skitzo)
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
        let granules = detect(&image).expect("detected");
        assert_eq!(granules, 68);
        let fs = RsDos::open(&image, granules).unwrap();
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
        assert_eq!(fs.free_granules(), 68 - (1 + 1 + 1 + 4));
        assert!(matches!(fs.find(b"NOPE"), Err(Error::NotFound(_))));
    }

    #[test]
    fn killed_entries_are_skipped_and_the_end_stops_the_list() {
        let mut image = build(&[("A.TXT", 3, 0xFF, b"a"), ("B.TXT", 3, 0xFF, b"b")]);
        let mut sector = image.sector(17, 0, 3).unwrap().to_vec();
        sector[0] = 0; // kill A
        image.write_sector(17, 0, 3, &sector).unwrap();
        let fs = RsDos::open(&image, 68).unwrap();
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
        let fs = RsDos::open(&image, 68).unwrap();
        let loops = fs.find(b"LOOP.BIN").unwrap();
        assert!(fs.extent(&loops).chain.fault.is_some());
        assert!(matches!(fs.read(&loops), Err(Error::Damaged(_))));
        let off = fs.find(b"OFF.BIN").unwrap();
        assert!(fs.extent(&off).chain.fault.is_some());
    }

    #[test]
    fn detection() {
        // Blank formatted disk: all $FF but the FAT's own free granules.
        assert_eq!(detect(&build(&[])), Some(68));
        // Nothing but $FF is no file system.
        let mut blank = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        for i in 0..blank.sector_count() {
            blank.write_sector_at(i, &[0xFF; 256]).unwrap();
        }
        assert_eq!(detect(&blank), None);
        // Nor is a disk of zeros.
        let zeros = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        assert_eq!(detect(&zeros), None);
        // Too few tracks to have a directory track.
        let small = DiskImage::new(Container::Raw, 10, 1, 18, 256).unwrap();
        assert_eq!(detect(&small), None);
    }
}
