//! What every sector of a disk is used for, and the problems found on the
//! way: the work behind [`crate::Volume::sector_map`] and
//! [`crate::Volume::validate`]. Nothing here changes a disk.

use std::fmt;

use crate::error::Result;
use crate::image::DiskImage;
use crate::names;
use crate::os9::{self, Os9};
use crate::rsdos::{
    self, DIR_SECTORS, DIR_TRACK, FAT_FREE, FAT_SECTOR, FIRST_DIR_SECTOR, Fault, GRANULE_SECTORS,
    RsDos, TRACK_SECTORS,
};
use crate::timestamp::Timestamp;

/// What a sector holds, from [`crate::Volume::sector_map`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SectorUse {
    /// In a free granule, which nothing uses.
    Free,
    /// The disk's own tables: on RS-DOS the FAT (track 17, sector 2); on OS-9
    /// LSN 0 and the allocation bitmap.
    System,
    /// OS-9 only: the boot track (cylinder 34, side 0, which Disk BASIC's
    /// `DOS` command loads the OS-9 bootstrap from, and which OS-9's `format`
    /// marks in use on nearly every disk, bootable or not), or the boot file
    /// the disk's LSN 0 names, when no directory entry claims the sectors.
    Boot,
    /// RS-DOS: track 17's sectors Disk BASIC doesn't use (1 and 12 to 18).
    /// OS-9: sectors past those the allocation bitmap covers.
    Reserved,
    /// Part of a directory, with its path (empty for the main directory: all
    /// there is on RS-DOS; on OS-9 the names of the directories from the root,
    /// joined by `/`). On OS-9 this includes the directory's file descriptor.
    Directory(Vec<u8>),
    /// In the file with this name (`NAME.EXT`; on OS-9 its path from the
    /// root, joined by `/`). On RS-DOS a file owns whole granules, so this
    /// includes the sectors of its last granule it doesn't fill; on OS-9
    /// it is the file's descriptor and every sector of its segments.
    File(Vec<u8>),
    /// Marked in use (RS-DOS: a granule the FAT says is in use), but no
    /// file uses it: space lost until it is freed.
    Unowned,
    /// Not part of the file system: the second side of a double-sided
    /// image, tracks beyond the disk's granules, or a sector the image
    /// doesn't have (a cut-short file, or a protected disk's DMK image
    /// with no such sector).
    Outside,
}

/// How much a [`Problem`] matters: whether it can lose data or space, or
/// stop a file being read, or is only a departure from what the real system
/// writes, which it copes with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Something that can lose or hide data, or stop a file being read by the
    /// real system: space marked free that a file uses, two files sharing
    /// space, a chain that can't be followed, a sector in a file that can't be
    /// read. [`crate::Volume::validate`] reports these.
    Damage,
    /// Something unusual that costs no data and that the real system copes
    /// with: space marked in use that no file uses (lost space, a reservation,
    /// a bad block marked out of use, copy protection), a sector that can't be
    /// read but is in no file, a field a DOS doesn't check. Nothing is lost
    /// by leaving such space alone, which is what this crate does: it never
    /// writes to it. Only [`crate::Volume::validate_strict`] reports these.
    Irregularity,
}

/// A departure from what the real system writes, which the real system is
/// known to cope with: an [`Severity::Irregularity`]. Each was tried on the
/// real thing (Disk BASIC 1.1 running in XRoar) before being called harmless;
/// see [`crate::formats`] for what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Oddity {
    /// RS-DOS: the 16 spare bytes of a directory entry aren't zero. (Some
    /// DOSes use them.)
    SpareBytesNotZero,
    /// RS-DOS: a file type other than 0 to 3 (BASIC, data, machine code,
    /// text). Programs use others, and Disk BASIC doesn't check.
    UnusualFileType(u8),
    /// RS-DOS: the last sector of a file is recorded as full (256 bytes). Disk
    /// BASIC writes a partly filled one, even an empty one, but reads either.
    LastSectorFull,
    /// RS-DOS: the directory holds something after its end marker (an
    /// entry starting `$FF`), which Disk BASIC never reads, so it can't see
    /// any file there. Disks made to boot another system (FLEX), and copy
    /// protection, keep their own data there.
    DataAfterEndMarker {
        /// 32-byte slots after the marker that aren't all `$FF`.
        slots: u32,
        /// Of those, how many look like directory entries of files.
        look_like_files: u32,
    },
    /// RS-DOS: the FAT sector has bytes past the granules that are neither
    /// `$00` nor `$FF`. Disk BASIC never reads them, and writes them as
    /// zeros.
    FatBeyondTable,
    /// OS-9: files whose descriptor has a link count of 0, which the tool that
    /// wrote them (DriveWire's and Becker's) doesn't keep. OS-9 reads them
    /// fine, but deleting one removes its directory entry and leaves its space
    /// allocated, because OS-9 only frees a file whose count drops to 0.
    LinkCountsNotKept {
        /// How many files.
        files: u32,
    },
    /// OS-9: file descriptors whose dates aren't dates (a month or day of 0).
    /// OS-9 doesn't care.
    InvalidFileDates {
        /// How many descriptors.
        files: u32,
    },
    /// OS-9: the date the disk was made (in LSN 0) isn't a date.
    InvalidDiskDate,
    /// OS-9: `DD.TKS` and `DD.SPT`, which both say how many sectors a track
    /// holds, disagree.
    TrackSizeDiffers {
        /// `DD.TKS`.
        tks: u32,
        /// `DD.SPT`.
        spt: u32,
    },
    /// OS-9: the allocation bitmap covers fewer sectors than the disk has,
    /// so the rest can never be allocated.
    BitmapShort {
        /// Sectors the bitmap covers.
        covered: u32,
        /// Sectors the disk has.
        disk: u32,
    },
    /// OS-9: `DD.FMT` has bits set that mean nothing (the top five).
    UnknownFormatBits(u8),
    /// DragonDOS: the copy of the directory track (track 16) isn't the same as
    /// the directory track. The real DragonDOS reads the directory track and
    /// only uses the copy when it can't, so this loses nothing until the
    /// first can't be read.
    DirectoryCopyDiffers,
    /// The image file holds fewer sectors than the disk it describes. The
    /// DriveWire and Becker tools store only the sectors in use.
    ImageShorter {
        /// Sectors the image holds.
        held: u32,
        /// Sectors the disk has.
        disk: u32,
    },
}

impl fmt::Display for Oddity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Oddity::SpareBytesNotZero => {
                write!(f, "the spare bytes of its directory entry aren't zero")
            }
            Oddity::UnusualFileType(t) => write!(f, "its file type is {t}, not 0 to 3"),
            Oddity::LastSectorFull => write!(f, "its last sector is recorded as holding 256 bytes"),
            Oddity::DataAfterEndMarker {
                slots,
                look_like_files,
            } => write!(
                f,
                "the directory holds data after its end marker ({slots} slot{}, {look_like_files} looking like file{}) that Disk BASIC never reads",
                if *slots == 1 { "" } else { "s" },
                if *look_like_files == 1 { "" } else { "s" },
            ),
            Oddity::FatBeyondTable => write!(
                f,
                "the FAT has bytes past its granules that are not 0 or $FF"
            ),
            Oddity::LinkCountsNotKept { files } => write!(
                f,
                "{files} file{} ha{} a link count of 0, so deleting {} under OS-9 leaves the space allocated",
                if *files == 1 { "" } else { "s" },
                if *files == 1 { "s" } else { "ve" },
                if *files == 1 { "it" } else { "one" },
            ),
            Oddity::InvalidFileDates { files } => write!(
                f,
                "{files} file descriptor{} ha{} a date that isn't one",
                if *files == 1 { "" } else { "s" },
                if *files == 1 { "s" } else { "ve" },
            ),
            Oddity::InvalidDiskDate => write!(f, "the date the disk was made isn't a date"),
            Oddity::TrackSizeDiffers { tks, spt } => {
                write!(f, "DD.TKS says {tks} sectors a track, DD.SPT says {spt}")
            }
            Oddity::BitmapShort { covered, disk } => write!(
                f,
                "the allocation bitmap covers {covered} of the disk's {disk} sectors"
            ),
            Oddity::UnknownFormatBits(b) => write!(f, "DD.FMT has unknown bits set (${b:02X})"),
            Oddity::DirectoryCopyDiffers => write!(
                f,
                "the copy of the directory track (track 16) differs from the directory track"
            ),
            Oddity::ImageShorter { held, disk } => {
                write!(f, "the image holds {held} sectors of the disk's {disk}")
            }
        }
    }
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
    /// is freed, or reserved on purpose. An [`Severity::Irregularity`]: it
    /// only reduces the space there is.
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
    /// other can't be reached by name. (On OS-9 names are compared without
    /// regard to case, and `name` is the whole path.)
    DuplicateName {
        /// The name (`NAME.EXT`).
        name: Vec<u8>,
    },
    /// OS-9: `owner` uses these sectors, but the allocation bitmap says
    /// they are free, so OS-9 could give them to a new file. `first` is the
    /// first sector, `count` how many follow in a run (a cluster's sectors
    /// are together).
    SectorsMarkedFree {
        /// The first sector of the run.
        first: u32,
        /// Sectors in it.
        count: u32,
        /// What uses them.
        owner: SectorUse,
    },
    /// OS-9: two files (or one and the disk's own tables) claim the same
    /// sectors.
    SectorsShared {
        /// The first sector of the run.
        first: u32,
        /// Sectors in it.
        count: u32,
        /// The first to claim them.
        first_owner: SectorUse,
        /// The second.
        second_owner: SectorUse,
    },
    /// OS-9: marked in use in the allocation bitmap, but nothing uses them:
    /// space lost until it is freed, or reserved on purpose (a lost file's
    /// sectors look like this too: an orphaned file whose directory entry is
    /// gone). An [`Severity::Irregularity`]: it only reduces the space there is.
    SectorsUnowned {
        /// The first sector of the run.
        first: u32,
        /// Sectors in it.
        count: u32,
    },
    /// A sector the disk controller can't read: its data CRC is wrong, or
    /// it isn't on the track (or its ID field is damaged). Only a DMK image
    /// can have either, and only where the sector is part of a file, the
    /// directory or a disk table does it matter ([`Severity::Damage`]: the
    /// real system reports an I/O error reading it). In free space, or in
    /// space marked in use by no file, it is an irregularity: a bad block
    /// marked out of use, or what copy protection leaves.
    UnreadableSector {
        /// The track the sector is on.
        cylinder: u32,
        /// The side.
        side: u32,
        /// The sector number.
        sector: u32,
        /// What the sector belongs to.
        owner: SectorUse,
        /// What's wrong with it.
        why: String,
    },
    /// A departure from what the real system writes that it copes with (see
    /// [`Oddity`]); `path` is the file it is about, empty when it is about the
    /// disk. Always an [`Severity::Irregularity`], reported only by
    /// [`crate::Volume::validate_strict`].
    Odd {
        /// The file (`NAME.EXT`, or on OS-9 its path), or empty.
        path: Vec<u8>,
        /// What it is.
        oddity: Oddity,
    },
    /// OS-9: a file descriptor's count of the directory entries that name it
    /// is not the number there are. Too low is [`Severity::Damage`] (deleting
    /// one name frees the file while another still leads to it); too high only
    /// leaves the space allocated when a name is deleted, an
    /// [`Severity::Irregularity`]. (A count of 0 means a tool that doesn't keep
    /// one: see [`Oddity::LinkCountsNotKept`].)
    LinkCount {
        /// The file's path.
        path: Vec<u8>,
        /// What its descriptor says.
        recorded: u32,
        /// How many directory entries name it.
        counted: u32,
    },
}

impl Problem {
    /// Whether this is [`Severity::Damage`] or only an
    /// [`Severity::Irregularity`].
    pub fn severity(&self) -> Severity {
        match self {
            Problem::UnreadableSector {
                owner:
                    SectorUse::Free
                    | SectorUse::Unowned
                    | SectorUse::Reserved
                    | SectorUse::Boot
                    | SectorUse::Outside,
                ..
            } => Severity::Irregularity,
            // Space marked in use that no file uses only reduces the space
            // there is; nothing writes to it, so no data is at risk.
            Problem::Odd { .. } | Problem::Unowned { .. } | Problem::SectorsUnowned { .. } => {
                Severity::Irregularity
            }
            // A count that is too high only leaves a file's space allocated
            // when one name is deleted; one that is too low frees the file
            // while another name still leads to it, which loses data.
            Problem::LinkCount {
                recorded, counted, ..
            } if recorded > counted => Severity::Irregularity,
            _ => Severity::Damage,
        }
    }
}

impl fmt::Display for SectorUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SectorUse::Free => write!(f, "free"),
            SectorUse::System => write!(f, "the disk's own tables"),
            SectorUse::Boot => write!(f, "the boot file"),
            SectorUse::Reserved => write!(f, "not used by Disk BASIC"),
            SectorUse::Directory(p) if p.is_empty() => write!(f, "the directory"),
            SectorUse::Directory(p) => write!(f, "directory {}", names::to_text(p)),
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
            Problem::SectorsMarkedFree {
                first,
                count,
                owner,
            } => write!(
                f,
                "{} marked free but belong{} to {owner}",
                sectors(*first, *count),
                if *count == 1 { "s" } else { "" }
            ),
            Problem::SectorsShared {
                first,
                count,
                first_owner,
                second_owner,
            } => write!(
                f,
                "{} belong{} to both {first_owner} and {second_owner}",
                sectors(*first, *count),
                if *count == 1 { "s" } else { "" }
            ),
            Problem::SectorsUnowned { first, count } => write!(
                f,
                "{} marked in use but nothing uses {}",
                sectors(*first, *count),
                if *count == 1 { "it" } else { "them" }
            ),
            Problem::UnreadableSector {
                cylinder,
                side,
                sector,
                owner,
                why,
            } => {
                let place = match owner {
                    SectorUse::Free => "free space".to_string(),
                    SectorUse::Unowned => "space marked in use that no file uses".to_string(),
                    SectorUse::Reserved => "space the file system doesn't use".to_string(),
                    SectorUse::Outside => "space outside the file system".to_string(),
                    other => other.to_string(),
                };
                write!(
                    f,
                    "track {cylinder} sector {sector}{} can't be read ({why}); it is in {place}",
                    if *side == 0 {
                        String::new()
                    } else {
                        format!(" side {side}")
                    },
                )
            }
            Problem::Odd { path, oddity } if path.is_empty() => write!(f, "{oddity}"),
            Problem::Odd { path, oddity } => write!(f, "{}: {oddity}", names::to_text(path)),
            Problem::LinkCount {
                path,
                recorded,
                counted,
            } => write!(
                f,
                "{} says it has {recorded} link{}, but {counted} directory entr{} name{} it",
                names::to_text(path),
                if *recorded == 1 { "" } else { "s" },
                if *counted == 1 { "y" } else { "ies" },
                if *counted == 1 { "s" } else { "" },
            ),
        }
    }
}

/// Why the controller can't read the sector at this place, if it can't. A
/// missing sector is reported for a sector that matters (`owned`) or on a DMK
/// image, which records what is on the track; on a raw image that is cut
/// short, the unused end simply isn't there.
fn unreadable(
    image: &DiskImage,
    cylinder: u32,
    side: u32,
    sector: u32,
    owned: bool,
) -> Option<String> {
    reason(image.sector_info(cylinder, side, sector), image, owned)
}

/// [`unreadable`], for the sector with this index.
fn unreadable_at(image: &DiskImage, index: u32, owned: bool) -> Option<String> {
    reason(image.sector_info_at(index), image, owned)
}

fn reason(
    info: Result<crate::image::SectorInfo>,
    image: &DiskImage,
    owned: bool,
) -> Option<String> {
    match info {
        Ok(info) if !info.data_crc_ok => Some("its data CRC is wrong".into()),
        Ok(_) => None,
        Err(crate::error::Error::SectorNotFound { .. })
        | Err(crate::error::Error::SectorIndexOutOfRange { .. })
            if owned || image.records_tracks() =>
        {
            Some("it isn't on the track, or its ID field is damaged".into())
        }
        Err(_) => None,
    }
}

/// "sector 5" or "sectors 5 to 9".
fn sectors(first: u32, count: u32) -> String {
    if count == 1 {
        format!("sector {first}")
    } else {
        format!("sectors {first} to {}", first + count - 1)
    }
}

/// The index of a sector of this side, if the image has it. (A DMK
/// image of a protected disk can lack some, and a cut-short file the last.)
fn present(image: &DiskImage, side: u32, track: u32, sector: u32) -> Option<usize> {
    let index = image.index_of(track, side, sector).ok()?;
    image.read_sector_at(index).ok().map(|_| index as usize)
}

/// Check an RS-DOS disk of `granules` granules: what each sector of the
/// image is used for, in the order of the image's sectors, and the problems.
pub(crate) fn rsdos(
    image: &DiskImage,
    side: u32,
    granules: u32,
) -> Result<(Vec<SectorUse>, Vec<Problem>)> {
    let fs = RsDos::open(image, side, granules)?;
    let granules = fs.table_granules() as usize;
    let fat = fs.fat();
    let mut map = vec![SectorUse::Outside; image.sector_count() as usize];
    let mut problems = Vec::new();

    // Track 17: the FAT and directory, and the sectors nothing uses.
    for s in 1..=TRACK_SECTORS {
        if let Some(i) = present(image, side, DIR_TRACK, s) {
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
    // How many of each granule's sectors a file really uses: all nine, but for a
    // file's last granule only as many as the FAT says. The rest is slack.
    let mut used: Vec<usize> = vec![GRANULE_SECTORS; granules];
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
        if let (None, Some(&last)) = (&extent.chain.fault, extent.chain.granules.last())
            && let Some(slot) = used.get_mut(usize::from(last))
        {
            *slot = extent.chain.last_sectors;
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

    // Departures from what Disk BASIC writes that it copes with.
    for (n, entry) in entries.iter().enumerate() {
        let path = names[n].clone();
        let mut odd = |oddity| {
            problems.push(Problem::Odd {
                path: path.clone(),
                oddity,
            })
        };
        if entry.spare_used {
            odd(Oddity::SpareBytesNotZero);
        }
        if entry.file_type > 3 {
            odd(Oddity::UnusualFileType(entry.file_type));
        }
        if entry.last_bytes == 256 {
            odd(Oddity::LastSectorFull);
        }
    }
    let (slots, look_like_files) = fs.after_end()?;
    if slots > 0 {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity: Oddity::DataAfterEndMarker {
                slots,
                look_like_files,
            },
        });
    }
    if fs.fat_beyond_table_used() {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity: Oddity::FatBeyondTable,
        });
    }

    // Track 17's sectors the controller can't read.
    for s in 1..=TRACK_SECTORS {
        let owner = match s {
            FAT_SECTOR => SectorUse::System,
            s if (FIRST_DIR_SECTOR..FIRST_DIR_SECTOR + DIR_SECTORS).contains(&s) => {
                SectorUse::Directory(Vec::new())
            }
            _ => SectorUse::Reserved,
        };
        let matters = matches!(owner, SectorUse::System | SectorUse::Directory(_));
        if let Some(why) = unreadable(image, DIR_TRACK, side, s, matters) {
            problems.push(Problem::UnreadableSector {
                cylinder: DIR_TRACK,
                side: 0,
                sector: s,
                owner,
                why,
            });
        }
    }

    // Every granule's sectors.
    for g in 0..granules {
        let (track, first) = rsdos::granule_position(g as u8);
        // A sector matters if a file uses it; the slack at the end of a file's
        // last granule doesn't.
        let bad: Vec<(u32, String, bool)> = (0..GRANULE_SECTORS as u32)
            .filter_map(|s| {
                let matters = owner[g].is_some() && (s as usize) < used[g];
                unreadable(image, track, side, first + s, matters)
                    .map(|why| (first + s, why, matters))
            })
            .collect();
        let use_of = match owner[g] {
            Some(n) => SectorUse::File(names[n].clone()),
            None if fat[g] == FAT_FREE => SectorUse::Free,
            // Marked in use, no file uses it, and it holds sectors that can't
            // be read: marked out of use, as a bad block is (or reserved by
            // copy protection). That is not lost space.
            None if !bad.is_empty() => SectorUse::Unowned,
            None => {
                problems.push(Problem::Unowned { granule: g as u32 });
                SectorUse::Unowned
            }
        };
        for (sector, why, matters) in bad {
            problems.push(Problem::UnreadableSector {
                cylinder: track,
                side: 0,
                sector,
                // (Slack at the end of a file is nobody's.)
                owner: if matters {
                    use_of.clone()
                } else if owner[g].is_some() {
                    SectorUse::Unowned
                } else {
                    use_of.clone()
                },
                why,
            });
        }
        for s in 0..GRANULE_SECTORS as u32 {
            if let Some(i) = present(image, side, track, first + s) {
                map[i] = use_of.clone();
            }
        }
    }
    Ok((map, problems))
}

/// Runs of consecutive sectors with the same key, as `(first, count, key)`.
fn runs<K: PartialEq + Clone>(items: &[(u32, K)]) -> Vec<(u32, u32, K)> {
    let mut out: Vec<(u32, u32, K)> = Vec::new();
    for (sector, key) in items {
        match out.last_mut() {
            Some((first, count, k)) if *k == *key && *first + *count == *sector => *count += 1,
            _ => out.push((*sector, 1, key.clone())),
        }
    }
    out
}

/// Check an OS-9 disk: what each sector of the image is used for, in the
/// order of the image's sectors (an OS-9 sector number is its index), and
/// the problems.
pub(crate) fn os9(image: &DiskImage) -> Result<(Vec<SectorUse>, Vec<Problem>)> {
    use std::collections::{HashMap, HashSet};
    const NONE: u32 = u32::MAX;
    const SYSTEM: u32 = u32::MAX - 1;

    struct Node {
        path: Vec<u8>,
        dir: bool,
        links: u32,
        dated: bool,
    }
    let fs = Os9::open(image)?;
    let l = fs.lsn0.clone();
    let count = image.sector_count() as usize;
    // Sectors this can speak of: the disk's, and in the image.
    let limit = (l.total as usize).min(count);
    let mut problems = Vec::new();
    if count < l.total as usize {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity: Oddity::ImageShorter {
                held: count as u32,
                disk: l.total,
            },
        });
    }

    // Who owns each sector: an index into `nodes`, or SYSTEM.
    let mut owner = vec![NONE; limit];
    let mut nodes: Vec<Node> = Vec::new();
    let mut shared: Vec<(u32, (u32, u32))> = Vec::new();
    let mut claim = |owner: &mut Vec<u32>, sector: usize, who: u32| {
        if sector >= owner.len() {
            return;
        }
        match owner[sector] {
            NONE => owner[sector] = who,
            first if first != who => shared.push((sector as u32, (first, who))),
            _ => {}
        }
    };
    for s in 0..=fs.bitmap_sectors() as usize {
        claim(&mut owner, s, SYSTEM); // LSN 0 and the bitmap
    }

    // Walk the tree from the root.
    let join = |dir: &[u8], name: &[u8]| -> Vec<u8> {
        if dir.is_empty() {
            name.to_vec()
        } else {
            [dir, b"/", name].concat()
        }
    };
    let mut visited: HashMap<u32, usize> = HashMap::new();
    let mut stack: Vec<(u32, Vec<u8>, u32)> = vec![(l.dir, Vec::new(), l.dir)];
    let mut refs: HashMap<u32, u32> = HashMap::new();
    while let Some((lsn, path, parent)) = stack.pop() {
        if visited.contains_key(&lsn) {
            continue;
        }
        let fd = match fs.fd(lsn) {
            Ok(fd) => fd,
            Err(_) => {
                problems.push(Problem::Damaged {
                    path: path.clone(),
                    why: format!("its file descriptor (sector {lsn}) can't be read"),
                });
                continue;
            }
        };
        let id = nodes.len();
        nodes.push(Node {
            path: path.clone(),
            dir: fd.is_dir(),
            links: u32::from(fd.links),
            // All zeros is no date at all (a file made without a clock; a
            // root directory made by `format`, which leaves its creation
            // date zero); only a date that is something else but not a date
            // is odd.
            dated: (fd.modified == [0; 5] || fd.modified_time().is_some())
                && (fd.created == [0; 3] || fd.created_time().is_some()),
        });
        visited.insert(lsn, id);
        let damaged = |why: String| Problem::Damaged {
            path: path.clone(),
            why,
        };
        claim(&mut owner, lsn as usize, id as u32);
        for seg in &fd.segments {
            let end = u64::from(seg.lsn) + u64::from(seg.count);
            if end > u64::from(l.total) {
                problems.push(damaged(format!(
                    "a segment (sectors {} to {}) runs past the end of the disk",
                    seg.lsn,
                    end.saturating_sub(1)
                )));
            } else if end > count as u64 {
                problems.push(damaged(format!(
                    "a segment (sectors {} to {}) lies beyond the end of the image",
                    seg.lsn,
                    end.saturating_sub(1)
                )));
            }
            for s in seg.lsn..seg.lsn.saturating_add(seg.count).min(limit as u32) {
                claim(&mut owner, s as usize, id as u32);
            }
        }
        if u64::from(fd.size) > fd.sectors() * os9::SECTOR as u64 {
            problems.push(damaged(format!(
                "its size is {} bytes, but its segments hold {}",
                fd.size,
                fd.sectors() * os9::SECTOR as u64
            )));
        }
        if fd.is_dir() {
            if fd.size % 32 != 0 {
                problems.push(damaged(format!(
                    "its size ({}) isn't a whole number of directory entries",
                    fd.size
                )));
            }
            let Ok(entries) = fs.entries(&fd) else {
                problems.push(damaged("its entries can't be read".into()));
                continue;
            };
            match entries.as_slice() {
                [dotdot, dot, ..] if dotdot.name == b".." && dot.name == b"." => {
                    if dot.fd != lsn {
                        problems.push(damaged(format!(
                            "its . names sector {}, not itself",
                            dot.fd
                        )));
                    }
                    if dotdot.fd != parent {
                        problems.push(damaged(format!(
                            "its .. names sector {}, not its parent's ({parent})",
                            dotdot.fd
                        )));
                    }
                }
                _ => problems.push(damaged("its first entries aren't .. and .".into())),
            }
            let mut names = HashSet::new();
            for item in entries.iter().filter(|e| e.name != b"." && e.name != b"..") {
                let child = join(&path, &item.name);
                if !names.insert(item.name.to_ascii_lowercase()) {
                    problems.push(Problem::DuplicateName {
                        name: child.clone(),
                    });
                }
                *refs.entry(item.fd).or_insert(0) += 1;
                stack.push((item.fd, child, lsn));
            }
        }
    }

    // Link counts (0 means none is kept; the root's is 1 or 2).
    let mut not_kept = 0;
    for (&lsn, &id) in &visited {
        let n = &nodes[id];
        let counted = refs.get(&lsn).copied().unwrap_or(0);
        if n.links == 0 {
            not_kept += 1;
        } else if !(n.links == counted || (lsn == l.dir && (n.links == 1 || n.links == 2))) {
            problems.push(Problem::LinkCount {
                path: n.path.clone(),
                recorded: n.links,
                counted,
            });
        }
    }
    // Departures OS-9 copes with (each tried on the real thing).
    let mut odd = |oddity| {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity,
        })
    };
    if not_kept > 0 {
        odd(Oddity::LinkCountsNotKept { files: not_kept });
    }
    let undated = nodes.iter().filter(|n| !n.dated).count() as u32;
    if undated > 0 {
        odd(Oddity::InvalidFileDates { files: undated });
    }
    // (All zeros is no date at all, as for a file.)
    if l.created != [0; 5]
        && Timestamp::new(
            1900 + u16::from(l.created[0]),
            l.created[1],
            l.created[2],
            l.created[3],
            l.created[4],
            0,
        )
        .is_err()
    {
        odd(Oddity::InvalidDiskDate);
    }
    if l.tks != l.spt {
        odd(Oddity::TrackSizeDiffers {
            tks: l.tks,
            spt: l.spt,
        });
    }
    let covered_sectors = fs.mapped_clusters() * l.cluster;
    if covered_sectors < l.total {
        odd(Oddity::BitmapShort {
            covered: covered_sectors,
            disk: l.total,
        });
    }
    if l.format & 0xF8 != 0 {
        odd(Oddity::UnknownFormatBits(l.format & 0xF8));
    }

    // What every sector is, against the allocation bitmap.
    let bitmap = fs.bitmap()?;
    let covered = fs.mapped_clusters();
    // The boot file LSN 0 names, and the boot track: cylinder 34, side 0.
    let boot = if l.boot != 0 {
        l.boot..l.boot + l.boot_size.div_ceil(os9::SECTOR as u32)
    } else {
        0..0
    };
    let sides = 1 + u32::from(l.format & 1);
    let boot_track = 34 * sides * l.spt..(34 * sides + 1) * l.spt;
    let use_of = |who: u32| -> SectorUse {
        if who == SYSTEM {
            SectorUse::System
        } else {
            let n = &nodes[who as usize];
            if n.dir {
                SectorUse::Directory(n.path.clone())
            } else {
                SectorUse::File(n.path.clone())
            }
        }
    };
    let mut map = vec![SectorUse::Outside; count];
    let mut marked_free: Vec<(u32, u32)> = Vec::new();
    let mut unowned: Vec<(u32, ())> = Vec::new();
    let mut unreadable_sectors: Vec<(u32, SectorUse, String)> = Vec::new();
    for s in 0..limit {
        let present = image.read_sector_at(s as u32).is_ok();
        let cluster = s as u32 / l.cluster;
        let bit = (cluster < covered)
            .then(|| bitmap[(cluster / 8) as usize] & (0x80 >> (cluster % 8)) != 0);
        let kind = match (owner[s], bit) {
            (NONE, None) => SectorUse::Reserved,
            (NONE, Some(false)) => SectorUse::Free,
            (NONE, Some(true))
                if boot.contains(&(s as u32)) || boot_track.contains(&(s as u32)) =>
            {
                SectorUse::Boot
            }
            (NONE, Some(true)) => {
                unowned.push((s as u32, ()));
                SectorUse::Unowned
            }
            (who, Some(false)) => {
                marked_free.push((s as u32, who));
                use_of(who)
            }
            (who, _) => use_of(who),
        };
        // A sector the controller can't read. In space nothing uses that is
        // marked in use, it is a bad block marked out of use (or protection),
        // not lost space.
        if let Some(why) = unreadable_at(image, s as u32, owner[s] != NONE) {
            if kind == SectorUse::Unowned {
                unowned.pop();
            }
            unreadable_sectors.push((s as u32, kind.clone(), why));
        }
        if present {
            map[s] = kind;
        }
    }
    for (s, owner, why) in unreadable_sectors {
        let (cylinder, side, sector) = image.coordinates(s)?;
        problems.push(Problem::UnreadableSector {
            cylinder,
            side,
            sector,
            owner,
            why,
        });
    }
    for (first, count, who) in runs(&marked_free) {
        problems.push(Problem::SectorsMarkedFree {
            first,
            count,
            owner: use_of(who),
        });
    }
    for (first, count, (a, b)) in runs(&shared) {
        problems.push(Problem::SectorsShared {
            first,
            count,
            first_owner: use_of(a),
            second_owner: use_of(b),
        });
    }
    for (first, count, ()) in runs(&unowned) {
        problems.push(Problem::SectorsUnowned { first, count });
    }
    Ok((map, problems))
}

/// Check a DragonDOS disk: what each sector of the image is used for (the
/// image's sector index is the LSN), and the problems. The copy of the
/// directory track is shown as the directory track is.
pub(crate) fn dragondos(image: &DiskImage) -> Result<(Vec<SectorUse>, Vec<Problem>)> {
    use crate::dragondos as dd;
    const NONE: usize = usize::MAX;
    const SYSTEM: usize = usize::MAX - 1;
    const DIRECTORY: usize = usize::MAX - 2;

    let fs = dd::DragonDos::open(image)?;
    let count = image.sector_count() as usize;
    let mut problems = Vec::new();
    if (count as u32) < fs.tracks * fs.spt {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity: Oddity::ImageShorter {
                held: count as u32,
                disk: fs.tracks * fs.spt,
            },
        });
    }
    let limit = (fs.total as usize).min(count);

    // The directory track and its copy.
    let mut owner = vec![NONE; count];
    let mut copy_differs = false;
    for (base, is_copy) in [(fs.dir_lsn, false), (fs.backup_lsn(), true)] {
        for n in 0..dd::TRACK_SECTORS {
            let lsn = (base + n) as usize;
            if lsn < count {
                owner[lsn] = if n < 2 { SYSTEM } else { DIRECTORY };
            }
            if is_copy {
                let (a, b) = (
                    image.read_sector_at(fs.dir_lsn + n),
                    image.read_sector_at(base + n),
                );
                copy_differs |= matches!((a, b), (Ok(a), Ok(b)) if a != b);
            }
        }
    }
    if copy_differs {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity: Oddity::DirectoryCopyDiffers,
        });
    }

    // The files.
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut shared: Vec<(u32, (usize, usize))> = Vec::new();
    let entries = fs.entries()?;
    let mut seen_names = std::collections::HashSet::new();
    for e in &entries {
        let name = e.file_name();
        if !seen_names.insert((e.name, e.ext)) {
            problems.push(Problem::DuplicateName { name: name.clone() });
        }
        let id = names.len();
        names.push(name.clone());
        let chain = fs.chain(e);
        if chain.fault {
            problems.push(Problem::Damaged {
                path: name.clone(),
                why: "its entries or extents don't add up (a loop, a slot or sectors past the disk, or a continuation entry that isn't one)".into(),
            });
        }
        for x in &chain.extents {
            for lsn in x.lsn..x.lsn + x.count {
                let lsn = lsn as usize;
                if lsn >= limit {
                    continue;
                }
                match owner[lsn] {
                    NONE => owner[lsn] = id,
                    other if other == id => {}
                    other => shared.push((lsn as u32, (other, id))),
                }
            }
        }
    }
    // Entries past the end marker, which DragonDOS never reads.
    let mut hidden = 0u32;
    let mut look_like_files = 0u32;
    let mut past_end = false;
    for index in 0..dd::MAX_ENTRIES {
        let e = fs.entry(index)?;
        if past_end && !e.is_deleted() {
            hidden += 1;
            look_like_files += u32::from(!e.is_continuation() && e.name[0] != 0);
        }
        past_end |= e.is_end();
    }
    if hidden > 0 {
        problems.push(Problem::Odd {
            path: Vec::new(),
            oddity: Oddity::DataAfterEndMarker {
                slots: hidden,
                look_like_files,
            },
        });
    }

    let use_of = |who: usize| match who {
        NONE => SectorUse::Unowned,
        SYSTEM => SectorUse::System,
        DIRECTORY => SectorUse::Directory(Vec::new()),
        id => SectorUse::File(names[id].clone()),
    };
    let mut map = vec![SectorUse::Outside; count];
    let mut marked_free = Vec::new();
    let mut unowned = Vec::new();
    let mut unreadable_sectors = Vec::new();
    for s in 0..count {
        let present = image.read_sector_at(s as u32).is_ok();
        let bit = (s < limit).then(|| fs.is_free(s as u32)).transpose()?;
        let kind = match (owner[s], bit) {
            (NONE, None) => SectorUse::Outside,
            (NONE, Some(true)) => SectorUse::Free,
            (NONE, Some(false)) => {
                unowned.push((s as u32, ()));
                SectorUse::Unowned
            }
            (who, Some(true)) if who != SYSTEM && who != DIRECTORY => {
                marked_free.push((s as u32, who));
                use_of(who)
            }
            (who, _) => use_of(who),
        };
        if let Some(why) = unreadable_at(image, s as u32, owner[s] != NONE) {
            if kind == SectorUse::Unowned {
                unowned.pop();
            }
            unreadable_sectors.push((s as u32, kind.clone(), why));
        }
        if present {
            map[s] = kind;
        }
    }
    for (s, owner, why) in unreadable_sectors {
        let (cylinder, side, sector) = image.coordinates(s)?;
        problems.push(Problem::UnreadableSector {
            cylinder,
            side,
            sector,
            owner,
            why,
        });
    }
    for (first, count, who) in runs(&marked_free) {
        problems.push(Problem::SectorsMarkedFree {
            first,
            count,
            owner: use_of(who),
        });
    }
    for (first, count, (a, b)) in runs(&shared) {
        problems.push(Problem::SectorsShared {
            first,
            count,
            first_owner: use_of(a),
            second_owner: use_of(b),
        });
    }
    for (first, count, ()) in runs(&unowned) {
        problems.push(Problem::SectorsUnowned { first, count });
    }
    Ok((map, problems))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Container;
    use crate::volume::{FileType, Layout, Volume, WriteOptions};

    fn disk() -> Volume {
        let mut vol = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        vol.write(
            "A.DAT",
            &[1; 3000],
            &WriteOptions::rsdos(FileType::Data, true),
        )
        .unwrap(); // granules 32, 33
        vol.write("B.DAT", b"b", &WriteOptions::rsdos(FileType::Data, true))
            .unwrap(); // 34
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
        forty
            .write("A.DAT", b"a", &WriteOptions::rsdos(FileType::Data, true))
            .unwrap();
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
        // Lost space only reduces the space there is, and nothing writes to
        // it: an irregularity, not damage.
        let vol = with_fat(&disk(), |fat| fat[10] = 0xC1);
        assert!(vol.validate().unwrap().is_empty());
        let strict = vol.validate_strict().unwrap();
        assert_eq!(strict, [Problem::Unowned { granule: 10 }]);
        assert_eq!(strict[0].severity(), Severity::Irregularity);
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

    // -- OS-9 -------------------------------------------------------------

    use crate::os9::tests::{Node, build};

    fn os9_disk() -> DiskImage {
        build(vec![
            ("hello", Node::File(b"hello, world".to_vec(), 0x0B, 1)),
            (
                "Games",
                Node::Dir(vec![
                    (
                        "Big",
                        Node::File((0..1000u32).map(|i| (i % 251) as u8).collect(), 0x0B, 3),
                    ),
                    (
                        "deep",
                        Node::Dir(vec![("x", Node::File(b"x".to_vec(), 0x03, 1))]),
                    ),
                ]),
            ),
        ])
    }

    /// Change a sector of a disk.
    fn edit(image: &mut DiskImage, lsn: u32, change: impl FnOnce(&mut [u8])) {
        let mut bytes = image.sector_at(lsn).unwrap().to_vec();
        change(&mut bytes);
        image.write_sector_at(lsn, &bytes).unwrap();
    }

    fn problems(image: DiskImage) -> Vec<Problem> {
        Volume::open(image).unwrap().validate().unwrap()
    }

    /// Where a file's descriptor is, by path.
    fn fd_of(image: &DiskImage, path: &str) -> u32 {
        Volume::open(image.clone())
            .unwrap()
            .entry(path)
            .unwrap()
            .descriptor
            .unwrap()
    }

    #[test]
    fn a_sound_os9_disk_has_no_problems() {
        let image = os9_disk();
        assert!(problems(image.clone()).is_empty());
        let vol = Volume::open(image).unwrap();
        let map = vol.sector_map().unwrap();
        assert_eq!(map.len(), 630);
        assert_eq!(map[0], SectorUse::System);
        assert_eq!(map[1], SectorUse::System); // the bitmap
        assert_eq!(map[2], SectorUse::Directory(vec![])); // the root's descriptor
        // The boot track is marked in use and belongs to nothing.
        assert_eq!(map[612], SectorUse::Boot);
        assert_eq!(map[629], SectorUse::Boot);
        let at = |path: &str| vol.entry(path).unwrap().descriptor.unwrap() as usize;
        assert_eq!(map[at("hello")], SectorUse::File(b"hello".to_vec()));
        assert_eq!(map[at("games")], SectorUse::Directory(b"Games".to_vec()));
        assert_eq!(
            map[at("games/deep/x")],
            SectorUse::File(b"Games/deep/x".to_vec())
        );
        let free = map.iter().filter(|u| **u == SectorUse::Free).count() as u32;
        assert_eq!(free, vol.free_sectors().unwrap());
    }

    #[test]
    fn os9_sectors_marked_free_but_used_or_used_by_nothing() {
        let mut image = os9_disk();
        let big = fd_of(&image, "games/big");
        let first = {
            let v = Volume::open(image.clone()).unwrap();
            let fd = v.entry("games/big").unwrap();
            assert_eq!(fd.descriptor, Some(big));
            big
        };
        // Free the file's descriptor sector in the bitmap.
        edit(&mut image, 1, |b| {
            b[first as usize / 8] &= !(0x80 >> (first % 8))
        });
        let found = problems(image);
        assert_eq!(
            found,
            [Problem::SectorsMarkedFree {
                first,
                count: 1,
                owner: SectorUse::File(b"Games/Big".to_vec())
            }]
        );
        assert_eq!(
            found[0].to_string(),
            format!("sector {first} marked free but belongs to file Games/Big")
        );

        // Ten sectors in a row marked in use that nothing uses: one run.
        let mut image = os9_disk();
        edit(&mut image, 1, |b| {
            for s in 400..410usize {
                b[s / 8] |= 0x80 >> (s % 8);
            }
        });
        // (Space marked in use that nothing uses is an irregularity.)
        assert!(problems(image.clone()).is_empty());
        let found = Volume::open(image).unwrap().validate_strict().unwrap();
        assert_eq!(
            found,
            [Problem::SectorsUnowned {
                first: 400,
                count: 10
            }]
        );
        assert_eq!(found[0].severity(), Severity::Irregularity);
        assert_eq!(
            found[0].to_string(),
            "sectors 400 to 409 marked in use but nothing uses them"
        );
    }

    #[test]
    fn os9_files_sharing_sectors() {
        let mut image = os9_disk();
        let hello = fd_of(&image, "hello");
        let deep_x = fd_of(&image, "games/deep/x");
        // x's data is made to be hello's sector.
        let hello_data = {
            let fd = image.sector_at(hello).unwrap().to_vec();
            [fd[16], fd[17], fd[18]]
        };
        edit(&mut image, deep_x, |b| {
            b[16..19].copy_from_slice(&hello_data)
        });
        let found = Volume::open(image).unwrap().validate_strict().unwrap();
        let shared = found
            .iter()
            .find(|p| matches!(p, Problem::SectorsShared { .. }))
            .expect("a shared sector");
        let Problem::SectorsShared {
            count,
            first_owner,
            second_owner,
            ..
        } = shared
        else {
            unreachable!()
        };
        assert_eq!(*count, 1);
        assert_ne!(first_owner, second_owner);
        // (x's own sector is now used by nothing.)
        assert!(
            found
                .iter()
                .any(|p| matches!(p, Problem::SectorsUnowned { .. }))
        );
    }

    #[test]
    fn os9_damaged_files_and_directories() {
        // A size no segment holds.
        let mut image = os9_disk();
        let hello = fd_of(&image, "hello");
        edit(&mut image, hello, |b| {
            b[9..13].copy_from_slice(&5000u32.to_be_bytes())
        });
        assert!(problems(image).contains(&Problem::Damaged {
            path: b"hello".to_vec(),
            why: "its size is 5000 bytes, but its segments hold 256".into()
        }));
        // A segment off the end of the disk.
        let mut image = os9_disk();
        edit(&mut image, hello, |b| {
            b[16..19].copy_from_slice(&[0, 0x02, 0x70]); // sector 624
            b[19..21].copy_from_slice(&[0, 20]);
        });
        assert!(problems(image).iter().any(|p| matches!(p,
            Problem::Damaged { path, why } if path == b"hello" && why.contains("past the end of the disk"))));
        // A directory whose . names another sector, and one whose .. does.
        let mut image = os9_disk();
        let games = fd_of(&image, "games");
        let games_data = u32::from_be_bytes([
            0,
            image.sector_at(games).unwrap()[16],
            image.sector_at(games).unwrap()[17],
            image.sector_at(games).unwrap()[18],
        ]);
        edit(&mut image, games_data, |b| {
            b[32 + 29..32 + 32].copy_from_slice(&[0, 0, 9])
        }); // "."
        edit(&mut image, games_data, |b| {
            b[29..32].copy_from_slice(&[0, 0, 9])
        }); // ".."
        let found = problems(image);
        assert!(
            found
                .iter()
                .any(|p| matches!(p, Problem::Damaged { path, why }
            if path == b"Games" && why.contains("its . names sector 9")))
        );
        assert!(
            found
                .iter()
                .any(|p| matches!(p, Problem::Damaged { path, why }
            if path == b"Games" && why.contains("its .. names sector 9")))
        );
    }

    #[test]
    fn os9_names_that_differ_only_in_case_and_link_counts() {
        let mut image = os9_disk();
        // Make the entry "hello" read "GAMES": the same name as another, in other case.
        let root_data = {
            let fd = image.sector_at(2).unwrap();
            u32::from_be_bytes([0, fd[16], fd[17], fd[18]])
        };
        edit(&mut image, root_data, |b| {
            let at = 2 * 32; // after .. and .
            b[at..at + 29].fill(0);
            b[at..at + 5].copy_from_slice(b"GAMES");
            b[at + 4] |= 0x80;
        });
        // (The later of the two is the one reported.)
        assert!(problems(image).contains(&Problem::DuplicateName {
            name: b"Games".to_vec()
        }));

        // A link count of 5 on a file with one name is wrong, but only leaves
        // the file's space allocated when its name is deleted (tried on real
        // OS-9): an irregularity, not damage.
        let mut image = os9_disk();
        let hello = fd_of(&image, "hello");
        edit(&mut image, hello, |b| b[8] = 5);
        let (default, strict) = both(image.clone());
        assert!(default.is_empty(), "{default:?}");
        let count = Problem::LinkCount {
            path: b"hello".to_vec(),
            recorded: 5,
            counted: 1,
        };
        assert_eq!(strict, std::slice::from_ref(&count));
        assert_eq!(count.severity(), Severity::Irregularity);
        assert_eq!(
            count.to_string(),
            "hello says it has 5 links, but 1 directory entry names it"
        );
        // 0 means the tool that wrote the disk keeps none (DriveWire, Becker):
        // an irregularity too, reported once for all such files.
        edit(&mut image, hello, |b| b[8] = 0);
        let (default, strict) = both(image);
        assert!(default.is_empty());
        assert_eq!(
            odd(&strict),
            [(Vec::new(), Oddity::LinkCountsNotKept { files: 1 })]
        );

        // Too low is damage: a second name leads to a file whose count is 1,
        // so deleting either name frees it while the other still points at it.
        let mut image = os9_disk();
        let hello = fd_of(&image, "hello");
        let root_data = {
            let fd = image.sector_at(2).unwrap();
            u32::from_be_bytes([0, fd[16], fd[17], fd[18]])
        };
        edit(&mut image, 2, |b| {
            b[9..13].copy_from_slice(&160u32.to_be_bytes())
        }); // a fifth entry
        edit(&mut image, root_data, |b| {
            let at = 4 * 32;
            b[at..at + 5].copy_from_slice(b"again");
            b[at + 4] |= 0x80;
            b[at + 29..at + 32].copy_from_slice(&hello.to_be_bytes()[1..]);
        });
        let (default, _) = both(image);
        // (Reported under whichever name the walk met first.)
        assert!(
            matches!(default.as_slice(), [Problem::LinkCount { path, recorded: 1, counted: 2 }]
                if path == b"hello" || path == b"again"),
            "{default:?}"
        );
        assert_eq!(default[0].severity(), Severity::Damage);
    }

    // -- Unreadable sectors, and what they mean -----------------------------

    use crate::image::Crc;

    /// An RS-DOS DMK disk with A.DAT (granules 32 and 33, track 16, the
    /// last with 3 of its 9 sectors used).
    fn dmk_rsdos() -> DiskImage {
        let mut vol = Volume::format(Layout::RsDos35, Container::Dmk).unwrap();
        vol.write(
            "A.DAT",
            &[1; 3000],
            &WriteOptions::rsdos(FileType::Data, true),
        )
        .unwrap();
        vol.into_image()
    }

    /// The same sector, with a wrong data CRC.
    fn spoil(mut image: DiskImage, track: u32, sector: u32) -> DiskImage {
        let data = image.read_sector(track, 0, sector).unwrap().into_owned();
        image
            .write_sector_crc(track, 0, sector, &data, Crc::Set(0xDEAD))
            .unwrap();
        image
    }

    fn both(image: DiskImage) -> (Vec<Problem>, Vec<Problem>) {
        let vol = Volume::open(image).unwrap();
        (vol.validate().unwrap(), vol.validate_strict().unwrap())
    }

    #[test]
    fn a_bad_sector_in_a_file_is_damage() {
        assert_eq!(both(dmk_rsdos()), (vec![], vec![]));
        let (default, strict) = both(spoil(dmk_rsdos(), 16, 1));
        let bad = Problem::UnreadableSector {
            cylinder: 16,
            side: 0,
            sector: 1,
            owner: SectorUse::File(b"A.DAT".to_vec()),
            why: "its data CRC is wrong".into(),
        };
        assert_eq!(default, std::slice::from_ref(&bad));
        assert_eq!(strict, std::slice::from_ref(&bad));
        assert_eq!(bad.severity(), Severity::Damage);
        assert_eq!(
            bad.to_string(),
            "track 16 sector 1 can't be read (its data CRC is wrong); it is in file A.DAT"
        );
        // So is one in the FAT or the directory, which Disk BASIC can't do without.
        for sector in [2, 3] {
            let (default, _) = both(spoil(dmk_rsdos(), 17, sector));
            assert_eq!(default.len(), 1, "track 17 sector {sector}");
            assert_eq!(default[0].severity(), Severity::Damage);
        }
    }

    #[test]
    fn a_bad_sector_nobody_uses_is_only_an_irregularity() {
        // In free space, and in the unused end of a file's last granule.
        for (track, sector, place) in [
            (0, 1, "free space"),
            (16, 16, "space marked in use that no file uses"),
        ] {
            let (default, strict) = both(spoil(dmk_rsdos(), track, sector));
            assert!(
                default.is_empty(),
                "track {track} sector {sector}: {default:?}"
            );
            assert_eq!(strict.len(), 1);
            assert_eq!(strict[0].severity(), Severity::Irregularity);
            assert!(strict[0].to_string().ends_with(place), "{}", strict[0]);
        }
        // Track 17's sectors Disk BASIC doesn't use.
        let (default, strict) = both(spoil(dmk_rsdos(), 17, 12));
        assert!(default.is_empty() && strict.len() == 1);
    }

    #[test]
    fn a_granule_marked_in_use_by_no_file_is_an_irregularity() {
        // Granule 10 (track 5) marked in use, though no file uses it.
        let mark = |mut image: DiskImage| {
            let mut fat = image.read_sector(17, 0, 2).unwrap().into_owned();
            fat[10] = 0xC1;
            image.write_sector(17, 0, 2, &fat).unwrap();
            image
        };
        // With every sector readable it is lost space or a reservation; with
        // a sector that can't be read it is a bad block marked out of use (or
        // protection). Neither puts data at risk: both are irregularities, and
        // the second is told apart because it shows it was done on purpose.
        let (default, strict) = both(mark(dmk_rsdos()));
        assert!(default.is_empty());
        assert_eq!(strict, [Problem::Unowned { granule: 10 }]);
        let (default, strict) = both(spoil(mark(dmk_rsdos()), 5, 3));
        assert!(default.is_empty(), "{default:?}");
        assert_eq!(strict.len(), 1);
        assert_eq!(strict[0].severity(), Severity::Irregularity);
        // And the map still says what the granule is.
        let vol = Volume::open(spoil(mark(dmk_rsdos()), 5, 3)).unwrap();
        assert_eq!(vol.sector_map().unwrap()[5 * 18], SectorUse::Unowned);
    }

    #[test]
    fn a_sector_missing_from_a_dmk_track_is_unreadable_too() {
        // Track 3 of a blank disk, with its last sector's pointer removed.
        let mut bytes = dmk_rsdos().to_bytes();
        let at = 16 + 3 * 6400 + 2 * 17;
        bytes[at] = 0;
        bytes[at + 1] = 0;
        let (default, strict) = both(DiskImage::from_bytes(&bytes).unwrap());
        assert!(default.is_empty());
        assert_eq!(strict.len(), 1);
        assert!(
            strict[0].to_string().contains("isn't on the track"),
            "{}",
            strict[0]
        );
    }

    /// An OS-9 disk as a DMK image.
    fn dmk_os9() -> DiskImage {
        let raw = os9_disk();
        let mut image = DiskImage::new(Container::Dmk, 35, 1, 18, 256).unwrap();
        for s in 0..raw.sector_count() {
            image.write_sector_at(s, raw.sector_at(s).unwrap()).unwrap();
        }
        image
    }

    fn spoil_at(mut image: DiskImage, lsn: u32) -> DiskImage {
        let data = image.read_sector_at(lsn).unwrap().into_owned();
        let (c, s, n) = image.coordinates(lsn).unwrap();
        image
            .write_sector_crc(c, s, n, &data, Crc::Set(0xDEAD))
            .unwrap();
        image
    }

    #[test]
    fn os9_bad_sectors_follow_the_same_rule() {
        assert_eq!(both(dmk_os9()), (vec![], vec![]));
        // In a file (hello's descriptor is wherever it is).
        let hello = fd_of(&dmk_os9(), "hello");
        let (default, _) = both(spoil_at(dmk_os9(), hello));
        assert_eq!(default.len(), 1);
        assert_eq!(default[0].severity(), Severity::Damage);
        // In free space, and on the boot track: only an irregularity.
        for lsn in [500, 615] {
            let (default, strict) = both(spoil_at(dmk_os9(), lsn));
            assert!(default.is_empty(), "sector {lsn}: {default:?}");
            assert_eq!(strict.len(), 1, "sector {lsn}");
            assert_eq!(strict[0].severity(), Severity::Irregularity);
        }
        // Marked in use but used by nothing: lost space if readable, a bad
        // block marked out of use if not; an irregularity either way.
        let lost = 400usize; // its bit in the bitmap: byte 50, the top bit
        let mark = |mut image: DiskImage| {
            edit(&mut image, 1, |b| b[lost / 8] |= 0x80 >> (lost % 8));
            image
        };
        let (default, strict) = both(mark(dmk_os9()));
        assert!(default.is_empty());
        assert_eq!(
            strict,
            [Problem::SectorsUnowned {
                first: 400,
                count: 1
            }]
        );
        let (default, strict) = both(spoil_at(mark(dmk_os9()), 400));
        assert!(default.is_empty(), "{default:?}");
        assert_eq!(strict.len(), 1);
        let (c, n) = (400 / 18, 400 % 18 + 1);
        assert!(
            matches!(&strict[0], Problem::UnreadableSector { cylinder, side: 0, sector, owner: SectorUse::Unowned, .. }
            if (*cylinder, *sector) == (c, n))
        );
    }

    // -- Oddities ------------------------------------------------------------

    fn odd(problems: &[Problem]) -> Vec<(Vec<u8>, Oddity)> {
        problems
            .iter()
            .filter_map(|p| match p {
                Problem::Odd { path, oddity } => Some((path.clone(), oddity.clone())),
                _ => None,
            })
            .collect()
    }

    fn raw_rsdos() -> DiskImage {
        let mut vol = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        vol.write(
            "A.DAT",
            b"some text\r",
            &WriteOptions::rsdos(FileType::Data, true),
        )
        .unwrap();
        vol.into_image()
    }

    /// Change a byte of the first directory entry or the FAT of an RS-DOS disk.
    fn poke(mut image: DiskImage, sector: u32, at: usize, bytes: &[u8]) -> DiskImage {
        let mut data = image.read_sector(17, 0, sector).unwrap().into_owned();
        data[at..at + bytes.len()].copy_from_slice(bytes);
        image.write_sector(17, 0, sector, &data).unwrap();
        image
    }

    #[test]
    fn rsdos_oddities_are_irregularities_of_the_strict_check_only() {
        assert_eq!(both(raw_rsdos()), (vec![], vec![]));
        let a = b"A.DAT".to_vec();
        for (image, expect) in [
            (
                poke(raw_rsdos(), 3, 20, &[0xA5; 4]),
                (a.clone(), Oddity::SpareBytesNotZero),
            ),
            (
                poke(raw_rsdos(), 3, 11, &[5]),
                (a.clone(), Oddity::UnusualFileType(5)),
            ),
            // The last sector recorded as full (one sector, FAT byte $C1, 256 bytes).
            (
                poke(poke(raw_rsdos(), 3, 14, &[1, 0]), 2, 32, &[0xC1]),
                (a.clone(), Oddity::LastSectorFull),
            ),
            (
                poke(raw_rsdos(), 2, 100, &[0x55; 3]),
                (Vec::new(), Oddity::FatBeyondTable),
            ),
            (
                poke(raw_rsdos(), 3, 5 * 32, &[0x01, 0x02]),
                (
                    Vec::new(),
                    Oddity::DataAfterEndMarker {
                        slots: 1,
                        look_like_files: 0,
                    },
                ),
            ),
        ] {
            let (default, strict) = both(image);
            assert!(default.is_empty(), "{expect:?}: {default:?}");
            assert_eq!(odd(&strict), std::slice::from_ref(&expect), "{expect:?}");
            assert_eq!(strict[0].severity(), Severity::Irregularity);
        }
        // Something after the end marker that looks like a file Disk BASIC can't see.
        let mut image = raw_rsdos();
        let entry = image.read_sector(17, 0, 3).unwrap()[..32].to_vec();
        image = poke(image, 3, 5 * 32, &entry);
        let (default, strict) = both(image);
        // (The copy shares A.DAT's granule, which is a different matter.)
        assert!(default.iter().all(|p| !matches!(p, Problem::Odd { .. })));
        assert!(odd(&strict).contains(&(
            Vec::new(),
            Oddity::DataAfterEndMarker {
                slots: 1,
                look_like_files: 1
            }
        )));
        assert_eq!(
            Problem::Odd {
                path: a,
                oddity: Oddity::UnusualFileType(5)
            }
            .to_string(),
            "A.DAT: its file type is 5, not 0 to 3"
        );
    }

    #[test]
    fn an_image_shorter_than_its_disk_is_an_irregularity() {
        let raw = os9_disk();
        let bytes = raw.to_bytes();
        // Everything past the first 600 sectors is missing: the boot track, which
        // nothing uses, so nothing else is wrong.
        let short = DiskImage::from_bytes(&bytes[..600 * 256]).unwrap();
        let (default, strict) = both(short);
        assert!(default.is_empty(), "{default:?}");
        assert_eq!(
            odd(&strict),
            [(
                Vec::new(),
                Oddity::ImageShorter {
                    held: 600,
                    disk: 630
                }
            )]
        );
        assert_eq!(
            strict[0].to_string(),
            "the image holds 600 sectors of the disk's 630"
        );
    }
}
