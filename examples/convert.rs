//! Convert a disk image between the two formats that record tracks: DMK
//! and the CocoSDC's SDF.
//!
//! ```text
//! cargo run --example convert -- PROTECTED.DMK PROTECTED.SDF
//! cargo run --example convert -- PROTECTED.SDF PROTECTED.DMK
//! ```
//!
//! Every sector keeps its ID, its data, its deleted mark and whether its
//! CRCs are good, so a protected disk stays protected. An image that can't
//! be held in the other format (an SDF track holds 6,250 bytes and 31
//! sectors) is refused, and nothing is written. The output file is never
//! overwritten.

use coco_disk::{Container, DiskImage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: cargo run --example convert -- IN.DMK|IN.SDF OUT.SDF|OUT.DMK");
        std::process::exit(2);
    }
    let to = match args[1]
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("sdf") => Container::Sdf,
        Some("dmk") => Container::Dmk,
        _ => return Err("the output file name must end in .sdf or .dmk".into()),
    };
    let image = DiskImage::from_bytes(&std::fs::read(&args[0])?)?;
    let converted = image.convert(to)?;

    // `create_new` refuses to overwrite a file that is already there.
    use std::io::Write;
    std::fs::File::create_new(&args[1])?.write_all(&converted.to_bytes())?;
    println!(
        "Converted {} ({:?}) to {} ({to:?}).",
        args[0],
        image.container(),
        args[1]
    );
    Ok(())
}
