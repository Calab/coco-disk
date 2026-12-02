//! DMK disk images: a record of bytes for each track, as a disk controller
//! sees them, with a table of where the sectors are. See
//! [`crate::formats`] for the layout.
//!
//! This reads the table, so sectors can be found by cylinder, side and
//! sector number as the controller would. The bytes themselves are kept
//! exactly as read, so an image written back is as it was, protection and
//! all.

use std::borrow::Cow;

use crate::error::{Error, Result};
use crate::image::Crc;

/// The header at the start of a file.
pub(crate) const HEADER_LEN: usize = 16;
/// The table of sector pointers at the start of each track record.
pub(crate) const TRACK_HEADER_LEN: usize = 128;
/// Sector pointers a track record's table holds.
pub(crate) const MAX_IDAMS: usize = TRACK_HEADER_LEN / 2;
/// The shortest and longest track record XRoar accepts: 0x0CC0 is a 3"
/// single-density track, 0x2940 a high-density one.
pub(crate) const TRACK_LEN_RANGE: std::ops::RangeInclusive<usize> = 0x0CC0..=0x2940;
/// Flag in the header: only one side.
const FLAG_SINGLE_SIDED: u8 = 0x10;
/// Flags in the header: single-density bytes are stored once, not twice.
const FLAG_ONE_BYTE_SD: u8 = 0x40;
const FLAG_IGNORE_DENSITY: u8 = 0x80;
/// In a sector pointer: the sector is double density.
const POINTER_DOUBLE_DENSITY: u16 = 0x8000;
const POINTER_OFFSET_MASK: u16 = 0x3FFF;
/// How far past a sector's ID field the controller looks for its data
/// mark, in bytes of the track (single and double density).
const DAM_WINDOW_SD: usize = 30;
const DAM_WINDOW_DD: usize = 43;
/// CRC starting values: after the three `$A1` of a double-density mark, and
/// at the start of a single-density one.
const CRC_INIT_DD: u16 = 0xCDB4;
const CRC_INIT_SD: u16 = 0xFFFF;

/// The CRC the floppy controllers use (CRC-CCITT, polynomial `$1021`),
/// continuing from `crc`.
pub(crate) fn crc16(mut crc: u16, bytes: &[u8]) -> u16 {
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// One sector found in a track record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DmkSector {
    /// The sector number in its ID field.
    pub id: u8,
    /// The cylinder and side in its ID field. (A protected disk can name
    /// the wrong ones.)
    pub id_cylinder: u8,
    pub id_side: u8,
    /// Bytes of data (128 to 1,024), from the ID field's size code.
    pub size: usize,
    /// Where the data starts, in the track records (all of them, one after
    /// another), and the gap between one byte and the next: 2 for
    /// single-density tracks, which store each byte twice.
    pub data: usize,
    pub step: usize,
    pub double_density: bool,
    /// The data mark says the sector is deleted (`$F8` or `$F9`).
    pub deleted: bool,
    /// There is a data field: a data mark followed by all the data. A
    /// sector with only an ID field is listed (a protected disk has them)
    /// but has no data to read or write, and a controller can't find it.
    pub has_data: bool,
    /// The ID field's CRC is right.
    pub id_crc_ok: bool,
    /// The data's CRC is right.
    pub data_crc_ok: bool,
    /// Where the ID address mark (`$FE`) is, in the track records.
    pub id_at: usize,
    /// An SDF image's table entry for the sector (8 bytes, in the track
    /// header), where the flags that say the CRCs are bad are kept: `None` in
    /// a DMK image, which has only the bytes themselves.
    pub entry_at: Option<usize>,
}

/// A DMK image's sectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dmk {
    /// Bytes in each track record.
    pub track_len: usize,
    pub tracks: u32,
    pub sides: u32,
    pub write_protected: bool,
    /// The sectors of each track record, in the order of the record's
    /// table; record *n* is cylinder *n* / sides, side *n* % sides.
    pub records: Vec<Vec<DmkSector>>,
    /// The disk's usual sector size, sectors a track and first sector
    /// number, for addressing sectors by index (see [`crate::DiskImage`]).
    pub size: usize,
    pub spt: u32,
    pub first: u32,
}

/// Whether the bytes begin a DMK file: a 16-byte header with the tracks and
/// the length of each track record, then that many whole records (or
/// fewer, for a file with its last tracks missing, as some are).
pub(crate) fn looks_like_dmk(bytes: &[u8]) -> bool {
    if bytes.len() < HEADER_LEN || !matches!(bytes[0], 0x00 | 0xFF) || bytes[1] == 0 {
        return false;
    }
    // Non-zero bytes at the end of the header are a specification for a
    // real floppy drive.
    if bytes[12..16] != [0; 4] {
        return false;
    }
    let tracks = usize::from(bytes[1]);
    let sides = if bytes[4] & FLAG_SINGLE_SIDED != 0 {
        1
    } else {
        2
    };
    let track_len = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
    if !TRACK_LEN_RANGE.contains(&track_len) {
        return false;
    }
    let body = bytes.len() - HEADER_LEN;
    body > 0 && body.is_multiple_of(track_len) && body / track_len <= tracks * sides
}

impl Dmk {
    /// Read the header and find the sectors of every track record in
    /// `records` (the file after its header).
    pub fn parse(header: &[u8], records: &[u8]) -> Result<Self> {
        let tracks = u32::from(header[1]);
        let flags = header[4];
        let sides = if flags & FLAG_SINGLE_SIDED != 0 { 1 } else { 2 };
        let track_len = usize::from(u16::from_le_bytes([header[2], header[3]]));
        let one_byte = flags & (FLAG_ONE_BYTE_SD | FLAG_IGNORE_DENSITY) != 0;
        if tracks == 0 || !TRACK_LEN_RANGE.contains(&track_len) {
            return Err(Error::NotAnImage(format!(
                "a DMK file, but with {tracks} tracks of {track_len} bytes"
            )));
        }
        let mut all = Vec::new();
        for n in 0..(tracks * sides) as usize {
            let start = n * track_len;
            let record = records.get(start..).unwrap_or(&[]);
            let record = &record[..record.len().min(track_len)];
            all.push(find_sectors(record, start, one_byte));
        }
        let (size, spt, first) = usual_layout(&all);
        Ok(Self {
            track_len,
            tracks,
            sides,
            write_protected: header[0] == 0xFF,
            records: all,
            size,
            spt,
            first,
        })
    }

    /// The sector a disk controller would find for this cylinder, side and
    /// sector number: the first in the record's table with that number whose
    /// ID field is intact and names that cylinder. (The side in an ID
    /// field isn't compared, as the drive's controller doesn't.)
    pub fn find(&self, cylinder: u32, side: u32, id: u32) -> Option<&DmkSector> {
        let (record, i) = self.locate(cylinder, side, id)?;
        Some(&self.records[record][i])
    }

    /// Where [`Dmk::find`] finds a sector: its track record, and its place
    /// in that record's list.
    pub fn locate(&self, cylinder: u32, side: u32, id: u32) -> Option<(usize, usize)> {
        if cylinder >= self.tracks || side >= self.sides {
            return None;
        }
        let record = (cylinder * self.sides + side) as usize;
        let i = self.records[record].iter().position(|s| {
            s.has_data
                && u32::from(s.id) == id
                && u32::from(s.id_cylinder) == cylinder
                && s.id_crc_ok
        })?;
        Some((record, i))
    }
}

/// The length of a track record DSKINI (and XRoar) make for a standard
/// double-density disk.
pub(crate) const DEFAULT_TRACK_LEN: usize = 6400;
/// Bytes of gap before a track's first sector, and after each sector's ID
/// field and data, as Disk BASIC's DSKINI formats a track.
const GAP_START: usize = 32;
const GAP_ID_SYNC: usize = 8;
const GAP_AFTER_ID: usize = 22;
const GAP_DATA_SYNC: usize = 12;
const GAP_AFTER_DATA: usize = 24;
/// Bytes one sector takes on a track, besides its data.
const SECTOR_OVERHEAD: usize =
    GAP_ID_SYNC + 3 + 1 + 4 + 2 + GAP_AFTER_ID + GAP_DATA_SYNC + 3 + 1 + 2 + GAP_AFTER_DATA;

/// How many sectors of `size` bytes a track record of `track_len` bytes
/// holds when laid out by [`format_track`].
pub(crate) fn capacity(track_len: usize, size: usize) -> usize {
    ((track_len - TRACK_HEADER_LEN).saturating_sub(GAP_START) / (size + SECTOR_OVERHEAD))
        .min(MAX_IDAMS)
}

/// The sector numbers of a track in the order they are laid down. Disk
/// BASIC's DSKINI interleaves 18 sectors by 11 (1, 12, 5, 16, 9, 2 ...,
/// found by formatting a disk in XRoar); other counts are laid down in
/// order.
pub(crate) fn sector_order(spt: u32) -> Vec<u8> {
    let step = if spt == 18 { 11 } else { 1 };
    (0..spt).map(|k| ((k * step) % spt + 1) as u8).collect()
}

/// A track record formatted as DSKINI does a double-density track: a table
/// of sector pointers, then the track as a controller records it. Every
/// sector's data is `fill`. `size` is 128, 256, 512 or 1,024.
pub(crate) fn format_track(
    len: usize,
    cylinder: u8,
    side: u8,
    spt: u32,
    size: usize,
    fill: u8,
) -> Vec<u8> {
    let size_code = (size / 128).trailing_zeros() as u8;
    let mut body: Vec<u8> = Vec::with_capacity(len);
    let mut pointers = Vec::new();
    body.extend(std::iter::repeat_n(0x4E, GAP_START));
    for id in sector_order(spt) {
        body.extend(std::iter::repeat_n(0x00, GAP_ID_SYNC));
        body.extend([0xA1; 3]);
        pointers.push(POINTER_DOUBLE_DENSITY | (TRACK_HEADER_LEN + body.len()) as u16);
        let mut id_field = vec![0xFE, cylinder, side, id, size_code];
        let crc = crc16(CRC_INIT_DD, &id_field);
        id_field.extend(crc.to_be_bytes());
        body.extend(id_field);
        body.extend(std::iter::repeat_n(0x4E, GAP_AFTER_ID));
        body.extend(std::iter::repeat_n(0x00, GAP_DATA_SYNC));
        body.extend([0xA1; 3]);
        let mut data = vec![0xFB];
        data.extend(std::iter::repeat_n(fill, size));
        let crc = crc16(CRC_INIT_DD, &data);
        data.extend(crc.to_be_bytes());
        body.extend(data);
        body.extend(std::iter::repeat_n(0x4E, GAP_AFTER_DATA));
    }
    let mut record = vec![0; TRACK_HEADER_LEN];
    for (i, p) in pointers.iter().enumerate() {
        record[2 * i..2 * i + 2].copy_from_slice(&p.to_le_bytes());
    }
    record.extend(body);
    record.resize(len, 0x4E);
    record
}

/// A new DMK file: the header, then every track formatted by
/// [`format_track`].
pub(crate) fn format_file(
    cylinders: u32,
    sides: u32,
    spt: u32,
    size: usize,
    fill: u8,
) -> Result<Vec<u8>> {
    let len = DEFAULT_TRACK_LEN;
    if cylinders == 0 || cylinders > 255 {
        return Err(Error::NotRepresentable(format!(
            "{cylinders} tracks (a DMK file has 1 to 255)"
        )));
    }
    if !matches!(size, 128 | 256 | 512 | 1024) || spt == 0 || spt as usize > capacity(len, size) {
        return Err(Error::NotRepresentable(format!(
            "{spt} sectors of {size} bytes on a track of {len} bytes (at most {} fit)",
            capacity(len, size)
        )));
    }
    let mut out = vec![0; HEADER_LEN];
    out[1] = cylinders as u8;
    out[2..4].copy_from_slice(&(len as u16).to_le_bytes());
    out[4] = if sides == 1 { FLAG_SINGLE_SIDED } else { 0 };
    for cylinder in 0..cylinders {
        for side in 0..sides {
            out.extend(format_track(
                len,
                cylinder as u8,
                side as u8,
                spt,
                size,
                fill,
            ));
        }
    }
    Ok(out)
}

/// A sector's data: borrowed from the records where it is stored as it is,
/// copied out of single density's doubled bytes.
pub(crate) fn read<'a>(records: &'a [u8], sector: &DmkSector) -> Cow<'a, [u8]> {
    if sector.step == 1 {
        Cow::Borrowed(&records[sector.data..sector.data + sector.size])
    } else {
        Cow::Owned(
            (0..sector.size)
                .map(|k| records[sector.data + k * sector.step])
                .collect(),
        )
    }
}

/// Replace a sector's data (exactly `sector.size` bytes), and its CRC as
/// `crc` says. The data mark, the ID field and everything else on the
/// track are left as they are, so a deleted sector stays deleted.
pub(crate) fn write(records: &mut [u8], sector: &mut DmkSector, bytes: &[u8], crc: Crc) {
    debug_assert_eq!(bytes.len(), sector.size);
    let step = sector.step;
    // A single-density byte is stored twice.
    let put = |records: &mut [u8], at: usize, byte: u8| records[at..at + step].fill(byte);
    for (k, &byte) in bytes.iter().enumerate() {
        put(records, sector.data + k * step, byte);
    }
    let init = if sector.double_density {
        CRC_INIT_DD
    } else {
        CRC_INIT_SD
    };
    let mut field = vec![records[sector.data - step]];
    field.extend_from_slice(bytes);
    let computed = crc16(init, &field);
    let at = sector.data + sector.size * step;
    let wanted = match crc {
        Crc::Recalculate => Some(computed),
        Crc::Set(value) => Some(value),
        Crc::Keep => None,
    };
    if let Some(value) = wanted {
        let [hi, lo] = value.to_be_bytes();
        put(records, at, hi);
        put(records, at + step, lo);
    }
    let stored = u16::from_be_bytes([records[at], records[at + step]]);
    let was_ok = sector.data_crc_ok;
    sector.data_crc_ok = stored == computed;
    // An SDF image says in its table whether a sector's CRC is bad, and that
    // is what a controller is made to report, whatever the bytes are. A sector
    // marked bad stays so unless its CRC is made right.
    if let Some(entry) = sector.entry_at {
        if matches!(crc, Crc::Keep) && !was_ok {
            sector.data_crc_ok = false;
        }
        let flags = u16::from_le_bytes([records[entry + 2], records[entry + 3]]);
        let flags = if sector.data_crc_ok {
            flags & !crate::sdf::FLAG_BAD_CRC
        } else {
            flags | crate::sdf::FLAG_BAD_CRC
        };
        records[entry + 2..entry + 4].copy_from_slice(&flags.to_le_bytes());
    }
}

/// The sectors in one track record, which starts at `base` in the records.
fn find_sectors(record: &[u8], base: usize, one_byte: bool) -> Vec<DmkSector> {
    let mut sectors = Vec::new();
    if record.len() < TRACK_HEADER_LEN {
        return sectors;
    }
    for i in 0..MAX_IDAMS {
        let pointer = u16::from_le_bytes([record[2 * i], record[2 * i + 1]]);
        if pointer == 0 {
            break;
        }
        let double_density = pointer & POINTER_DOUBLE_DENSITY != 0;
        let at = usize::from(pointer & POINTER_OFFSET_MASK);
        let step = if double_density || one_byte { 1 } else { 2 };
        if at < TRACK_HEADER_LEN || at + 7 * step > record.len() || record[at] != 0xFE {
            continue;
        }
        let byte = |k: usize| record[at + k * step];
        let id_field: Vec<u8> = (0..7).map(byte).collect();
        let init = if double_density {
            CRC_INIT_DD
        } else {
            CRC_INIT_SD
        };
        let id_crc_ok =
            crc16(init, &id_field[..5]) == u16::from_be_bytes([id_field[5], id_field[6]]);
        let size = 128usize << (id_field[4] & 3);
        let mut sector = DmkSector {
            id: id_field[3],
            id_cylinder: id_field[1],
            id_side: id_field[2],
            size,
            data: 0,
            step,
            double_density,
            has_data: false,
            deleted: false,
            id_crc_ok,
            data_crc_ok: false,
            id_at: base + at,
            entry_at: None,
        };
        // The data mark follows within a window; without one (or with the
        // data running off the track) the sector has an ID field only.
        let data_at = find_data_mark(record, at + 7 * step, step, double_density)
            .map(|mark| (mark, mark + step))
            .filter(|&(_, data)| data + (size + 2) * step <= record.len());
        let Some((mark, data)) = data_at else {
            sectors.push(sector);
            continue;
        };
        let mut field = vec![record[mark]];
        field.extend((0..size).map(|k| record[data + k * step]));
        let stored =
            u16::from_be_bytes([record[data + size * step], record[data + (size + 1) * step]]);
        sector.data = base + data;
        sector.has_data = true;
        sector.deleted = matches!(record[mark], 0xF8 | 0xF9);
        sector.data_crc_ok = crc16(init, &field) == stored;
        sectors.push(sector);
    }
    sectors
}

/// The position of the data mark (`$F8` to `$FB`) after an ID field.
fn find_data_mark(record: &[u8], start: usize, step: usize, double_density: bool) -> Option<usize> {
    if double_density {
        (0..=DAM_WINDOW_DD)
            .map(|i| start + i)
            .take_while(|&p| p + 3 < record.len())
            .find(|&p| record[p..p + 3] == [0xA1; 3] && (0xF8..=0xFB).contains(&record[p + 3]))
            .map(|p| p + 3)
    } else {
        (0..=DAM_WINDOW_SD)
            .map(|i| start + i * step)
            .take_while(|&p| p < record.len())
            .find(|&p| (0xF8..=0xFB).contains(&record[p]))
    }
}

/// The disk's usual sector size, sectors a track and first sector number:
/// whichever is most common among the sectors of the tracks, so that a
/// disk with a few protected tracks still has the layout of the rest.
pub(crate) fn usual_layout(records: &[Vec<DmkSector>]) -> (usize, u32, u32) {
    fn most_common<T: Ord + Copy>(items: impl Iterator<Item = T>, default: T) -> T {
        let mut counts = std::collections::BTreeMap::new();
        for item in items {
            *counts.entry(item).or_insert(0usize) += 1;
        }
        // The most common; the smaller on a tie.
        counts
            .into_iter()
            .max_by_key(|&(item, n)| (n, std::cmp::Reverse(item)))
            .map_or(default, |(item, _)| item)
    }
    // (Only sectors with data count: a header with no data isn't a sector.)
    let sectors =
        |r: &'_ Vec<DmkSector>| r.iter().filter(|s| s.has_data).cloned().collect::<Vec<_>>();
    let records: Vec<Vec<DmkSector>> = records.iter().map(sectors).collect();
    let size = most_common(records.iter().flatten().map(|s| s.size), 256);
    let spt = most_common(
        records
            .iter()
            .map(|r| r.iter().filter(|s| s.size == size).count() as u32)
            .filter(|&n| n > 0),
        18,
    );
    let first = most_common(
        records.iter().filter_map(|r| {
            r.iter()
                .filter(|s| s.size == size)
                .map(|s| u32::from(s.id))
                .min()
        }),
        1,
    );
    (size, spt, first)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One sector to put in a track built by [`track`].
    pub struct Sec {
        pub cylinder: u8,
        pub side: u8,
        pub id: u8,
        pub data: Vec<u8>,
        /// The data mark: `$FB` normally, `$F8` for a deleted sector.
        pub mark: u8,
        pub bad_data_crc: bool,
    }

    impl Sec {
        pub fn new(cylinder: u8, side: u8, id: u8, size: usize, fill: u8) -> Self {
            Self {
                cylinder,
                side,
                id,
                data: vec![fill; size],
                mark: 0xFB,
                bad_data_crc: false,
            }
        }
    }

    /// A track record of `len` bytes holding these sectors, double density
    /// (or single, with every byte stored twice), laid out as a controller
    /// formats it: gaps, ID fields, data fields.
    pub fn track(len: usize, double_density: bool, sectors: &[Sec]) -> Vec<u8> {
        let (gap, init) = if double_density {
            (0x4E, CRC_INIT_DD)
        } else {
            (0xFF, CRC_INIT_SD)
        };
        let mut bytes: Vec<u8> = Vec::new();
        let mut pointers = Vec::new();
        bytes.extend(std::iter::repeat_n(gap, 40));
        for s in sectors {
            bytes.extend(std::iter::repeat_n(0x00, 12));
            if double_density {
                bytes.extend([0xA1; 3]);
            }
            pointers.push((TRACK_HEADER_LEN + bytes.len()) as u16);
            let size_code = (s.data.len() / 128).trailing_zeros() as u8;
            let mut id = vec![0xFE, s.cylinder, s.side, s.id, size_code];
            let crc = crc16(init, &id);
            id.extend(crc.to_be_bytes());
            bytes.extend(id);
            // The gap between the ID field and the data: shorter in single
            // density, so the data mark is within the controller's window.
            let (gap2, sync2) = if double_density { (22, 12) } else { (11, 6) };
            bytes.extend(std::iter::repeat_n(gap, gap2));
            bytes.extend(std::iter::repeat_n(0x00, sync2));
            if double_density {
                bytes.extend([0xA1; 3]);
            }
            let mut field = vec![s.mark];
            field.extend(&s.data);
            let mut crc = crc16(init, &field);
            if s.bad_data_crc {
                crc ^= 0x1234;
            }
            field.extend(crc.to_be_bytes());
            bytes.extend(field);
            bytes.extend(std::iter::repeat_n(gap, 24));
        }
        if !double_density {
            bytes = bytes.iter().flat_map(|&b| [b, b]).collect();
            for p in &mut pointers {
                *p = (TRACK_HEADER_LEN + 2 * (usize::from(*p) - TRACK_HEADER_LEN)) as u16;
            }
        }
        let mut record = vec![0; TRACK_HEADER_LEN];
        for (i, p) in pointers.iter().enumerate() {
            let p = if double_density {
                p | POINTER_DOUBLE_DENSITY
            } else {
                *p
            };
            record[2 * i..2 * i + 2].copy_from_slice(&p.to_le_bytes());
        }
        record.extend(bytes);
        assert!(record.len() <= len, "sectors don't fit in a track of {len}");
        record.resize(len, gap);
        record
    }

    /// A DMK file: this header and these track records.
    pub fn file(tracks: u8, single_sided: bool, track_len: usize, records: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0, tracks];
        out.extend((track_len as u16).to_le_bytes());
        out.push(if single_sided { FLAG_SINGLE_SIDED } else { 0 });
        out.resize(HEADER_LEN, 0);
        for r in records {
            out.extend(r);
        }
        out
    }

    /// 18 sectors numbered 1 to 18 on cylinder `cyl`, filled with `fill`.
    pub fn standard(cyl: u8, side: u8, fill: u8) -> Vec<Sec> {
        (1..=18)
            .map(|id| Sec::new(cyl, side, id, 256, fill ^ id))
            .collect()
    }

    #[test]
    fn crc_matches_the_controllers() {
        // A known value: the CRC-CCITT of "123456789" from $FFFF is $29B1.
        assert_eq!(crc16(0xFFFF, b"123456789"), 0x29B1);
        // Three $A1 bytes leave the double-density starting value.
        assert_eq!(crc16(0xFFFF, &[0xA1; 3]), CRC_INIT_DD);
    }

    #[test]
    fn finds_double_and_single_density_sectors() {
        let dd = track(6400, true, &standard(0, 0, 0x10));
        let sd = track(
            6400,
            false,
            &[Sec::new(1, 0, 1, 128, 0x55), Sec::new(1, 0, 2, 256, 0x66)],
        );
        let bytes = file(2, true, 6400, &[dd, sd]);
        assert!(looks_like_dmk(&bytes));
        let dmk = Dmk::parse(&bytes[..HEADER_LEN], &bytes[HEADER_LEN..]).unwrap();
        assert_eq!((dmk.tracks, dmk.sides), (2, 1));
        assert_eq!(dmk.records[0].len(), 18);
        let s = dmk.find(0, 0, 5).unwrap();
        assert!(s.double_density && s.id_crc_ok && s.data_crc_ok && !s.deleted);
        assert_eq!((s.size, s.step), (256, 1));
        let at = HEADER_LEN + s.data;
        assert!(bytes[at..at + 256].iter().all(|&b| b == 0x10 ^ 5));
        // Single density: each byte stored twice.
        let s = dmk.find(1, 0, 2).unwrap();
        assert!(!s.double_density && s.data_crc_ok);
        assert_eq!((s.size, s.step), (256, 2));
        assert_eq!(bytes[HEADER_LEN + s.data], 0x66);
        assert_eq!(bytes[HEADER_LEN + s.data + 1], 0x66);
        assert_eq!(dmk.find(1, 0, 1).unwrap().size, 128);
        assert!(dmk.find(0, 0, 19).is_none());
        assert!(dmk.find(2, 0, 1).is_none());
        assert!(dmk.find(0, 1, 1).is_none());
    }

    #[test]
    fn protected_sectors_are_seen_as_a_controller_would() {
        let mut sectors = standard(0, 0, 0x20);
        sectors[2].mark = 0xF8; // sector 3 deleted
        sectors[3].bad_data_crc = true; // sector 4's data CRC is wrong
        sectors[4].cylinder = 9; // sector 5 names another cylinder
        let dd = track(6400, true, &sectors[..18]);
        let dmk_bytes = file(1, true, 6400, &[dd]);
        let dmk = Dmk::parse(&dmk_bytes[..HEADER_LEN], &dmk_bytes[HEADER_LEN..]).unwrap();
        assert!(dmk.find(0, 0, 3).unwrap().deleted);
        assert!(!dmk.find(0, 0, 4).unwrap().data_crc_ok);
        // The controller can't find a sector whose ID names another cylinder.
        assert!(dmk.find(0, 0, 5).is_none());
        assert_eq!(dmk.records[0].len(), 18);
        // The usual layout is that of most sectors.
        assert_eq!((dmk.size, dmk.spt, dmk.first), (256, 18, 1));
    }

    #[test]
    fn usual_layout_ignores_a_few_odd_tracks() {
        let normal = |c| track(6400, true, &standard(c, 0, 0));
        let odd: Vec<Sec> = (10..=13).map(|i| Sec::new(2, 0, i, 1024, 0)).collect();
        let records = vec![normal(0), normal(1), track(6400, true, &odd), normal(3)];
        let bytes = file(4, true, 6400, &records);
        let dmk = Dmk::parse(&bytes[..HEADER_LEN], &bytes[HEADER_LEN..]).unwrap();
        assert_eq!((dmk.size, dmk.spt, dmk.first), (256, 18, 1));
        assert_eq!(dmk.find(2, 0, 10).unwrap().size, 1024);
    }

    #[test]
    fn a_file_with_its_last_track_missing() {
        let records = vec![
            track(6400, true, &standard(0, 0, 1)),
            track(6400, true, &standard(1, 0, 1)),
        ];
        let bytes = file(3, true, 6400, &records);
        assert!(looks_like_dmk(&bytes));
        let dmk = Dmk::parse(&bytes[..HEADER_LEN], &bytes[HEADER_LEN..]).unwrap();
        assert!(dmk.find(1, 0, 18).is_some());
        assert!(dmk.find(2, 0, 1).is_none());
        // A header whose real-drive bytes are set isn't one of ours.
        let mut other = bytes.clone();
        other[12] = 0x78;
        assert!(!looks_like_dmk(&other));
    }

    #[test]
    fn pointers_to_nothing_are_skipped() {
        let mut record = track(6400, true, &standard(0, 0, 0));
        // Point the first entry into the header, and the second at a byte
        // that isn't an ID mark.
        record[0..2].copy_from_slice(&(0x8000u16 | 5).to_le_bytes());
        record[2..4].copy_from_slice(&(0x8000u16 | 200).to_le_bytes());
        let bytes = file(1, true, 6400, &[record]);
        let dmk = Dmk::parse(&bytes[..HEADER_LEN], &bytes[HEADER_LEN..]).unwrap();
        assert_eq!(dmk.records[0].len(), 16);
        assert!(dmk.find(0, 0, 1).is_none() && dmk.find(0, 0, 2).is_none());
        assert!(dmk.find(0, 0, 3).is_some());
    }

    /// Tracks 0 and 34 as the real Disk BASIC 1.1 DSKINI formatted them, in
    /// XRoar (see private/tools/dmkscan.py): the formatter reproduces them
    /// byte for byte, interleave and all.
    #[test]
    fn format_track_matches_the_real_dskini() {
        let real0 = include_bytes!("testdata/dskini-track0.bin");
        let real34 = include_bytes!("testdata/dskini-track34.bin");
        assert_eq!(format_track(6400, 0, 0, 18, 256, 0xFF), real0);
        assert_eq!(format_track(6400, 34, 0, 18, 256, 0xFF), real34);
        // And what it says about them: the first sectors in order.
        let ids: Vec<u8> = sector_order(18);
        assert_eq!(ids[..6], [1, 12, 5, 16, 9, 2]);
        assert_eq!(ids.len(), 18);
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(sorted, (1..=18).collect::<Vec<u8>>());
    }

    #[test]
    fn formatted_files_have_the_sectors_they_say() {
        for (spt, size) in [(18, 256), (10, 512), (5, 1024), (26, 128), (1, 256)] {
            let bytes = format_file(3, 2, spt, size, 0x5A).unwrap();
            assert!(looks_like_dmk(&bytes), "{spt}x{size}");
            assert_eq!(bytes.len(), HEADER_LEN + 3 * 2 * 6400);
            let dmk = Dmk::parse(&bytes[..HEADER_LEN], &bytes[HEADER_LEN..]).unwrap();
            assert_eq!((dmk.tracks, dmk.sides), (3, 2));
            assert_eq!(
                (dmk.size, dmk.spt, dmk.first),
                (size, spt, 1),
                "{spt}x{size}"
            );
            for cylinder in 0..3 {
                for side in 0..2 {
                    for id in 1..=spt {
                        let s = dmk.find(cylinder, side, id).unwrap();
                        assert!(s.id_crc_ok && s.data_crc_ok && s.double_density && !s.deleted);
                        assert_eq!((s.size, u32::from(s.id_side)), (size, side));
                        assert!(read(&bytes[HEADER_LEN..], s).iter().all(|&b| b == 0x5A));
                    }
                }
            }
        }
        // Too many sectors for the track, or sizes and tracks that can't be.
        for (cyl, spt, size) in [
            (3, 19, 256),
            (3, 11, 512),
            (3, 18, 300),
            (0, 18, 256),
            (256, 18, 256),
            (3, 0, 256),
        ] {
            assert!(
                format_file(cyl, 1, spt, size, 0).is_err(),
                "{cyl} {spt} {size}"
            );
        }
        assert_eq!(capacity(6400, 256), 18);
        assert_eq!(capacity(6400, 512), 10);
    }
}
