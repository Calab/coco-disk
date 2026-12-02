//! Read and write TRS-80 Color Computer and Dragon disk images, and the
//! files on them. Work in progress: the disk image containers (raw, JVC,
//! VDK and, to read, DMK) are done, and RS-DOS files can be listed, read, written, renamed
//! and deleted; OS-9, DragonDOS and writing DMK images are to come.
//!
//! The crate does no file I/O: read the image file's bytes, open them,
//! make changes, then save [`DiskImage::to_bytes`] the way your program
//! prefers.

#![warn(missing_docs)]

mod check;
mod dmk;
mod error;
pub mod formats;
mod image;
mod names;
mod rsdos;
mod volume;

pub use check::{Problem, SectorUse};
pub use error::{Error, Result};
pub use image::{Container, DiskImage};
pub use volume::{DirEntry, EntryKind, Features, FileSystem, FileType, Layout, Volume};
