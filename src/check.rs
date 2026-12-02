//! What every sector of a disk is used for, and the problems found on the
//! way: the work behind [`crate::Volume::sector_map`] and
//! [`crate::Volume::validate`]. Nothing here changes a disk.

use std::fmt;

use crate::error::Result;
use crate::image::DiskImage;
use crate::names;
use crate::rsdos::{
    self, DIR_SECTORS, DIR_TRACK, FAT_FREE, FAT_SECTOR, FIRST_DIR_SECTOR, Fault, GRANULE_SECTORS,
    RsDos, TRACK_SECTORS,
};

/// What a sector holds, from [`crate::Volume::sector_map`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SectorUse {
    /// In a free granule, which nothing uses.
    Free,
    /// The FAT (track 17, sector 2).
    System,
    /// Track 17's sectors Disk BASIC doesn't use (1 and 12 to 18).
    Reserved,
    /// Part of the directory: its path is empty, as RS-DOS has only the one.
    Directory(Vec<u8>),
    /// In a granule belonging to the file with this name (`NAME.EXT`). A
    /// file owns whole granules, so this includes the sectors of its last
    /// granule that it doesn't fill.
    File(Vec<u8>),
    /// In a granule the FAT says is in use, but no file uses: space lost
    /// until it is freed.
    Unowned,
    /// Not part of the file system: the second side of a double-sided
    /// image, tracks beyond the disk's granules, or a sector the image
    /// doesn't have (a cut-short file, or a protected disk's DMK image
    /// with no such sector).
    Outside,
}

/// A problem [`crate::Volume::validate`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Problem {
    /// `owner` uses the granule, but the FAT says it's free, so Disk BASIC
    /// could give it to a new file and overwrite `owner`.
    MarkedFree {
        /// The granule.
        granule: u32,
        /// What uses it.
        owner: SectorUse,
    },
    /// Two files claim the same granule.
    Shared {
        /// The granule.
        granule: u32,
        /// The first to claim it.
        first: SectorUse,
        /// The second.
        second: SectorUse,
    },
    /// Marked in use in the FAT, but no file uses it: space lost until it
    /// is freed.
    Unowned {
        /// The granule.
        granule: u32,
    },
    /// A file's granules can't be followed to a proper end, or its last
    /// sector doesn't add up.
    Damaged {
        /// The file's name (`NAME.EXT`).
        path: Vec<u8>,
        /// What's wrong, in words.
        why: String,
    },
    /// Two files have the same name. Disk BASIC finds the first, so the
    /// other can't be reached by name.
    DuplicateName {
        /// The name (`NAME.EXT`).
        name: Vec<u8>,
    },
}

impl fmt::Display for SectorUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SectorUse::Free => write!(f, "free"),
            SectorUse::System => write!(f, "the FAT"),
            SectorUse::Reserved => write!(f, "not used by Disk BASIC"),
            SectorUse::Directory(_) => write!(f, "the directory"),
            SectorUse::File(name) => write!(f, "file {}", names::to_text(name)),
            SectorUse::Unowned => write!(f, "in use by nothing"),
            SectorUse::Outside => write!(f, "outside the file system"),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::MarkedFree { granule, owner } => {
                write!(f, "granule {granule} is marked free but belongs to {owner}")
            }
            Problem::Shared {
                granule,
                first,
                second,
            } => write!(f, "granule {granule} belongs to both {first} and {second}"),
            Problem::Unowned { granule } => {
                write!(f, "granule {granule} is marked in use but nothing uses it")
            }
            Problem::Damaged { path, why } => {
                write!(f, "{} is damaged: {why}", names::to_text(path))
            }
            Problem::DuplicateName { name } => {
                write!(f, "more than one file is named {}", names::to_text(name))
            }
        }
    }
}

/// The index of a sector of the first side, if the image has it. (A DMK
/// image of a protected disk can lack some, and a cut-short file the last.)
fn present(image: &DiskImage, track: u32, sector: u32) -> Option<usize> {
    let index = image.index_of(track, 0, sector).ok()?;
    image.read_sector_at(index).ok().map(|_| index as usize)
}

/// Check an RS-DOS disk of `granules` granules: what each sector of the
/// image is used for, in the order of the image's sectors, and the problems.
pub(crate) fn rsdos(image: &DiskImage, granules: u32) -> Result<(Vec<SectorUse>, Vec<Problem>)> {
    let fs = RsDos::open(image, granules)?;
    let granules = fs.table_granules() as usize;
    let fat = fs.fat();
    let mut map = vec![SectorUse::Outside; image.sector_count() as usize];
    let mut problems = Vec::new();

    // Track 17: the FAT and directory, and the sectors nothing uses.
    for s in 1..=TRACK_SECTORS {
        if let Some(i) = present(image, DIR_TRACK, s) {
            map[i] = match s {
                FAT_SECTOR => SectorUse::System,
                s if (FIRST_DIR_SECTOR..FIRST_DIR_SECTOR + DIR_SECTORS).contains(&s) => {
                    SectorUse::Directory(Vec::new())
                }
                _ => SectorUse::Reserved,
            };
        }
    }

    // Who owns each granule: files in directory order.
    let entries = fs.entries()?;
    let mut owner: Vec<Option<usize>> = vec![None; granules];
    let mut reported = Vec::new();
    let names: Vec<Vec<u8>> = entries.iter().map(|e| e.file_name()).collect();
    for (n, entry) in entries.iter().enumerate() {
        let name = &names[n];
        if names[..n].contains(name) && !reported.contains(name) {
            reported.push(name.clone());
            problems.push(Problem::DuplicateName { name: name.clone() });
        }
        let extent = fs.extent(entry);
        match &extent.chain.fault {
            None => {}
            // A granule the file uses that the FAT calls free.
            Some(Fault::Free(g)) => problems.push(Problem::MarkedFree {
                granule: u32::from(*g),
                owner: SectorUse::File(name.clone()),
            }),
            Some(fault) => problems.push(Problem::Damaged {
                path: name.clone(),
                why: fault.to_string(),
            }),
        }
        for &g in &extent.chain.granules {
            match owner.get_mut(usize::from(g)) {
                Some(slot @ None) => *slot = Some(n),
                Some(Some(first)) if *first != n => problems.push(Problem::Shared {
                    granule: u32::from(g),
                    first: SectorUse::File(names[*first].clone()),
                    second: SectorUse::File(name.clone()),
                }),
                _ => {}
            }
        }
    }

    // Every granule's sectors.
    for g in 0..granules {
        let use_of = match owner[g] {
            Some(n) => SectorUse::File(names[n].clone()),
            None if fat[g] == FAT_FREE => SectorUse::Free,
            None => {
                problems.push(Problem::Unowned { granule: g as u32 });
                SectorUse::Unowned
            }
        };
        let (track, first) = rsdos::granule_position(g as u8);
        for s in 0..GRANULE_SECTORS as u32 {
            if let Some(i) = present(image, track, first + s) {
                map[i] = use_of.clone();
            }
        }
    }
    Ok((map, problems))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Container;
    use crate::volume::{FileType, Layout, Volume};

    fn disk() -> Volume {
        let mut vol = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        vol.write("A.DAT", FileType::Data, true, &[1; 3000])
            .unwrap(); // granules 32, 33
        vol.write("B.DAT", FileType::Data, true, b"b").unwrap(); // 34
        vol
    }

    /// Change the FAT of a disk, then check it.
    fn with_fat(vol: &Volume, change: impl FnOnce(&mut [u8])) -> Volume {
        let mut image = vol.image().clone();
        let mut fat = image.sector(17, 0, 2).unwrap().to_vec();
        change(&mut fat);
        image.write_sector(17, 0, 2, &fat).unwrap();
        Volume::open(image).unwrap()
    }

    #[test]
    fn a_sound_disk_has_no_problems() {
        assert!(disk().validate().unwrap().is_empty());
        let blank = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        assert!(blank.validate().unwrap().is_empty());
        // Nor does a 40-track disk, whose FAT Disk BASIC wrote back as 68
        // granules and zeros.
        let mut forty = Volume::format(Layout::RsDos40, Container::Raw).unwrap();
        forty.write("A.DAT", FileType::Data, true, b"a").unwrap();
        assert!(forty.validate().unwrap().is_empty());
    }

    #[test]
    fn the_sector_map_says_what_each_sector_is() {
        let vol = disk();
        let map = vol.sector_map().unwrap();
        assert_eq!(map.len(), 630);
        let at = |t: usize, s: usize| t * 18 + s - 1;
        assert_eq!(map[at(17, 1)], SectorUse::Reserved);
        assert_eq!(map[at(17, 2)], SectorUse::System);
        for s in 3..=11 {
            assert_eq!(map[at(17, s)], SectorUse::Directory(vec![]));
        }
        assert_eq!(map[at(17, 12)], SectorUse::Reserved);
        assert_eq!(map[at(17, 18)], SectorUse::Reserved);
        // A.DAT: granules 32 and 33 are track 16, whole; B.DAT: granule 34 is
        // track 18's first.
        for s in 1..=18 {
            assert_eq!(map[at(16, s)], SectorUse::File(b"A.DAT".to_vec()));
        }
        assert_eq!(map[at(18, 9)], SectorUse::File(b"B.DAT".to_vec()));
        assert_eq!(map[at(18, 10)], SectorUse::Free);
        assert_eq!(map[at(0, 1)], SectorUse::Free);
        let free = map.iter().filter(|u| **u == SectorUse::Free).count();
        assert_eq!(free as u32, vol.free_sectors().unwrap());
        // A disk of 40 tracks: the tracks past the 68 granules are outside.
        let image = DiskImage::new(Container::Raw, 40, 1, 18, 256).unwrap();
        let mut image = image;
        image.fill(0xFF);
        let mut fat = image.sector(17, 0, 2).unwrap().to_vec();
        fat[68..].fill(0);
        image.write_sector(17, 0, 2, &fat).unwrap();
        let map = Volume::open(image).unwrap().sector_map().unwrap();
        assert_eq!(map[at(34, 18)], SectorUse::Free);
        assert_eq!(map[at(35, 1)], SectorUse::Outside);
        assert_eq!(map[at(39, 18)], SectorUse::Outside);
    }

    #[test]
    fn a_granule_marked_free_but_used() {
        let vol = with_fat(&disk(), |fat| fat[34] = 0xFF); // B.DAT's granule
        let problems = vol.validate().unwrap();
        assert_eq!(
            problems,
            [Problem::MarkedFree {
                granule: 34,
                owner: SectorUse::File(b"B.DAT".to_vec())
            }]
        );
        assert_eq!(
            problems[0].to_string(),
            "granule 34 is marked free but belongs to file B.DAT"
        );
    }

    #[test]
    fn a_lost_granule() {
        let vol = with_fat(&disk(), |fat| fat[10] = 0xC1);
        assert_eq!(vol.validate().unwrap(), [Problem::Unowned { granule: 10 }]);
        let map = vol.sector_map().unwrap();
        assert_eq!(map[5 * 18], SectorUse::Unowned); // granule 10 is track 5
    }

    #[test]
    fn a_shared_granule() {
        // B.DAT's chain is made to run into A.DAT's last granule.
        let vol = with_fat(&disk(), |fat| fat[34] = 33);
        let problems = vol.validate().unwrap();
        assert_eq!(
            problems,
            [Problem::Shared {
                granule: 33,
                first: SectorUse::File(b"A.DAT".to_vec()),
                second: SectorUse::File(b"B.DAT".to_vec()),
            }]
        );
    }

    #[test]
    fn damaged_chains() {
        // Off the disk, a loop, and a byte that means nothing.
        for (change, expect) in [
            (100u8, "granule 100 is off the disk"),
            (32, "the granules loop"),
            (0xD0, "granule 33 has FAT byte $D0, which is not valid"),
        ] {
            let vol = with_fat(&disk(), |fat| fat[33] = change);
            let problems = vol.validate().unwrap();
            assert!(
                matches!(&problems[0], Problem::Damaged { path, why }
                    if path == b"A.DAT" && why == expect),
                "{problems:?}"
            );
        }
    }

    #[test]
    fn duplicate_names_and_a_bad_last_sector() {
        let vol = disk();
        let mut image = vol.image().clone();
        let mut dir = image.sector(17, 0, 3).unwrap().to_vec();
        let first: Vec<u8> = dir[..11].to_vec();
        dir[32..43].copy_from_slice(&first); // B.DAT is now named like A.DAT
        dir[32 + 14..32 + 16].copy_from_slice(&300u16.to_be_bytes()); // 300 bytes in a sector
        image.write_sector(17, 0, 3, &dir).unwrap();
        let problems = Volume::open(image).unwrap().validate().unwrap();
        assert!(problems.contains(&Problem::DuplicateName {
            name: b"A.DAT".to_vec()
        }));
        assert!(problems.contains(&Problem::Damaged {
            path: b"A.DAT".to_vec(),
            why: "300 bytes in the last sector".into()
        }));
    }

    #[test]
    fn no_rsdos_no_check() {
        let raw = Volume::open_raw(DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap());
        assert!(raw.validate().is_err());
        assert!(raw.sector_map().is_err());
    }
}
