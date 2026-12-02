//! Copy a file from this computer onto a Color Computer disk image.
//!
//! ```text
//! cargo run --example add -- GAMES.DSK HELLO.BAS hello.bas
//! cargo run --example add -- GAMES.DSK GAME.BIN game.bin
//! cargo run --example add -- GAMES.DSK NOTES notes.txt text
//! cargo run --example add -- GAMES.DSK SCORES.DAT scores.txt data ascii
//! cargo run --example add -- WORK.DSK SUB/notes notes.txt   # an OS-9 disk
//! ```
//!
//! On an OS-9 disk the name is a path (the directory must exist) and
//! needs no file type: OS-9 doesn't keep one. Nor does DragonDOS: the file
//! is put on the disk as it is (a BASIC or machine-code file already
//! starts with the nine-byte header DragonDOS uses).
//!
//! On an RS-DOS disk a directory entry records what the file is: a BASIC program, data, a
//! machine-language program or editor text, and whether it is ASCII or
//! binary. Leave them out and they come from the name's extension (`.BAS`,
//! `.DAT`, `.BIN`, `.TXT`). Give them as `basic`, `data`, `code` or `text`,
//! then `ascii` or `binary` (BASIC and code default to binary, data and
//! text to ASCII). The disk is changed in memory, then saved. Keep a
//! backup of any disk you care about.

use coco_disk::{DiskImage, FileSystem, FileType, Volume, WriteOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !(3..=5).contains(&args.len()) {
        eprintln!(
            "usage: cargo run --example add -- DISK.DSK NAME FILE [basic|data|code|text] [ascii|binary]"
        );
        std::process::exit(2);
    }
    let (image_path, name, file_path) = (&args[0], &args[1], &args[2]);

    let mut vol = Volume::open(DiskImage::from_bytes(&std::fs::read(image_path)?)?)?;
    let data = std::fs::read(file_path)?;

    // Refused (with a plain-English error) if the name is bad, the file
    // exists already, or the disk is full. Nothing changes if it is refused.
    if matches!(vol.file_system(), FileSystem::Os9 | FileSystem::DragonDos) {
        vol.write(name, &data, &WriteOptions::new())?;
        return save(&vol, image_path, data.len());
    }

    let kind = match args.get(3).map(|k| k.to_ascii_lowercase()) {
        Some(kind) => kind,
        None => match name
            .rsplit('.')
            .next()
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("BAS") => "basic",
            Some("DAT") => "data",
            Some("BIN") => "code",
            Some("TXT") => "text",
            _ => return Err("give the file type: basic, data, code or text".into()),
        }
        .to_string(),
    };
    let (file_type, mut ascii) = match kind.as_str() {
        "basic" => (FileType::Basic, false),
        "data" => (FileType::Data, true),
        "code" => (FileType::MachineCode, false),
        "text" => (FileType::Text, true),
        other => return Err(format!("unknown file type {other:?}").into()),
    };
    match args.get(4).map(String::as_str) {
        Some("ascii") => ascii = true,
        Some("binary") => ascii = false,
        Some(other) => return Err(format!("expected ascii or binary, not {other:?}").into()),
        None => {}
    }

    // To replace an existing file, call `vol.set_overwrite(true)` first.
    vol.write(name, &data, &WriteOptions::rsdos(file_type, ascii))?;
    save(&vol, image_path, data.len())
}

/// Save: write the new image beside the old one, then swap it in, so
/// a crash part-way can't leave a half-written disk.
fn save(vol: &Volume, image_path: &str, added: usize) -> Result<(), Box<dyn std::error::Error>> {
    let temp = format!("{image_path}.tmp");
    std::fs::write(&temp, vol.image().to_bytes())?;
    std::fs::rename(&temp, image_path)?;

    println!(
        "Added {added} bytes to {image_path}; {} bytes free.",
        vol.free_bytes()?
    );
    Ok(())
}
