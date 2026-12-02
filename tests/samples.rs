//! Tests against real disk images in `samples/` (git-ignored, copyrighted).
//! They do nothing when the folder is missing, as on CI.

use coco_disk::{Container, DiskImage};
use std::path::Path;

fn samples() -> Vec<(String, Vec<u8>)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("samples");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<_> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

/// Every sample either opens and writes back byte for byte, or is refused
/// with a reason. Run with `--nocapture` to see how each one was read.
#[test]
fn samples_round_trip() {
    for (name, bytes) in samples() {
        match DiskImage::from_bytes(&bytes) {
            Ok(image) => {
                println!(
                    "{name}: {:?} {} cyl, {} sides, {} spt, {}-byte sectors, header {}",
                    image.container(),
                    image.cylinders(),
                    image.sides(),
                    image.sectors_per_track(),
                    image.sector_size(),
                    image.header().len()
                );
                assert_eq!(image.to_bytes(), bytes, "{name} changed");
            }
            Err(e) => println!("{name}: refused: {e}"),
        }
    }
}

#[test]
fn known_samples_are_read_as_expected() {
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        if name.ends_with("sdcx.vdk") {
            assert_eq!(image.container(), Container::Vdk);
            assert_eq!((image.cylinders(), image.sectors_per_track()), (40, 18));
        }
        if name.starts_with("161280-") {
            assert_eq!(image.container(), Container::Raw);
            assert_eq!(image.cylinders(), 35);
        }
    }
}
