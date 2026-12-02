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

/// What file system each sample holds, and that every RS-DOS file reads
/// back at the size its entry says. Run with `--nocapture` to see them.
#[test]
fn samples_open_as_volumes() {
    use coco_disk::{FileSystem, Volume};
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let vol = Volume::open(image).unwrap();
        if vol.file_system() != FileSystem::RsDos {
            println!("{name}: {}", vol.file_system().name());
            continue;
        }
        let list = vol.list("").unwrap();
        let damaged = list.iter().filter(|e| e.damaged).count();
        println!(
            "{name}: RS-DOS, {} files ({damaged} damaged), {} granules free",
            list.len(),
            vol.free_granules().unwrap()
        );
        for e in &list {
            // Some disks have two files of one name; a name finds the first.
            if list.iter().filter(|o| o.name == e.name).count() > 1 {
                continue;
            }
            match vol.read(&e.name) {
                Ok(data) => assert_eq!(data.len(), e.size as usize, "{name}: {}", e.name_text()),
                Err(_) => assert!(
                    e.damaged,
                    "{name}: {} unreadable but not damaged",
                    e.name_text()
                ),
            }
        }
    }
}
