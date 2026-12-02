//! List everything on a Color Computer disk image, then check it.
//!
//! ```text
//! cargo run --example ls -- GAMES.DSK
//! ```
//!
//! Shows the disk as Disk BASIC's `DIR` would: name, extension, file type,
//! whether it is ASCII or binary, and the size, then the space left, then
//! any problems `validate` finds. A disk with no file system this crate can
//! read (OS-9 and DragonDOS are recognised but not supported yet) is
//! reported as sectors only.

use coco_disk::{DiskImage, Volume};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run --example ls -- DISK.DSK");
        std::process::exit(2);
    };
    let image = DiskImage::from_bytes(&std::fs::read(&path)?)?;
    println!(
        "{path}: {:?} image, {} tracks, {} side{}, {} sectors of {} bytes",
        image.container(),
        image.cylinders(),
        image.sides(),
        if image.sides() == 1 { "" } else { "s" },
        image.sectors_per_track(),
        image.sector_size(),
    );
    let vol = Volume::open(image)?;
    if !vol.features().files {
        println!("A {} disk: sectors only.", vol.file_system().name());
        return Ok(());
    }
    println!();
    for entry in vol.list("")? {
        let damaged = if entry.damaged { "  DAMAGED" } else { "" };
        println!(
            "{:12} {:12} {} {:7} bytes{damaged}",
            entry.name_text(),
            format!("{:?}", entry.file_type),
            if entry.ascii { "ASCII " } else { "binary" },
            entry.size,
        );
    }
    println!("{} bytes free.", vol.free_bytes()?);

    let problems = vol.validate()?;
    println!();
    if problems.is_empty() {
        println!("No problems found.");
    }
    for problem in problems {
        println!("Problem: {problem}");
    }
    Ok(())
}
