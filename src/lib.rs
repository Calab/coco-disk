//! Read and write TRS-80 Color Computer and Dragon disk images, and the
//! files on them. Work in progress: the disk image containers (raw, JVC,
//! VDK, DMK and the CocoSDC's SDF) are done, and RS-DOS, OS-9 and DragonDOS disks can be made,
//! checked, and have their files listed, read, written, renamed and deleted
//! (OS-9 also has directories and attributes, DragonDOS protection).
//!
//! The crate does no file I/O: read the image file's bytes, open them,
//! make changes, then save [`DiskImage::to_bytes`] the way your program
//! prefers.

#![warn(missing_docs)]

mod check;
mod dmk;
mod dragondos;
mod dragondos_write;
mod error;
pub mod formats;
mod image;
mod names;
mod os9;
mod os9_format;
mod os9_write;
mod rsdos;
mod sdf;
mod timestamp;
mod volume;

pub use check::{Oddity, Problem, SectorUse, Severity};
pub use error::{Error, Result};
pub use image::{Container, Crc, DiskImage, SectorInfo};
pub use timestamp::Timestamp;
pub use volume::{
    Attributes, DirEntry, EntryKind, Features, FileSystem, FileType, FormatOptions, Layout, Volume,
    WriteOptions,
};
