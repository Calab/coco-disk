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
//!
//! On a DMK or SDF image it also says what the track records about the sector
//! (deleted, a wrong CRC, an unusual size) and lists any sectors on the
//! track a controller couldn't find: the marks of a copy-protected disk.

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

    // What the track records first, so that a sector a controller can't find
    // is explained, not just refused. (Only DMK images record this; others
    // report every sector as ordinary.)
    for s in image.track_sectors(track, 0)? {
        let odd =
            !s.is_normal() || s.size != image.sector_size() || u32::from(s.id_cylinder) != track;
        if odd {
            println!(
                "  track also records sector {} (names cylinder {}, side {}, {} bytes{}{}{}{})",
                s.id,
                s.id_cylinder,
                s.id_side,
                s.size,
                if s.deleted { ", deleted" } else { "" },
                if s.id_crc_ok { "" } else { ", wrong ID CRC" },
                if s.has_data { "" } else { ", no data" },
                if s.has_data && !s.data_crc_ok {
                    ", wrong data CRC"
                } else {
                    ""
                },
            );
        }
    }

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

    // What the track says about this sector.
    let info = image.sector_info(track, 0, sector)?;
    if info.is_normal() && info.size == image.sector_size() {
        println!("An ordinary sector.");
    } else {
        println!(
            "{} bytes, {} density{}{}.",
            info.size,
            if info.double_density {
                "double"
            } else {
                "single"
            },
            if info.deleted { ", deleted" } else { "" },
            if info.data_crc_ok {
                ""
            } else {
                ", wrong data CRC"
            },
        );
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
