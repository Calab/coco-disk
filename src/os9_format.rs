//! Making a blank OS-9 disk, as OS-9's `format` makes one (the Tandy Level 1
//! `format` was run in XRoar and its disk compared byte for byte): every
//! sector zero but LSN 0 (the disk's description), the allocation bitmap, the
//! root directory's file descriptor and the first sector of the root
//! directory.

use crate::error::{Error, Result};
use crate::image::DiskImage;
use crate::os9::{ATTR_DIRECTORY, DIR_ENTRY, NAME_LEN, SECTOR};
use crate::volume::FormatOptions;

/// Sectors the root directory is given (what `format` gives it on every
/// floppy disk sampled; the one hard disk sampled has 8).
const ROOT_SECTORS_FLOPPY: u32 = 7;
const ROOT_SECTORS_HARD: u32 = 8;
/// The most bytes an allocation bitmap can have (`DD.MAP` is 16 bits).
const MAX_MAP_BYTES: u32 = 0xFFFF;

/// Format `image` (already blank, with its geometry) as an OS-9 disk.
pub(crate) fn format(
    image: &mut DiskImage,
    options: &FormatOptions,
    hard_disk: bool,
) -> Result<()> {
    let total = image.sector_count();
    let spt = image.sectors_per_track();
    let sides = image.sides();
    let tracks = total / (spt * sides);
    if image.sector_size() != SECTOR {
        return Err(Error::NotRepresentable(
            "OS-9 disks have 256-byte sectors".into(),
        ));
    }
    let map_bytes = total.div_ceil(8);
    if map_bytes > MAX_MAP_BYTES {
        return Err(Error::NotRepresentable(format!(
            "{total} sectors is more than a one-sector-a-cluster bitmap can map ({} at most)",
            MAX_MAP_BYTES * 8
        )));
    }
    if options.name.len() > 32 || options.name.contains(&0) {
        return Err(Error::BadName(
            "a disk's name is 1 to 32 characters, none of them a zero byte".into(),
        ));
    }
    let bitmap_sectors = map_bytes.div_ceil(SECTOR as u32);
    let root_fd = 1 + bitmap_sectors;
    let root_dir = root_fd + 1;
    let root_sectors = if hard_disk {
        ROOT_SECTORS_HARD
    } else {
        ROOT_SECTORS_FLOPPY
    };
    if root_dir + root_sectors > total {
        return Err(Error::NotRepresentable("a disk too small for OS-9".into()));
    }
    // Dates are year from 1900, month, day, hour, minute; no clock, no date.
    let date: [u8; 5] = match options.when {
        Some(t) => [(t.year - 1900) as u8, t.month, t.day, t.hour, t.minute],
        None => [0; 5],
    };
    let stored = |name: &[u8]| {
        let mut out = [0; NAME_LEN];
        out[..name.len()].copy_from_slice(name);
        out[name.len() - 1] |= 0x80;
        out
    };

    // LSN 0
    let mut l = [0; SECTOR];
    l[0..3].copy_from_slice(&total.to_be_bytes()[1..]);
    l[3] = spt as u8;
    l[4..6].copy_from_slice(&(map_bytes as u16).to_be_bytes());
    l[6..8].copy_from_slice(&1u16.to_be_bytes());
    l[8..11].copy_from_slice(&root_fd.to_be_bytes()[1..]);
    l[13] = 0xFF;
    l[14..16].copy_from_slice(&options.id.to_be_bytes());
    // Double density, and the sides and track density the disk has.
    l[16] = 2 | u8::from(sides == 2) | if tracks > 40 { 4 } else { 0 };
    l[17..19].copy_from_slice(&(spt as u16).to_be_bytes());
    l[26..31].copy_from_slice(&date);
    if !options.name.is_empty() {
        l[31..63].fill(0);
        l[31..31 + options.name.len()]
            .copy_from_slice(&stored(&options.name)[..options.name.len()]);
    } else {
        l[31] = 0x80;
    }
    // The device's options, as the path descriptor `format` used held them:
    // drive 1, step rate, type, density, cylinders, sides, verify, sectors a
    // track and on track 0, interleave 3 and segment allocation size 8.
    l[63] = 1;
    l[64] = 1;
    l[66] = 0x20;
    l[67] = 1;
    l[68..70].copy_from_slice(&(tracks.min(0xFFFF) as u16).to_be_bytes());
    l[70] = sides as u8;
    l[71] = 1;
    l[72..74].copy_from_slice(&(spt as u16).to_be_bytes());
    l[74..76].copy_from_slice(&(spt as u16).to_be_bytes());
    l[76] = 3;
    l[77] = 8;
    image.write_sector_at(0, &l)?;

    // The bitmap: the sectors in use, then the bits past the end of the disk
    // and the rest of the last bitmap sector, all set.
    let used = root_dir + root_sectors;
    let mut map = vec![0xFF_u8; bitmap_sectors as usize * SECTOR];
    for c in 0..total {
        if c >= used {
            map[(c / 8) as usize] &= !(0x80 >> (c % 8));
        }
    }
    for (n, chunk) in map.chunks(SECTOR).enumerate() {
        image.write_sector_at(1 + n as u32, chunk)?;
    }

    // The root directory's descriptor.
    let mut fd = [0; SECTOR];
    fd[0] = ATTR_DIRECTORY | 0x3F;
    fd[3..8].copy_from_slice(&date);
    fd[8] = 2;
    fd[9..13].copy_from_slice(&(2 * DIR_ENTRY as u32).to_be_bytes());
    fd[16..19].copy_from_slice(&root_dir.to_be_bytes()[1..]);
    fd[19..21].copy_from_slice(&(root_sectors as u16).to_be_bytes());
    image.write_sector_at(root_fd, &fd)?;

    // `..` and `.`, both the root itself.
    let mut dir = [0; SECTOR];
    for (slot, name) in [&b".."[..], &b"."[..]].into_iter().enumerate() {
        let at = slot * DIR_ENTRY;
        dir[at..at + NAME_LEN].copy_from_slice(&stored(name));
        dir[at + NAME_LEN..at + DIR_ENTRY].copy_from_slice(&root_fd.to_be_bytes()[1..]);
    }
    image.write_sector_at(root_dir, &dir)
}

#[cfg(test)]
mod tests {
    use crate::{Container, FileSystem, FormatOptions, Layout, Timestamp, Volume, WriteOptions};

    #[test]
    fn every_layout_formats_clean_and_takes_files() {
        for (layout, sectors, container) in [
            (Layout::Os9Ss35, 630, Container::Raw),
            (Layout::Os9Ss35, 630, Container::Jvc),
            (Layout::Os9Ss35, 630, Container::Vdk),
            (Layout::Os9Ss35, 630, Container::Dmk),
            (Layout::Os9Ss40, 720, Container::Raw),
            (Layout::Os9Ds40, 1440, Container::Raw),
            (Layout::Os9Ds40, 1440, Container::Jvc),
            (Layout::Os9Ds80, 2880, Container::Raw),
            (Layout::Os9Ds80, 2880, Container::Dmk),
            (Layout::Os9HardDisk(18 * 100), 1800, Container::Raw),
            (Layout::Os9HardDisk(524_268), 524_268, Container::Raw),
        ] {
            let mut vol = Volume::format(layout, container).unwrap();
            assert_eq!(vol.file_system(), FileSystem::Os9, "{layout:?}");
            assert_eq!(vol.image().sector_count(), sectors, "{layout:?}");
            assert_eq!(
                vol.validate_strict().unwrap(),
                [],
                "{layout:?} {container:?}"
            );
            assert!(vol.list("").unwrap().is_empty());
            let free = vol.free_sectors().unwrap();
            vol.write("A", &[7; 1000], &WriteOptions::new()).unwrap();
            vol.make_dir("D", &WriteOptions::new()).unwrap();
            vol.write("D/B", b"x", &WriteOptions::new()).unwrap();
            assert_eq!(vol.read("A").unwrap(), vec![7; 1000]);
            assert_eq!(
                vol.free_sectors().unwrap(),
                free - (1 + 4) - (1 + 8) - (1 + 1),
                "{layout:?}"
            );
            assert_eq!(
                vol.validate_strict().unwrap(),
                [],
                "{layout:?} after writing"
            );
            // and it reopens from its bytes
            let again =
                Volume::open(crate::DiskImage::from_bytes(&vol.image().to_bytes()).unwrap())
                    .unwrap();
            assert_eq!(again.read("D/B").unwrap(), b"x");
        }
    }

    #[test]
    fn what_the_description_says() {
        let vol = Volume::format_with(
            Layout::Os9Ss35,
            Container::Raw,
            &FormatOptions {
                name: b"Hello".to_vec(),
                when: Some(Timestamp::new(2002, 8, 1, 0, 0, 0).unwrap()),
                id: 0x1234,
            },
        )
        .unwrap();
        let b = vol.image().to_bytes();
        assert_eq!(&b[..3], &[0, 2, 0x76]);
        assert_eq!(b[3], 18);
        assert_eq!(&b[4..6], &[0, 79]);
        assert_eq!(&b[8..11], &[0, 0, 2]);
        assert_eq!(&b[14..16], &[0x12, 0x34]);
        assert_eq!(b[16], 2);
        assert_eq!(&b[26..31], &[102, 8, 1, 0, 0]);
        assert_eq!(&b[31..36], b"Hell\xEF");
        assert_eq!(&b[256..258], &[0xFF, 0xC0]);
        assert_eq!(vol.volume_name().unwrap(), b"Hello");
        assert_eq!(vol.free_sectors().unwrap(), 620);
        // 80 tracks, two sides: the format byte says so
        let big = Volume::format(Layout::Os9Ds80, Container::Raw).unwrap();
        assert_eq!(big.image().to_bytes()[16], 7);
    }

    #[test]
    fn bad_formats_are_refused() {
        use crate::Error;
        assert!(matches!(
            Volume::format(Layout::Os9HardDisk(100), Container::Raw),
            Err(Error::NotRepresentable(_))
        ));
        assert!(matches!(
            Volume::format(Layout::Os9HardDisk(1800), Container::Jvc),
            Err(Error::NotRepresentable(_))
        ));
        assert!(matches!(
            Volume::format(Layout::Os9HardDisk(18 * 30_000), Container::Raw),
            Err(Error::NotRepresentable(_))
        ));
        assert!(matches!(
            Volume::format_with(
                Layout::Os9Ss35,
                Container::Raw,
                &FormatOptions::named("x".repeat(33))
            ),
            Err(Error::BadName(_))
        ));
    }
}
