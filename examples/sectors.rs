//! Look at, or change, one sector (256 bytes) of a disk image.
//!
//! ```text
//! cargo run --example sectors -- GAMES.DSK 17 2        # hex dump
//! cargo run --example sectors -- GAMES.DSK 20 5 E5     # fill with $E5
//! ```
//!
//! Sectors are addressed by track and sector, as Disk BASIC does: track 17
//! sector 2 is the RS-DOS FAT, and sectors 3 to 11 are its directory. This
//! works on any image, even one with no file system on it (use the side
//! of a double-sided disk with a fifth argument). Filling a sector changes
//! the disk, and can damage it: use a copy.

use coco_disk::DiskImage;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !(3..=4).contains(&args.len()) {
        eprintln!("usage: cargo run --example sectors -- DISK.DSK TRACK SECTOR [FILL-BYTE-IN-HEX]");
        std::process::exit(2);
    }
    let path = &args[0];
    let track: u32 = args[1].parse()?;
    let sector: u32 = args[2].parse()?;

    let mut image = DiskImage::from_bytes(&std::fs::read(path)?)?;

    // A bad track or sector number is an error, not a panic. Side 0; a
    // double-sided image's other side is `image.read_sector(track, 1, sector)`.
    // (`read_sector` copies only where it must, e.g. a DMK image's
    // single-density sectors; `sector` always borrows.)
    let bytes = image.read_sector(track, 0, sector)?;
    println!("{path}, track {track} sector {sector}:");
    for (i, row) in bytes.chunks(16).enumerate() {
        let hex: Vec<String> = row.iter().map(|b| format!("{b:02X}")).collect();
        let text: String = row
            .iter()
            .map(|&b| {
                if (0x20..0x7F).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        println!("{:02X}: {}  {text}", i * 16, hex.join(" "));
    }

    if let Some(fill) = args.get(3) {
        let byte = u8::from_str_radix(fill, 16)?;
        // `write_sector` takes exactly one sector's worth of bytes. (On a DMK
        // image it also works out the sector's CRC again; see
        // `write_sector_crc` to do otherwise.)
        let len = image.read_sector(track, 0, sector)?.len();
        image.write_sector(track, 0, sector, &vec![byte; len])?;
        std::fs::write(path, image.to_bytes())?;
        println!("Filled the sector with ${byte:02X} and saved {path}.");
    }
    Ok(())
}
