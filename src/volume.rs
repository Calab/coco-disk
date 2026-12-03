//! [`Volume`]: a disk image and the file system on it, for listing and
//! reading (and, soon, changing) files.

use std::ops::Range;

use crate::check::{self, Problem, SectorUse, Severity};
use crate::dragondos::{self, DragonDos};
use crate::dragondos_write;
use crate::error::{Error, Result};
use crate::image::{Container, DiskImage};
use crate::names;
use crate::os9::{self, DirItem, Fd, Os9};
use crate::os9_format;
use crate::os9_write;
use crate::rsdos::{self, GRANULE_BYTES, RsDos};
use crate::timestamp::Timestamp;

/// The file systems this crate knows of.
///
/// | | |
/// |---|---|
/// | [`RsDos`](FileSystem::RsDos) | Disk BASIC |
/// | [`Os9`](FileSystem::Os9) | OS-9: read now, write soon |
/// | [`DragonDos`](FileSystem::DragonDos) | DragonDOS |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileSystem {
    /// RS-DOS, the Disk BASIC of the Tandy Color Computer.
    RsDos,
    /// OS-9 (RBF), as on the Color Computer (Level 1, Level 2, NitrOS-9).
    /// Files can be listed and read; changing them comes later.
    Os9,
    /// DragonDOS, the Dragon 32/64's disk system: a directory of 160 files on
    /// track 20 (mirrored on track 16), no subdirectories.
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
    /// OS-9 attributes (who may read, write and execute a file), and an
    /// owner.
    pub attributes: bool,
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
    /// assert!(FileSystem::Os9.features().directories);
    /// assert_eq!(FileSystem::DragonDos.features().max_entries, Some(160));
    /// ```
    pub fn features(self) -> Features {
        let os9 = self == FileSystem::Os9;
        let dragon = self == FileSystem::DragonDos;
        Features {
            files: self == FileSystem::RsDos || os9 || dragon,
            directories: os9,
            locking: dragon,
            dates: os9,
            volume_name: os9,
            attributes: os9,
            max_entries: match self {
                FileSystem::RsDos => Some(72),
                FileSystem::DragonDos => Some(160),
                _ => None,
            },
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
    /// RS-DOS on 80 tracks, one side: 156 granules. Like [`Layout::RsDos40`] this
    /// follows the DOSes that use more than the 35 tracks of Disk BASIC 1.1
    /// (ADOS, which was run in XRoar to check it, and Toolshed): files are
    /// given granules with the same search, over the larger disk.
    RsDos80,
    /// Two RS-DOS disks of 35 tracks on the two sides of one image, each with its
    /// own FAT and directory, as double-sided drives are used by DOSes that make
    /// the back of a drive a drive of its own (ADOS does). [`Volume::format`]
    /// gives the front, and [`Volume::open_side`] opens the back.
    RsDosDs35,
    /// Two RS-DOS disks of 40 tracks on the two sides of one image: see
    /// [`Layout::RsDosDs35`].
    RsDosDs40,
    /// Two RS-DOS disks of 80 tracks on the two sides of one image: see
    /// [`Layout::RsDosDs35`] and [`Layout::RsDos80`].
    RsDosDs80,
    /// OS-9 on 35 tracks of 18 sectors, one side, double density: 630
    /// sectors. The usual Color Computer OS-9 disk.
    Os9Ss35,
    /// OS-9, 40 tracks, one side: 720 sectors.
    Os9Ss40,
    /// OS-9, 40 tracks, two sides: 1,440 sectors.
    Os9Ds40,
    /// OS-9, 80 tracks, two sides: 2,880 sectors.
    Os9Ds80,
    /// DragonDOS on 40 tracks, one side: 720 sectors, 184,320 bytes.
    DragonDos40,
    /// DragonDOS, 80 tracks, one side: 1,440 sectors. Made as DragonDOS 4.x's
    /// `DSKINIT` makes it, with all of it free (1.0 and 1.1c mark only the first
    /// 720 sectors free).
    DragonDos80,
    /// DragonDOS, 40 tracks, two sides: 1,440 sectors, 36 to a track.
    DragonDosDs40,
    /// DragonDOS, 80 tracks, two sides: 2,880 sectors, the most DragonDOS's
    /// bitmap can hold.
    DragonDosDs80,
    /// An OS-9 hard disk image of this many sectors of 256 bytes (a multiple
    /// of 18, and no more than 524,280, the most a bitmap with a bit for each
    /// sector can map). Hard disk images are raw: only [`Container::Raw`]
    /// can hold one.
    Os9HardDisk(u32),
}

impl Layout {
    /// The file system a disk of this layout holds.
    pub fn file_system(self) -> FileSystem {
        match self {
            Layout::RsDos35
            | Layout::RsDos40
            | Layout::RsDos80
            | Layout::RsDosDs35
            | Layout::RsDosDs40
            | Layout::RsDosDs80 => FileSystem::RsDos,
            Layout::DragonDos40
            | Layout::DragonDos80
            | Layout::DragonDosDs40
            | Layout::DragonDosDs80 => FileSystem::DragonDos,
            _ => FileSystem::Os9,
        }
    }

    /// Tracks (cylinders) on the disk; a hard disk image is taken to have
    /// 18 sectors a track.
    pub fn tracks(self) -> u32 {
        match self {
            Layout::RsDos35 | Layout::RsDosDs35 | Layout::Os9Ss35 => 35,
            Layout::RsDos40
            | Layout::RsDosDs40
            | Layout::Os9Ss40
            | Layout::Os9Ds40
            | Layout::DragonDos40
            | Layout::DragonDosDs40 => 40,
            Layout::Os9Ds80
            | Layout::DragonDos80
            | Layout::DragonDosDs80
            | Layout::RsDos80
            | Layout::RsDosDs80 => 80,
            Layout::Os9HardDisk(sectors) => sectors / 18,
        }
    }

    /// Sides the disk has.
    pub fn sides(self) -> u32 {
        match self {
            Layout::Os9Ds40
            | Layout::Os9Ds80
            | Layout::DragonDosDs40
            | Layout::DragonDosDs80
            | Layout::RsDosDs35
            | Layout::RsDosDs40
            | Layout::RsDosDs80 => 2,
            _ => 1,
        }
    }
}

/// What to put on a new disk besides the file system itself: see
/// [`Volume::format_with`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FormatOptions {
    /// OS-9: the disk's name, up to 32 characters (RS-DOS disks have none).
    /// [`Volume::format`] uses `NEW`.
    pub name: Vec<u8>,
    /// OS-9: the date and time recorded as when the disk was made (the library
    /// has no clock). `None` leaves them zeros, which OS-9 shows as no date.
    pub when: Option<Timestamp>,
    /// OS-9: the 16-bit disk identifier (`DD.DSK`), which the real `format`
    /// picks at random. 0 to begin with.
    pub id: u16,
}

impl FormatOptions {
    /// An OS-9 disk named `name`.
    pub fn named(name: impl AsRef<[u8]>) -> Self {
        Self {
            name: name.as_ref().to_vec(),
            ..Self::default()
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

/// An OS-9 file's attributes: who may read, write and execute it, whether it
/// is a directory, and whether it can be used by only one process at a time.
///
/// ```
/// use coco_disk::Attributes;
///
/// let a = Attributes::from_byte(0xBF);
/// assert!(a.directory() && a.owner_write() && !a.single_user());
/// assert_eq!(a.to_string(), "d-ewrewr"); // as OS-9's `dir -e` shows it
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attributes(u8);

impl Attributes {
    /// From the byte in the file descriptor.
    pub fn from_byte(byte: u8) -> Self {
        Self(byte)
    }

    /// The byte for the file descriptor.
    pub fn to_byte(self) -> u8 {
        self.0
    }

    /// A directory.
    pub fn directory(self) -> bool {
        self.0 & 0x80 != 0
    }

    /// Non-sharable: one process at a time may use it.
    pub fn single_user(self) -> bool {
        self.0 & 0x40 != 0
    }

    /// Others (the public) may execute it.
    pub fn public_execute(self) -> bool {
        self.0 & 0x20 != 0
    }

    /// Others may write it.
    pub fn public_write(self) -> bool {
        self.0 & 0x10 != 0
    }

    /// Others may read it.
    pub fn public_read(self) -> bool {
        self.0 & 0x08 != 0
    }

    /// Its owner may execute it.
    pub fn owner_execute(self) -> bool {
        self.0 & 0x04 != 0
    }

    /// Its owner may write it.
    pub fn owner_write(self) -> bool {
        self.0 & 0x02 != 0
    }

    /// Its owner may read it.
    pub fn owner_read(self) -> bool {
        self.0 & 0x01 != 0
    }
}

impl std::fmt::Display for Attributes {
    /// As `dir -e` shows them: `d`, `s`, then public execute, write, read
    /// and owner execute, write, read (`-` where an attribute is off).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (bit, letter) in [
            (0x80, 'd'),
            (0x40, 's'),
            (0x20, 'e'),
            (0x10, 'w'),
            (0x08, 'r'),
            (0x04, 'e'),
            (0x02, 'w'),
            (0x01, 'r'),
        ] {
            write!(f, "{}", if self.0 & bit != 0 { letter } else { '-' })?;
        }
        Ok(())
    }
}

/// What to record about a file [`Volume::write`] makes. Each file system uses
/// the fields it has and ignores the others, so one set of options does for
/// any disk.
///
/// * RS-DOS records a [file type](WriteOptions::file_type) and whether the file
///   is [ASCII](WriteOptions::ascii).
/// * OS-9 records [attributes](WriteOptions::attributes), an
///   [owner](WriteOptions::owner) and a [date](WriteOptions::when).
///
/// ```
/// use coco_disk::{Attributes, FileType, WriteOptions};
///
/// // A BASIC program saved as text, for an RS-DOS disk:
/// let basic = WriteOptions::rsdos(FileType::Basic, true);
/// // A file its owner can read, write and execute, and the public read:
/// let program = WriteOptions::new().attributes(Attributes::from_byte(0x0F));
/// assert_eq!(basic.file_type, FileType::Basic);
/// assert_eq!(program.attributes.to_string(), "----rewr");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WriteOptions {
    /// RS-DOS: BASIC program, data, machine code or text.
    pub file_type: FileType,
    /// RS-DOS: marked as ASCII (not binary or tokenised BASIC).
    pub ascii: bool,
    /// OS-9: who may read, write and execute the file.
    pub attributes: Attributes,
    /// OS-9: the user number of the file's owner.
    pub owner: u16,
    /// OS-9: the date and time recorded as when the file was made and last
    /// changed (the library has no clock). `None` leaves the dates unset
    /// (zeros, which OS-9 shows as no date).
    pub when: Option<Timestamp>,
}

impl Default for WriteOptions {
    /// An RS-DOS binary data file; on OS-9 a file its owner may read and write
    /// and the public read (`----r-wr`, which a shell redirection makes), owned
    /// by user 0, with no date.
    fn default() -> Self {
        Self {
            file_type: FileType::Data,
            ascii: false,
            attributes: Attributes::from_byte(0x0B),
            owner: 0,
            when: None,
        }
    }
}

impl WriteOptions {
    /// The defaults: see [`WriteOptions::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// For an RS-DOS disk: this file type and ASCII flag.
    pub fn rsdos(file_type: FileType, ascii: bool) -> Self {
        Self {
            file_type,
            ascii,
            ..Self::default()
        }
    }

    /// Set the RS-DOS file type.
    pub fn file_type(mut self, file_type: FileType) -> Self {
        self.file_type = file_type;
        self
    }

    /// Set the RS-DOS ASCII flag.
    pub fn ascii(mut self, ascii: bool) -> Self {
        self.ascii = ascii;
        self
    }

    /// Set the OS-9 attributes.
    pub fn attributes(mut self, attributes: Attributes) -> Self {
        self.attributes = attributes;
        self
    }

    /// Set the OS-9 owner.
    pub fn owner(mut self, owner: u16) -> Self {
        self.owner = owner;
        self
    }

    /// Set the OS-9 dates.
    pub fn when(mut self, when: Timestamp) -> Self {
        self.when = Some(when);
        self
    }
}

/// One entry in a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DirEntry {
    /// The name as stored: `NAME.EXT` on RS-DOS (no dot when there's no
    /// extension), a name of up to 29 characters on OS-9. Give it back in a
    /// path to reach the entry. See [`DirEntry::name_text`] to show it.
    pub name: Vec<u8>,
    /// File or directory.
    pub kind: EntryKind,
    /// The length in bytes.
    pub size: u32,
    /// The sectors it takes up. On RS-DOS space is given out a granule (9
    /// sectors) at a time, so the disk uses more than this. On OS-9 it
    /// counts the file descriptor sector and every sector of the file's
    /// segments, the unused ones at the end included.
    pub sectors: u32,
    /// RS-DOS only: BASIC program, data, machine code or text.
    pub file_type: Option<FileType>,
    /// RS-DOS only: marked as ASCII text (not binary or tokenised BASIC).
    pub ascii: Option<bool>,
    /// OS-9 only: who may read, write and execute it.
    pub attributes: Option<Attributes>,
    /// OS-9 only: the user number of its owner.
    pub owner: Option<u16>,
    /// OS-9 only: when it was last changed, to the minute, if the disk's
    /// record of it means a date.
    pub modified: Option<Timestamp>,
    /// OS-9 only: when it was made, to the day, if the record means a date.
    pub created: Option<Timestamp>,
    /// OS-9 only: the sector of its file descriptor.
    pub descriptor: Option<u32>,
    /// DragonDOS only: protected (locked) against writing and deleting.
    pub locked: Option<bool>,
    /// DragonDOS only: the load address in the 9-byte header a BASIC or
    /// machine-code file starts with (the machine treats the header as part
    /// of the file; this only reads it).
    pub load_address: Option<u16>,
    /// DragonDOS only: the execution address in that header.
    pub exec_address: Option<u16>,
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
    /// The side of the image the file system is on (always 0 unless the volume
    /// was made with [`Volume::open_side`]).
    side: u32,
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
        rsdos::detect(image, 0).map(|granules| (FileSystem::RsDos, granules))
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
            side: 0,
            uppercase: false,
            overwrite: false,
        })
    }

    /// How many disks `image` holds: 2 when it is a double-sided image with an
    /// RS-DOS disk on each side (see [`Volume::open_side`]), otherwise 1. OS-9 and
    /// DragonDOS use both sides as one disk, so they count as 1.
    ///
    /// A raw image doesn't record its sides, so one that isn't a disk on its own
    /// is tried as two: each of two sides is a disk of its own only if both
    /// sides hold an RS-DOS file system.
    ///
    /// ```
    /// use coco_disk::{Container, DiskImage, Layout, Volume};
    ///
    /// let two = Volume::format(Layout::RsDosDs35, Container::Raw)?.into_image();
    /// // Read back from a file, a raw image knows nothing of its sides.
    /// let two = DiskImage::from_bytes(&two.to_bytes())?;
    /// assert_eq!(Volume::volumes(&two), 2);
    /// let one = Volume::format(Layout::RsDos35, Container::Raw)?.into_image();
    /// assert_eq!(Volume::volumes(&one), 1);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn volumes(image: &DiskImage) -> u32 {
        if matches!(
            Self::detect(image),
            Some(FileSystem::Os9 | FileSystem::DragonDos)
        ) {
            return 1;
        }
        let Some(two) = Self::two_sided(image) else {
            return 1;
        };
        if rsdos::detect(&two, 0).is_none() || rsdos::detect(&two, 1).is_none() {
            return 1;
        }
        // Both sides could be a disk. A header says what the image is; a raw
        // image doesn't, and is a disk of one side if that holds RS-DOS, which
        // is also what a blank double-sided disk looks like.
        if image.sides() == 2 {
            return 2;
        }
        if rsdos::detect(image, 0).is_none() {
            return 2;
        }
        // Both ways look right: files decide, or on blank disks the size (35,
        // 40 and 80 tracks are the disks of one side).
        let has_files = |image: &DiskImage, side: u32| {
            Self::open_side(image.clone(), side)
                .and_then(|v| v.list(""))
                .is_ok_and(|files| !files.is_empty())
        };
        if has_files(image, 0) {
            1
        } else if has_files(&two, 0)
            || has_files(&two, 1)
            || !matches!(image.cylinders(), 35 | 40 | 80)
        {
            2
        } else {
            1
        }
    }

    /// `image` as a double-sided one: itself, or (a raw image, which doesn't
    /// say) a copy with two sides. `None` if it can't have two.
    fn two_sided(image: &DiskImage) -> Option<DiskImage> {
        if image.sides() == 2 {
            return Some(image.clone());
        }
        let mut two = image.clone();
        two.set_sides(2).ok()?;
        Some(two)
    }

    /// Open the RS-DOS disk on one side of a double-sided image, which is how
    /// most double-sided RS-DOS disks work: each side is a disk of its own, with
    /// its own FAT and directory on track 17 (ADOS makes drive 2 the back of drive 0
    /// and drive 3 the back of drive 1; the sectors of the other side belong to
    /// the other disk, and are [`SectorUse::Outside`] here). [`Volume::open`]
    /// is the same as `open_side(image, 0)` for an RS-DOS disk.
    ///
    /// A raw image doesn't record its sides: asking for side 1 of one tries it
    /// as double-sided.
    ///
    /// Fails with [`Error::UnknownFileSystem`] if that side holds no RS-DOS disk
    /// (OS-9 and DragonDOS use both sides as one disk, so there is no
    /// "side" of them to open).
    ///
    /// ```
    /// use coco_disk::{Container, Layout, Volume};
    ///
    /// // A double-sided image holding two blank RS-DOS disks.
    /// let mut front = Volume::format(Layout::RsDosDs35, Container::Jvc)?;
    /// front.write("FRONT.TXT", b"on side 0", &Default::default())?;
    /// let mut back = Volume::open_side(front.into_image(), 1)?;
    /// back.write("BACK.TXT", b"on side 1", &Default::default())?;
    /// assert_eq!(back.read("BACK.TXT")?, b"on side 1");
    /// assert!(!back.exists("FRONT.TXT"));
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn open_side(image: DiskImage, side: u32) -> Result<Self> {
        let image = match Self::two_sided(&image) {
            Some(two) if side > 0 && image.sides() == 1 => two,
            _ => image,
        };
        if side >= image.sides() {
            return Err(Error::UnknownFileSystem(format!(
                "the image has {} side{}, not a side {side}",
                image.sides(),
                if image.sides() == 1 { "" } else { "s" }
            )));
        }
        let granules = rsdos::detect(&image, side)
            .ok_or_else(|| Error::UnknownFileSystem(format!("no RS-DOS disk on side {side}")))?;
        Ok(Self {
            image,
            fs: FileSystem::RsDos,
            granules,
            side,
            uppercase: false,
            overwrite: false,
        })
    }

    /// Open disk `n` of an image in one call: the one to use for a file you have
    /// just read. [`Volume::volumes`] says how many there are. When it is 2 (a
    /// double-sided image with an RS-DOS disk on each side) the image is made
    /// double-sided if it is raw and doesn't say, and disk `n` is the RS-DOS disk
    /// on side `n`. Otherwise there is one disk, `n` must be 0, and it is opened
    /// as [`Volume::open`] does (so OS-9 and DragonDOS, which use both sides as
    /// one disk, work too).
    ///
    /// ```
    /// use coco_disk::{Container, DiskImage, Layout, Volume};
    ///
    /// let two = Volume::format(Layout::RsDosDs35, Container::Raw)?.into_image();
    /// // Read back from a file, a raw image knows nothing of its sides.
    /// let two = DiskImage::from_bytes(&two.to_bytes())?;
    /// for n in 0..Volume::volumes(&two) {
    ///     let mut vol = Volume::open_volume(two.clone(), n)?;
    ///     vol.write("HELLO.TXT", b"hi", &Default::default())?;
    ///     assert_eq!(vol.side(), n);
    /// }
    /// assert!(Volume::open_volume(two, 2).is_err());
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn open_volume(image: DiskImage, n: u32) -> Result<Self> {
        let volumes = Self::volumes(&image);
        if n >= volumes {
            return Err(Error::UnknownFileSystem(format!(
                "the image has {volumes} disk{}, not a disk {n}",
                if volumes == 1 { "" } else { "s" }
            )));
        }
        if volumes == 1 {
            return Self::open(image);
        }
        let image = Self::two_sided(&image).unwrap_or(image);
        Self::open_side(image, n)
    }

    /// The side of the image the file system is on: 0, unless the volume was made
    /// by [`Volume::open_side`].
    pub fn side(&self) -> u32 {
        self.side
    }

    /// Open `image` as [`FileSystem::Raw`] whatever it holds: sectors
    /// only, e.g. to repair a damaged disk by hand.
    pub fn open_raw(image: DiskImage) -> Self {
        Self {
            image,
            fs: FileSystem::Raw,
            granules: 0,
            side: 0,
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
    ///
    /// An OS-9 layout makes a disk as OS-9's `format` does (named `NEW`; see
    /// [`Volume::format_with`] to choose): all zeros but the disk's description,
    /// the allocation bitmap, and the root directory.
    pub fn format(layout: Layout, container: Container) -> Result<Self> {
        Self::format_with(layout, container, &FormatOptions::named("NEW"))
    }

    /// Like [`Volume::format`], with the [`FormatOptions`] an OS-9 disk
    /// records.
    ///
    /// ```
    /// use coco_disk::{Container, FormatOptions, Layout, Volume};
    ///
    /// let vol = Volume::format_with(Layout::Os9Ss35, Container::Raw, &FormatOptions::named("WORK"))?;
    /// assert_eq!(vol.volume_name().unwrap(), b"WORK");
    /// assert_eq!(vol.free_sectors()?, 620);
    /// assert!(vol.list("")?.is_empty());
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn format_with(
        layout: Layout,
        container: Container,
        options: &FormatOptions,
    ) -> Result<Self> {
        let hard = matches!(layout, Layout::Os9HardDisk(_));
        if hard && container != Container::Raw {
            return Err(Error::NotRepresentable(
                "an OS-9 hard disk image is a raw file".into(),
            ));
        }
        if let Layout::Os9HardDisk(sectors) = layout
            && (sectors == 0 || sectors % 18 != 0)
        {
            return Err(Error::NotRepresentable(
                "a hard disk image's sectors are a multiple of 18".into(),
            ));
        }
        let mut image = DiskImage::new(container, layout.tracks(), layout.sides(), 18, 256)?;
        if layout.file_system() == FileSystem::Os9 {
            os9_format::format(&mut image, options, hard)?;
        } else if layout.file_system() == FileSystem::DragonDos {
            dragondos::format(&mut image)?;
        } else {
            rsdos::format(&mut image);
        }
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
            RsDos::open(&self.image, self.side, self.granules)
        } else {
            Err(self.no_files())
        }
    }

    fn os9(&self) -> Result<Os9<'_>> {
        if self.fs == FileSystem::Os9 {
            Os9::open(&self.image)
        } else {
            Err(self.no_files())
        }
    }

    fn dragon(&self) -> Result<DragonDos<'_>> {
        if self.fs == FileSystem::DragonDos {
            DragonDos::open(&self.image)
        } else {
            Err(self.no_files())
        }
    }

    /// A DragonDOS entry's listing.
    fn dragon_entry(dd: &DragonDos<'_>, e: &dragondos::Entry) -> DirEntry {
        let chain = dd.chain(e);
        let header = chain
            .extents
            .first()
            .and_then(|x| dd.sector(x.lsn).ok())
            .and_then(|b| dragondos::header(&b));
        DirEntry {
            name: e.file_name(),
            kind: EntryKind::File,
            size: chain.size(),
            sectors: chain.sectors(),
            file_type: header.and_then(|h| match h.kind {
                1 => Some(FileType::Basic),
                2 => Some(FileType::MachineCode),
                _ => None,
            }),
            ascii: None,
            attributes: None,
            owner: None,
            modified: None,
            created: None,
            descriptor: None,
            locked: Some(e.is_protected()),
            load_address: header.map(|h| h.load),
            exec_address: header.map(|h| h.exec),
            damaged: chain.fault,
        }
    }

    /// The error for a file call on a disk with no file system we can use.
    fn no_files(&self) -> Error {
        Error::Unsupported(format!("files on {} disks", self.fs.name()))
    }

    fn path(&self, path: &[u8]) -> Vec<u8> {
        if self.uppercase {
            path.to_ascii_uppercase()
        } else {
            path.to_vec()
        }
    }

    /// The disk's name: an OS-9 disk's, which may be empty. `None` on file
    /// systems that don't keep one.
    pub fn volume_name(&self) -> Option<Vec<u8>> {
        Some(self.os9().ok()?.lsn0.name)
    }

    /// Granules free on the disk (each 9 sectors). Counts only those the
    /// image file holds: some end part way through a disk. RS-DOS only.
    pub fn free_granules(&self) -> Result<u32> {
        let fs = self.rsdos()?;
        Ok(fs.free_granules(&rsdos::usable_granules(
            &self.image,
            self.side,
            self.granules,
        )))
    }

    /// Sectors free: on RS-DOS nine for each free granule; on OS-9 the
    /// sectors of the clusters the allocation bitmap shows free.
    pub fn free_sectors(&self) -> Result<u32> {
        match self.fs {
            FileSystem::Os9 => {
                let os9 = self.os9()?;
                Ok(os9.free_clusters()? * os9.lsn0.cluster)
            }
            FileSystem::DragonDos => self.dragon()?.free_sectors(),
            _ => Ok(self.free_granules()? * 9),
        }
    }

    /// Bytes free: 256 for each free sector (2,304 for each free RS-DOS
    /// granule).
    pub fn free_bytes(&self) -> Result<u32> {
        match self.fs {
            FileSystem::Os9 | FileSystem::DragonDos => Ok(self.free_sectors()? * 256),
            _ => Ok(self.free_granules()? * GRANULE_BYTES as u32),
        }
    }

    fn entry_of(fs: &RsDos<'_>, e: &rsdos::Entry) -> DirEntry {
        let extent = fs.extent(e);
        DirEntry {
            name: e.file_name(),
            kind: EntryKind::File,
            size: extent.size as u32,
            sectors: extent.sectors as u32,
            file_type: Some(FileType::from_byte(e.file_type)),
            ascii: Some(e.ascii != 0),
            attributes: None,
            owner: None,
            modified: None,
            created: None,
            descriptor: None,
            locked: None,
            load_address: None,
            exec_address: None,
            damaged: extent.chain.fault.is_some(),
        }
    }

    /// An OS-9 directory entry's listing. A descriptor that can't be read
    /// (off the disk) gives an empty, damaged entry.
    fn os9_entry(os9: &Os9<'_>, name: Vec<u8>, fd: Result<Fd>, descriptor: u32) -> DirEntry {
        let mut entry = DirEntry {
            name,
            kind: EntryKind::File,
            size: 0,
            sectors: 0,
            file_type: None,
            ascii: None,
            attributes: None,
            owner: None,
            modified: None,
            created: None,
            descriptor: Some(descriptor),
            locked: None,
            load_address: None,
            exec_address: None,
            damaged: true,
        };
        if let Ok(fd) = fd {
            let beyond = fd
                .segments
                .iter()
                .any(|s| u64::from(s.lsn) + u64::from(s.count) > u64::from(os9.lsn0.total));
            entry.kind = if fd.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            entry.size = fd.size;
            entry.sectors = (fd.sectors() + 1).min(u64::from(u32::MAX)) as u32;
            entry.attributes = Some(Attributes::from_byte(fd.attributes));
            entry.owner = Some(fd.owner);
            entry.modified = fd.modified_time();
            entry.created = fd.created_time();
            entry.damaged = beyond || u64::from(fd.size) > fd.sectors() * os9::SECTOR as u64;
        }
        entry
    }

    /// The files on the disk, in directory order. On RS-DOS, which has no
    /// directories, `dir` must be empty; on OS-9 it is the path of a
    /// directory (`""` or `"/"` for the root), and the `.` and `..` entries
    /// every directory has are left out.
    pub fn list(&self, dir: impl AsRef<[u8]>) -> Result<Vec<DirEntry>> {
        if self.fs == FileSystem::Os9 {
            let os9 = self.os9()?;
            let path = dir.as_ref();
            let fd = os9.lookup(path)?;
            if !fd.is_dir() {
                return Err(Error::NotADirectory(
                    String::from_utf8_lossy(path).into_owned(),
                ));
            }
            return Ok(os9
                .entries(&fd)?
                .into_iter()
                .filter(|e| e.name != b"." && e.name != b"..")
                .map(|DirItem { name, fd }| Self::os9_entry(&os9, name, os9.fd(fd), fd))
                .collect());
        }
        if !dir.as_ref().is_empty() {
            return Err(Error::Unsupported(format!(
                "directories on {} disks",
                self.fs.name()
            )));
        }
        if self.fs == FileSystem::DragonDos {
            let dd = self.dragon()?;
            return Ok(dd
                .entries()?
                .iter()
                .map(|e| Self::dragon_entry(&dd, e))
                .collect());
        }
        let fs = self.rsdos()?;
        Ok(fs
            .entries()?
            .iter()
            .map(|e| Self::entry_of(&fs, e))
            .collect())
    }

    /// The entry at `path`, without listing the whole directory. (On OS-9
    /// the root directory's name is empty.)
    pub fn entry(&self, path: impl AsRef<[u8]>) -> Result<DirEntry> {
        if self.fs == FileSystem::Os9 {
            let os9 = self.os9()?;
            let (name, fd) = os9.lookup_named(path.as_ref())?;
            let lsn = fd.lsn;
            return Ok(Self::os9_entry(&os9, name, Ok(fd), lsn));
        }
        if self.fs == FileSystem::DragonDos {
            let dd = self.dragon()?;
            let (name, ext) = dragondos::parse_name(path.as_ref())?;
            return Ok(Self::dragon_entry(&dd, &dd.find(&name, &ext)?));
        }
        let fs = self.rsdos()?;
        let e = fs.find(&self.path(path.as_ref()))?;
        Ok(Self::entry_of(&fs, &e))
    }

    /// Is there a file at `path`?
    pub fn exists(&self, path: impl AsRef<[u8]>) -> bool {
        self.entry(path).is_ok()
    }

    /// A file's contents. Fails with [`Error::IsDirectory`] for an OS-9
    /// directory.
    pub fn read(&self, path: impl AsRef<[u8]>) -> Result<Vec<u8>> {
        if self.fs == FileSystem::Os9 {
            let os9 = self.os9()?;
            let fd = os9.lookup(path.as_ref())?;
            if fd.is_dir() {
                return Err(Error::IsDirectory(
                    String::from_utf8_lossy(path.as_ref()).into_owned(),
                ));
            }
            return os9.read(&fd);
        }
        if self.fs == FileSystem::DragonDos {
            let dd = self.dragon()?;
            let (name, ext) = dragondos::parse_name(path.as_ref())?;
            return dd.read(&dd.find(&name, &ext)?);
        }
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
    /// part of the file system. On OS-9 the sectors are numbered as OS-9
    /// numbers them (LSN), and a file's path is its names from the root,
    /// joined by `/`. Fails if the disk has no file system this can check.
    ///
    /// ```
    /// use coco_disk::{Container, FileType, Layout, SectorUse, Volume, WriteOptions};
    ///
    /// let mut vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// vol.write("HI.TXT", b"hello", &WriteOptions::rsdos(FileType::Text, true))?;
    /// let map = vol.sector_map()?;
    /// let at = |track: usize, sector: usize| track * 18 + sector - 1;
    /// assert_eq!(map[at(17, 2)], SectorUse::System); // the FAT
    /// assert_eq!(map[at(17, 3)], SectorUse::Directory(vec![]));
    /// assert_eq!(map[at(16, 1)], SectorUse::File(b"HI.TXT".to_vec())); // granule 32
    /// assert_eq!(map[at(0, 1)], SectorUse::Free);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn sector_map(&self) -> Result<Vec<SectorUse>> {
        if self.fs == FileSystem::Os9 {
            return Ok(check::os9(&self.image)?.0);
        }
        if self.fs == FileSystem::DragonDos {
            return Ok(check::dragondos(&self.image)?.0);
        }
        self.rsdos()?;
        Ok(check::rsdos(&self.image, self.side, self.granules)?.0)
    }

    /// Check the whole disk, changing nothing, and report its **damage**: what
    /// can lose or hide data, or stop the real system reading a file. (Things that are merely unusual, which the real system copes
    /// with, are left out: [`Volume::validate_strict`] has those too, and
    /// [`Problem::severity`] says which is which.) Every file's granules can
    /// be followed to a proper end, no granule belongs to two files or is
    /// marked free while a file uses it, no sector of a file can't be read,
    /// and no two files share a name. An empty list means the disk is
    /// sound. Fails only if the disk has no file system this can check.
    ///
    /// On OS-9 it checks that every file and directory can be followed (its
    /// descriptor, its segments within the disk, its size within its
    /// segments), that directories begin with `..` and `.` naming the right
    /// sectors, that no sector is claimed twice, that the allocation bitmap
    /// marks every sector a file uses, that no two names in a directory
    /// differ only in case, and that link counts, where a disk keeps them,
    /// are right. Problems with sectors are reported as runs ("sectors 100
    /// to 119 are marked free but belong to file CMDS/shell"). Sectors marked
    /// in use that nothing uses (lost space, or a reservation) only reduce the
    /// space there is, and are reported by [`Volume::validate_strict`].
    ///
    /// ```
    /// use coco_disk::{Container, FileType, Layout, Volume, WriteOptions};
    ///
    /// let mut vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// vol.write("HI.TXT", b"hello", &WriteOptions::rsdos(FileType::Text, true))?;
    /// for problem in vol.validate()? {
    ///     println!("{problem}"); // e.g. "granule 12 is marked free but belongs to file HI.TXT"
    /// }
    /// assert!(vol.validate()?.is_empty());
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn validate(&self) -> Result<Vec<Problem>> {
        Ok(self
            .validate_strict()?
            .into_iter()
            .filter(|p| p.severity() == Severity::Damage)
            .collect())
    }

    /// Like [`Volume::validate`], but reports everything unusual about the
    /// disk, not only the damage: the [`Severity::Irregularity`] problems too,
    /// which the real system copes with (see [`Problem::severity`]). Each
    /// problem says which it is, so none can be mistaken for the other.
    ///
    /// On a copy-protected DMK disk, for instance, a track of sectors with
    /// wrong CRCs in space marked in use by no file is an irregularity, not
    /// damage: it is how the disk keeps Disk BASIC away.
    pub fn validate_strict(&self) -> Result<Vec<Problem>> {
        if self.fs == FileSystem::Os9 {
            return Ok(check::os9(&self.image)?.1);
        }
        if self.fs == FileSystem::DragonDos {
            return Ok(check::dragondos(&self.image)?.1);
        }
        self.rsdos()?;
        Ok(check::rsdos(&self.image, self.side, self.granules)?.1)
    }

    // -- Changing files --------------------------------------------------

    /// The granules files can be written to, if they can: no more than 80
    /// tracks, with only the granules whose sectors the image holds counted.
    fn writable(&self) -> Result<(u32, rsdos::Usable)> {
        self.rsdos()?;
        if self.granules > rsdos::MAX_WRITABLE_GRANULES {
            return Err(Error::Unsupported(
                "changing an RS-DOS disk of more than 80 tracks (it can be read)".into(),
            ));
        }
        Ok((
            self.granules,
            rsdos::usable_granules(&self.image, self.side, self.granules),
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
        if self.fs == FileSystem::Os9 {
            return os9_write::check_name(&self.path(name.as_ref()));
        }
        if self.fs == FileSystem::DragonDos {
            return dragondos::parse_name(name.as_ref()).map(|_| ());
        }
        names::split_new(&self.path(name.as_ref())).map(|_| ())
    }

    /// Write a file. [`WriteOptions`] say what to record about it: on RS-DOS
    /// a BASIC program is `WriteOptions::rsdos(FileType::Basic, false)`, or
    /// `(FileType::Basic, true)` if saved as text; ASCII data is
    /// `(FileType::Data, true)`, machine code `(FileType::MachineCode, false)`.
    ///
    /// If a file of that name is already there this fails with
    /// [`Error::AlreadyExists`], unless [`Volume::set_overwrite`] is on;
    /// then it's replaced (its space freed first, so a file that only fits
    /// once the old one is gone still fits). On RS-DOS, as SAVE does, the
    /// replacement keeps the file's directory slot; on OS-9, where nothing
    /// replaces a file in place, it is deleted and written again; on DragonDOS
    /// the old file is kept as `NAME.BAK` (a `NAME.BAK` already there is deleted
    /// first), as the real DOS does.
    ///
    /// Space is chosen as the real system chooses it. RS-DOS: granules spread
    /// out from the directory track. Like the real thing, a file always ends in
    /// a sector holding fewer than 256 bytes of it, so one of an exact
    /// multiple of 256 bytes takes a sector more, and an empty file takes
    /// a granule. The unused rest of a file's last sector keeps whatever
    /// it held (all `$FF` on a new disk).
    ///
    /// ```
    /// use coco_disk::{Container, Error, FileType, Layout, Volume, WriteOptions};
    ///
    /// let mut vol = Volume::format(Layout::RsDos35, Container::Raw)?;
    /// let text = WriteOptions::rsdos(FileType::Text, true);
    /// vol.write("NOTES.TXT", b"first", &text)?;
    /// // A second write of the same name is refused, until allowed:
    /// let again = vol.write("NOTES.TXT", b"second", &text);
    /// assert!(matches!(again, Err(Error::AlreadyExists(_))));
    /// vol.set_overwrite(true);
    /// vol.write("NOTES.TXT", b"second", &text)?;
    /// assert_eq!(vol.read("NOTES.TXT")?, b"second");
    /// assert_eq!(vol.free_granules()?, 67);
    /// # Ok::<(), Error>(())
    /// ```
    pub fn write(
        &mut self,
        path: impl AsRef<[u8]>,
        data: &[u8],
        options: &WriteOptions,
    ) -> Result<()> {
        if self.fs == FileSystem::Os9 {
            let plan = os9_write::plan_write(
                &self.os9()?,
                &self.path(path.as_ref()),
                data,
                &os9_new(options),
                self.overwrite,
            )?;
            return plan.apply(&mut self.image);
        }
        if self.fs == FileSystem::DragonDos {
            let plan =
                dragondos_write::plan_write(&self.dragon()?, path.as_ref(), data, self.overwrite)?;
            return plan.apply(&mut self.image);
        }
        let (granules, usable) = self.writable()?;
        let (name, ext) = names::split_new(&self.path(path.as_ref()))?;
        let file = rsdos::NewFile {
            name,
            ext,
            file_type: options.file_type.to_byte(),
            ascii: if options.ascii { 0xFF } else { 0x00 },
            data,
        };
        rsdos::plan_write(
            &self.image,
            self.side,
            granules,
            &usable,
            &file,
            self.overwrite,
        )?
        .apply(&mut self.image)
    }

    /// Would [`Volume::write`] of `len` bytes to `path` fit? `Ok(false)`
    /// when the disk or directory is too full; other problems (a bad
    /// name, a file in the way, ...) are errors, as `write` would give
    /// them.
    pub fn fits(&self, path: impl AsRef<[u8]>, len: usize) -> Result<bool> {
        if self.fs == FileSystem::Os9 {
            return os9_write::fits(&self.os9()?, &self.path(path.as_ref()), len, self.overwrite);
        }
        if self.fs == FileSystem::DragonDos {
            return dragondos_write::fits(&self.dragon()?, path.as_ref(), len, self.overwrite);
        }
        let (granules, usable) = self.writable()?;
        let (name, ext) = names::split_new(&self.path(path.as_ref()))?;
        let file = rsdos::NewFile {
            name,
            ext,
            file_type: 0,
            ascii: 0,
            data: &vec![0; len],
        };
        match rsdos::plan_write(
            &self.image,
            self.side,
            granules,
            &usable,
            &file,
            self.overwrite,
        ) {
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
        if self.fs == FileSystem::Os9 {
            let plan = os9_write::plan_delete(&self.os9()?, &self.path(path.as_ref()))?;
            return plan.apply(&mut self.image);
        }
        if self.fs == FileSystem::DragonDos {
            let plan = dragondos_write::plan_delete(&self.dragon()?, path.as_ref())?;
            return plan.apply(&mut self.image);
        }
        let (granules, _) = self.writable()?;
        let (name, ext) = names::split(&self.path(path.as_ref()))?;
        rsdos::plan_delete(&self.image, self.side, granules, &name, &ext)?.apply(&mut self.image)
    }

    /// Give a file the name `new_name`. Fails with
    /// [`Error::AlreadyExists`] if another file has that name.
    pub fn rename(&mut self, path: impl AsRef<[u8]>, new_name: impl AsRef<[u8]>) -> Result<()> {
        if self.fs == FileSystem::Os9 {
            let plan = os9_write::plan_rename(
                &self.os9()?,
                &self.path(path.as_ref()),
                &self.path(new_name.as_ref()),
            )?;
            return plan.apply(&mut self.image);
        }
        if self.fs == FileSystem::DragonDos {
            let plan =
                dragondos_write::plan_rename(&self.dragon()?, path.as_ref(), new_name.as_ref())?;
            return plan.apply(&mut self.image);
        }
        let (granules, _) = self.writable()?;
        let old = names::split(&self.path(path.as_ref()))?;
        let new = names::split_new(&self.path(new_name.as_ref()))?;
        rsdos::plan_rename(
            &self.image,
            self.side,
            granules,
            (&old.0, &old.1),
            (&new.0, &new.1),
        )?
        .apply(&mut self.image)
    }

    /// Make a directory (OS-9 only; RS-DOS has none). The parent must
    /// exist. The options' attributes (the directory bit is added), owner and
    /// date are recorded.
    pub fn make_dir(&mut self, path: impl AsRef<[u8]>, options: &WriteOptions) -> Result<()> {
        if self.fs != FileSystem::Os9 {
            return Err(Error::Unsupported(format!(
                "directories on {} disks",
                self.fs.name()
            )));
        }
        let plan =
            os9_write::plan_make_dir(&self.os9()?, &self.path(path.as_ref()), &os9_new(options))?;
        plan.apply(&mut self.image)
    }

    /// Protect a DragonDOS file against being changed, replaced, renamed or
    /// deleted, or take its protection off (DragonDOS only).
    pub fn set_locked(&mut self, path: impl AsRef<[u8]>, locked: bool) -> Result<()> {
        if self.fs != FileSystem::DragonDos {
            return Err(Error::Unsupported(format!(
                "protecting files on {} disks",
                self.fs.name()
            )));
        }
        let plan = dragondos_write::plan_protect(&self.dragon()?, path.as_ref(), locked)?;
        plan.apply(&mut self.image)
    }

    /// Set the attributes of an OS-9 file or directory. A directory stays
    /// a directory and a file a file.
    pub fn set_attributes(&mut self, path: impl AsRef<[u8]>, attributes: Attributes) -> Result<()> {
        if self.fs != FileSystem::Os9 {
            return Err(Error::Unsupported(format!(
                "attributes on {} disks",
                self.fs.name()
            )));
        }
        let plan = os9_write::plan_set_attributes(
            &self.os9()?,
            &self.path(path.as_ref()),
            attributes.to_byte(),
        )?;
        plan.apply(&mut self.image)
    }
}

/// What OS-9 records about a new file, from the options.
fn os9_new(options: &WriteOptions) -> os9_write::New {
    let (modified, created) = match options.when {
        Some(t) => {
            let y = (t.year - 1900) as u8;
            ([y, t.month, t.day, t.hour, t.minute], [y, t.month, t.day])
        }
        None => ([0; 5], [0; 3]),
    };
    os9_write::New {
        attributes: options.attributes.to_byte(),
        owner: options.owner,
        modified,
        created,
    }
}

/// OS-9: LSN 0 describes a disk, and the root directory's first sector
/// begins with the entries for `..` and `.` (their last characters have
/// the top bit set).
fn is_os9(image: &DiskImage) -> bool {
    Os9::open(image).is_ok_and(|os9| os9.root_looks_right())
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
        assert_eq!(list[0].file_type, Some(FileType::Basic));
        assert_eq!(list[0].ascii, Some(false));
        assert_eq!(list[1].name_text(), "NOTES.TXT");
        assert_eq!((list[1].size, list[1].sectors), (9, 1));
        assert!(list[1].ascii == Some(true) && !list[1].damaged);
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
            vol.write(
                "A.BAS",
                b"abc",
                &WriteOptions::rsdos(FileType::Basic, false),
            )
            .unwrap();
            vol.write(
                "B.DAT",
                &[7; 3000],
                &WriteOptions::rsdos(FileType::Data, true),
            )
            .unwrap();
            // Saved and opened again, it's the same RS-DOS disk.
            let again =
                Volume::open(DiskImage::from_bytes(&vol.image().to_bytes()).unwrap()).unwrap();
            assert_eq!(again.file_system(), FileSystem::RsDos);
            assert_eq!(again.free_granules().unwrap(), granules - 3);
            assert_eq!(again.read("A.BAS").unwrap(), b"abc");
            assert_eq!(again.read("B.DAT").unwrap(), vec![7; 3000]);
            let list = again.list("").unwrap();
            assert_eq!(
                (list[0].file_type, list[0].ascii),
                (Some(FileType::Basic), Some(false))
            );
            assert_eq!(
                (list[1].file_type, list[1].ascii),
                (Some(FileType::Data), Some(true))
            );
        }
    }

    #[test]
    fn names_are_checked_when_writing() {
        let mut vol = Volume::format(Layout::RsDos35, Container::Raw).unwrap();
        for bad in ["", "TOOLONGNAME.BAS", "A:B", "X.LONG", "A/B"] {
            assert!(
                matches!(
                    vol.write(bad, b"", &WriteOptions::rsdos(FileType::Data, true)),
                    Err(Error::BadName(_))
                ),
                "{bad}"
            );
            assert!(vol.check_name(bad).is_err());
        }
        assert!(vol.check_name("good.txt").is_ok());
        // Lower case is a different name, unless asked.
        vol.write(
            "mixed.dat",
            b"1",
            &WriteOptions::rsdos(FileType::Data, true),
        )
        .unwrap();
        vol.write(
            "MIXED.DAT",
            b"2",
            &WriteOptions::rsdos(FileType::Data, true),
        )
        .unwrap();
        assert_eq!(vol.list("").unwrap().len(), 2);
        vol.set_auto_uppercase(true);
        assert!(
            vol.write(
                "mixed.dat",
                b"3",
                &WriteOptions::rsdos(FileType::Data, true)
            )
            .is_err()
        );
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
        vol.write("A.DAT", b"aaa", &WriteOptions::rsdos(FileType::Data, true))
            .unwrap();
        vol.write("B.DAT", b"bbb", &WriteOptions::rsdos(FileType::Data, true))
            .unwrap();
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
        vol.write(
            "BIG.DAT",
            &vec![0; 60 * 2304],
            &WriteOptions::rsdos(FileType::Data, true),
        )
        .unwrap();
        assert!(!vol.fits("OTHER.DAT", 30 * 2304).unwrap());
        vol.set_overwrite(true);
        assert!(vol.fits("BIG.DAT", 66 * 2304).unwrap());
    }

    #[test]
    fn an_ados_disk_of_80_tracks_has_128_granules() {
        // ADOS keeps 128 granules on 80 tracks and zeros in the rest of the FAT sector.
        let mut image = Volume::format(Layout::RsDos80, Container::Raw)
            .unwrap()
            .into_image();
        let mut fat = image.read_sector(17, 0, 2).unwrap().into_owned();
        fat[128..].fill(0);
        image.write_sector(17, 0, 2, &fat).unwrap();
        let mut vol = Volume::open(image).unwrap();
        assert_eq!(vol.free_granules().unwrap(), 128);
        // a file of 127 granules fits, and the zeros stay as they are
        vol.write(
            "ALL.DAT",
            &vec![1; 127 * 2304 - 100],
            &WriteOptions::rsdos(FileType::Data, false),
        )
        .unwrap();
        assert_eq!(vol.free_granules().unwrap(), 1);
        assert_eq!(
            &vol.image().read_sector(17, 0, 2).unwrap()[128..],
            &[0; 128][..]
        );
        assert_eq!(vol.validate_strict().unwrap(), []);
    }

    #[test]
    fn double_sided_disks_have_a_disk_on_each_side_and_80_tracks_work() {
        // On a double-sided image each side is an RS-DOS disk of its own.
        let mut image = DiskImage::new(Container::Jvc, 40, 2, 18, 256).unwrap();
        image.fill(0xFF);
        let mut vol = Volume::open(image).unwrap();
        assert_eq!(vol.file_system(), FileSystem::RsDos);
        assert_eq!(vol.side(), 0);
        assert!(vol.list("").unwrap().is_empty());
        let text = WriteOptions::rsdos(FileType::Text, true);
        vol.write("FRONT.TXT", b"front", &text).unwrap();
        let mut back = Volume::open_side(vol.into_image(), 1).unwrap();
        assert_eq!(back.side(), 1);
        assert!(back.list("").unwrap().is_empty());
        back.write("BACK.TXT", &[9; 5000], &text).unwrap();
        assert_eq!(back.validate_strict().unwrap(), []);
        // each side has only its own files, and writing to one leaves the other
        let front = Volume::open_side(back.image().clone(), 0).unwrap();
        assert_eq!(front.list("").unwrap().len(), 1);
        assert_eq!(front.read("FRONT.TXT").unwrap(), b"front");
        assert!(!front.exists("BACK.TXT"));
        assert_eq!(front.validate_strict().unwrap(), []);
        assert_eq!(back.read("BACK.TXT").unwrap(), vec![9; 5000]);
        // the sector map says the other side is not part of this disk
        let map = back.sector_map().unwrap();
        assert_eq!(map[(17 * 2) * 18], SectorUse::Outside); // side 0, track 17, sector 1
        assert_eq!(map[(17 * 2 + 1) * 18 + 1], SectorUse::System); // side 1's FAT
        // a side that isn't there, or holds no RS-DOS disk
        assert!(Volume::open_side(back.image().clone(), 2).is_err());
        let single = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        assert!(Volume::open_side(single, 1).is_err());
        assert_eq!(Volume::volumes(back.image()), 2);
        // One of 80 tracks can be changed (as 40 can): 156 granules.
        let mut vol = Volume::format(Layout::RsDos80, Container::Raw).unwrap();
        assert_eq!(vol.free_granules().unwrap(), 156);
        vol.write(
            "B.TXT",
            &[1; 5000],
            &WriteOptions::rsdos(FileType::Text, true),
        )
        .unwrap();
        assert_eq!(vol.read("B.TXT").unwrap(), vec![1; 5000]);
        assert_eq!(vol.validate_strict().unwrap(), []);
        // A disk of no file system: no file calls at all.
        let mut raw = Volume::open_raw(DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap());
        assert!(matches!(
            raw.write("A.TXT", b"x", &WriteOptions::rsdos(FileType::Text, true)),
            Err(Error::Unsupported(_))
        ));
    }

    fn os9_volume() -> Volume {
        use crate::os9::tests::{Node, build};
        Volume::open(build(vec![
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
        ]))
        .unwrap()
    }

    #[test]
    fn os9_disks_are_listed_and_read() {
        let vol = os9_volume();
        assert_eq!(vol.file_system(), FileSystem::Os9);
        let can = vol.features();
        assert!(can.files && can.directories && can.dates && can.attributes && can.volume_name);
        assert_eq!(vol.volume_name(), Some(b"TEST".to_vec()));

        // The root, without the `.` and `..` every directory has.
        let root = vol.list("").unwrap();
        let names: Vec<String> = root.iter().map(DirEntry::name_text).collect();
        assert_eq!(names, ["hello", "Games"]);
        assert_eq!(vol.list("/").unwrap().len(), 2);
        let hello = &root[0];
        assert_eq!((hello.kind, hello.size), (EntryKind::File, 12));
        assert_eq!(hello.attributes.unwrap().to_string(), "----r-wr");
        assert!(root[1].is_dir() && root[1].attributes.unwrap().directory());
        assert_eq!(hello.owner, Some(7));
        assert_eq!(hello.modified.unwrap().to_string(), "1998-03-14 16:20:00");
        assert_eq!(hello.created.unwrap().to_string(), "1998-03-14 00:00:00");
        assert_eq!((hello.file_type, hello.ascii), (None, None));
        assert_eq!(hello.sectors, 2); // the descriptor and one sector
        assert!(!hello.damaged && hello.descriptor.is_some());

        // Paths: case doesn't matter; the entry has the name it was made with.
        assert_eq!(vol.read("HELLO").unwrap(), b"hello, world");
        assert_eq!(vol.read("/games/deep/X").unwrap(), b"x");
        assert_eq!(vol.entry("GAMES/big").unwrap().name_text(), "Big");
        assert_eq!(vol.entry("games/BIG").unwrap().size, 1000);
        assert_eq!(
            vol.read_range("games/big", 250..254).unwrap(),
            [250, 0, 1, 2]
        );
        assert!(vol.exists("Games/deep") && !vol.exists("Games/nope"));
        let inside = vol.list("games").unwrap();
        assert_eq!(
            inside.iter().map(DirEntry::name_text).collect::<Vec<_>>(),
            ["Big", "deep"]
        );
        assert_eq!(vol.entry("").unwrap().name, b"");
    }

    #[test]
    fn os9_path_errors() {
        let vol = os9_volume();
        assert!(matches!(vol.read("Games"), Err(Error::IsDirectory(_))));
        assert!(matches!(vol.list("hello"), Err(Error::NotADirectory(_))));
        assert!(matches!(vol.read("hello/x"), Err(Error::NotADirectory(_))));
        assert!(matches!(vol.read("nope"), Err(Error::NotFound(_))));
    }

    #[test]
    fn os9_free_space_is_counted_from_the_bitmap() {
        let vol = os9_volume();
        let free = vol.free_sectors().unwrap();
        assert!(free > 560 && free < 612, "{free}");
        assert_eq!(vol.free_bytes().unwrap(), free * 256);
        // RS-DOS's granules aren't an OS-9 notion.
        assert!(vol.free_granules().is_err());
        assert_eq!(vol.volume_name().unwrap(), b"TEST");
        // An RS-DOS disk has no volume name.
        let rsdos = Volume::open(build(&[])).unwrap();
        assert_eq!(rsdos.volume_name(), None);
    }

    #[test]
    fn volumes_counts_the_disks_in_an_image() {
        let one = |layout, container| Volume::format(layout, container).unwrap().into_image();
        // Raw images are read back without their sides.
        let reread = |image: DiskImage| DiskImage::from_bytes(&image.to_bytes()).unwrap();
        for container in [Container::Raw, Container::Jvc, Container::Vdk] {
            assert_eq!(
                Volume::volumes(&reread(one(Layout::RsDosDs35, container))),
                2,
                "{container:?}"
            );
            assert_eq!(Volume::volumes(&reread(one(Layout::RsDos35, container))), 1);
            assert_eq!(Volume::volumes(&reread(one(Layout::RsDos80, container))), 1);
        }
        assert_eq!(
            Volume::volumes(&reread(one(Layout::RsDosDs80, Container::Raw))),
            2
        );
        // OS-9 and DragonDOS use both sides as one disk.
        assert_eq!(
            Volume::volumes(&reread(one(Layout::Os9Ds40, Container::Raw))),
            1
        );
        // With files on them the disks are told apart too.
        let text = WriteOptions::rsdos(FileType::Text, true);
        let mut front = Volume::format(Layout::RsDosDs80, Container::Raw).unwrap();
        front.write("A.TXT", b"a", &text).unwrap();
        let mut back = Volume::open_side(front.into_image(), 1).unwrap();
        back.write("B.TXT", b"b", &text).unwrap();
        assert_eq!(Volume::volumes(&reread(back.into_image())), 2);
        let mut single = Volume::format(Layout::RsDos80, Container::Raw).unwrap();
        single.write("A.TXT", b"a", &text).unwrap();
        assert_eq!(Volume::volumes(&reread(single.into_image())), 1);
        // A raw image of two sides opens its back without being told.
        let two = reread(one(Layout::RsDosDs35, Container::Raw));
        assert_eq!(two.sides(), 1);
        assert_eq!(Volume::open_side(two, 1).unwrap().side(), 1);
    }

    #[test]
    fn open_volume_opens_either_disk_in_one_call() {
        let reread = |image: DiskImage| DiskImage::from_bytes(&image.to_bytes()).unwrap();
        let text = WriteOptions::rsdos(FileType::Text, true);
        let mut front = Volume::format(Layout::RsDosDs35, Container::Raw).unwrap();
        front.write("A.TXT", b"a", &text).unwrap();
        let mut back = Volume::open_side(front.into_image(), 1).unwrap();
        back.write("B.TXT", b"b", &text).unwrap();
        let two = reread(back.into_image());
        assert_eq!(two.sides(), 1);
        let v0 = Volume::open_volume(two.clone(), 0).unwrap();
        assert_eq!(
            (v0.side(), v0.exists("A.TXT"), v0.exists("B.TXT")),
            (0, true, false)
        );
        let v1 = Volume::open_volume(two.clone(), 1).unwrap();
        assert_eq!(
            (v1.side(), v1.exists("A.TXT"), v1.exists("B.TXT")),
            (1, false, true)
        );
        assert!(Volume::open_volume(two, 2).is_err());
        // One disk: n must be 0, and OS-9 opens whole.
        let os9 = reread(
            Volume::format(Layout::Os9Ds40, Container::Raw)
                .unwrap()
                .into_image(),
        );
        assert_eq!(
            Volume::open_volume(os9.clone(), 0).unwrap().fs,
            FileSystem::Os9
        );
        assert!(Volume::open_volume(os9, 1).is_err());
    }
}
