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

/// On a copy of every RS-DOS sample: write a file, check every other file
/// is untouched and the disk reopens, then delete it and check the disk
/// is back as it was.
#[test]
fn samples_accept_changes() {
    use coco_disk::{Error, FileSystem, FileType, Volume};
    let mut changed = 0;
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let mut vol = Volume::open(image).unwrap();
        if vol.file_system() != FileSystem::RsDos {
            continue;
        }
        let list = vol.list("").unwrap();
        // Contents of every undamaged file with a unique name. (A damaged
        // file can have a granule marked free, which a new file may take,
        // as it would on the real machine.)
        let snapshot = |vol: &Volume| -> Vec<(Vec<u8>, Vec<u8>)> {
            let list = vol.list("").unwrap();
            list.iter()
                .filter(|e| !e.damaged && list.iter().filter(|o| o.name == e.name).count() == 1)
                .map(|e| (e.name.clone(), vol.read(&e.name).unwrap()))
                .collect()
        };
        let before = snapshot(&vol);
        let sound = vol.validate().unwrap().is_empty();
        let free = vol.free_granules().unwrap();
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        match vol.write("ZZTEST.DAT", FileType::Data, false, &data) {
            Ok(()) => {}
            Err(Error::Unsupported(_) | Error::DiskFull { .. } | Error::DirectoryFull) => {
                println!("{name}: not changed");
                continue;
            }
            Err(Error::SectorNotFound { .. }) => {
                println!("{name}: not changed (its image is cut short)");
                continue;
            }
            Err(e) => panic!("{name}: {e}"),
        }
        changed += 1;
        assert!(vol.read("ZZTEST.DAT").unwrap() == data, "{name}");
        // A sound disk stays sound.
        if sound {
            assert_eq!(vol.validate().unwrap(), [], "{name}");
        }
        assert_eq!(vol.free_granules().unwrap(), free - 3, "{name}");
        assert_eq!(vol.list("").unwrap().len(), list.len() + 1, "{name}");
        for (file, contents) in &before {
            assert!(&vol.read(file).unwrap() == contents, "{name}");
        }
        // On a DMK image (a protected disk, say) only the sectors written
        // may differ, gaps, marks and the rest of the track included: every
        // byte that changed is in a sector that changed (its data or CRC).
        if vol.image().container() == coco_disk::Container::Dmk {
            let after = vol.image().to_bytes();
            assert_eq!(after.len(), bytes.len(), "{name}");
            let differing = bytes.iter().zip(&after).filter(|(a, b)| a != b).count();
            let orig = DiskImage::from_bytes(&bytes).unwrap();
            let sectors = (0..orig.sector_count())
                .filter(
                    |&i| match (orig.read_sector_at(i), vol.image().read_sector_at(i)) {
                        (Ok(a), Ok(b)) => a != b,
                        _ => false,
                    },
                )
                .count();
            assert!(sectors > 0 && differing > 0, "{name}");
            // Each changed sector can differ in its data and its 2 CRC bytes.
            assert!(
                differing <= sectors * 258,
                "{name}: {differing} bytes in {sectors} sectors"
            );
            println!("{name}: {differing} bytes changed, in {sectors} sectors");
        }
        // Saved and opened again, it is the same disk.
        let again = Volume::open(DiskImage::from_bytes(&vol.image().to_bytes()).unwrap()).unwrap();
        assert_eq!(again.file_system(), FileSystem::RsDos, "{name}");
        assert!(again.read("ZZTEST.DAT").unwrap() == data, "{name}");

        vol.delete("ZZTEST.DAT").unwrap();
        // On a disk with a damaged file, the new file can share granules
        // with it, and those are left alone when the new file goes (so
        // nothing a file might still use is freed).
        if !list.iter().any(|e| e.damaged) {
            assert_eq!(vol.free_granules().unwrap(), free, "{name}");
        }
        if sound {
            assert_eq!(vol.validate().unwrap(), [], "{name}");
        }
        // (A damaged file the new file took a granule from may now look
        // fine, so check the files that were fine before.)
        for (file, contents) in &before {
            assert!(&vol.read(file).unwrap() == contents, "{name}");
        }
        assert!(!vol.exists("ZZTEST.DAT"));
        println!("{name}: changed and put back");
    }
    println!("{changed} disks changed");
}

/// Check every RS-DOS sample: the sector map covers the image, agrees with
/// the free space, and `validate` says something sensible. Run with
/// `--nocapture` to see what it finds on these real (sometimes damaged)
/// disks.
#[test]
fn samples_validate() {
    use coco_disk::{FileSystem, SectorUse, Volume};
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let count = image.sector_count() as usize;
        let vol = Volume::open(image).unwrap();
        if vol.file_system() != FileSystem::RsDos {
            continue;
        }
        let map = vol.sector_map().unwrap();
        assert_eq!(map.len(), count, "{name}");
        let free = map.iter().filter(|u| **u == SectorUse::Free).count();
        let problems = vol.validate().unwrap();
        println!("{name}: {} problems", problems.len());
        for p in problems.iter().take(6) {
            println!("    {p}");
        }
        if problems.len() > 6 {
            println!("    ... and {} more", problems.len() - 6);
        }
        // Granules past the end of a cut-short image aren't in the map,
        // so the map's free sectors are the free ones that exist.
        assert!(free as u32 <= vol.free_sectors().unwrap() + 9, "{name}");
    }
}

/// What every DMK sample's tracks record: how many sectors are ordinary and
/// how many are the sort a protected disk uses. The figures for the protected
/// ones are those found independently, by reading the raw bytes with a
/// separate script, before this crate could read DMK at all. Run with
/// `--nocapture` to see the report.
#[test]
fn dmk_samples_protection_report() {
    use coco_disk::Container;
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        if image.container() != Container::Dmk {
            continue;
        }
        let (mut total, mut normal) = (0, 0);
        let (mut deleted, mut bad_data, mut bad_id, mut no_data) = (0, 0, 0, 0);
        let (mut other_size, mut single, mut wrong_cyl) = (0, 0, 0);
        for cylinder in 0..image.cylinders() {
            for side in 0..image.sides() {
                for s in image.track_sectors(cylinder, side).unwrap() {
                    total += 1;
                    normal += usize::from(s.is_normal() && s.size == 256);
                    deleted += usize::from(s.deleted);
                    bad_data += usize::from(s.has_data && !s.data_crc_ok);
                    bad_id += usize::from(!s.id_crc_ok);
                    no_data += usize::from(!s.has_data);
                    other_size += usize::from(s.size != 256);
                    single += usize::from(!s.double_density);
                    wrong_cyl += usize::from(u32::from(s.id_cylinder) != cylinder);
                }
            }
        }
        println!(
            "{name}: {total} sectors, {normal} ordinary; {deleted} deleted, {bad_data} bad data CRC, \
             {bad_id} bad ID CRC, {no_data} no data, {other_size} not 256 bytes, {single} single density, \
             {wrong_cyl} naming another cylinder"
        );
        // Figures from the independent survey (dmkscan.py), for what is real.
        if name.contains("iron1") {
            assert_eq!((other_size, wrong_cyl, single), (33, 32, 0), "{name}");
        }
        if name.contains("BARB1") {
            assert_eq!((bad_data, other_size, total), (18, 0, 721), "{name}");
        }
        if name.contains("gofdgame") {
            // 355 real sectors (the survey also counted 1,821 pointers that
            // point at no ID mark, which a controller skips), 31 of them 1,024
            // bytes and naming another cylinder.
            assert_eq!(
                (total, other_size, wrong_cyl, single),
                (355, 31, 31, 0),
                "{name}"
            );
        }
        if name.contains("wild1") {
            assert_eq!(total, 666, "{name}");
        }
        if name.contains("GS_Coco3_Demo") || name.contains("720k") {
            assert_eq!(normal, total, "{name}: nothing unusual about it");
        }
    }
}
