//! List everything on a Color Computer disk image, then check it.
//!
//! ```text
//! cargo run --example ls -- GAMES.DSK              # the whole disk
//! cargo run --example ls -- GAMES.OS9 CMDS         # just the directory CMDS (and what is in it)
//! cargo run --example ls -- GAMES.OS9 -n           # only the root: don't go into directories
//! cargo run --example ls -- GAMES.OS9 CMDS -n      # only CMDS
//! cargo run --example ls -- GAMES.DSK -s           # strict: report irregularities too
//! ```
//!
//! Shows an RS-DOS disk as Disk BASIC's `DIR` would: name, extension, file
//! type, whether it is ASCII or binary, and the size. Shows an OS-9 disk as
//! `dir -e` would, every directory in turn: owner, date, attributes, the
//! sector of the file descriptor, size and name. An OS-9 disk's directories
//! are listed in turn unless you give `-n`. Then the space left, then
//! any problems `validate` finds. A disk with no file system this crate can
//! read (DragonDOS is recognised but not supported yet) is reported as
//! sectors only.
//!
//! The check reports damage (what can lose or hide data, or stop a file being
//! read). With `-s` it also reports irregularities: things unusual that the
//! real system copes with, such as space marked in use that no file uses, a
//! protected disk's unreadable sectors, or an image file shorter than the
//! disk it describes.

use coco_disk::{DiskImage, Error, FileSystem, Severity, Volume};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The image, then (OS-9) a directory to list, and -n not to go into
    // the directories inside it.
    let mut recurse = true;
    let mut strict = false;
    let mut args: Vec<String> = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg == "-n" {
            recurse = false;
        } else if arg == "-s" {
            strict = true;
        } else {
            args.push(arg);
        }
    }
    let Some(path) = args.first().cloned() else {
        eprintln!("usage: cargo run --example ls -- DISK.DSK [DIRECTORY] [-n] [-s]");
        std::process::exit(2);
    };
    let dir = args.get(1).cloned().unwrap_or_default();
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
        list_os9(&vol, &dir, 0, recurse)?;
    } else if vol.file_system() == FileSystem::DragonDos {
        for entry in vol.list("")? {
            let damaged = if entry.damaged { "  DAMAGED" } else { "" };
            let locked = if entry.locked == Some(true) {
                " P"
            } else {
                "  "
            };
            let kind = entry
                .file_type
                .map_or("Data".to_string(), |t| format!("{t:?}"));
            let addresses = match (entry.load_address, entry.exec_address) {
                (Some(load), Some(exec)) => format!("load ${load:04X} exec ${exec:04X}"),
                _ => String::new(),
            };
            println!(
                "{:12}{locked} {kind:12} {:7} bytes  {addresses}{damaged}",
                entry.name_text(),
                entry.size,
            );
        }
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

    let found = if strict {
        vol.validate_strict()
    } else {
        vol.validate()
    };
    match found {
        Ok(problems) => {
            println!();
            if problems.is_empty() {
                println!("No problems found.");
            }
            for problem in problems {
                let kind = match problem.severity() {
                    Severity::Damage => "Problem",
                    _ => "Irregularity",
                };
                println!("{kind}: {problem}");
            }
        }
        // (Checking an OS-9 disk isn't written yet.)
        Err(Error::Unsupported(why)) => println!("\nNot checked: {why}."),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Print directory `dir` of an OS-9 disk and, indented, those inside it.
fn list_os9(vol: &Volume, dir: &str, depth: usize, recurse: bool) -> coco_disk::Result<()> {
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
        if recurse && entry.is_dir() && !entry.damaged {
            let inner = if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            };
            list_os9(vol, &inner, depth + 1, recurse)?;
        }
    }
    Ok(())
}
