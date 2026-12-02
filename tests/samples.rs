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
                // (A protected disk's file can have a sector the controller
                // can't read, which the directory doesn't know.)
                Err(_) if matches!(vol.image().container(), Container::Dmk | Container::Sdf) => {}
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
    use coco_disk::{Error, FileSystem, FileType, Volume, WriteOptions};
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
                .filter_map(|e| Some((e.name.clone(), vol.read(&e.name).ok()?)))
                .collect()
        };
        let before = snapshot(&vol);
        let sound = vol.validate().unwrap().is_empty();
        let free = vol.free_granules().unwrap();
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        match vol.write(
            "ZZTEST.DAT",
            &data,
            &WriteOptions::rsdos(FileType::Data, false),
        ) {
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

/// FNV-1a, a hash simple enough to match in a script.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// Write every OS-9 sample's whole directory tree to `private/tmp/os9dump/`,
/// one line per file: path, owner, date, attributes, descriptor sector,
/// size, and a hash of its contents. `private/tools/xcheck_os9.py` compares
/// them with what Toolshed's `os9` tool says.
#[test]
#[ignore = "writes files for private/tools/xcheck_os9.py"]
fn dump_os9_listings() {
    use coco_disk::{FileSystem, Volume};
    fn walk(vol: &Volume, dir: &str, out: &mut String) {
        for e in vol.list(dir).unwrap() {
            let path = format!("{dir}/{}", e.name_text());
            let owner = e.owner.unwrap_or(0);
            let date = e.modified.map_or(String::new(), |t| {
                format!(
                    "{:04}/{:02}/{:02} {:02}{:02}",
                    t.year, t.month, t.day, t.hour, t.minute
                )
            });
            let hash = if e.is_dir() {
                String::new()
            } else {
                match vol.read(&path) {
                    Ok(data) => format!("{:016x}", fnv(&data)),
                    Err(err) => format!("ERR:{err}"),
                }
            };
            out.push_str(&format!(
                "{path}\t{}.{}\t{date}\t{}\t{:X}\t{}\t{hash}\n",
                owner >> 8,
                owner & 0xFF,
                e.attributes.map(|a| a.to_string()).unwrap_or_default(),
                e.descriptor.unwrap_or(0),
                e.size,
            ));
            if e.is_dir() && !e.damaged {
                walk(vol, &path, out);
            }
        }
    }
    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("private/tmp/os9dump");
    std::fs::create_dir_all(&out_dir).unwrap();
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let vol = Volume::open(image).unwrap();
        if vol.file_system() != FileSystem::Os9 {
            continue;
        }
        let mut out = String::new();
        walk(&vol, "", &mut out);
        std::fs::write(out_dir.join(format!("{name}.tsv")), out).unwrap();
    }
}

/// Every file of every OS-9 sample reads, and none is called damaged: the
/// truncated Becker images only lack sectors nothing uses.
#[test]
fn samples_os9_read_everything() {
    if samples().is_empty() {
        return; // no sample disks here, as on CI
    }
    use coco_disk::{FileSystem, Volume};
    fn walk(vol: &Volume, dir: &str, files: &mut usize, dirs: &mut usize, name: &str) {
        for e in vol.list(dir).unwrap() {
            let path = format!("{dir}/{}", e.name_text());
            assert!(!e.damaged, "{name}: {path} is damaged");
            if e.is_dir() {
                *dirs += 1;
                walk(vol, &path, files, dirs, name);
            } else {
                *files += 1;
                let data = vol
                    .read(&path)
                    .unwrap_or_else(|err| panic!("{name}: {path}: {err}"));
                assert_eq!(data.len(), e.size as usize, "{name}: {path}");
            }
        }
    }
    let (mut disks, mut files, mut dirs) = (0, 0, 0);
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let vol = Volume::open(image).unwrap();
        if vol.file_system() != FileSystem::Os9 {
            continue;
        }
        disks += 1;
        walk(&vol, "", &mut files, &mut dirs, &name);
        // Free space is a sensible number: not more than the disk.
        assert!(
            vol.free_sectors().unwrap() <= vol.image().sector_count().max(524_268),
            "{name}"
        );
    }
    println!("{disks} OS-9 disks: {dirs} directories, {files} files, all read");
    assert!(disks >= 60 && files > 1000);
}

/// Check every OS-9 sample: the sector map covers the image, every disk is
/// free of damage, and strict validation finds the three that have space
/// marked in use that nothing uses (orphaned files, and a stray sector).
/// Run with `--nocapture` to see the findings.
#[test]
fn samples_os9_validate() {
    if samples().is_empty() {
        return; // no sample disks here, as on CI
    }
    use coco_disk::{FileSystem, Problem, SectorUse, Volume};
    let (mut disks, mut with_lost_space) = (0, Vec::new());
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let count = image.sector_count() as usize;
        let vol = Volume::open(image).unwrap();
        if vol.file_system() != FileSystem::Os9 {
            continue;
        }
        disks += 1;
        let map = vol.sector_map().unwrap();
        assert_eq!(map.len(), count, "{name}");
        let free = map.iter().filter(|u| **u == SectorUse::Free).count() as u32;
        // The map's free sectors are the bitmap's, but for the few the bitmap
        // doesn't cover and those past the end of a short image.
        assert!(free <= vol.free_sectors().unwrap(), "{name}");
        // No damage on any of them.
        assert_eq!(vol.validate().unwrap(), [], "{name}");
        let lost: Vec<_> = vol
            .validate_strict()
            .unwrap()
            .into_iter()
            .filter(|p| matches!(p, Problem::SectorsUnowned { .. }))
            .collect();
        if !lost.is_empty() {
            println!(
                "{name}: {} runs of space in use that nothing uses",
                lost.len()
            );
            for p in lost.iter().take(4) {
                println!("    {p}");
            }
            with_lost_space.push(name);
        }
    }
    println!(
        "{disks} OS-9 disks, none damaged; {} with lost space",
        with_lost_space.len()
    );
    assert_eq!(with_lost_space.len(), 3, "{with_lost_space:?}");
    for n in ["CITY", "sstar", "LARRY1"] {
        assert!(with_lost_space.iter().any(|d| d.contains(n)), "{n}");
    }
}

/// What strict validation adds on every sample: irregularities only, and
/// the default result is exactly the strict result without them. Run with
/// `--nocapture` to see what real disks have.
#[test]
fn samples_strict_validation() {
    if samples().is_empty() {
        return; // no sample disks here, as on CI
    }
    use coco_disk::{Oddity, Problem, Severity, Volume};
    let mut counts: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        // (The SDF samples are protected disks of their own; their figures
        // are not part of this survey.)
        if image.container() == Container::Sdf {
            continue;
        }
        let vol = Volume::open(image).unwrap();
        if !vol.features().files {
            continue;
        }
        let default = vol.validate().unwrap();
        let strict = vol.validate_strict().unwrap();
        // Default = damage; strict = damage and irregularities, in the same order.
        let damage: Vec<_> = strict
            .iter()
            .filter(|p| p.severity() == Severity::Damage)
            .cloned()
            .collect();
        assert_eq!(default, damage, "{name}");
        for p in strict
            .iter()
            .filter(|p| p.severity() == Severity::Irregularity)
        {
            let kind = match p {
                Problem::Odd { oddity, .. } => match oddity {
                    Oddity::SpareBytesNotZero => "spare directory bytes used",
                    Oddity::UnusualFileType(_) => "file type beyond 3",
                    Oddity::LastSectorFull => "last sector recorded as 256 bytes",
                    Oddity::DataAfterEndMarker { .. } => "data after the directory end marker",
                    Oddity::FatBeyondTable => "FAT bytes past the granules",
                    Oddity::ImageShorter { .. } => "image shorter than its disk",
                    Oddity::LinkCountsNotKept { .. } => "OS-9 link counts not kept (0)",
                    Oddity::InvalidFileDates { .. } => "OS-9 file dates that aren't dates",
                    Oddity::InvalidDiskDate => "OS-9 disk date isn't a date",
                    Oddity::TrackSizeDiffers { .. } => "OS-9 DD.TKS differs from DD.SPT",
                    Oddity::BitmapShort { .. } => "OS-9 bitmap covers fewer sectors",
                    Oddity::UnknownFormatBits(_) => "OS-9 unknown DD.FMT bits",
                    _ => "other",
                },
                Problem::UnreadableSector { .. } => "sector that can't be read, not in a file",
                _ => "other",
            };
            counts
                .entry(kind.to_string())
                .or_default()
                .push(name.clone());
        }
    }
    for (kind, mut disks) in counts.clone() {
        disks.sort();
        disks.dedup();
        println!("{:3} disks: {kind}   e.g. {}", disks.len(), disks[0]);
    }
    let disks = |k: &str| {
        let mut v = counts.get(k).cloned().unwrap_or_default();
        v.dedup();
        v.len()
    };
    // The figures an independent survey of the raw bytes found.
    assert_eq!(disks("file type beyond 3"), 1);
    assert!(disks("spare directory bytes used") >= 6);
    assert!(disks("data after the directory end marker") >= 2);
    assert!(disks("image shorter than its disk") >= 40);
    // The independent survey found 48 OS-9 disks with link counts of 0 and
    // 5 with dates that aren't dates; one of those has only a creation date of
    // zero beside a good modified date, which the real `format` writes for the
    // root directory, so it is not counted here.
    assert_eq!(disks("OS-9 link counts not kept (0)"), 48);
    assert!(disks("OS-9 file dates that aren't dates") >= 4);
}

/// The DragonDOS samples read as Toolshed's `dgndos` reads them (names, sizes
/// and free space were compared by hand) and are sound.
#[test]
fn dragondos_samples_read_and_validate() {
    use coco_disk::{FileSystem, Oddity, Problem, Volume};
    let mut seen = 0;
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        let Ok(vol) = Volume::open(image) else {
            continue;
        };
        if vol.file_system() != FileSystem::DragonDos {
            continue;
        }
        seen += 1;
        let list = vol.list("").unwrap();
        let shown: Vec<(String, u32)> = list.iter().map(|e| (e.name_text(), e.size)).collect();
        println!(
            "{name}: {shown:?}, {} bytes free",
            vol.free_bytes().unwrap()
        );
        for e in &list {
            assert!(!e.damaged, "{name}: {}", e.name_text());
            assert_eq!(vol.read(&e.name).unwrap().len() as u32, e.size);
        }
        // (nyan-dragon.dsk was made by a tool that never wrote the copy of the
        // directory track, so track 16 is still the format's fill: an
        // irregularity, which the real DragonDOS doesn't mind.)
        let problems: Vec<_> = vol
            .validate_strict()
            .unwrap()
            .into_iter()
            .filter(|p| {
                !matches!(
                    p,
                    Problem::Odd {
                        oddity: Oddity::DirectoryCopyDiffers,
                        ..
                    }
                )
            })
            // (sdcx.vdk marks LSN 2 in use with no file there: boot code.)
            .filter(|p| {
                !(name.ends_with("sdcx.vdk")
                    && *p == Problem::SectorsUnowned { first: 2, count: 1 })
            })
            .collect();
        assert_eq!(problems, [], "{name}");
        assert!(vol.validate().unwrap().is_empty(), "{name}");
        if name.ends_with("nyan-dragon.dsk") {
            assert_eq!(shown, [("DEMO.BIN".to_string(), 7185)]);
            assert_eq!(vol.free_bytes().unwrap(), 167_680);
        }
        if name.ends_with("SETUP.VDK") {
            assert_eq!(shown.len(), 4);
            assert_eq!(shown[3], ("FIRMWARE.BIN".to_string(), 23_819));
            assert_eq!(vol.free_bytes().unwrap(), 148_480);
        }
        if name.ends_with("sdcx.vdk") {
            assert_eq!(shown[1], ("SDCX.BAS".to_string(), 44)); // in LSN 0, the boot sector
            assert_eq!(vol.free_bytes().unwrap(), 166_912);
        }
    }
    println!("{seen} DragonDOS samples");
}

/// What a track's sectors are: for comparing two images of one disk.
fn track_summary(image: &DiskImage) -> Vec<String> {
    let mut out = Vec::new();
    for cylinder in 0..image.cylinders() {
        for side in 0..image.sides() {
            for info in image.track_sectors(cylinder, side).unwrap() {
                // (the sector's data, if the controller could read it)
                let data = image
                    .read_sector(cylinder, side, u32::from(info.id))
                    .map(|d| d.iter().map(|&b| u32::from(b)).sum::<u32>())
                    .ok();
                out.push(format!("{cylinder}/{side} {info:?} {data:?}"));
            }
        }
    }
    out
}

/// The real SDF disks (made for the CocoSDC from protected originals) open
/// as they are, say the same things about their sectors when converted to DMK
/// and back, and the tracks that are formatted as DSKINI formats one have the
/// tables this crate makes.
#[test]
fn sdf_samples_open_convert_and_have_the_expected_tables() {
    let mut seen = 0;
    let mut standard_tracks = 0;
    let mut not_dmk = 0;
    // A blank disk's first track table, the one DSKINI's layout gives.
    let blank = DiskImage::new(Container::Sdf, 35, 1, 18, 256)
        .unwrap()
        .to_bytes();
    let blank_table = blank[512..512 + 256].to_vec();
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        if image.container() != Container::Sdf {
            continue;
        }
        seen += 1;
        assert_eq!(image.to_bytes(), bytes, "{name}");
        // (Some protected disks can't be held as DMK at all: refused, not lost.)
        let Ok(dmk) = image.convert(Container::Dmk) else {
            println!("{name}: not convertible to DMK");
            not_dmk += 1;
            continue;
        };
        let back = dmk.convert(Container::Sdf).unwrap();
        for (what, other) in [("as DMK", &dmk), ("back", &back)] {
            let (a, b) = (track_summary(&image), track_summary(other));
            if let Some(i) = (0..a.len().max(b.len())).find(|&i| a.get(i) != b.get(i)) {
                panic!(
                    "{name} {what}: first difference at sector {i} of {}:\n  {:?}\n  {:?}",
                    a.len(),
                    a.get(i),
                    b.get(i)
                );
            }
        }
        for t in 0..(bytes[4] as usize * bytes[5] as usize) {
            let at = 512 + t * 6656;
            let rec = &bytes[at..at + 6656];
            // A track of 18 sectors, every CRC good, in DSKINI's order and
            // place has this crate's table (but for the cylinder in each ID
            // and the offsets' tracks being the same).
            let table = &rec[..256];
            if table[0] == 18
                && (0..18)
                    .all(|i| table[8 + 8 * i + 1] & 0x80 == 0 && table[8 + 8 * i + 3] & 0x80 == 0)
            {
                let same_offsets = (0..18).all(|i| {
                    table[8 + 8 * i..8 + 8 * i + 4] == blank_table[8 + 8 * i..8 + 8 * i + 4]
                        && table[8 + 8 * i + 6] == blank_table[8 + 8 * i + 6]
                });
                if same_offsets {
                    standard_tracks += 1;
                }
            }
        }
    }
    println!(
        "{seen} SDF samples ({not_dmk} not convertible to DMK), {standard_tracks} tracks laid out as DSKINI does"
    );
    if seen > 0 {
        assert!(standard_tracks > 100, "{standard_tracks}");
    }
}

/// A DMK sample converts to SDF and back with the same sectors, if its tracks
/// fit in an SDF track.
#[test]
fn dmk_samples_convert_to_sdf() {
    for (name, bytes) in samples() {
        let Ok(image) = DiskImage::from_bytes(&bytes) else {
            continue;
        };
        if image.container() != Container::Dmk {
            continue;
        }
        match image.convert(Container::Sdf) {
            Ok(sdf) => {
                assert_eq!(track_summary(&image), track_summary(&sdf), "{name} as SDF");
                println!("{name}: converts to SDF");
            }
            Err(e) => println!("{name}: not converted ({e})"),
        }
    }
}
