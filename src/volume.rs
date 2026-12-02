//! [`Volume`]: a disk image and the file system on it, for listing and
//! reading (and, soon, changing) files.

use std::ops::Range;

use crate::check::{self, Problem, SectorUse};
use crate::error::{Error, Result};
use crate::image::{Container, DiskImage};
use crate::names;
use crate::rsdos::{self, GRANULE_BYTES, RsDos};

/// The file systems this crate knows of.
///
/// | | |
/// |---|---|
/// | [`RsDos`](FileSystem::RsDos) | Disk BASIC |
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

/// A kind of blank disk [`Volume::format`] can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Layout {
    /// RS-DOS on 35 tracks of 18 sectors, one side: 161,280 bytes, 68
    /// granules. What Disk BASIC's DSKINI makes.
    RsDos35,
    /// RS-DOS on 40 tracks, one side: 184,320 bytes, 78 granules. The real
    /// Disk BASIC 1.1 only ever uses 68 granules, whatever the drive, so
    /// this follows the Toolshed tools (and the patched DOSes that use all
    /// 40 tracks) rather than a real ROM: files are given granules with the
    /// same search as on 35 tracks, over the larger disk.
    RsDos40,
}

impl Layout {
    /// The file system a disk of this layout holds.
    pub fn file_system(self) -> FileSystem {
        FileSystem::RsDos
    }

    /// Tracks on the disk.
    pub fn tracks(self) -> u32 {
        match self {
            Layout::RsDos35 => 35,
            Layout::RsDos40 => 40,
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
    overwrite: bool,
}

impl Volume {
    /// Which file system, if any, `image` holds. [`Volume::open`] takes
    /// the image, so ask this first if you want to keep the image when
    /// it isn't one this crate can read. For RS-DOS, which has no signature,
    /// this is a judgement that accepts damaged disks: see
    /// [`crate::formats`].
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
    /// none, the volume is [`FileSystem::Raw`]. RS-DOS has no signature, so
    /// detection is a judgement, deliberately generous so that damaged and
    /// copy-protected disks open (see [`crate::formats`] for the rules). On a raw disk, or one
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
            overwrite: false,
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
            overwrite: false,
        }
    }

    /// A blank, formatted disk, as Disk BASIC's DSKINI makes one: every
    /// byte `$FF`, so the FAT shows every granule free and the directory
    /// is empty. (Toolshed's `decb dskini` writes some zeros that the real
    /// thing doesn't.)
    ///
    /// ```
    /// use coco_disk::{Container, Layout, Volume};
    ///
    /// let vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// assert_eq!(vol.free_granules()?, 68);
    /// assert_eq!(vol.free_bytes()?, 156_672);
    /// assert!(vol.list("")?.is_empty());
    /// assert_eq!(vol.image().to_bytes().len(), 161_280);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn format(layout: Layout, container: Container) -> Result<Self> {
        let mut image = DiskImage::new(container, layout.tracks(), 1, 18, 256)?;
        rsdos::format(&mut image);
        let vol = Self::open(image)?;
        debug_assert_eq!(vol.file_system(), layout.file_system());
        Ok(vol)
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

    /// Granules free on the disk (each 9 sectors). Counts only those the
    /// image file holds: some end part way through a disk.
    pub fn free_granules(&self) -> Result<u32> {
        let fs = self.rsdos()?;
        Ok(fs.free_granules(&rsdos::usable_granules(&self.image, self.granules)))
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

    /// What every sector of the image is used for, in the order the image
    /// stores them (see [`DiskImage::sector_at`]): the FAT, the directory,
    /// the granules of each file, free and lost granules, and what isn't
    /// part of the file system. Fails if the disk has no RS-DOS on it.
    ///
    /// ```
    /// use coco_disk::{Container, FileType, Layout, SectorUse, Volume};
    ///
    /// let mut vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// vol.write("HI.TXT", FileType::Text, true, b"hello")?;
    /// let map = vol.sector_map()?;
    /// let at = |track: usize, sector: usize| track * 18 + sector - 1;
    /// assert_eq!(map[at(17, 2)], SectorUse::System); // the FAT
    /// assert_eq!(map[at(17, 3)], SectorUse::Directory(vec![]));
    /// assert_eq!(map[at(16, 1)], SectorUse::File(b"HI.TXT".to_vec())); // granule 32
    /// assert_eq!(map[at(0, 1)], SectorUse::Free);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn sector_map(&self) -> Result<Vec<SectorUse>> {
        self.rsdos()?;
        Ok(check::rsdos(&self.image, self.granules)?.0)
    }

    /// Check the whole disk, changing nothing: every file's granules can
    /// be followed to a proper end, no granule belongs to two files or is
    /// marked free while a file uses it, no granule is marked in use that
    /// nothing uses, and no two files share a name. An empty list means the
    /// disk is sound. Fails only if the disk has no RS-DOS on it.
    ///
    /// ```
    /// use coco_disk::{Container, FileType, Layout, Volume};
    ///
    /// let mut vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// vol.write("HI.TXT", FileType::Text, true, b"hello")?;
    /// for problem in vol.validate()? {
    ///     println!("{problem}"); // e.g. "granule 12 is marked free but belongs to file HI.TXT"
    /// }
    /// assert!(vol.validate()?.is_empty());
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn validate(&self) -> Result<Vec<Problem>> {
        self.rsdos()?;
        Ok(check::rsdos(&self.image, self.granules)?.1)
    }

    // -- Changing files --------------------------------------------------

    /// The granules files can be written to, if they can: one side, and no
    /// more than 40 tracks, with only the granules whose sectors the image holds counted.
    /// (Double-sided and 80-track RS-DOS disks can be read but not yet
    /// changed.)
    fn writable(&self) -> Result<(u32, rsdos::Usable)> {
        self.rsdos()?;
        if self.image.sides() != 1 || self.granules > rsdos::MAX_WRITABLE_GRANULES {
            return Err(Error::Unsupported(
                "changing double-sided or 80-track RS-DOS disks (they can be read)".into(),
            ));
        }
        Ok((
            self.granules,
            rsdos::usable_granules(&self.image, self.granules),
        ))
    }

    /// Say whether [`Volume::write`] may replace a file that is already
    /// there (off to begin with).
    pub fn set_overwrite(&mut self, on: bool) {
        self.overwrite = on;
    }

    /// Whether files are replaced: see [`Volume::set_overwrite`].
    pub fn overwrite(&self) -> bool {
        self.overwrite
    }

    /// Check a name that would be given to a new file: `NAME.EXT`, a name
    /// of up to 8 printable characters and an extension of up to 3. Lower
    /// case is fine (it shows in inverse video on the real machine).
    /// `:`, `/`, `\`, `*`, `?` and `"` aren't allowed, nor a space at the
    /// start or end of the name or extension.
    pub fn check_name(&self, name: impl AsRef<[u8]>) -> Result<()> {
        names::split_new(&self.path(name.as_ref())).map(|_| ())
    }

    /// Write a file. `file_type` and `ascii` are what the directory
    /// records: a BASIC program is `(FileType::Basic, false)`, or
    /// `(FileType::Basic, true)` if saved as text; data files are
    /// `(FileType::Data, true)` for ASCII data, machine code
    /// `(FileType::MachineCode, false)`.
    ///
    /// If a file of that name is already there this fails with
    /// [`Error::AlreadyExists`], unless [`Volume::set_overwrite`] is on;
    /// then it's replaced (its granules freed first, so a file that only
    /// fits once the old one is gone still fits), as SAVE does.
    ///
    /// Space is chosen as Disk BASIC chooses it: granules spread out from
    /// the directory track. Like the real thing, a file always ends in a
    /// sector holding fewer than 256 bytes of it, so one of an exact
    /// multiple of 256 bytes takes a sector more, and an empty file takes
    /// a granule. The unused rest of a file's last sector keeps whatever
    /// it held (all `$FF` on a new disk).
    ///
    /// ```
    /// use coco_disk::{Container, Error, FileType, Layout, Volume};
    ///
    /// let mut vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// vol.write("NOTES.TXT", FileType::Text, true, b"first")?;
    /// // A second write of the same name is refused, until allowed:
    /// let again = vol.write("NOTES.TXT", FileType::Text, true, b"second");
    /// assert!(matches!(again, Err(Error::AlreadyExists(_))));
    /// vol.set_overwrite(true);
    /// vol.write("NOTES.TXT", FileType::Text, true, b"second")?;
    /// assert_eq!(vol.read("NOTES.TXT")?, b"second");
    /// assert_eq!(vol.free_granules()?, 67);
    /// # Ok::<(), Error>(())
    /// ```
    pub fn write(
        &mut self,
        path: impl AsRef<[u8]>,
        file_type: FileType,
        ascii: bool,
        data: &[u8],
    ) -> Result<()> {
        let (granules, usable) = self.writable()?;
        let (name, ext) = names::split_new(&self.path(path.as_ref()))?;
        let file = rsdos::NewFile {
            name,
            ext,
            file_type: file_type.to_byte(),
            ascii: if ascii { 0xFF } else { 0x00 },
            data,
        };
        rsdos::plan_write(&self.image, granules, &usable, &file, self.overwrite)?
            .apply(&mut self.image)
    }

    /// Would [`Volume::write`] of `len` bytes to `path` fit? `Ok(false)`
    /// when the disk or directory is too full; other problems (a bad
    /// name, a file in the way, ...) are errors, as `write` would give
    /// them.
    pub fn fits(&self, path: impl AsRef<[u8]>, len: usize) -> Result<bool> {
        let (granules, usable) = self.writable()?;
        let (name, ext) = names::split_new(&self.path(path.as_ref()))?;
        let file = rsdos::NewFile {
            name,
            ext,
            file_type: 0,
            ascii: 0,
            data: &vec![0; len],
        };
        match rsdos::plan_write(&self.image, granules, &usable, &file, self.overwrite) {
            Ok(_) => Ok(true),
            Err(Error::DiskFull { .. } | Error::DirectoryFull) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Delete a file, as KILL does: its entry is marked unused and its
    /// granules freed. The data stays on the disk until something else
    /// is written over it.
    ///
    /// One difference from KILL: a granule that another file's chain also
    /// uses is *not* freed. That only happens on a damaged disk (see
    /// [`DirEntry::damaged`]), where the real KILL would free it and leave
    /// the other file pointing at free space. Here the granule stays in use
    /// (which [`Volume::validate`] will report once the file that claims it
    /// is deleted too), so nothing is lost but a little space.
    pub fn delete(&mut self, path: impl AsRef<[u8]>) -> Result<()> {
        let (granules, _) = self.writable()?;
        let (name, ext) = names::split(&self.path(path.as_ref()))?;
        rsdos::plan_delete(&self.image, granules, &name, &ext)?.apply(&mut self.image)
    }

    /// Give a file the name `new_name`. Fails with
    /// [`Error::AlreadyExists`] if another file has that name.
    pub fn rename(&mut self, path: impl AsRef<[u8]>, new_name: impl AsRef<[u8]>) -> Result<()> {
        let (granules, _) = self.writable()?;
        let old = names::split(&self.path(path.as_ref()))?;
        let new = names::split_new(&self.path(new_name.as_ref()))?;
        rsdos::plan_rename(&self.image, granules, (&old.0, &old.1), (&new.0, &new.1))?
            .apply(&mut self.image)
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
    let Some(lsn0) = sector(0).filter(|s| s.len() == 256) else {
        return false;
    };
    let Some(fd) = sector(u24(&lsn0[8..11])).filter(|s| s.len() == 256) else {
        return false;
    };
    // The file descriptor's first segment is where the directory starts.
    let Some(dir) = sector(u24(&fd[16..19])).filter(|s| s.len() == 256) else {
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
    let Ok(sector) = image.read_sector(20, 0, 1) else {
        return false;
    };
    if sector.len() != 256 {
        return false;
    }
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

    #[test]
    fn formatting_writing_and_reading_back() {
        for (layout, container, bytes, granules) in [
            (Layout::RsDos35, Container::Raw, 161_280, 68),
            (Layout::RsDos40, Container::Raw, 184_320, 78),
            (Layout::RsDos35, Container::Jvc, 161_280, 68),
            (Layout::RsDos35, Container::Vdk, 12 + 161_280, 68),
            (Layout::RsDos35, Container::Dmk, 16 + 35 * 6400, 68),
            (Layout::RsDos40, Container::Dmk, 16 + 40 * 6400, 78),
        ] {
            let mut vol = Volume::format(layout, container).unwrap();
            assert_eq!(vol.image().to_bytes().len(), bytes);
            assert_eq!(vol.free_granules().unwrap(), granules);
            vol.write("A.BAS", FileType::Basic, false, b"abc").unwrap();
            vol.write("B.DAT", FileType::Data, true, &[7; 3000])
                .unwrap();
            // Saved and opened again, it's the same RS-DOS disk.
            let again =
                Volume::open(DiskImage::from_bytes(&vol.image().to_bytes()).unwrap()).unwrap();
            assert_eq!(again.file_system(), FileSystem::RsDos);
            assert_eq!(again.free_granules().unwrap(), granules - 3);
            assert_eq!(again.read("A.BAS").unwrap(), b"abc");
            assert_eq!(again.read("B.DAT").unwrap(), vec![7; 3000]);
            let list = again.list("").unwrap();
            assert_eq!((list[0].file_type, list[0].ascii), (FileType::Basic, false));
            assert_eq!((list[1].file_type, list[1].ascii), (FileType::Data, true));
        }
    }

    #[test]
    fn names_are_checked_when_writing() {
        let mut vol = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        for bad in ["", "TOOLONGNAME.BAS", "A:B", "X.LONG", "A/B"] {
            assert!(
                matches!(
                    vol.write(bad, FileType::Data, true, b""),
                    Err(Error::BadName(_))
                ),
                "{bad}"
            );
            assert!(vol.check_name(bad).is_err());
        }
        assert!(vol.check_name("good.txt").is_ok());
        // Lower case is a different name, unless asked.
        vol.write("mixed.dat", FileType::Data, true, b"1").unwrap();
        vol.write("MIXED.DAT", FileType::Data, true, b"2").unwrap();
        assert_eq!(vol.list("").unwrap().len(), 2);
        vol.set_auto_uppercase(true);
        assert!(vol.write("mixed.dat", FileType::Data, true, b"3").is_err());
        assert_eq!(vol.read("mixed.dat").unwrap(), b"2");
        // Nothing was written by the refused calls.
        assert_eq!(vol.free_granules().unwrap(), 66);
    }

    #[test]
    fn fits_delete_and_rename() {
        let mut vol = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        assert!(vol.fits("A.DAT", 68 * 2304 - 1).unwrap());
        assert!(!vol.fits("A.DAT", 68 * 2304).unwrap());
        assert!(vol.fits("BAD:NAME", 1).is_err());
        vol.write("A.DAT", FileType::Data, true, b"aaa").unwrap();
        vol.write("B.DAT", FileType::Data, true, b"bbb").unwrap();
        assert!(matches!(
            vol.rename("A.DAT", "B.DAT"),
            Err(Error::AlreadyExists(_))
        ));
        assert!(matches!(
            vol.rename("NONE.DAT", "C.DAT"),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            vol.rename("A.DAT", "BAD:"),
            Err(Error::BadName(_))
        ));
        vol.rename("A.DAT", "C.TXT").unwrap();
        assert!(!vol.exists("A.DAT"));
        assert_eq!(vol.read("C.TXT").unwrap(), b"aaa");
        let free = vol.free_granules().unwrap();
        vol.delete("C.TXT").unwrap();
        assert_eq!(vol.free_granules().unwrap(), free + 1);
        assert!(matches!(vol.delete("C.TXT"), Err(Error::NotFound(_))));
        // Fits once a big file's own space is counted as free.
        vol.write("BIG.DAT", FileType::Data, true, &vec![0; 60 * 2304])
            .unwrap();
        assert!(!vol.fits("OTHER.DAT", 30 * 2304).unwrap());
        vol.set_overwrite(true);
        assert!(vol.fits("BIG.DAT", 66 * 2304).unwrap());
    }

    #[test]
    fn double_sided_and_other_disks_are_read_only() {
        // An RS-DOS disk on a double-sided image can be read, not changed.
        let mut image = DiskImage::new(Container::Jvc, 40, 2, 18, 256).unwrap();
        image.fill(0xFF);
        let mut vol = Volume::open(image).unwrap();
        assert_eq!(vol.file_system(), FileSystem::RsDos);
        assert!(vol.list("").unwrap().is_empty());
        assert!(matches!(
            vol.write("B.TXT", FileType::Text, true, b"x"),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(vol.delete("A.TXT"), Err(Error::Unsupported(_))));
        assert!(matches!(
            vol.rename("A.TXT", "B.TXT"),
            Err(Error::Unsupported(_))
        ));
        // So is one of 80 tracks.
        let mut image = DiskImage::new(Container::Raw, 80, 1, 18, 256).unwrap();
        image.fill(0xFF);
        let mut vol = Volume::open(image).unwrap();
        assert_eq!(vol.file_system(), FileSystem::RsDos);
        assert!(matches!(
            vol.write("B.TXT", FileType::Text, true, b"x"),
            Err(Error::Unsupported(_))
        ));
        // A disk of no file system: no file calls at all.
        let mut raw = Volume::open_raw(DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap());
        assert!(matches!(
            raw.write("A.TXT", FileType::Text, true, b"x"),
            Err(Error::Unsupported(_))
        ));
    }
}
