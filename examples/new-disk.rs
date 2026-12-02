//! Make a new, blank, formatted disk image.
//!
//! ```text
//! cargo run --example new-disk -- NEW.DSK          # 35 tracks
//! cargo run --example new-disk -- NEW.DSK 40       # 40 tracks
//! ```
//!
//! The kind of file comes from its extension: `.dsk` is a plain image of
//! sectors (what nearly every emulator reads), `.jvc` has a JVC header
//! (which a standard disk doesn't need, so it comes out the same), `.vdk`
//! is the Dragon's format, and `.dmk` records every track as a controller
//! sees it (what XRoar makes when it formats a new disk). The disk is
//! formatted as Disk BASIC's DSKINI does it: a `.dmk` is byte for byte what
//! the real DSKINI writes.

use coco_disk::{Container, Layout, Volume};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !(1..=2).contains(&args.len()) {
        eprintln!("usage: cargo run --example new-disk -- NEW.DSK [35|40]");
        std::process::exit(2);
    }
    let path = &args[0];
    let container = match path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("dsk") => Container::Raw,
        Some("jvc") => Container::Jvc,
        Some("vdk") => Container::Vdk,
        Some("dmk") => Container::Dmk,
        _ => return Err("the file name must end in .dsk, .jvc, .vdk or .dmk".into()),
    };
    let layout = match args.get(1).map(String::as_str) {
        None | Some("35") => Layout::RsDos35,
        Some("40") => Layout::RsDos40,
        Some(other) => return Err(format!("{other} tracks: choose 35 or 40").into()),
    };

    // The same as DSKINI: a blank disk, ready to use.
    let vol = Volume::format(layout, container)?;

    // `create_new` refuses to overwrite a file that is already there.
    use std::io::Write;
    std::fs::File::create_new(path)?.write_all(&vol.image().to_bytes())?;

    println!(
        "Made {path}: {} tracks, {} bytes free.",
        layout.tracks(),
        vol.free_bytes()?
    );
    Ok(())
}
