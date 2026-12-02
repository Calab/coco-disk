//! Read and write TRS-80 Color Computer and Dragon disk images, and the
//! files on them. Work in progress: so far only the disk image containers
//! (raw, JVC and VDK `.dsk` files) are done; the file systems (RS-DOS,
//! OS-9, DragonDOS) are to come.
//!
//! The crate does no file I/O: read the image file's bytes, open them,
//! make changes, then save [`DiskImage::to_bytes`] the way your program
//! prefers.

#![warn(missing_docs)]

mod error;
pub mod formats;
mod image;

pub use error::{Error, Result};
pub use image::{Container, DiskImage};
