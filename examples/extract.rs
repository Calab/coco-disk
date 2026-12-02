//! Read one file off a Color Computer disk image and save it on this
//! computer.
//!
//! ```text
//! cargo run --example extract -- GAMES.DSK HELLO.BAS hello.bas
//! ```
//!
//! The library does no file I/O: this program reads the image file,
//! hands the bytes to the library, and writes out what comes back. The
//! file is written exactly as it is on the disk: a tokenised BASIC program
//! stays tokenised, and a machine-language file keeps its load and
//! execute headers.

use coco_disk::{DiskImage, Volume};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [image_path, name, out_path] = args.as_slice() else {
        eprintln!("usage: cargo run --example extract -- DISK.DSK NAME OUT-FILE");
        std::process::exit(2);
    };

    // Open the disk: read the file, then give the bytes to the library.
    let vol = Volume::open(DiskImage::from_bytes(&std::fs::read(image_path)?)?)?;

    // Names are `NAME.EXT`, compared exactly as Disk BASIC does: `hello.bas`
    // is not `HELLO.BAS`. Call `vol.set_auto_uppercase(true)` first to
    // make the names you give upper case.
    let data = vol.read(name)?;

    std::fs::write(out_path, &data)?;
    println!("Wrote {} bytes to {out_path}.", data.len());
    Ok(())
}
