//! The one error type the crate returns.

use std::fmt;

/// Everything that can go wrong reading or changing a disk image. More
/// kinds will be added, so a `match` needs a `_` arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The bytes aren't a disk image this crate understands; the text says
    /// why.
    NotAnImage(String),
    /// A valid image, but of a kind not supported (yet), e.g. a JVC file
    /// with a status byte before every sector.
    Unsupported(String),
    /// No sector with that cylinder, side and sector number on the disk.
    SectorNotFound {
        /// The cylinder (track) asked for, counted from 0.
        cylinder: u32,
        /// The side asked for, 0 or 1.
        side: u32,
        /// The sector number asked for (usually 1 to 18).
        sector: u32,
    },
    /// Sector indexes run from 0 to one less than the disk's sector count.
    SectorIndexOutOfRange {
        /// The index asked for.
        index: u32,
        /// The disk's sector count.
        count: u32,
    },
    /// Data written to a sector must be exactly the sector's length.
    WrongSectorLength {
        /// The sector's length.
        expected: usize,
        /// The length given.
        got: usize,
    },
    /// The disk doesn't hold the file system asked for; the text says why.
    UnknownFileSystem(String),
    /// The file system's own records don't add up (e.g. a file's granules
    /// lead off the disk); the text says where.
    Damaged(String),
    /// No file of that name.
    NotFound(String),
    /// A file of that name is already there.
    AlreadyExists(String),
    /// A directory was given where a file is needed (e.g. to read it).
    IsDirectory(String),
    /// A file was given where a directory is needed (e.g. in a path).
    NotADirectory(String),
    /// Not a date and time the file system can store.
    BadDate(String),
    /// The name breaks the file system's rules; the text says how.
    BadName(String),
    /// Not enough free space for the change. The units are those the file
    /// system gives space out in: RS-DOS granules (9 sectors, 2,304 bytes), OS-9
    /// clusters (usually a sector).
    DiskFull {
        /// Units the change needs.
        needed: u32,
        /// Units free.
        free: u32,
    },
    /// OS-9: the file would need more than the 48 segments a file descriptor
    /// holds, because the free space is too broken up.
    TooFragmented(String),
    /// Only an empty directory can be deleted.
    DirectoryNotEmpty(String),
    /// The directory has no room for another entry (RS-DOS holds 72, DragonDOS
    /// 160).
    DirectoryFull,
    /// DragonDOS: the file is protected, so it can't be changed, replaced,
    /// renamed or deleted until it is unprotected.
    Protected(String),
    /// The image can't be changed that way (e.g. a VDK file can't hold
    /// more than 255 tracks); the text says why.
    NotRepresentable(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotAnImage(why) => write!(f, "not a disk image: {why}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::SectorNotFound {
                cylinder,
                side,
                sector,
            } => write!(
                f,
                "no sector {sector} on track {cylinder}, side {side} of this disk"
            ),
            Error::SectorIndexOutOfRange { index, count } => write!(
                f,
                "sector index {index} is outside the disk (0 to {})",
                count.saturating_sub(1)
            ),
            Error::WrongSectorLength { expected, got } => {
                write!(f, "a sector holds {expected} bytes, but {got} were given")
            }
            Error::UnknownFileSystem(why) => write!(f, "unknown file system ({why})"),
            Error::Damaged(why) => write!(f, "damaged: {why}"),
            Error::NotFound(name) => write!(f, "{name} not found"),
            Error::AlreadyExists(name) => write!(f, "{name} already exists"),
            Error::IsDirectory(name) => write!(f, "{name} is a directory"),
            Error::NotADirectory(name) => write!(f, "{name} is not a directory"),
            Error::BadDate(when) => write!(f, "bad date: {when}"),
            Error::BadName(why) => write!(f, "bad name: {why}"),
            Error::DiskFull { needed, free } => {
                write!(f, "disk full: {needed} units of space needed, {free} free")
            }
            Error::DirectoryFull => write!(f, "the directory is full"),
            Error::TooFragmented(name) => {
                write!(
                    f,
                    "{name} would need more than 48 pieces: the free space is too broken up"
                )
            }
            Error::DirectoryNotEmpty(name) => write!(f, "{name} is not empty"),
            Error::Protected(name) => write!(f, "{name} is protected"),
            Error::NotRepresentable(why) => write!(f, "can't be stored that way: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// Shorthand for results from this crate.
pub type Result<T> = std::result::Result<T, Error>;
