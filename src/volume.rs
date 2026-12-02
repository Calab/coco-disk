//! [`Volume`]: a disk image and the file system on it, for listing and
//! reading (and, soon, changing) files.

use std::ops::Range;

use crate::error::{Error, Result};
use crate::image::DiskImage;
use crate::names;
use crate::rsdos::{self, GRANULE_BYTES, RsDos};

/// The file systems this crate knows of.
///
/// | | |
/// |---|---|
/// | [`RsDos`](FileSystem::RsDos) | Disk BASIC: read now, write soon |
/// | [`Os9`](FileSystem::Os9), [`DragonDos`](FileSystem::DragonDos) | Recognised, but sectors only so far |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileSystem {
    /// RS-DOS, the Disk BASIC of the Tandy Color Computer.
    RsDos,
    /// OS-9 (RBF), recognised but not supported yet: only the image's
    /// sectors can be used.
    Os9,
    /// DragonDOS, recognised but not supported yet: like
    /// [`FileSystem::Os9`].
    DragonDos,
    /// No file system this crate knows (or none at all): only the image's
    /// sectors can be used, and the file calls give [`Error::Unsupported`].
    Raw,
}

/// What a file system can do, from [`FileSystem::features`] or
/// [`Volume::features`], e.g. to show only the buttons that work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Features {
    /// Files at all (list, read): false for [`FileSystem::Raw`] and the
    /// file systems that are recognised only.
    pub files: bool,
    /// Directories: paths with `/`.
    pub directories: bool,
    /// Locked (read-only) files.
    pub locking: bool,
    /// Dates on files.
    pub dates: bool,
    /// A volume name.
    pub volume_name: bool,
    /// The most entries the directory holds, if there's a fixed limit (72
    /// on RS-DOS).
    pub max_entries: Option<u32>,
}

impl FileSystem {
    /// What it can do.
    ///
    /// ```
    /// use coco_disk::FileSystem;
    ///
    /// let can = FileSystem::RsDos.features();
    /// assert!(can.files && !can.directories);
    /// assert_eq!(can.max_entries, Some(72));
    /// assert!(!FileSystem::Os9.features().files); // recognised, not supported
    /// ```
    pub fn features(self) -> Features {
        Features {
            files: self == FileSystem::RsDos,
            directories: false,
            locking: false,
            dates: false,
            volume_name: false,
            max_entries: (self == FileSystem::RsDos).then_some(72),
        }
    }

    /// Its name, to show: `"RS-DOS"`, `"OS-9"`, `"DragonDOS"` or `"raw"`.
    pub fn name(self) -> &'static str {
        match self {
            FileSystem::RsDos => "RS-DOS",
            FileSystem::Os9 => "OS-9",
            FileSystem::DragonDos => "DragonDOS",
            FileSystem::Raw => "raw",
        }
    }
}

/// Is a directory entry a file or a directory?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryKind {
    /// A file.
    File,
    /// Only on file systems with directories (OS-9).
    Directory,
}

/// What an RS-DOS file holds, from its directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileType {
    /// A BASIC program.
    Basic,
    /// Data for a BASIC program.
    Data,
    /// A machine-language program.
    MachineCode,
    /// A text-editor source file.
    Text,
    /// Any other type byte, as stored.
    Other(u8),
}

impl FileType {
    /// From the byte in the directory.
    pub fn from_byte(byte: u8) -> Self {
        match byte {
            0 => FileType::Basic,
            1 => FileType::Data,
            2 => FileType::MachineCode,
            3 => FileType::Text,
            other => FileType::Other(other),
        }
    }

    /// The byte for the directory.
    pub fn to_byte(self) -> u8 {
        match self {
            FileType::Basic => 0,
            FileType::Data => 1,
            FileType::MachineCode => 2,
            FileType::Text => 3,
            FileType::Other(byte) => byte,
        }
    }
}

/// One entry in a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DirEntry {
    /// The name as stored, `NAME.EXT` (no dot when there's no extension):
    /// give it back in a path to reach the entry. See
    /// [`DirEntry::name_text`] to show it.
    pub name: Vec<u8>,
    /// File or directory.
    pub kind: EntryKind,
    /// The length in bytes.
    pub size: u32,
    /// The sectors it takes up. Space is given out a granule (9 sectors)
    /// at a time, so the disk uses more than this.
    pub sectors: u32,
    /// BASIC program, data, machine code or text.
    pub file_type: FileType,
    /// Marked as ASCII text (not binary or tokenised BASIC).
    pub ascii: bool,
    /// The file system's records for it don't add up, so reading it will
    /// fail (and `size` is only what could be followed).
    pub damaged: bool,
}

impl DirEntry {
    /// The name as text to show: ASCII as it is, any other byte as `?`.
    pub fn name_text(&self) -> String {
        names::to_text(&self.name)
    }

    /// A directory, not a file.
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Directory
    }
}

/// A disk image and the file system on it. The volume owns the image;
/// [`Volume::image`] gives it back to save, e.g. with
/// [`DiskImage::to_bytes`].
///
/// Paths are bytes, as the disk stores names: `NAME.EXT`, which can be
/// given as a Rust string. RS-DOS has no directories. Names are compared
/// exactly, as Disk BASIC does (lower case is a different character, shown
/// in inverse video on the real machine); [`Volume::set_auto_uppercase`]
/// makes the names you give upper case first.
///
/// ```no_run
/// use coco_disk::{DiskImage, Volume};
///
/// let bytes = std::fs::read("GAMES.DSK")?;
/// let vol = Volume::open(DiskImage::from_bytes(&bytes)?)?;
/// for entry in vol.list("")? {
///     println!("{:12} {:6} bytes", entry.name_text(), entry.size);
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct Volume {
    image: DiskImage,
    fs: FileSystem,
    /// Granules on an RS-DOS disk.
    granules: u32,
    uppercase: bool,
}

impl Volume {
    /// Which file system, if any, `image` holds. [`Volume::open`] takes
    /// the image, so ask this first if you want to keep the image when
    /// it isn't one this crate can read.
    pub fn detect(image: &DiskImage) -> Option<FileSystem> {
        Self::detect_with_granules(image).map(|(fs, _)| fs)
    }

    fn detect_with_granules(image: &DiskImage) -> Option<(FileSystem, u32)> {
        // OS-9 and DragonDOS first: their signs are exact, while a disk of
        // theirs can pass for RS-DOS.
        if is_os9(image) {
            return Some((FileSystem::Os9, 0));
        }
        if is_dragondos(image) {
            return Some((FileSystem::DragonDos, 0));
        }
        rsdos::detect(image).map(|granules| (FileSystem::RsDos, granules))
    }

    /// Open the file system on `image`. When [`Volume::detect`] finds
    /// none, the volume is [`FileSystem::Raw`]. On a raw disk, or one
    /// of a file system that is recognised but not supported yet, the
    /// file calls give [`Error::Unsupported`] ([`Volume::features`] says
    /// which).
    pub fn open(image: DiskImage) -> Result<Self> {
        let (fs, granules) = Self::detect_with_granules(&image).unwrap_or((FileSystem::Raw, 0));
        Ok(Self {
            image,
            fs,
            granules,
            uppercase: false,
        })
    }

    /// Open `image` as [`FileSystem::Raw`] whatever it holds: sectors
    /// only, e.g. to repair a damaged disk by hand.
    pub fn open_raw(image: DiskImage) -> Self {
        Self {
            image,
            fs: FileSystem::Raw,
            granules: 0,
            uppercase: false,
        }
    }

    /// What this disk's file system can do (see [`Features`]).
    pub fn features(&self) -> Features {
        self.fs.features()
    }

    /// The file system on the disk.
    pub fn file_system(&self) -> FileSystem {
        self.fs
    }

    /// The disk image, e.g. to save with [`DiskImage::to_bytes`] or to
    /// read its sectors.
    pub fn image(&self) -> &DiskImage {
        &self.image
    }

    /// Give the image back.
    pub fn into_image(self) -> DiskImage {
        self.image
    }

    /// Make the names given to this volume upper case before they are
    /// looked up (off to begin with).
    pub fn set_auto_uppercase(&mut self, on: bool) {
        self.uppercase = on;
    }

    /// Whether names are made upper case: see
    /// [`Volume::set_auto_uppercase`].
    pub fn auto_uppercase(&self) -> bool {
        self.uppercase
    }

    fn rsdos(&self) -> Result<RsDos<'_>> {
        if self.fs == FileSystem::RsDos {
            RsDos::open(&self.image, self.granules)
        } else {
            Err(Error::Unsupported(format!(
                "files on {} disks",
                self.fs.name()
            )))
        }
    }

    fn path(&self, path: &[u8]) -> Vec<u8> {
        if self.uppercase {
            path.to_ascii_uppercase()
        } else {
            path.to_vec()
        }
    }

    /// Granules free on the disk (each 9 sectors).
    pub fn free_granules(&self) -> Result<u32> {
        Ok(self.rsdos()?.free_granules())
    }

    /// Sectors free: nine for each free granule.
    pub fn free_sectors(&self) -> Result<u32> {
        Ok(self.free_granules()? * 9)
    }

    /// Bytes free: 2,304 for each free granule.
    pub fn free_bytes(&self) -> Result<u32> {
        Ok(self.free_granules()? * GRANULE_BYTES as u32)
    }

    fn entry_of(fs: &RsDos<'_>, e: &rsdos::Entry) -> DirEntry {
        let extent = fs.extent(e);
        DirEntry {
            name: e.file_name(),
            kind: EntryKind::File,
            size: extent.size as u32,
            sectors: extent.sectors as u32,
            file_type: FileType::from_byte(e.file_type),
            ascii: e.ascii != 0,
            damaged: extent.chain.fault.is_some(),
        }
    }

    /// The files on the disk, in directory order. RS-DOS has no
    /// directories, so `dir` must be empty.
    pub fn list(&self, dir: impl AsRef<[u8]>) -> Result<Vec<DirEntry>> {
        if !dir.as_ref().is_empty() {
            return Err(Error::Unsupported("directories on RS-DOS disks".into()));
        }
        let fs = self.rsdos()?;
        Ok(fs
            .entries()?
            .iter()
            .map(|e| Self::entry_of(&fs, e))
            .collect())
    }

    /// The entry at `path`, without listing the whole directory.
    pub fn entry(&self, path: impl AsRef<[u8]>) -> Result<DirEntry> {
        let fs = self.rsdos()?;
        let e = fs.find(&self.path(path.as_ref()))?;
        Ok(Self::entry_of(&fs, &e))
    }

    /// Is there a file at `path`?
    pub fn exists(&self, path: impl AsRef<[u8]>) -> bool {
        self.entry(path).is_ok()
    }

    /// A file's contents.
    pub fn read(&self, path: impl AsRef<[u8]>) -> Result<Vec<u8>> {
        let fs = self.rsdos()?;
        let e = fs.find(&self.path(path.as_ref()))?;
        fs.read(&e)
    }

    /// Bytes `range` of a file (e.g. `100..200`); a range running past
    /// the end gives what there is, and one starting past it gives none.
    pub fn read_range(&self, path: impl AsRef<[u8]>, range: Range<usize>) -> Result<Vec<u8>> {
        let data = self.read(path)?;
        let end = range.end.min(data.len());
        let start = range.start.min(end);
        Ok(data[start..end].to_vec())
    }
}

/// OS-9: the root directory's first sector, found from LSN 0, begins with
/// the entries for `..` and `.` (their last characters have the high bit
/// set).
fn is_os9(image: &DiskImage) -> bool {
    if image.sector_size() != 256 {
        return false;
    }
    let u24 = |b: &[u8]| (usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]);
    let sector = |lsn: usize| {
        u32::try_from(lsn)
            .ok()
            .and_then(|n| image.sector_at(n).ok())
    };
    let Some(lsn0) = sector(0) else {
        return false;
    };
    let Some(fd) = sector(u24(&lsn0[8..11])) else {
        return false;
    };
    // The file descriptor's first segment is where the directory starts.
    let Some(dir) = sector(u24(&fd[16..19])) else {
        return false;
    };
    dir[0] == 0x2E && dir[1] == 0xAE && dir[32] == 0xAE
}

/// DragonDOS: the first bitmap sector, on track 20, ends with the tracks
/// and sectors a track, each followed by its complement.
fn is_dragondos(image: &DiskImage) -> bool {
    if image.sector_size() != 256 || image.sectors_per_track() != 18 {
        return false;
    }
    let Ok(sector) = image.sector(20, 0, 1) else {
        return false;
    };
    sector[0xFC] ^ sector[0xFE] == 0xFF
        && sector[0xFD] ^ sector[0xFF] == 0xFF
        && matches!(sector[0xFD], 18 | 36)
        && sector[0xFC] >= 21
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rsdos::tests::build;

    #[test]
    fn lists_and_reads() {
        let vol = Volume::open(build(&[
            ("HELLO.BAS", 0, 0, b"10 PRINT"),
            ("NOTES.TXT", 3, 0xFF, b"some text"),
        ]))
        .unwrap();
        assert_eq!(vol.file_system(), FileSystem::RsDos);
        assert!(vol.features().files);
        let list = vol.list("").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, b"HELLO.BAS");
        assert_eq!(list[0].file_type, FileType::Basic);
        assert!(!list[0].ascii);
        assert_eq!(list[1].name_text(), "NOTES.TXT");
        assert_eq!((list[1].size, list[1].sectors), (9, 1));
        assert!(list[1].ascii && !list[1].damaged);
        assert_eq!(vol.read("NOTES.TXT").unwrap(), b"some text");
        assert_eq!(vol.read_range("NOTES.TXT", 5..100).unwrap(), b"text");
        assert_eq!(vol.read_range("NOTES.TXT", 50..60).unwrap(), b"");
        assert!(vol.exists("HELLO.BAS"));
        assert!(!vol.exists("NOPE.BAS"));
        assert_eq!(vol.free_granules().unwrap(), 66);
        assert_eq!(vol.free_bytes().unwrap(), 66 * 2304);
    }

    #[test]
    fn names_are_exact_unless_asked() {
        let mut vol = Volume::open(build(&[("HELLO.BAS", 0, 0, b"x")])).unwrap();
        assert!(matches!(vol.read("hello.bas"), Err(Error::NotFound(_))));
        vol.set_auto_uppercase(true);
        assert_eq!(vol.read("hello.bas").unwrap(), b"x");
        // A lower case name on the disk is reachable as it is.
        let mut vol = Volume::open(build(&[("lower.txt", 3, 0xFF, b"y")])).unwrap();
        assert_eq!(vol.read("lower.txt").unwrap(), b"y");
        vol.set_auto_uppercase(true);
        assert!(vol.read("lower.txt").is_err());
    }

    #[test]
    fn directories_are_refused() {
        let vol = Volume::open(build(&[])).unwrap();
        assert!(matches!(vol.list("GAMES"), Err(Error::Unsupported(_))));
        assert!(vol.list("").unwrap().is_empty());
    }

    #[test]
    fn a_disk_with_no_file_system_is_raw() {
        let image = DiskImage::from_bytes(&vec![0; 161_280]).unwrap();
        assert_eq!(Volume::detect(&image), None);
        let vol = Volume::open(image).unwrap();
        assert_eq!(vol.file_system(), FileSystem::Raw);
        assert!(!vol.features().files);
        assert!(matches!(vol.list(""), Err(Error::Unsupported(_))));
        assert!(matches!(vol.read("X"), Err(Error::Unsupported(_))));
    }

    #[test]
    fn file_types_round_trip() {
        for byte in 0..=255u8 {
            assert_eq!(FileType::from_byte(byte).to_byte(), byte);
        }
        assert_eq!(FileType::from_byte(2), FileType::MachineCode);
    }
}
