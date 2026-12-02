//! List everything on a Color Computer disk image, then check it.
//!
//! ```text
//! cargo run --example ls -- GAMES.DSK
//! ```
//!
//! Shows an RS-DOS disk as Disk BASIC's `DIR` would: name, extension, file
//! type, whether it is ASCII or binary, and the size. Shows an OS-9 disk as
//! `dir -e` would, every directory in turn: owner, date, attributes, the
//! sector of the file descriptor, size and name. Then the space left, then
//! any problems `validate` finds. A disk with no file system this crate can
//! read (DragonDOS is recognised but not supported yet) is reported as
//! sectors only.

use coco_disk::{DiskImage, Error, FileSystem, Volume};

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
    if vol.file_system() == FileSystem::Os9 {
        let name = vol.volume_name().unwrap_or_default();
        println!("OS-9 disk \"{}\"", String::from_utf8_lossy(&name));
        println!();
        println!(" Owner    Last modified    Attributes Sector Bytecount Name");
        println!("-------   ---------------  ---------- ------ --------- ----");
        list_os9(&vol, "", 0)?;
    } else {
        for entry in vol.list("")? {
            let damaged = if entry.damaged { "  DAMAGED" } else { "" };
            println!(
                "{:12} {:12} {} {:7} bytes{damaged}",
                entry.name_text(),
                format!("{:?}", entry.file_type.unwrap()),
                if entry.ascii == Some(true) {
                    "ASCII "
                } else {
                    "binary"
                },
                entry.size,
            );
        }
    }
    println!("{} bytes free.", vol.free_bytes()?);

    match vol.validate() {
        Ok(problems) => {
            println!();
            if problems.is_empty() {
                println!("No problems found.");
            }
            for problem in problems {
                println!("Problem: {problem}");
            }
        }
        // (Checking an OS-9 disk isn't written yet.)
        Err(Error::Unsupported(why)) => println!("\nNot checked: {why}."),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Print directory `dir` of an OS-9 disk and, indented, those inside it.
fn list_os9(vol: &Volume, dir: &str, depth: usize) -> coco_disk::Result<()> {
    for entry in vol.list(dir)? {
        let name = entry.name_text();
        let date = entry.modified.map_or("                 ".to_string(), |t| {
            format!(
                "{:04}/{:02}/{:02} {:02}{:02}",
                t.year, t.month, t.day, t.hour, t.minute
            )
        });
        println!(
            "{:3}.{:<3}   {date}   {}   {:>6X} {:>9} {}{name}{}",
            entry.owner.unwrap_or(0) >> 8,
            entry.owner.unwrap_or(0) & 0xFF,
            entry
                .attributes
                .map_or("--------".into(), |a| a.to_string()),
            entry.descriptor.unwrap_or(0),
            entry.size,
            "  ".repeat(depth),
            if entry.damaged { "  DAMAGED" } else { "" },
        );
        if entry.is_dir() && !entry.damaged {
            let inner = if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            };
            list_os9(vol, &inner, depth + 1)?;
        }
    }
    Ok(())
}
