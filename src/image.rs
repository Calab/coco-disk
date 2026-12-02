//! Disk image containers: the sectors of a disk, as stored in a raw
//! `.dsk`, a JVC `.dsk` (or `.jvc`) or a VDK file. Nothing here knows about
//! file systems. The layouts are described in [`crate::formats`].

use std::borrow::Cow;

use crate::dmk::{self, Dmk};
use crate::error::{Error, Result};
use crate::sdf;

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
    /// A CocoSDC `.sdf` file: a 512-byte header (`SDF1`), then a fixed-size
    /// record for each track (up to 80 cylinders, one or two sides) with a
    /// table of its sectors and the raw bytes of the track. Like DMK it
    /// holds what copy protection needs (bad CRCs, deleted data marks, ID-only
    /// sectors) and is kept exactly as it is. See [`crate::formats`].
    Sdf,
}

/// What to do about a sector's CRC when its data is written, in
/// [`DiskImage::write_sector_crc`]. Only disk images that store CRCs (DMK)
/// have one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Crc {
    /// Work out the right one, as a disk controller does when it writes a
    /// sector. What [`DiskImage::write_sector`] does.
    Recalculate,
    /// Leave the stored one as it is: if it was right it is now wrong
    /// (unless the data is the same), and if it was wrong (as a protected
    /// disk's can be) it stays so.
    Keep,
    /// Store this one, whatever the data: to make a sector with a wrong CRC,
    /// or put back one that was read from a protected disk.
    Set(u16),
}

/// What a track records about a sector, from [`DiskImage::sector_info`] and
/// [`DiskImage::track_sectors`]: the things a copy-protected disk plays
/// with. Only DMK images record them; others report every sector as an
/// ordinary one of [`DiskImage::sector_size`] bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SectorInfo {
    /// The cylinder, side and sector number written in the sector's ID
    /// field. A controller only finds a sector whose cylinder is the one it
    /// is on, so a protected disk can name another.
    pub id_cylinder: u8,
    /// The side in the ID field.
    pub id_side: u8,
    /// The sector number in the ID field.
    pub id: u8,
    /// Bytes of data, from the ID field's size code (128 to 1,024).
    pub size: usize,
    /// Recorded in double density (MFM), as nearly every Color Computer
    /// disk is, rather than single (FM).
    pub double_density: bool,
    /// The data mark says the sector is deleted.
    pub deleted: bool,
    /// The ID field's CRC is right. A controller can't find a sector whose
    /// isn't.
    pub id_crc_ok: bool,
    /// There is a data field. (False for an ID field with nothing after it.)
    pub has_data: bool,
    /// The data's CRC is right (false if there is no data).
    pub data_crc_ok: bool,
}

impl SectorInfo {
    /// An ordinary sector: double density, not deleted, with intact ID and
    /// data fields.
    pub fn is_normal(&self) -> bool {
        self.double_density && !self.deleted && self.id_crc_ok && self.has_data && self.data_crc_ok
    }

    fn from_dmk(s: &dmk::DmkSector) -> Self {
        Self {
            id_cylinder: s.id_cylinder,
            id_side: s.id_side,
            id: s.id,
            size: s.size,
            double_density: s.double_density,
            deleted: s.deleted,
            id_crc_ok: s.id_crc_ok,
            has_data: s.has_data,
            data_crc_ok: s.data_crc_ok,
        }
    }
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
    /// `sector_size` is 128, 256, 512 or 1024 for a JVC or DMK file; raw and
    /// VDK files only hold 256. A DMK file is formatted as Disk BASIC's
    /// DSKINI formats a track (see [`crate::formats`]), with room for 18
    /// sectors of 256 bytes or 10 of 512, and up to 255 tracks. A raw file doesn't record sides or sectors per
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
            Container::Sdf => {
                // Formatted as DSKINI does it, every sector zeros.
                let bytes = sdf::format_file(cylinders, sides, sectors_per_track, sector_size, 0)?;
                return Self::from_sdf(&bytes);
            }
            Container::Dmk => {
                // Formatted as DSKINI does it, every sector zeros.
                let bytes = dmk::format_file(cylinders, sides, sectors_per_track, sector_size, 0)?;
                return Self::from_dmk(&bytes);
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
        // Before raw: an SDF file's length is a multiple of 256.
        if sdf::looks_like_sdf(bytes) {
            return Self::from_sdf(bytes);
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

    fn from_sdf(bytes: &[u8]) -> Result<Self> {
        let map = sdf::parse(&bytes[..sdf::HEADER_LEN], &bytes[sdf::HEADER_LEN..])?;
        let count = u64::from(map.tracks) * u64::from(map.sides) * u64::from(map.spt);
        Ok(Self {
            container: Container::Sdf,
            header: bytes[..sdf::HEADER_LEN].to_vec(),
            sector_size: map.size,
            sectors_per_track: map.spt,
            sides: map.sides,
            first_sector: map.first,
            count: u32::try_from(count).unwrap_or(u32::MAX),
            data: bytes[sdf::HEADER_LEN..].to_vec(),
            trailing: Vec::new(),
            dmk: Some(map),
        })
    }

    /// The same disk in another file format, for the two that record tracks:
    /// a DMK image as an SDF one, and an SDF image as a DMK one (the
    /// CocoSDC's `dmk2sdf` does the first). Every sector keeps its ID, data,
    /// deleted mark and CRC state. An SDF track holds at most 6,250 bytes and
    /// 31 sectors, 80 cylinders in all, so a DMK image that doesn't fit is
    /// refused; going the other way the last 22 bytes of each DMK track are
    /// filled in with `$4E`, as a gap.
    ///
    /// ```
    /// use coco_disk::{Container, DiskImage};
    ///
    /// let dmk = DiskImage::new(Container::Dmk, 35, 1, 18, 256)?;
    /// let sdf = dmk.convert(Container::Sdf)?;
    /// assert_eq!(sdf.container(), Container::Sdf);
    /// assert_eq!(sdf.to_bytes().len(), 512 + 35 * 6656);
    /// assert_eq!(sdf.convert(Container::Dmk)?.to_bytes(), dmk.to_bytes());
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn convert(&self, to: Container) -> Result<Self> {
        match (self.container, to) {
            (from, to) if from == to => Ok(self.clone()),
            (Container::Dmk, Container::Sdf) => Self::from_sdf(&sdf::from_dmk(&self.to_bytes())?),
            (Container::Sdf, Container::Dmk) => Self::from_dmk(&sdf::to_dmk(&self.to_bytes())?),
            (from, to) => Err(Error::NotRepresentable(format!(
                "converting a {from:?} image to {to:?} (only DMK and SDF images record tracks)"
            ))),
        }
    }

    /// Whether the file records tracks, with a table of the sectors on each
    /// (DMK and SDF), so a sector can be missing, have a bad CRC and so on.
    pub(crate) fn records_tracks(&self) -> bool {
        matches!(self.container, Container::Dmk | Container::Sdf)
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
        let Self { dmk, data, .. } = self;
        match dmk {
            None => data.fill(byte),
            // Every sector's data, with its CRC made right.
            Some(dmk) => {
                for s in dmk.records.iter_mut().flatten().filter(|s| s.has_data) {
                    let bytes = vec![byte; s.size];
                    dmk::write(data, s, &bytes, Crc::Recalculate);
                }
            }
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
    /// recorded in single density can't be borrowed this way: use
    /// [`DiskImage::read_sector`].
    pub fn sector(&self, cylinder: u32, side: u32, sector: u32) -> Result<&[u8]> {
        if self.dmk.is_some() {
            return self.dmk_sector(cylinder, side, sector);
        }
        self.sector_at(self.index_of(cylinder, side, sector)?)
    }

    /// A sector of a DMK image, borrowed (not single density).
    fn dmk_sector(&self, cylinder: u32, side: u32, sector: u32) -> Result<&[u8]> {
        match self.read_dmk(cylinder, side, sector)? {
            Cow::Borrowed(bytes) => Ok(bytes),
            Cow::Owned(_) => Err(Error::Unsupported(
                "borrowing a sector recorded in single density from a DMK image: use read_sector"
                    .into(),
            )),
        }
    }

    /// A sector of a DMK image, copied if it has to be.
    fn read_dmk(&self, cylinder: u32, side: u32, sector: u32) -> Result<Cow<'_, [u8]>> {
        let dmk = self.dmk.as_ref().expect("a DMK image");
        let s = dmk
            .find(cylinder, side, sector)
            .ok_or(Error::SectorNotFound {
                cylinder,
                side,
                sector,
            })?;
        Ok(dmk::read(&self.data, s))
    }

    /// Where the sector with this index is, from the disk's usual layout:
    /// cylinder, side and sector number (see [`DiskImage`]).
    pub fn coordinates(&self, index: u32) -> Result<(u32, u32, u32)> {
        if index >= self.count {
            return Err(Error::SectorIndexOutOfRange {
                index,
                count: self.count,
            });
        }
        let per_cylinder = self.sides * self.sectors_per_track;
        let within = index % per_cylinder;
        Ok((
            index / per_cylinder,
            within / self.sectors_per_track,
            within % self.sectors_per_track + self.first_sector,
        ))
    }

    /// Like [`DiskImage::sector`], but works for every sector, however it
    /// is stored: the bytes are borrowed from the image where they are
    /// stored as they are, and copied where they aren't (the single-density
    /// sectors of a DMK image, which store every byte twice).
    pub fn read_sector(&self, cylinder: u32, side: u32, sector: u32) -> Result<Cow<'_, [u8]>> {
        if self.dmk.is_some() {
            return self.read_dmk(cylinder, side, sector);
        }
        self.sector(cylinder, side, sector).map(Cow::Borrowed)
    }

    /// Like [`DiskImage::sector_at`], but works for every sector: see
    /// [`DiskImage::read_sector`].
    pub fn read_sector_at(&self, index: u32) -> Result<Cow<'_, [u8]>> {
        if self.dmk.is_some() {
            let (cylinder, side, sector) = self.coordinates(index)?;
            return self.read_dmk(cylinder, side, sector);
        }
        self.sector_at(index).map(Cow::Borrowed)
    }

    /// Replace a sector; `bytes` must be exactly as long as the sector (for
    /// nearly every sector, [`DiskImage::sector_size`]). On a DMK image the
    /// sector's CRC is worked out again, as a disk controller does when it
    /// writes one; see [`DiskImage::write_sector_crc`] to do otherwise.
    pub fn write_sector(
        &mut self,
        cylinder: u32,
        side: u32,
        sector: u32,
        bytes: &[u8],
    ) -> Result<()> {
        self.write_sector_crc(cylinder, side, sector, bytes, Crc::Recalculate)
    }

    /// Replace a sector, and say what to do about its CRC. Only DMK images
    /// store CRCs: on others [`Crc::Recalculate`] and [`Crc::Keep`] change
    /// nothing, and [`Crc::Set`] is refused.
    ///
    /// The sector's data mark and ID field, and everything else on the
    /// track, are left as they are, so a protected disk stays protected
    /// except for the sectors written. A deleted sector stays deleted.
    ///
    /// ```
    /// use coco_disk::{Container, Crc, DiskImage};
    ///
    /// let mut image = DiskImage::new(Container::Raw, 35, 1, 18, 256)?;
    /// image.write_sector_crc(0, 0, 1, &[0x42; 256], Crc::Recalculate)?;
    /// assert_eq!(image.sector(0, 0, 1)?[0], 0x42);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn write_sector_crc(
        &mut self,
        cylinder: u32,
        side: u32,
        sector: u32,
        bytes: &[u8],
        crc: Crc,
    ) -> Result<()> {
        if self.dmk.is_some() {
            return self.write_dmk(cylinder, side, sector, bytes, crc);
        }
        if let Crc::Set(_) = crc {
            return Err(Error::NotRepresentable(
                "this kind of disk image stores no CRCs".into(),
            ));
        }
        let index = self.index_of(cylinder, side, sector)?;
        self.write_sector_at(index, bytes)
    }

    /// What the track records about the sector at this cylinder, side and
    /// sector number: the one [`DiskImage::read_sector`] would return. On
    /// images other than DMK, which record none of this, every sector is an
    /// ordinary one.
    ///
    /// ```
    /// use coco_disk::{Container, DiskImage};
    ///
    /// let image = DiskImage::new(Container::Dmk, 35, 1, 18, 256)?;
    /// let info = image.sector_info(0, 0, 1)?;
    /// assert!(info.is_normal() && info.size == 256);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn sector_info(&self, cylinder: u32, side: u32, sector: u32) -> Result<SectorInfo> {
        if let Some(dmk) = &self.dmk {
            return dmk
                .find(cylinder, side, sector)
                .map(SectorInfo::from_dmk)
                .ok_or(Error::SectorNotFound {
                    cylinder,
                    side,
                    sector,
                });
        }
        self.index_of(cylinder, side, sector)?;
        Ok(SectorInfo {
            id_cylinder: cylinder as u8,
            id_side: side as u8,
            id: sector as u8,
            size: self.sector_size,
            double_density: true,
            deleted: false,
            id_crc_ok: true,
            has_data: true,
            data_crc_ok: true,
        })
    }

    /// What the track records about the sector with this index: like
    /// [`DiskImage::sector_info`].
    pub fn sector_info_at(&self, index: u32) -> Result<SectorInfo> {
        let (cylinder, side, sector) = self.coordinates(index)?;
        self.sector_info(cylinder, side, sector)
    }

    /// Everything a track records, in the order it is recorded: every
    /// sector's ID field, including those a controller could never find
    /// (a cylinder or CRC that is wrong, a number given twice, no data). This
    /// is what shows how a copy-protected disk is made. On images other than
    /// DMK it is the sectors of the track, in order.
    ///
    /// ```
    /// use coco_disk::{Container, DiskImage};
    ///
    /// let image = DiskImage::new(Container::Dmk, 35, 1, 18, 256)?;
    /// let track = image.track_sectors(17, 0)?;
    /// assert_eq!(track.len(), 18);
    /// assert!(track.iter().all(|s| s.is_normal()));
    /// // DSKINI lays the sectors down interleaved: 1, 12, 5, 16, ...
    /// assert_eq!(track[1].id, 12);
    /// # Ok::<(), coco_disk::Error>(())
    /// ```
    pub fn track_sectors(&self, cylinder: u32, side: u32) -> Result<Vec<SectorInfo>> {
        if let Some(dmk) = &self.dmk {
            if cylinder >= dmk.tracks || side >= dmk.sides {
                return Err(Error::SectorNotFound {
                    cylinder,
                    side,
                    sector: 0,
                });
            }
            let record = (cylinder * dmk.sides + side) as usize;
            return Ok(dmk.records[record]
                .iter()
                .map(SectorInfo::from_dmk)
                .collect());
        }
        (self.first_sector..self.first_sector + self.sectors_per_track)
            .filter(|&n| self.index_of(cylinder, side, n).is_ok())
            .map(|n| self.sector_info(cylinder, side, n))
            .collect()
    }

    /// Write a sector of a DMK image.
    fn write_dmk(
        &mut self,
        cylinder: u32,
        side: u32,
        sector: u32,
        bytes: &[u8],
        crc: Crc,
    ) -> Result<()> {
        let Self { dmk, data, .. } = self;
        let dmk = dmk.as_mut().expect("a DMK image");
        let (record, i) = dmk
            .locate(cylinder, side, sector)
            .ok_or(Error::SectorNotFound {
                cylinder,
                side,
                sector,
            })?;
        let s = &mut dmk.records[record][i];
        if bytes.len() != s.size {
            return Err(Error::WrongSectorLength {
                expected: s.size,
                got: bytes.len(),
            });
        }
        dmk::write(data, s, bytes, crc);
        Ok(())
    }

    /// The sector with this index (see [`DiskImage`]). On a DMK image the
    /// index is worked out from the disk's usual layout, so a sector that
    /// isn't there is [`Error::SectorNotFound`].
    pub fn sector_at(&self, index: u32) -> Result<&[u8]> {
        if self.dmk.is_some() {
            let (cylinder, side, sector) = self.coordinates(index)?;
            return self.dmk_sector(cylinder, side, sector);
        }
        Ok(&self.data[self.slot(index)?])
    }

    /// Replace the sector with this index; `bytes` must be exactly
    /// [`DiskImage::sector_size`] long (for a DMK image, as long as the
    /// sector). The CRC is recalculated, as for [`DiskImage::write_sector`].
    pub fn write_sector_at(&mut self, index: u32, bytes: &[u8]) -> Result<()> {
        if self.dmk.is_some() {
            let (cylinder, side, sector) = self.coordinates(index)?;
            return self.write_dmk(cylinder, side, sector, bytes, Crc::Recalculate);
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
    fn dmk_single_density_sectors_are_read_by_copying() {
        use crate::dmk::tests::{Sec, file, standard, track};
        let sd = track(6400, false, &[Sec::new(1, 0, 1, 256, 0x66)]);
        let records = vec![track(6400, true, &standard(0, 0, 0)), sd];
        let bytes = file(2, true, 6400, &records);
        let image = DiskImage::from_bytes(&bytes).unwrap();
        // It can't be borrowed (the bytes are stored twice), but can be read.
        assert!(matches!(image.sector(1, 0, 1), Err(Error::Unsupported(_))));
        assert_eq!(&*image.read_sector(1, 0, 1).unwrap(), &[0x66; 256][..]);
        assert_eq!(&*image.read_sector(0, 0, 3).unwrap(), &[3; 256][..]);
        assert_eq!(image.to_bytes(), bytes);
    }

    #[test]
    fn sector_info_and_track_sectors_show_what_protection_does() {
        use crate::dmk::tests::{Sec, file, standard, track};
        let mut sectors = standard(0, 0, 0);
        sectors.truncate(10);
        sectors[1].mark = 0xF8; // sector 2: deleted
        sectors[2].bad_data_crc = true; // sector 3: data CRC wrong
        sectors[3].cylinder = 9; // sector 4: names another cylinder
        sectors.push(Sec::new(0, 0, 5, 256, 0x99)); // a second sector 5
        sectors.push(Sec::new(0, 0, 20, 1024, 0x77)); // a sector of 1,024
        let mut record = track(6400, true, &sectors);
        // Sector 6: its ID CRC wrong. Sector 7: its data mark wiped out.
        let id_at = |record: &[u8], k: usize| {
            usize::from(u16::from_le_bytes([record[2 * k], record[2 * k + 1]]) & 0x3FFF)
        };
        let at = id_at(&record, 5);
        record[at + 5] ^= 0xFF;
        let at = id_at(&record, 6);
        let mark = (at + 7..at + 60)
            .find(|&p| record[p..p + 4] == [0xA1, 0xA1, 0xA1, 0xFB])
            .unwrap();
        record[mark..mark + 4].fill(0x4E);
        let bytes = file(1, true, 6400, &[record]);
        let image = DiskImage::from_bytes(&bytes).unwrap();

        let all = image.track_sectors(0, 0).unwrap();
        assert_eq!(all.len(), 12);
        let ids: Vec<u8> = all.iter().map(|s| s.id).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 5, 20]);
        assert!(all[0].is_normal());
        assert!(all[1].deleted && !all[1].is_normal() && all[1].data_crc_ok);
        assert!(!all[2].data_crc_ok && all[2].has_data);
        assert_eq!(all[3].id_cylinder, 9);
        assert!(!all[5].id_crc_ok);
        assert!(!all[6].has_data && !all[6].data_crc_ok);
        assert_eq!((all[11].size, all[11].is_normal()), (1024, true));
        assert!(all.iter().all(|s| s.double_density));

        // A controller finds only some of them.
        assert!(image.sector_info(0, 0, 2).unwrap().deleted);
        assert!(!image.sector_info(0, 0, 3).unwrap().data_crc_ok);
        for gone in [4, 6, 7] {
            assert!(
                matches!(
                    image.sector_info(0, 0, gone),
                    Err(Error::SectorNotFound { .. })
                ),
                "sector {gone}"
            );
            assert!(image.read_sector(0, 0, gone).is_err());
        }
        // The first of two sectors with a number is the one found.
        assert!(image.read_sector(0, 0, 5).unwrap().iter().all(|&b| b == 5));
        assert_eq!(image.sector_info(0, 0, 20).unwrap().size, 1024);
        // Nothing else changed: it's still the same file.
        assert_eq!(image.to_bytes(), bytes);
        assert!(image.track_sectors(1, 0).is_err() && image.track_sectors(0, 1).is_err());
    }

    #[test]
    fn other_images_report_every_sector_as_ordinary() {
        let image = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        let info = image.sector_info(3, 0, 7).unwrap();
        assert!(info.is_normal() && info.size == 256);
        assert_eq!((info.id_cylinder, info.id), (3, 7));
        assert!(image.sector_info(3, 0, 19).is_err());
        let track = image.track_sectors(3, 0).unwrap();
        assert_eq!(
            track.iter().map(|s| s.id).collect::<Vec<_>>(),
            (1..=18).collect::<Vec<u8>>()
        );
        // A raw image cut short has only the sectors it has.
        let short = DiskImage::from_bytes(&vec![0; 20 * 256]).unwrap();
        assert_eq!(short.track_sectors(1, 0).unwrap().len(), 2);
        // A new DMK disk is all ordinary, in DSKINI's interleaved order.
        let dmk = DiskImage::new(Container::Dmk, 2, 1, 18, 256).unwrap();
        let ids: Vec<u8> = dmk
            .track_sectors(1, 0)
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids[..4], [1, 12, 5, 16]);
        assert!(
            dmk.track_sectors(1, 0)
                .unwrap()
                .iter()
                .all(|s| s.is_normal())
        );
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

    /// The positions of a file's bytes that a sector's data and CRC occupy.
    fn sector_bytes(
        bytes: &[u8],
        cylinder: u32,
        sector: u32,
        track_len: usize,
    ) -> std::ops::Range<usize> {
        let image = DiskImage::from_bytes(bytes).unwrap();
        let dmk = image.dmk.as_ref().unwrap();
        let s = dmk.find(cylinder, 0, sector).unwrap();
        let _ = track_len;
        16 + s.data..16 + s.data + (s.size + 2) * s.step
    }

    #[test]
    fn dmk_writes_change_only_the_sector_and_its_crc() {
        use crate::dmk::tests::{file, standard, track};
        let records: Vec<Vec<u8>> = (0..3)
            .map(|c| track(6400, true, &standard(c, 0, c * 16)))
            .collect();
        let before = file(3, true, 6400, &records);
        let mut image = DiskImage::from_bytes(&before).unwrap();
        image.write_sector(1, 0, 7, &[0xAB; 256]).unwrap();
        assert_eq!(&*image.read_sector(1, 0, 7).unwrap(), &[0xAB; 256][..]);
        let after = image.to_bytes();
        assert_eq!(after.len(), before.len());
        // Only that sector's data and CRC differ: gaps, marks, ID fields and
        // every other sector are as they were.
        let changed = sector_bytes(&before, 1, 7, 6400);
        let differ: Vec<usize> = (0..before.len())
            .filter(|&i| before[i] != after[i])
            .collect();
        assert!(!differ.is_empty() && differ.iter().all(|i| changed.contains(i)));
        // The CRC is right, so a controller (or this crate) finds it good.
        let again = DiskImage::from_bytes(&after).unwrap();
        let s = again.dmk.as_ref().unwrap().find(1, 0, 7).unwrap();
        assert!(s.data_crc_ok && s.id_crc_ok);
        // The same by index (cylinder 1 starts at index 18).
        image.write_sector_at(18 + 8, &[0xCD; 256]).unwrap();
        assert_eq!(&*image.read_sector(1, 0, 9).unwrap(), &[0xCD; 256][..]);
        assert!(
            DiskImage::from_bytes(&image.to_bytes())
                .unwrap()
                .dmk
                .unwrap()
                .records[1]
                .iter()
                .all(|s| s.data_crc_ok)
        );
    }

    #[test]
    fn dmk_crc_choices() {
        use crate::dmk::tests::{file, standard, track};
        let mut sectors = standard(0, 0, 0x20);
        sectors[3].bad_data_crc = true; // sector 4 has a wrong CRC
        let bytes = file(1, true, 6400, &[track(6400, true, &sectors)]);
        let crc_at = |image: &DiskImage, n: u32| {
            let img = image.to_bytes();
            let r = sector_bytes(&img, 0, n, 6400);
            u16::from_be_bytes([img[r.end - 2], img[r.end - 1]])
        };
        let good = |image: &DiskImage, n: u32| {
            DiskImage::from_bytes(&image.to_bytes())
                .unwrap()
                .dmk
                .unwrap()
                .find(0, 0, n)
                .unwrap()
                .data_crc_ok
        };
        let mut image = DiskImage::from_bytes(&bytes).unwrap();
        assert!(!good(&image, 4));
        let wrong = crc_at(&image, 4);

        // Keep: the data changes, the CRC stays (and stays wrong).
        image
            .write_sector_crc(0, 0, 4, &[1; 256], Crc::Keep)
            .unwrap();
        assert_eq!(crc_at(&image, 4), wrong);
        assert!(!good(&image, 4));
        assert_eq!(&*image.read_sector(0, 0, 4).unwrap(), &[1; 256][..]);
        // Keep on a sector with a right CRC makes it wrong.
        image
            .write_sector_crc(0, 0, 5, &[9; 256], Crc::Keep)
            .unwrap();
        assert!(!good(&image, 5));
        // Recalculate repairs both.
        image
            .write_sector_crc(0, 0, 4, &[1; 256], Crc::Recalculate)
            .unwrap();
        image.write_sector(0, 0, 5, &[9; 256]).unwrap();
        assert!(good(&image, 4) && good(&image, 5));
        // Set stores what it is given, right or wrong.
        image
            .write_sector_crc(0, 0, 6, &[2; 256], Crc::Set(0xBEEF))
            .unwrap();
        assert_eq!(crc_at(&image, 6), 0xBEEF);
        assert!(!good(&image, 6));
        let right = {
            let mut copy = image.clone();
            copy.write_sector(0, 0, 6, &[2; 256]).unwrap();
            crc_at(&copy, 6)
        };
        image
            .write_sector_crc(0, 0, 6, &[2; 256], Crc::Set(right))
            .unwrap();
        assert!(good(&image, 6));
        // Raw images have no CRCs: Set is refused, the others just write.
        let mut raw = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        assert!(matches!(
            raw.write_sector_crc(0, 0, 1, &[0; 256], Crc::Set(1)),
            Err(Error::NotRepresentable(_))
        ));
        raw.write_sector_crc(0, 0, 1, &[7; 256], Crc::Keep).unwrap();
        assert_eq!(raw.sector(0, 0, 1).unwrap()[0], 7);
    }

    #[test]
    fn dmk_writes_keep_the_data_mark_and_respect_sector_sizes() {
        use crate::dmk::tests::{Sec, file, standard, track};
        let mut sectors = standard(0, 0, 0);
        sectors[2].mark = 0xF8; // sector 3 is deleted
        let mut big: Vec<Sec> = (10..=12).map(|i| Sec::new(1, 0, i, 1024, i)).collect();
        big.truncate(3);
        let bytes = file(
            2,
            true,
            6400,
            &[track(6400, true, &sectors), track(6400, true, &big)],
        );
        let mut image = DiskImage::from_bytes(&bytes).unwrap();
        image.write_sector(0, 0, 3, &[5; 256]).unwrap();
        let dmk = DiskImage::from_bytes(&image.to_bytes())
            .unwrap()
            .dmk
            .unwrap();
        let s = dmk.find(0, 0, 3).unwrap();
        assert!(
            s.deleted && s.data_crc_ok,
            "still deleted, with a right CRC"
        );
        // A sector of 1,024 bytes takes exactly 1,024.
        assert!(matches!(
            image.write_sector(1, 0, 11, &[0; 256]),
            Err(Error::WrongSectorLength {
                expected: 1024,
                got: 256
            })
        ));
        image.write_sector(1, 0, 11, &[0x77; 1024]).unwrap();
        assert_eq!(&*image.read_sector(1, 0, 11).unwrap(), &[0x77; 1024][..]);
        assert!(matches!(
            image.write_sector(0, 0, 40, &[0; 256]),
            Err(Error::SectorNotFound { .. })
        ));
        assert!(matches!(
            image.write_sector_at(9999, &[0; 256]),
            Err(Error::SectorIndexOutOfRange { .. })
        ));
    }

    #[test]
    fn dmk_single_density_sectors_are_written_doubled() {
        use crate::dmk::tests::{Sec, file, standard, track};
        let sd = track(
            6400,
            false,
            &[Sec::new(1, 0, 1, 256, 0x66), Sec::new(1, 0, 2, 256, 0x11)],
        );
        let before = file(2, true, 6400, &[track(6400, true, &standard(0, 0, 0)), sd]);
        let mut image = DiskImage::from_bytes(&before).unwrap();
        let data: Vec<u8> = (0..=255).collect();
        image.write_sector(1, 0, 1, &data).unwrap();
        assert_eq!(&*image.read_sector(1, 0, 1).unwrap(), &data[..]);
        assert_eq!(&*image.read_sector(1, 0, 2).unwrap(), &[0x11; 256][..]);
        let after = image.to_bytes();
        // Stored twice, and with a right CRC (also stored twice).
        let dmk = image.dmk.as_ref().unwrap();
        let s = dmk.find(1, 0, 1).unwrap();
        assert_eq!(s.step, 2);
        for k in [0usize, 1, 100, 255] {
            assert_eq!(after[16 + s.data + 2 * k], data[k]);
            assert_eq!(after[16 + s.data + 2 * k + 1], data[k]);
        }
        let again = DiskImage::from_bytes(&after).unwrap();
        assert!(again.dmk.unwrap().find(1, 0, 1).unwrap().data_crc_ok);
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
