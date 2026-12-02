//! SDF disk images, the CocoSDC's copy-protection-capable format: a 512-byte
//! header, then a fixed-size record for each track holding a table of the
//! track's sectors and the raw bytes of the track. A close cousin of DMK, so
//! it is read into the same model of sectors; see [`crate::formats`] for the
//! layout and where it differs.

use crate::dmk::{self, Dmk, DmkSector};
use crate::error::{Error, Result};

/// Bytes in the header at the start of a file.
pub(crate) const HEADER_LEN: usize = 512;
/// Bytes in each track record: a header, the raw track and padding.
pub(crate) const TRACK_LEN: usize = 6656;
/// Bytes of the track record before the raw track: a count, and the table.
pub(crate) const TRACK_HEADER_LEN: usize = 256;
/// Bytes of raw track (a double-density track at 250 kbit/s, 300 rpm).
pub(crate) const RAW_LEN: usize = 6250;
/// Entries a track's table holds, of 8 bytes, from byte 8 of the record.
pub(crate) const MAX_ENTRIES: usize = 31;
const TABLE_AT: usize = 8;
/// The most cylinders a file may have.
pub(crate) const MAX_CYLINDERS: u32 = 80;
/// What fills the end of each record.
const PADDING: u8 = 0xEE;

/// In an entry's offsets: the offset's low 14 bits, and these flags.
const OFFSET_MASK: u16 = 0x3FFF;
/// In the ID offset: the sector is single density (its bytes stored twice).
const FLAG_SINGLE_DENSITY: u16 = 0x4000;
/// In the data offset: the data mark says the sector is deleted.
const FLAG_DELETED: u16 = 0x4000;
/// In either offset: the CRC is bad (the ID field's or the data's).
pub(crate) const FLAG_BAD_CRC: u16 = 0x8000;

/// Whether the bytes begin an SDF file: its signature, a header that makes
/// sense and a whole number of track records (fewer than the header says
/// is allowed, as with a DMK file).
pub(crate) fn looks_like_sdf(bytes: &[u8]) -> bool {
    if bytes.len() < HEADER_LEN + TRACK_LEN || &bytes[..4] != b"SDF1" {
        return false;
    }
    let (cylinders, sides) = (u32::from(bytes[4]), u32::from(bytes[5]));
    let body = bytes.len() - HEADER_LEN;
    (1..=MAX_CYLINDERS).contains(&cylinders)
        && (1..=2).contains(&sides)
        && body.is_multiple_of(TRACK_LEN)
        && body / TRACK_LEN <= (cylinders * sides) as usize
}

/// Read the header and find the sectors of every track record in `records`
/// (the file after its header).
pub(crate) fn parse(header: &[u8], records: &[u8]) -> Result<Dmk> {
    let (tracks, sides) = (u32::from(header[4]), u32::from(header[5]));
    if tracks == 0 || tracks > MAX_CYLINDERS || !(1..=2).contains(&sides) {
        return Err(Error::NotAnImage(format!(
            "an SDF file, but with {tracks} cylinders and {sides} sides"
        )));
    }
    let mut all = Vec::new();
    for n in 0..(tracks * sides) as usize {
        let start = n * TRACK_LEN;
        let record = records.get(start..).unwrap_or(&[]);
        let record = &record[..record.len().min(TRACK_LEN)];
        all.push(find_sectors(record, start));
    }
    let (size, spt, first) = dmk::usual_layout(&all);
    Ok(Dmk {
        track_len: TRACK_LEN,
        tracks,
        sides,
        write_protected: header[6] == 0xFF,
        records: all,
        size,
        spt,
        first,
    })
}

/// The sectors in one track record, which starts at `base` in the records.
fn find_sectors(record: &[u8], base: usize) -> Vec<DmkSector> {
    let mut sectors = Vec::new();
    if record.len() < TRACK_HEADER_LEN {
        return sectors;
    }
    let count = usize::from(record[0]).min(MAX_ENTRIES);
    for i in 0..count {
        let at = TABLE_AT + 8 * i;
        let e = &record[at..at + 8];
        let id_offset = u16::from_le_bytes([e[0], e[1]]);
        let data_offset = u16::from_le_bytes([e[2], e[3]]);
        let double_density = id_offset & FLAG_SINGLE_DENSITY == 0;
        let step = if double_density { 1 } else { 2 };
        // The ID offset is that of the ID field's first byte, after its mark.
        let id = usize::from(id_offset & OFFSET_MASK);
        if id < TRACK_HEADER_LEN + step || id + 6 * step > record.len() {
            continue;
        }
        let size = 128usize << (e[7] & 3);
        let mut sector = DmkSector {
            id: e[6],
            id_cylinder: e[4],
            id_side: e[5],
            size,
            data: 0,
            step,
            double_density,
            deleted: false,
            has_data: false,
            id_crc_ok: id_offset & FLAG_BAD_CRC == 0,
            data_crc_ok: false,
            id_at: base + id - step,
            entry_at: Some(base + at),
        };
        // The data offset is that of the data's first byte, after its mark; 0
        // means the sector has an ID field only.
        let data = usize::from(data_offset & OFFSET_MASK);
        if data >= TRACK_HEADER_LEN + step && data + (size + 2) * step <= record.len() {
            sector.data = base + data;
            sector.has_data = true;
            sector.deleted = data_offset & FLAG_DELETED != 0;
            sector.data_crc_ok = data_offset & FLAG_BAD_CRC == 0;
        }
        sectors.push(sector);
    }
    sectors
}

/// A new SDF file: every track formatted as DSKINI does it (as a DMK
/// file's is), and set out in SDF's records.
pub(crate) fn format_file(
    cylinders: u32,
    sides: u32,
    spt: u32,
    size: usize,
    fill: u8,
) -> Result<Vec<u8>> {
    if cylinders == 0 || cylinders > MAX_CYLINDERS {
        return Err(Error::NotRepresentable(format!(
            "{cylinders} cylinders (an SDF file has 1 to {MAX_CYLINDERS})"
        )));
    }
    if spt as usize > MAX_ENTRIES
        || !matches!(size, 128 | 256 | 512 | 1024)
        || spt as usize > dmk::capacity(dmk::TRACK_HEADER_LEN + RAW_LEN, size)
    {
        return Err(Error::NotRepresentable(format!(
            "{spt} sectors of {size} bytes on an SDF track (at most {} fit)",
            dmk::capacity(dmk::TRACK_HEADER_LEN + RAW_LEN, size).min(MAX_ENTRIES)
        )));
    }
    from_dmk(&dmk::format_file(cylinders, sides, spt, size, fill)?)
}

/// An SDF file from a DMK file's bytes: each track's raw bytes, trimmed to
/// SDF's track length, with a table of its sectors (their CRC flags from
/// what the bytes say). Fails if more than 80 cylinders, or a sector doesn't
/// fit in the track SDF holds.
pub(crate) fn from_dmk(dmk_bytes: &[u8]) -> Result<Vec<u8>> {
    let map = Dmk::parse(&dmk_bytes[..dmk::HEADER_LEN], &dmk_bytes[dmk::HEADER_LEN..])?;
    if map.tracks > MAX_CYLINDERS {
        return Err(Error::NotRepresentable(format!(
            "{} cylinders (an SDF file has {MAX_CYLINDERS} at most)",
            map.tracks
        )));
    }
    let records = &dmk_bytes[dmk::HEADER_LEN..];
    let shift = TRACK_HEADER_LEN - dmk::TRACK_HEADER_LEN;
    let mut out = vec![0; HEADER_LEN];
    out[..4].copy_from_slice(b"SDF1");
    out[4] = map.tracks as u8;
    out[5] = map.sides as u8;
    out[6] = if map.write_protected { 0xFF } else { 0 };
    let mut nested = false;
    for (n, sectors) in map.records.iter().enumerate() {
        let base = n * map.track_len;
        let mut record = vec![0u8; TRACK_HEADER_LEN];
        // The raw track: the DMK record after its table, 6,250 bytes or as
        // many as the last sector reaches.
        let reach = sectors
            .iter()
            .map(|s| {
                if s.has_data {
                    s.data - base + shift + (s.size + 2) * s.step
                } else {
                    s.id_at - base + shift + 7 * s.step
                }
            })
            .max()
            .unwrap_or(0);
        let raw_len = RAW_LEN.max(reach.saturating_sub(TRACK_HEADER_LEN));
        let from = base + dmk::TRACK_HEADER_LEN;
        let have = records.get(from..).unwrap_or(&[]);
        let have = &have[..have.len().min(raw_len)];
        record.extend_from_slice(have);
        record.resize(TRACK_HEADER_LEN + RAW_LEN.max(have.len()), 0x4E);
        record.resize(TRACK_LEN, PADDING);
        if sectors.len() > MAX_ENTRIES {
            return Err(Error::NotRepresentable(format!(
                "track {n} has {} sectors (an SDF track table holds {MAX_ENTRIES})",
                sectors.len()
            )));
        }
        record[0] = sectors.len() as u8;
        for (i, s) in sectors.iter().enumerate() {
            let id = s.id_at - base + shift + s.step;
            let end = if s.has_data {
                s.data - base + shift + (s.size + 2) * s.step
            } else {
                id + 6 * s.step
            };
            if end > TRACK_LEN {
                return Err(Error::NotRepresentable(format!(
                    "a sector of track {n} runs past the end of an SDF track record"
                )));
            }
            let mut id_offset = id as u16;
            if !s.double_density {
                id_offset |= FLAG_SINGLE_DENSITY;
            }
            if !s.id_crc_ok {
                id_offset |= FLAG_BAD_CRC;
            }
            let mut data_offset = 0u16;
            if s.has_data {
                data_offset = (s.data - base + shift) as u16;
                if s.deleted {
                    data_offset |= FLAG_DELETED;
                }
                if !s.data_crc_ok {
                    data_offset |= FLAG_BAD_CRC;
                }
            }
            let at = TABLE_AT + 8 * i;
            record[at..at + 2].copy_from_slice(&id_offset.to_le_bytes());
            record[at + 2..at + 4].copy_from_slice(&data_offset.to_le_bytes());
            record[at + 4] = s.id_cylinder;
            record[at + 5] = s.id_side;
            record[at + 6] = s.id;
            record[at + 7] = (s.size / 128).trailing_zeros() as u8;
        }
        nested |= sectors.iter().any(|a| {
            sectors.iter().any(|b| {
                a.id_at != b.id_at && b.has_data && (b.data..b.data + b.size).contains(&a.id_at)
            })
        });
        out.extend(record);
    }
    out[7] = u8::from(nested);
    let made = parse(&out[..HEADER_LEN], &out[HEADER_LEN..])?;
    same_sectors("SDF", &map, &made)?;
    Ok(out)
}

/// A DMK file from an SDF file's bytes. A sector the table says has a bad
/// CRC gets one in its bytes too, if it hasn't. (Whatever is in the last 22
/// bytes of a DMK track beyond SDF's is filled in with `$4E`.)
pub(crate) fn to_dmk(sdf_bytes: &[u8]) -> Result<Vec<u8>> {
    let map = parse(&sdf_bytes[..HEADER_LEN], &sdf_bytes[HEADER_LEN..])?;
    let records = &sdf_bytes[HEADER_LEN..];
    let len = dmk::DEFAULT_TRACK_LEN;
    let shift = TRACK_HEADER_LEN - dmk::TRACK_HEADER_LEN;
    let mut out = vec![0; dmk::HEADER_LEN];
    out[0] = if map.write_protected { 0xFF } else { 0 };
    out[1] = map.tracks as u8;
    out[2..4].copy_from_slice(&(len as u16).to_le_bytes());
    out[4] = if map.sides == 1 { 0x10 } else { 0 };
    for (n, sectors) in map.records.iter().enumerate() {
        let base = n * TRACK_LEN;
        let mut record = vec![0u8; dmk::TRACK_HEADER_LEN];
        // The raw track: 6,250 bytes, or as many as the last sector reaches
        // (some SDF sectors end in the padding).
        let reach = sectors
            .iter()
            .map(|s| {
                if s.has_data {
                    s.data - base + (s.size + 2) * s.step
                } else {
                    s.id_at - base + 7 * s.step
                }
            })
            .max()
            .unwrap_or(0);
        let raw_len = RAW_LEN.max(reach.saturating_sub(TRACK_HEADER_LEN));
        let from = base + TRACK_HEADER_LEN;
        let have = records.get(from..).unwrap_or(&[]);
        record.extend_from_slice(&have[..have.len().min(raw_len)]);
        record.resize(len.max(record.len()), 0x4E);
        record.truncate(len);
        for (i, s) in sectors.iter().enumerate().take(dmk::MAX_IDAMS) {
            let mut pointer = (s.id_at - base - shift) as u16;
            if s.double_density {
                pointer |= 0x8000;
            }
            record[2 * i..2 * i + 2].copy_from_slice(&pointer.to_le_bytes());
            // A bad CRC the table says is there but the bytes don't have.
            let id_crc_at = s.id_at - base - shift + 5 * s.step;
            if !s.id_crc_ok {
                spoil(
                    &mut record,
                    id_crc_at,
                    s.step,
                    s.double_density,
                    5,
                    s.id_at - base - shift,
                );
            }
            if s.has_data && !s.data_crc_ok {
                let mark = s.data - base - shift - s.step;
                let at = s.data - base - shift + s.size * s.step;
                spoil(&mut record, at, s.step, s.double_density, s.size + 1, mark);
            }
        }
        out.extend(record);
    }
    let made = Dmk::parse(&out[..dmk::HEADER_LEN], &out[dmk::HEADER_LEN..])?;
    same_sectors("DMK", &map, &made)?;
    Ok(out)
}

/// Check that a converted image has the sectors the original has: the same
/// IDs, sizes, data marks and CRC states in each track. (A DMK track finds a
/// sector's data only by looking a little way after its ID field, so an SDF
/// disk that puts data elsewhere can't be held as DMK.)
fn same_sectors(what: &str, a: &Dmk, b: &Dmk) -> Result<()> {
    let key = |s: &DmkSector| {
        (
            s.id,
            s.id_cylinder,
            s.id_side,
            s.size,
            s.double_density,
            s.has_data,
            s.deleted,
            s.id_crc_ok,
            s.has_data && s.data_crc_ok,
        )
    };
    for (n, (x, y)) in a.records.iter().zip(&b.records).enumerate() {
        let (x, y): (Vec<_>, Vec<_>) = (x.iter().map(key).collect(), y.iter().map(key).collect());
        if x != y {
            return Err(Error::NotRepresentable(format!(
                "track {n} can't be held as {what}: its sectors would not be the same (a protected disk's sectors can lie where only the other format can say)"
            )));
        }
    }
    Ok(())
}

/// Make the two CRC bytes at `at` wrong if they are right for the `count`
/// bytes from `from` (the field's mark on, `step` bytes apart).
fn spoil(
    record: &mut [u8],
    at: usize,
    step: usize,
    double_density: bool,
    count: usize,
    from: usize,
) {
    let init = if double_density { 0xCDB4 } else { 0xFFFF };
    let field: Vec<u8> = (0..count).map(|k| record[from + k * step]).collect();
    let right = dmk::crc16(init, &field);
    let stored = u16::from_be_bytes([record[at], record[at + step]]);
    if stored == right {
        let wrong = (!right).to_be_bytes();
        record[at..at + step].fill(wrong[0]);
        record[at + step..at + 2 * step].fill(wrong[1]);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Container, Crc, DiskImage, FileType, Layout, Volume, WriteOptions};

    fn blank() -> DiskImage {
        DiskImage::new(Container::Sdf, 35, 1, 18, 256).unwrap()
    }

    #[test]
    fn a_new_disk_is_a_whole_number_of_track_records() {
        let image = blank();
        let bytes = image.to_bytes();
        assert_eq!(bytes.len(), 512 + 35 * 6656);
        assert_eq!(&bytes[..4], b"SDF1");
        assert_eq!((bytes[4], bytes[5], bytes[6], bytes[7]), (35, 1, 0, 0));
        // 18 sectors in the first track's table, the first with the offsets a real
        // DSKINI-formatted SDF disk has (ID at 300, data at 344)
        let rec = &bytes[512..512 + 6656];
        assert_eq!(rec[0], 18);
        assert_eq!(u16::from_le_bytes([rec[8], rec[9]]), 300);
        assert_eq!(u16::from_le_bytes([rec[10], rec[11]]), 344);
        assert_eq!(&rec[12..16], &[0, 0, 1, 1]);
        // the raw track ends 150 bytes of $EE in the record
        assert!(rec[6506..].iter().all(|&b| b == 0xEE));
        // and the file is recognised, not taken for a raw image
        let again = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(again.container(), Container::Sdf);
        assert_eq!(again.to_bytes(), bytes);
        assert_eq!(
            (again.cylinders(), again.sides(), again.sectors_per_track()),
            (35, 1, 18)
        );
    }

    #[test]
    fn it_matches_the_dmk_it_is_converted_from() {
        for (cyl, sides, spt, size) in [
            (35, 1, 18, 256),
            (40, 2, 18, 256),
            (10, 1, 10, 512),
            (5, 1, 5, 1024),
        ] {
            let dmk = DiskImage::new(Container::Dmk, cyl, sides, spt, size).unwrap();
            let direct = DiskImage::new(Container::Sdf, cyl, sides, spt, size).unwrap();
            let converted = dmk.convert(Container::Sdf).unwrap();
            assert_eq!(direct.to_bytes(), converted.to_bytes());
            assert_eq!(
                converted.convert(Container::Dmk).unwrap().to_bytes(),
                dmk.to_bytes()
            );
        }
    }

    #[test]
    fn sectors_read_and_write_and_the_flags_follow_the_crc() {
        let mut image = blank();
        image.write_sector(3, 0, 5, &[7; 256]).unwrap();
        assert_eq!(&*image.read_sector(3, 0, 5).unwrap(), &[7; 256]);
        let flags = |image: &DiskImage| {
            let b = image.to_bytes();
            let rec = &b[512 + 3 * 6656..512 + 4 * 6656];
            let i = (0..18)
                .find(|&i| rec[8 + 8 * i + 6] == 5)
                .expect("sector 5 in the table");
            u16::from_le_bytes([rec[8 + 8 * i + 2], rec[8 + 8 * i + 3]])
        };
        assert_eq!(flags(&image) & 0x8000, 0);
        // a wrong CRC is stored and flagged
        image
            .write_sector_crc(3, 0, 5, &[8; 256], Crc::Set(0x1234))
            .unwrap();
        assert!(!image.sector_info(3, 0, 5).unwrap().data_crc_ok);
        assert_eq!(flags(&image) & 0x8000, 0x8000);
        // Keep leaves a bad sector bad, even if the bytes are written again
        image
            .write_sector_crc(3, 0, 5, &[9; 256], Crc::Keep)
            .unwrap();
        assert!(!image.sector_info(3, 0, 5).unwrap().data_crc_ok);
        assert_eq!(flags(&image) & 0x8000, 0x8000);
        // Recalculate puts it right
        image.write_sector(3, 0, 5, &[9; 256]).unwrap();
        assert!(image.sector_info(3, 0, 5).unwrap().data_crc_ok);
        assert_eq!(flags(&image) & 0x8000, 0);
        // The other sectors are untouched.
        assert_eq!(&*image.read_sector(3, 0, 4).unwrap(), &[0; 256]);
        // and the change survives a save and reload
        let again = DiskImage::from_bytes(&image.to_bytes()).unwrap();
        assert_eq!(&*again.read_sector(3, 0, 5).unwrap(), &[9; 256]);
    }

    #[test]
    fn every_file_system_works_on_an_sdf_disk() {
        for layout in [
            Layout::RsDos35,
            Layout::RsDos40,
            Layout::Os9Ss35,
            Layout::Os9Ds40,
            Layout::DragonDos40,
        ] {
            let mut vol = Volume::format(layout, Container::Sdf).unwrap();
            assert_eq!(vol.image().container(), Container::Sdf);
            vol.write(
                "HELLO",
                &[5; 3000],
                &WriteOptions::rsdos(FileType::Data, false),
            )
            .unwrap_or_else(|e| panic!("{layout:?}: {e}"));
            assert_eq!(vol.validate_strict().unwrap(), [], "{layout:?}");
            let again =
                Volume::open(DiskImage::from_bytes(&vol.image().to_bytes()).unwrap()).unwrap();
            assert_eq!(again.file_system(), vol.file_system(), "{layout:?}");
            assert_eq!(
                again.read(vol.list("").unwrap()[0].name.clone()).unwrap(),
                vec![5; 3000]
            );
        }
    }

    #[test]
    fn things_that_are_not_sdf_files_are_not() {
        let good = blank().to_bytes();
        // same size, no signature: a raw image
        let mut raw = good.clone();
        raw[..4].copy_from_slice(b"XXXX");
        assert_eq!(
            DiskImage::from_bytes(&raw).unwrap().container(),
            Container::Raw
        );
        // a header that makes no sense, or half a record
        let mut bad = good.clone();
        bad[4] = 0;
        assert_ne!(
            DiskImage::from_bytes(&bad).map(|i| i.container()).ok(),
            Some(Container::Sdf)
        );
        let cut = &good[..good.len() - 100];
        assert_ne!(
            DiskImage::from_bytes(cut).map(|i| i.container()).ok(),
            Some(Container::Sdf)
        );
        // too many cylinders, or a DMK that won't fit
        assert!(DiskImage::new(Container::Sdf, 81, 1, 18, 256).is_err());
        assert!(DiskImage::new(Container::Sdf, 5, 1, 40, 256).is_err());
        assert!(
            DiskImage::new(Container::Jvc, 5, 1, 18, 256)
                .unwrap()
                .convert(Container::Sdf)
                .is_err()
        );
    }
}
