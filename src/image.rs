//! Disk image containers: the sectors of a disk, as stored in a raw
//! `.dsk`, a JVC `.dsk` (or `.jvc`) or a VDK file. Nothing here knows about
//! file systems. The layouts are described in [`crate::formats`].

use crate::dmk::{self, Dmk};
use crate::error::{Error, Result};

/// The first two bytes of a VDK file.
const VDK_MAGIC: [u8; 2] = *b"dk";
/// The shortest VDK header (the fixed part; a disk name may follow it).
const VDK_MIN_HEADER: usize = 12;
/// What a JVC header leaves out means: 18 sectors a track, one side,
/// 256-byte sectors, the first sector numbered 1, no status bytes.
const JVC_DEFAULT_SPT: u8 = 18;
/// Sectors a track can hold: sector numbers are one byte.
const MAX_SPT: u32 = 255;

/// The file format holding the sectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Container {
    /// `.dsk` with no header: just the sectors, 256 bytes each, in order.
    /// The file doesn't say how many sides the disk has, so
    /// [`DiskImage::from_bytes`] assumes one (see [`DiskImage::set_sides`]).
    Raw,
    /// `.dsk` or `.jvc` with a JVC header of 1 to 255 bytes in front of
    /// the sectors. A header's length is the file's length modulo 256.
    Jvc,
    /// A Dragon `.vdk` file: a header of 12 or more bytes (starting `dk`),
    /// then the sectors.
    Vdk,
    /// A `.dmk` file (or a `.dsk` that is really one): a 16-byte header,
    /// then for each track the bytes a disk controller sees, with a table of
    /// where its sectors are. It holds what a copy-protected disk needs and
    /// raw images can't, so it is kept exactly as it is, and only the
    /// sectors you ask to change are touched. See [`crate::formats`].
    Dmk,
}

/// A disk's sectors, in memory. Changes are made here and written out
/// with [`DiskImage::to_bytes`].
///
/// A sector is found two ways: by where it is on the disk (cylinder, side
/// and the sector number written on it, as a disk controller does), or by
/// its *index*, counting from 0 in the order the file stores them: every
/// sector of cylinder 0 side 0, then cylinder 0 side 1, and so on. OS-9
/// calls an index a logical sector number (LSN) when the disk is laid out
/// that way.
///
/// ```
/// use coco_disk::{Container, DiskImage};
///
/// // A 35-track, single-sided disk, like the Color Computer's standard one.
/// let mut image = DiskImage::new(Container::Raw, 35, 1, 18, 256)?;
/// image.write_sector(17, 0, 2, &[0xFF; 256])?; // the RS-DOS FAT sector
/// assert_eq!(image.sector(17, 0, 2)?[0], 0xFF);
/// assert_eq!(image.sector_at(17 * 18 + 1)?[0], 0xFF); // the same sector
/// assert_eq!(image.to_bytes().len(), 161_280);
/// # Ok::<(), coco_disk::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskImage {
    container: Container,
    /// The JVC or VDK header as read, written back as it was. Empty for a
    /// raw image.
    header: Vec<u8>,
    sector_size: usize,
    sectors_per_track: u32,
    sides: u32,
    /// The number of the first sector of a track (1 on nearly every disk).
    first_sector: u32,
    count: u32,
    /// Every sector, one after another, `sector_size` bytes each.
    data: Vec<u8>,
    /// Bytes after the last whole sector, kept to write back as they were.
    trailing: Vec<u8>,
    /// The sectors of a DMK image, and where they are in `data` (which for
    /// one holds all the track records).
    dmk: Option<Dmk>,
}

impl DiskImage {
    /// A blank disk: every sector filled with zeros.
    ///
    /// `sector_size` is 128, 256, 512 or 1024 for a JVC file; raw and VDK
    /// files only hold 256. A raw file doesn't record sides or sectors per
    /// track, and a JVC file with the usual 18 sectors and one side has no
    /// header, so it is stored the same as a raw one.
    pub fn new(
        container: Container,
        cylinders: u32,
        sides: u32,
        sectors_per_track: u32,
        sector_size: usize,
    ) -> Result<Self> {
        if cylinders == 0 || sectors_per_track == 0 || !(1..=2).contains(&sides) {
            return Err(Error::NotRepresentable(
                "a disk needs at least one cylinder and sector, and one or two sides".into(),
            ));
        }
        if sectors_per_track > MAX_SPT {
            return Err(Error::NotRepresentable(format!(
                "{sectors_per_track} sectors a track is more than the {MAX_SPT} a track can number"
            )));
        }
        let header = match container {
            Container::Dmk => {
                return Err(Error::Unsupported("making new DMK images (not yet)".into()));
            }
            Container::Raw | Container::Vdk if sector_size != 256 => {
                return Err(Error::NotRepresentable(format!(
                    "this kind of file only holds 256-byte sectors, not {sector_size}"
                )));
            }
            Container::Raw => Vec::new(),
            Container::Jvc => {
                let code = size_code(sector_size).ok_or_else(|| {
                    Error::NotRepresentable(format!(
                        "{sector_size}-byte sectors (JVC has 128, 256, 512 or 1024)"
                    ))
                })?;
                jvc_header(sectors_per_track as u8, sides as u8, code)
            }
            Container::Vdk => {
                if cylinders > 255 {
                    return Err(Error::NotRepresentable(format!(
                        "{cylinders} tracks (a VDK file has 255 at most)"
                    )));
                }
                vdk_header(cylinders as u8, sides as u8)
            }
        };
        let count = u64::from(cylinders) * u64::from(sides) * u64::from(sectors_per_track);
        let count = u32::try_from(count)
            .map_err(|_| Error::NotRepresentable(format!("{count} sectors is too many")))?;
        Ok(Self {
            container,
            header,
            sector_size,
            sectors_per_track,
            sides,
            first_sector: 1,
            count,
            data: vec![0; count as usize * sector_size],
            trailing: Vec::new(),
            dmk: None,
        })
    }

    /// Read an image, telling a VDK file by its `dk` signature, a JVC file
    /// by its length not being a whole number of 256-byte sectors, and
    /// anything else as raw.
    ///
    /// A raw file is taken to have one side and 18 sectors a track. If the
    /// file system says otherwise (OS-9 records its sides), use
    /// [`DiskImage::set_sides`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(Error::NotAnImage("the file is empty".into()));
        }
        if bytes.starts_with(&VDK_MAGIC) {
            return Self::from_vdk(bytes);
        }
        if bytes.len().is_multiple_of(256) {
            return Ok(Self::from_raw(bytes));
        }
        // Before JVC: a DMK file's length says nothing about its header.
        if dmk::looks_like_dmk(bytes) {
            return Self::from_dmk(bytes);
        }
        Self::from_jvc(bytes)
    }

    fn from_raw(bytes: &[u8]) -> Self {
        Self {
            container: Container::Raw,
            header: Vec::new(),
            sector_size: 256,
            sectors_per_track: u32::from(JVC_DEFAULT_SPT),
            sides: 1,
            first_sector: 1,
            count: (bytes.len() / 256) as u32,
            data: bytes.to_vec(),
            trailing: Vec::new(),
            dmk: None,
        }
    }

    fn from_jvc(bytes: &[u8]) -> Result<Self> {
        let header_len = bytes.len() % 256;
        let header = &bytes[..header_len];
        let field = |i: usize, default: u8| header.get(i).copied().unwrap_or(default);
        let spt = u32::from(field(0, JVC_DEFAULT_SPT));
        let sides = u32::from(field(1, 1));
        let code = field(2, 1);
        let first = u32::from(field(3, 1));
        let attributes = field(4, 0);
        let wrong = |why: String| {
            Error::NotAnImage(format!(
                "{} bytes is not a whole number of sectors, and it doesn't have a valid JVC header: {why}",
                bytes.len()
            ))
        };
        if spt == 0 || !(1..=2).contains(&sides) || code > 3 || first + spt - 1 > MAX_SPT {
            return Err(wrong(format!(
                "{spt} sectors a track, {sides} sides, size code {code}, first sector {first}"
            )));
        }
        let sector_size = 128usize << code;
        let body = &bytes[header_len..];
        if body.len() < spt as usize * sides as usize * sector_size {
            return Err(wrong("less than one cylinder of sectors follows".into()));
        }
        if attributes != 0 {
            return Err(Error::Unsupported(
                "a JVC file with a status byte before each sector".into(),
            ));
        }
        let count = body.len() / sector_size;
        Ok(Self {
            container: Container::Jvc,
            header: header.to_vec(),
            sector_size,
            sectors_per_track: spt,
            sides,
            first_sector: first,
            count: count as u32,
            data: body[..count * sector_size].to_vec(),
            trailing: body[count * sector_size..].to_vec(),
            dmk: None,
        })
    }

    fn from_dmk(bytes: &[u8]) -> Result<Self> {
        let map = Dmk::parse(&bytes[..dmk::HEADER_LEN], &bytes[dmk::HEADER_LEN..])?;
        let count = u64::from(map.tracks) * u64::from(map.sides) * u64::from(map.spt);
        Ok(Self {
            container: Container::Dmk,
            header: bytes[..dmk::HEADER_LEN].to_vec(),
            sector_size: map.size,
            sectors_per_track: map.spt,
            sides: map.sides,
            first_sector: map.first,
            count: u32::try_from(count).unwrap_or(u32::MAX),
            data: bytes[dmk::HEADER_LEN..].to_vec(),
            trailing: Vec::new(),
            dmk: Some(map),
        })
    }

    fn from_vdk(bytes: &[u8]) -> Result<Self> {
        let bad = |why: &str| Error::NotAnImage(format!("a VDK file, but {why}"));
        if bytes.len() < VDK_MIN_HEADER {
            return Err(bad("the header is cut short"));
        }
        let header_len = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
        if header_len < VDK_MIN_HEADER || header_len > bytes.len() {
            return Err(bad(&format!("its header length ({header_len}) is wrong")));
        }
        let (tracks, sides) = (usize::from(bytes[8]), usize::from(bytes[9]));
        if tracks == 0 || !(1..=2).contains(&sides) {
            return Err(bad(&format!("it has {tracks} tracks and {sides} sides")));
        }
        let body = &bytes[header_len..];
        let track_bytes = tracks * sides * 256;
        // The header doesn't give the sectors a track: the size does.
        if body.is_empty() || !body.len().is_multiple_of(track_bytes) {
            return Err(bad(&format!(
                "{} bytes of sectors isn't a whole number of {tracks}-track, {sides}-sided tracks",
                body.len()
            )));
        }
        let spt = body.len() / track_bytes;
        if spt > MAX_SPT as usize {
            return Err(bad(&format!("it would have {spt} sectors a track")));
        }
        Ok(Self {
            container: Container::Vdk,
            header: bytes[..header_len].to_vec(),
            sector_size: 256,
            sectors_per_track: spt as u32,
            sides: sides as u32,
            first_sector: 1,
            count: (body.len() / 256) as u32,
            data: body.to_vec(),
            trailing: Vec::new(),
            dmk: None,
        })
    }

    /// The image as file bytes, in its container's format.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.header.len() + self.data.len() + self.trailing.len());
        out.extend_from_slice(&self.header);
        out.extend_from_slice(&self.data);
        out.extend_from_slice(&self.trailing);
        out
    }

    /// The file format the image is stored in.
    pub fn container(&self) -> Container {
        self.container
    }

    /// The header a JVC or VDK file had (or a new one has), as it will be
    /// written. Empty for a raw image, or a JVC one with only default
    /// settings.
    pub fn header(&self) -> &[u8] {
        &self.header
    }

    /// Bytes in a sector: 256 on nearly every disk.
    pub fn sector_size(&self) -> usize {
        self.sector_size
    }

    /// Sectors in one track of one side.
    pub fn sectors_per_track(&self) -> u32 {
        self.sectors_per_track
    }

    /// 1 or 2.
    pub fn sides(&self) -> u32 {
        self.sides
    }

    /// The number of the first sector of a track: 1 unless a JVC header
    /// says otherwise.
    pub fn first_sector(&self) -> u32 {
        self.first_sector
    }

    /// Tracks on the disk (on each side). A last, short track counts.
    pub fn cylinders(&self) -> u32 {
        match &self.dmk {
            Some(dmk) => dmk.tracks,
            None => self.count.div_ceil(self.sectors_per_track * self.sides),
        }
    }

    /// Sectors on the whole disk.
    pub fn sector_count(&self) -> u32 {
        self.count
    }

    /// Say how many sides a raw image has. A raw file doesn't record it,
    /// so a 368,640-byte file may be 80 tracks of one side or 40 of two:
    /// the file system on it knows. Only raw images can be changed: JVC and
    /// VDK headers say how many sides they have.
    pub fn set_sides(&mut self, sides: u32) -> Result<()> {
        if self.container != Container::Raw {
            return Err(Error::NotRepresentable(
                "only a raw image can have its sides changed: its header says".into(),
            ));
        }
        if !(1..=2).contains(&sides) {
            return Err(Error::NotRepresentable(format!("{sides} sides")));
        }
        self.sides = sides;
        Ok(())
    }

    /// Set every byte of every sector to `byte`.
    pub(crate) fn fill(&mut self, byte: u8) {
        // (A DMK image can't be made yet, so nothing formats one.)
        if self.dmk.is_none() {
            self.data.fill(byte);
        }
    }

    /// The index of a sector from where it is on the disk.
    pub(crate) fn index_of(&self, cylinder: u32, side: u32, sector: u32) -> Result<u32> {
        let not_found = || Error::SectorNotFound {
            cylinder,
            side,
            sector,
        };
        if side >= self.sides
            || sector < self.first_sector
            || sector - self.first_sector >= self.sectors_per_track
        {
            return Err(not_found());
        }
        let index = (u64::from(cylinder) * u64::from(self.sides) + u64::from(side))
            * u64::from(self.sectors_per_track)
            + u64::from(sector - self.first_sector);
        match u32::try_from(index) {
            Ok(index) if index < self.count => Ok(index),
            _ => Err(not_found()),
        }
    }

    fn slot(&self, index: u32) -> Result<std::ops::Range<usize>> {
        if index >= self.count {
            return Err(Error::SectorIndexOutOfRange {
                index,
                count: self.count,
            });
        }
        let at = index as usize * self.sector_size;
        Ok(at..at + self.sector_size)
    }

    /// The sector at this cylinder (counted from 0), side (0 or 1) and
    /// sector number (usually 1 to 18).
    ///
    /// On a DMK image this finds the sector as a disk controller does (the
    /// first with that number in the track, whose ID field is intact and
    /// names this cylinder), and returns it at its own size, which can
    /// differ from [`DiskImage::sector_size`] on a protected disk. A sector
    /// recorded in single density can't be read this way yet.
    pub fn sector(&self, cylinder: u32, side: u32, sector: u32) -> Result<&[u8]> {
        if self.dmk.is_some() {
            return self.dmk_sector(cylinder, side, sector);
        }
        self.sector_at(self.index_of(cylinder, side, sector)?)
    }

    /// A sector of a DMK image.
    fn dmk_sector(&self, cylinder: u32, side: u32, sector: u32) -> Result<&[u8]> {
        let dmk = self.dmk.as_ref().expect("a DMK image");
        let s = dmk
            .find(cylinder, side, sector)
            .ok_or(Error::SectorNotFound {
                cylinder,
                side,
                sector,
            })?;
        if s.step != 1 {
            return Err(Error::Unsupported(
                "reading sectors recorded in single density from DMK images (not yet)".into(),
            ));
        }
        Ok(&self.data[s.data..s.data + s.size])
    }

    /// Replace a sector; `bytes` must be exactly [`DiskImage::sector_size`]
    /// long.
    pub fn write_sector(
        &mut self,
        cylinder: u32,
        side: u32,
        sector: u32,
        bytes: &[u8],
    ) -> Result<()> {
        if self.dmk.is_some() {
            return Err(Error::Unsupported("changing DMK images (not yet)".into()));
        }
        let index = self.index_of(cylinder, side, sector)?;
        self.write_sector_at(index, bytes)
    }

    /// The sector with this index (see [`DiskImage`]). On a DMK image the
    /// index is worked out from the disk's usual layout, so a sector that
    /// isn't there is [`Error::SectorNotFound`].
    pub fn sector_at(&self, index: u32) -> Result<&[u8]> {
        if self.dmk.is_some() {
            if index >= self.count {
                return Err(Error::SectorIndexOutOfRange {
                    index,
                    count: self.count,
                });
            }
            let per_cylinder = self.sides * self.sectors_per_track;
            let within = index % per_cylinder;
            return self.dmk_sector(
                index / per_cylinder,
                within / self.sectors_per_track,
                within % self.sectors_per_track + self.first_sector,
            );
        }
        Ok(&self.data[self.slot(index)?])
    }

    /// Replace the sector with this index; `bytes` must be exactly
    /// [`DiskImage::sector_size`] long.
    pub fn write_sector_at(&mut self, index: u32, bytes: &[u8]) -> Result<()> {
        if self.dmk.is_some() {
            return Err(Error::Unsupported("changing DMK images (not yet)".into()));
        }
        let slot = self.slot(index)?;
        if bytes.len() != self.sector_size {
            return Err(Error::WrongSectorLength {
                expected: self.sector_size,
                got: bytes.len(),
            });
        }
        self.data[slot].copy_from_slice(bytes);
        Ok(())
    }
}

/// The JVC size code for a sector length (`128 << code`).
fn size_code(sector_size: usize) -> Option<u8> {
    (0..=3u8).find(|&code| 128usize << code == sector_size)
}

/// A JVC header for a new disk: the first bytes of sectors a track, sides,
/// size code, first sector, with the ones at their defaults left off the
/// end (so a standard disk gets none).
fn jvc_header(spt: u8, sides: u8, code: u8) -> Vec<u8> {
    let mut header = vec![spt, sides, code, 1];
    let defaults = [JVC_DEFAULT_SPT, 1, 1, 1];
    while header.last() == defaults.get(header.len() - 1) {
        header.pop();
        if header.is_empty() {
            break;
        }
    }
    header
}

/// A VDK header for a new disk, as XRoar writes one.
fn vdk_header(tracks: u8, sides: u8) -> Vec<u8> {
    let mut header = vec![0; VDK_MIN_HEADER];
    header[..2].copy_from_slice(&VDK_MAGIC);
    header[2] = VDK_MIN_HEADER as u8;
    header[4] = 0x10; // VDK version
    header[5] = 0x10; // oldest version that can read it
    header[8] = tracks;
    header[9] = sides;
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(image: &mut DiskImage) {
        for i in 0..image.sector_count() {
            let bytes = vec![(i % 251) as u8; image.sector_size()];
            image.write_sector_at(i, &bytes).unwrap();
        }
    }

    #[test]
    fn raw_round_trip_and_addressing() {
        let mut image = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        fill(&mut image);
        let bytes = image.to_bytes();
        assert_eq!(bytes.len(), 161_280);
        let again = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(again, image);
        assert_eq!(again.container(), Container::Raw);
        assert_eq!(again.cylinders(), 35);
        // Track 17 sector 2 is the 17 * 18 + 1 = 307th sector.
        assert_eq!(again.sector(17, 0, 2).unwrap()[0], (307 % 251) as u8);
        assert!(again.sector(17, 0, 0).is_err());
        assert!(again.sector(17, 0, 19).is_err());
        assert!(again.sector(35, 0, 1).is_err());
        assert!(again.sector(0, 1, 1).is_err());
    }

    #[test]
    fn raw_sides_are_set_by_the_caller() {
        let mut image = DiskImage::from_bytes(&vec![0; 368_640]).unwrap();
        assert_eq!((image.sides(), image.cylinders()), (1, 80));
        image.set_sides(2).unwrap();
        assert_eq!((image.sides(), image.cylinders()), (2, 40));
        // Side 1 of cylinder 0 follows side 0, as the file stores them.
        image.write_sector(0, 1, 1, &[7; 256]).unwrap();
        assert_eq!(image.sector_at(18).unwrap()[0], 7);
    }

    #[test]
    fn raw_with_a_short_last_track() {
        // 613 sectors: 34 tracks of 18, and one more.
        let image = DiskImage::from_bytes(&vec![0; 613 * 256]).unwrap();
        assert_eq!(image.cylinders(), 35);
        assert!(image.sector(34, 0, 1).is_ok());
        assert!(image.sector(34, 0, 2).is_err());
    }

    #[test]
    fn jvc_headers() {
        // One byte: sectors a track only.
        let mut bytes = vec![10];
        bytes.extend(vec![0; 10 * 256 * 3]);
        let image = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(image.container(), Container::Jvc);
        assert_eq!((image.sectors_per_track(), image.cylinders()), (10, 3));
        assert_eq!(image.to_bytes(), bytes);

        // Sides, a 512-byte sector, first sector 0, and extra header
        // bytes that are kept.
        let mut bytes = vec![9, 2, 2, 0, 0, 0xAA, 0xBB];
        bytes.extend((0..9 * 2 * 512 * 2).map(|i| i as u8));
        let image = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(image.sector_size(), 512);
        assert_eq!((image.sides(), image.first_sector()), (2, 0));
        assert_eq!(image.cylinders(), 2);
        assert_eq!(image.sector(0, 1, 0).unwrap()[0], (9 * 512) as u8);
        assert_eq!(image.to_bytes(), bytes);
    }

    #[test]
    fn jvc_bad_headers() {
        let long = vec![0; 256 * 40];
        for header in [
            vec![0],            // no sectors
            vec![18, 3],        // three sides
            vec![18, 1, 4],     // size code too large
            vec![255, 1, 1, 2], // sector numbers past 255
        ] {
            let mut bytes = header.clone();
            bytes.extend_from_slice(&long);
            assert!(
                matches!(DiskImage::from_bytes(&bytes), Err(Error::NotAnImage(_))),
                "{header:?}"
            );
        }
        // Less than a cylinder follows.
        let mut bytes = vec![18];
        bytes.extend(vec![0; 256]);
        assert!(DiskImage::from_bytes(&bytes).is_err());
        // Status bytes in front of sectors aren't handled.
        let mut bytes = vec![18, 1, 1, 1, 1];
        bytes.extend(vec![0; 18 * 257]);
        assert!(matches!(
            DiskImage::from_bytes(&bytes),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn jvc_new_disks_get_the_smallest_header() {
        let standard = DiskImage::new(Container::Jvc, 35, 1, 18, 256).unwrap();
        assert!(standard.header().is_empty());
        let double = DiskImage::new(Container::Jvc, 40, 2, 18, 256).unwrap();
        assert_eq!(double.header(), [18, 2]);
        let odd = DiskImage::new(Container::Jvc, 40, 1, 25, 256).unwrap();
        assert_eq!(odd.header(), [25]);
        let big = DiskImage::new(Container::Jvc, 10, 1, 8, 512).unwrap();
        assert_eq!(big.header(), [8, 1, 2]);
        // A header makes it read back as the same disk.
        for image in [double, odd, big] {
            let again = DiskImage::from_bytes(&image.to_bytes()).unwrap();
            assert_eq!(again, image);
        }
    }

    #[test]
    fn dmk_files_open_and_are_kept_as_they_are() {
        use crate::dmk::tests::{file, standard, track};
        let mut records: Vec<Vec<u8>> = (0..3)
            .map(|c| track(6400, true, &standard(c, 0, c * 16)))
            .collect();
        // Cylinder 2 is protected: a deleted sector, one with a wrong data
        // CRC, and one naming another cylinder.
        let mut odd = standard(2, 0, 0x30);
        odd[2].mark = 0xF8;
        odd[3].bad_data_crc = true;
        odd[4].cylinder = 7;
        records[2] = track(6400, true, &odd);
        let bytes = file(3, true, 6400, &records);
        let image = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(image.container(), Container::Dmk);
        assert_eq!(
            (image.cylinders(), image.sides(), image.sectors_per_track()),
            (3, 1, 18)
        );
        assert_eq!(
            (
                image.sector_size(),
                image.first_sector(),
                image.sector_count()
            ),
            (256, 1, 54)
        );
        assert_eq!(image.header(), &bytes[..16]);
        // Byte for byte as it was, odd sectors and all.
        assert_eq!(image.to_bytes(), bytes);

        // Sectors by place, and by index.
        assert_eq!(image.sector(1, 0, 7).unwrap(), &[0x10 ^ 7; 256][..]);
        assert_eq!(image.sector_at(18 + 6).unwrap(), &[0x10 ^ 7; 256][..]);
        assert_eq!(image.sector_at(0).unwrap(), &[1; 256][..]);
        // A sector the controller couldn't find is not found.
        assert!(matches!(
            image.sector(2, 0, 5),
            Err(Error::SectorNotFound {
                cylinder: 2,
                side: 0,
                sector: 5
            })
        ));
        assert!(image.sector(2, 0, 4).is_ok()); // a wrong CRC is still data
        assert!(image.sector(3, 0, 1).is_err());
        assert!(image.sector(0, 1, 1).is_err());
        assert!(matches!(
            image.sector_at(54),
            Err(Error::SectorIndexOutOfRange {
                index: 54,
                count: 54
            })
        ));
    }

    #[test]
    fn dmk_sectors_of_other_sizes_keep_their_size() {
        use crate::dmk::tests::{Sec, file, standard, track};
        let odd: Vec<Sec> = (10..=13).map(|i| Sec::new(1, 0, i, 1024, i)).collect();
        let records = vec![
            track(6400, true, &standard(0, 0, 0)),
            track(6400, true, &odd),
        ];
        let image = DiskImage::from_bytes(&file(2, true, 6400, &records)).unwrap();
        let big = image.sector(1, 0, 12).unwrap();
        assert_eq!((big.len(), big[0], image.sector_size()), (1024, 12, 256));
    }

    #[test]
    fn dmk_single_density_sectors_are_found_but_not_yet_read() {
        use crate::dmk::tests::{Sec, file, standard, track};
        let sd = track(6400, false, &[Sec::new(1, 0, 1, 256, 0x66)]);
        let records = vec![track(6400, true, &standard(0, 0, 0)), sd];
        let bytes = file(2, true, 6400, &records);
        let image = DiskImage::from_bytes(&bytes).unwrap();
        assert!(matches!(image.sector(1, 0, 1), Err(Error::Unsupported(_))));
        assert_eq!(image.to_bytes(), bytes);
    }

    #[test]
    fn dmk_files_with_nothing_on_them_or_cut_short() {
        // Header: not write protected, 35 tracks, 6,400 bytes a track,
        // single sided; nothing recorded.
        let mut bytes = vec![0, 35, 0x00, 0x19, 0x10];
        bytes.extend(vec![0; 11]);
        bytes.extend(vec![0xE5; 35 * 6400]);
        let image = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(image.container(), Container::Dmk);
        assert!(matches!(
            image.sector(0, 0, 1),
            Err(Error::SectorNotFound { .. })
        ));
        assert_eq!(image.to_bytes(), bytes);
        // Its last track missing is still a DMK file, kept as it is.
        bytes.truncate(bytes.len() - 6400);
        let image = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(image.to_bytes(), bytes);
        // A track length that isn't a whole number of records isn't.
        bytes.push(0);
        assert!(matches!(
            DiskImage::from_bytes(&bytes),
            Err(Error::NotAnImage(_))
        ));
    }

    #[test]
    fn dmk_images_cannot_be_changed_or_made_yet() {
        use crate::dmk::tests::{file, standard, track};
        let bytes = file(1, true, 6400, &[track(6400, true, &standard(0, 0, 0))]);
        let mut image = DiskImage::from_bytes(&bytes).unwrap();
        assert!(matches!(
            image.write_sector(0, 0, 1, &[0; 256]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            image.write_sector_at(0, &[0; 256]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            DiskImage::new(Container::Dmk, 35, 1, 18, 256),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn vdk_round_trip() {
        let mut image = DiskImage::new(Container::Vdk, 40, 2, 18, 256).unwrap();
        fill(&mut image);
        let bytes = image.to_bytes();
        assert_eq!(&bytes[..2], b"dk");
        assert_eq!(bytes.len(), 12 + 40 * 2 * 18 * 256);
        let again = DiskImage::from_bytes(&bytes).unwrap();
        assert_eq!(again, image);
        assert_eq!((again.sides(), again.sectors_per_track()), (2, 18));
        // A longer header (a disk name, say) is kept.
        let mut long = bytes.clone();
        long.splice(12..12, *b"NAME");
        long[2] = 16;
        let named = DiskImage::from_bytes(&long).unwrap();
        assert_eq!(named.header().len(), 16);
        assert_eq!(named.sector_at(5).unwrap(), image.sector_at(5).unwrap());
        assert_eq!(named.to_bytes(), long);
    }

    #[test]
    fn vdk_bad_files() {
        let good = DiskImage::new(Container::Vdk, 40, 1, 18, 256)
            .unwrap()
            .to_bytes();
        let mut short = good.clone();
        short.truncate(good.len() - 256);
        assert!(DiskImage::from_bytes(&short).is_err());
        assert!(DiskImage::from_bytes(&good[..8]).is_err());
        let mut no_tracks = good.clone();
        no_tracks[8] = 0;
        assert!(DiskImage::from_bytes(&no_tracks).is_err());
        let mut bad_len = good.clone();
        bad_len[2] = 4;
        assert!(DiskImage::from_bytes(&bad_len).is_err());
    }

    #[test]
    fn sector_errors() {
        let mut image = DiskImage::new(Container::Raw, 2, 1, 18, 256).unwrap();
        assert!(matches!(
            image.sector_at(36),
            Err(Error::SectorIndexOutOfRange {
                index: 36,
                count: 36
            })
        ));
        assert!(matches!(
            image.write_sector_at(0, &[0; 255]),
            Err(Error::WrongSectorLength {
                expected: 256,
                got: 255
            })
        ));
        assert!(DiskImage::from_bytes(&[]).is_err());
        assert!(DiskImage::new(Container::Raw, 0, 1, 18, 256).is_err());
        assert!(DiskImage::new(Container::Raw, 1, 1, 18, 512).is_err());
        assert!(DiskImage::new(Container::Vdk, 256, 1, 18, 256).is_err());
        assert!(image.set_sides(3).is_err());
        let mut jvc = DiskImage::new(Container::Jvc, 2, 1, 10, 256).unwrap();
        assert!(jvc.set_sides(2).is_err());
    }
}
