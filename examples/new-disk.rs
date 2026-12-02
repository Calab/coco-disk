//! Make a new, blank, formatted disk image.
//!
//! ```text
//! cargo run --example new-disk -- NEW.DSK          # 35 tracks
//! cargo run --example new-disk -- NEW.DSK 40       # 40 tracks
//! cargo run --example new-disk -- NEW.DSK ds40     # two 40-track disks, one a side (also 80, ds35, ds80)
//! cargo run --example new-disk -- NEW.DSK dragon   # DragonDOS, 40 tracks
//! cargo run --example new-disk -- NEW.DSK dragon-ds80   # also dragon-80, dragon-ds40
//! cargo run --example new-disk -- NEW.DSK os9      # OS-9, 35 tracks
//! cargo run --example new-disk -- NEW.DSK os9-40 NAME   # also os9-ds40, os9-ds80
//! cargo run --example new-disk -- NEW.DSK os9-hd:20000 # an OS-9 hard disk image
//! ```
//!
//! An OS-9 disk is formatted as OS-9's `format` does it, and takes an
//! optional disk name (`NEW` if none).
//!
//! The kind of file comes from its extension: `.dsk` is a plain image of
//! sectors (what nearly every emulator reads), `.jvc` has a JVC header
//! (which a standard disk doesn't need, so it comes out the same), `.vdk`
//! is the Dragon's format, `.dmk` records every track as a controller
//! sees it (what XRoar makes when it formats a new disk), and `.sdf` is the
//! CocoSDC's format, which does the same. The disk is
//! formatted as Disk BASIC's DSKINI does it: a `.dmk` is byte for byte what
//! the real DSKINI writes.

use coco_disk::{Container, FormatOptions, Layout, Volume};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !(1..=3).contains(&args.len()) {
        eprintln!(
            "usage: cargo run --example new-disk -- NEW.DSK [35|40|80|ds35|ds40|ds80|dragon|dragon-80|dragon-ds40|dragon-ds80|os9|os9-40|os9-ds40|os9-ds80|os9-hd:SECTORS] [NAME]"
        );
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
        Some("sdf") => Container::Sdf,
        _ => return Err("the file name must end in .dsk, .jvc, .vdk, .dmk or .sdf".into()),
    };
    let layout =
        match args.get(1).map(String::as_str) {
            None | Some("35") => Layout::RsDos35,
            Some("40") => Layout::RsDos40,
        Some("80") => Layout::RsDos80,
        Some("ds35") => Layout::RsDosDs35,
        Some("ds40") => Layout::RsDosDs40,
        Some("ds80") => Layout::RsDosDs80,
            Some("dragon") => Layout::DragonDos40,
            Some("dragon-80") => Layout::DragonDos80,
            Some("dragon-ds40") => Layout::DragonDosDs40,
            Some("dragon-ds80") => Layout::DragonDosDs80,
        Some("os9") => Layout::Os9Ss35,
            Some("os9-40") => Layout::Os9Ss40,
            Some("os9-ds40") => Layout::Os9Ds40,
            Some("os9-ds80") => Layout::Os9Ds80,
            Some(hd) if hd.starts_with("os9-hd:") => Layout::Os9HardDisk(hd[7..].parse()?),
            Some(other) => return Err(format!(
                "{other} tracks: choose 35, 40, 80, ds35, ds40, ds80, dragon, dragon-80, dragon-ds40, dragon-ds80, os9, os9-40, os9-ds40, os9-ds80 or os9-hd:SECTORS"
            )
            .into()),
        };

    // The same as DSKINI: a blank disk, ready to use.
    let name = args.get(2).map_or("NEW", String::as_str);
    let vol = Volume::format_with(layout, container, &FormatOptions::named(name))?;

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
