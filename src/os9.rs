//! OS-9 (RBF, the Random Block File manager): the file system of OS-9 on
//! the Color Computer, Level 1 and 2 and NitrOS-9. The layout is described
//! in [`crate::formats`].
//!
//! Sectors are addressed by logical sector number (LSN), which on every
//! disk this reads is the sector's index in the image: the track 0 of an
//! OS-9 floppy holds as many sectors as the others.

use std::borrow::Cow;

use crate::error::{Error, Result};
use crate::image::DiskImage;
use crate::timestamp::Timestamp;

/// Bytes in a sector.
pub(crate) const SECTOR: usize = 256;
/// Segments a file descriptor holds.
pub(crate) const MAX_SEGMENTS: usize = 48;
/// Bytes in a directory entry: 29 of name, 3 of file descriptor sector.
pub(crate) const DIR_ENTRY: usize = 32;
pub(crate) const NAME_LEN: usize = 29;
/// The attribute bit of a directory.
pub(crate) const ATTR_DIRECTORY: u8 = 0x80;

pub(crate) fn u16_at(b: &[u8], at: usize) -> u32 {
    u32::from(u16::from_be_bytes([b[at], b[at + 1]]))
}

pub(crate) fn u24_at(b: &[u8], at: usize) -> u32 {
    (u32::from(b[at]) << 16) | (u32::from(b[at + 1]) << 8) | u32::from(b[at + 2])
}

/// A name as stored (the last character has its top bit set) as the bytes
/// it spells.
pub(crate) fn decode_name(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in raw {
        out.push(b & 0x7F);
        if b & 0x80 != 0 {
            break;
        }
    }
    out
}

/// The identification sector, LSN 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lsn0 {
    /// Sectors on the disk (DD.TOT).
    pub total: u32,
    /// Bytes in the allocation bitmap (DD.MAP).
    pub map_bytes: u32,
    /// Sectors in a cluster, the unit of allocation (DD.BIT).
    pub cluster: u32,
    /// The root directory's file descriptor (DD.DIR).
    pub dir: u32,
    pub owner: u16,
    pub attributes: u8,
    pub disk_id: u16,
    /// Sectors a track, as `format` recorded it (DD.TKS).
    pub tks: u32,
    /// Sides and density (DD.FMT).
    pub format: u8,
    /// Sectors a track (DD.SPT).
    pub spt: u32,
    /// The boot file's first sector and length in bytes (DD.BT, DD.BSZ).
    pub boot: u32,
    pub boot_size: u32,
    /// When the disk was made, as stored (DD.DAT).
    pub created: [u8; 5],
    /// The disk's name (DD.NAM).
    pub name: Vec<u8>,
    /// The segment allocation size, in sectors: the least a file is given
    /// at a time (`PD.SAS` in the path options, usually 8).
    pub sas: u32,
}

/// A run of sectors a file lies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Segment {
    pub lsn: u32,
    /// Sectors.
    pub count: u32,
}

/// A file descriptor sector: everything about a file but its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fd {
    /// The sector it is in.
    pub lsn: u32,
    pub attributes: u8,
    pub owner: u16,
    /// When last changed, as stored: year from 1900, month, day, hour, minute.
    pub modified: [u8; 5],
    pub links: u8,
    pub size: u32,
    /// When made, as stored: year from 1900, month, day.
    pub created: [u8; 3],
    pub segments: Vec<Segment>,
}

impl Fd {
    /// A file descriptor from the bytes of its sector.
    pub fn parse_sector(lsn: u32, b: &[u8]) -> Self {
        Self::parse(lsn, b)
    }

    fn parse(lsn: u32, b: &[u8]) -> Self {
        let mut segments = Vec::new();
        for i in 0..MAX_SEGMENTS {
            let at = 16 + 5 * i;
            let start = u24_at(b, at);
            // A segment starting at sector 0 ends the list.
            if start == 0 {
                break;
            }
            segments.push(Segment {
                lsn: start,
                count: u16_at(b, at + 3),
            });
        }
        Self {
            lsn,
            attributes: b[0],
            owner: u16_at(b, 1) as u16,
            modified: b[3..8].try_into().unwrap(),
            links: b[8],
            size: u32::from_be_bytes([b[9], b[10], b[11], b[12]]),
            created: b[13..16].try_into().unwrap(),
            segments,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.attributes & ATTR_DIRECTORY != 0
    }

    /// Sectors the segments hold.
    pub fn sectors(&self) -> u64 {
        self.segments.iter().map(|s| u64::from(s.count)).sum()
    }

    /// When it was last changed, if the date means anything.
    pub fn modified_time(&self) -> Option<Timestamp> {
        let m = &self.modified;
        Timestamp::new(1900 + u16::from(m[0]), m[1], m[2], m[3], m[4], 0).ok()
    }

    /// When it was made (to the day), if the date means anything.
    pub fn created_time(&self) -> Option<Timestamp> {
        let c = &self.created;
        Timestamp::new(1900 + u16::from(c[0]), c[1], c[2], 0, 0, 0).ok()
    }
}

/// A directory entry: a name and where the file's descriptor is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirItem {
    /// The name, as the characters it spells.
    pub name: Vec<u8>,
    /// The file descriptor's sector.
    pub fd: u32,
}

/// A read-only view of the OS-9 file system on a disk image.
pub(crate) struct Os9<'a> {
    image: &'a DiskImage,
    pub lsn0: Lsn0,
}

impl<'a> Os9<'a> {
    /// Read LSN 0. Fails if it isn't plausibly an OS-9 identification sector.
    pub fn open(image: &'a DiskImage) -> Result<Self> {
        let not = |why: &str| Error::UnknownFileSystem(format!("no OS-9 here: {why}"));
        if image.sector_size() != SECTOR {
            return Err(not("OS-9 sectors are 256 bytes"));
        }
        let b = image.read_sector_at(0).map_err(|_| not("no sector 0"))?;
        if b.len() != SECTOR {
            return Err(not("sector 0 isn't 256 bytes"));
        }
        let lsn0 = Lsn0 {
            total: u24_at(&b, 0),
            map_bytes: u16_at(&b, 4),
            cluster: u16_at(&b, 6),
            dir: u24_at(&b, 8),
            owner: u16_at(&b, 11) as u16,
            attributes: b[13],
            disk_id: u16_at(&b, 14) as u16,
            tks: u32::from(b[3]),
            format: b[16],
            spt: u16_at(&b, 17),
            boot: u24_at(&b, 21),
            boot_size: u16_at(&b, 24),
            created: b[26..31].try_into().unwrap(),
            name: decode_name(&b[31..63]),
            sas: u32::from(b[77]).max(1),
        };
        if lsn0.total < 3
            || lsn0.map_bytes == 0
            || !lsn0.cluster.is_power_of_two()
            || lsn0.cluster > 64
            || lsn0.dir == 0
            || lsn0.dir >= lsn0.total
        {
            return Err(not("LSN 0 holds nothing like a disk's description"));
        }
        Ok(Self { image, lsn0 })
    }

    /// The disk image.
    pub fn image(&self) -> &'a DiskImage {
        self.image
    }

    /// A sector, by its LSN.
    pub fn sector(&self, lsn: u32) -> Result<Cow<'a, [u8]>> {
        let bytes = self
            .image
            .read_sector_at(lsn)
            .map_err(|_| Error::Damaged(format!("sector {lsn} is not in the image")))?;
        if bytes.len() == SECTOR {
            Ok(bytes)
        } else {
            Err(Error::Damaged(format!("sector {lsn} isn't 256 bytes")))
        }
    }

    /// The file descriptor in a sector.
    pub fn fd(&self, lsn: u32) -> Result<Fd> {
        Ok(Fd::parse(lsn, &self.sector(lsn)?))
    }

    /// The root directory's file descriptor.
    pub fn root(&self) -> Result<Fd> {
        self.fd(self.lsn0.dir)
    }

    /// Whether the root directory looks as one does: its first entries are
    /// `..` and `.`.
    pub fn root_looks_right(&self) -> bool {
        let Ok(root) = self.root() else {
            return false;
        };
        let Some(first) = root.segments.first() else {
            return false;
        };
        let Ok(dir) = self.sector(first.lsn) else {
            return false;
        };
        dir[0] == 0x2E && dir[1] == 0xAE && dir[32] == 0xAE
    }

    /// A file's contents: its segments in order, up to its size.
    pub fn read(&self, fd: &Fd) -> Result<Vec<u8>> {
        let size = fd.size as usize;
        if (size as u64) > fd.sectors() * SECTOR as u64 {
            return Err(Error::Damaged(format!(
                "its size is {size} bytes, but its segments hold {}",
                fd.sectors() * SECTOR as u64
            )));
        }
        let mut out = Vec::with_capacity(size);
        'segments: for segment in &fd.segments {
            for n in 0..segment.count {
                if out.len() >= size {
                    break 'segments;
                }
                out.extend_from_slice(&self.sector(segment.lsn + n)?);
            }
        }
        out.truncate(size);
        Ok(out)
    }

    /// The entries of a directory, in order, those in use only (a deleted
    /// entry starts with a zero byte) and including `.` and `..`.
    pub fn entries(&self, dir: &Fd) -> Result<Vec<DirItem>> {
        let data = self.read(dir)?;
        Ok(data
            .as_chunks::<DIR_ENTRY>()
            .0
            .iter()
            .filter(|e| e[0] != 0)
            .map(|e| DirItem {
                name: decode_name(&e[..NAME_LEN]),
                fd: u24_at(e, NAME_LEN),
            })
            .collect())
    }

    /// Find a file or directory by path: names between `/`, compared
    /// without regard to case, from the root (a leading `/` is allowed).
    pub fn lookup(&self, path: &[u8]) -> Result<Fd> {
        self.lookup_named(path).map(|(_, fd)| fd)
    }

    /// Like [`Os9::lookup`], and the name the directory gives the last
    /// component (empty for the root), in the case it was made with.
    pub fn lookup_named(&self, path: &[u8]) -> Result<(Vec<u8>, Fd)> {
        let shown = || String::from_utf8_lossy(path).into_owned();
        let mut fd = self.root()?;
        let mut stored = Vec::new();
        for name in path.split(|&b| b == b'/').filter(|n| !n.is_empty()) {
            if !fd.is_dir() {
                return Err(Error::NotADirectory(shown()));
            }
            let item = self
                .entries(&fd)?
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| Error::NotFound(shown()))?;
            fd = self.fd(item.fd)?;
            stored = item.name;
        }
        Ok((stored, fd))
    }

    /// Clusters not in use, by the allocation bitmap (which starts at LSN 1,
    /// a set bit meaning in use, most significant bit first). Bits past the
    /// disk's clusters, or past the bitmap, aren't part of it.
    pub fn free_clusters(&self) -> Result<u32> {
        let map = self.bitmap()?;
        Ok((0..self.mapped_clusters())
            .filter(|&c| map[(c / 8) as usize] & (0x80 >> (c % 8)) == 0)
            .count() as u32)
    }

    /// The clusters the allocation bitmap covers.
    pub fn mapped_clusters(&self) -> u32 {
        let l = &self.lsn0;
        (l.total / l.cluster).min(l.map_bytes * 8)
    }

    /// Sectors the allocation bitmap takes, from LSN 1.
    pub fn bitmap_sectors(&self) -> u32 {
        self.lsn0.map_bytes.div_ceil(SECTOR as u32)
    }

    /// The allocation bitmap's bytes.
    pub fn bitmap(&self) -> Result<Vec<u8>> {
        let l = &self.lsn0;
        let mut map = Vec::with_capacity(l.map_bytes as usize);
        for n in 0..self.bitmap_sectors() {
            map.extend_from_slice(&self.sector(1 + n)?);
        }
        map.truncate(l.map_bytes as usize);
        Ok(map)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image::Container;

    /// What goes in a test disk.
    pub enum Node {
        /// A file's contents, its attributes, and how many segments to
        /// break it into.
        File(Vec<u8>, u8, usize),
        /// A directory.
        Dir(Vec<(&'static str, Node)>),
    }

    /// A name as stored: the last character with its top bit set.
    fn stored(name: &str) -> [u8; NAME_LEN] {
        let mut out = [0; NAME_LEN];
        let bytes = name.as_bytes();
        out[..bytes.len()].copy_from_slice(bytes);
        out[bytes.len() - 1] |= 0x80;
        out
    }

    struct Builder {
        sectors: Vec<[u8; 256]>,
        used: Vec<bool>,
    }

    impl Builder {
        /// The next free sector.
        fn take(&mut self) -> u32 {
            let n = self.used.iter().position(|u| !u).expect("a free sector");
            self.used[n] = true;
            n as u32
        }

        /// Put `data` in `count` segments; a segment's sectors are contiguous,
        /// and between segments another sector is taken, to make them apart.
        fn store(&mut self, data: &[u8], parts: usize) -> Vec<Segment> {
            let total = data.len().div_ceil(256).max(1);
            let parts = parts.clamp(1, total);
            let mut segments = Vec::new();
            let mut gaps = Vec::new();
            let mut done = 0;
            for p in 0..parts {
                let n = if p + 1 == parts {
                    total - done
                } else {
                    total / parts
                };
                let first = self.take();
                for k in 0..n {
                    if k > 0 {
                        let next = self.take();
                        assert_eq!(next, first + k as u32, "contiguous");
                    }
                    let from = (done + k) * 256;
                    let piece = &data[from.min(data.len())..(from + 256).min(data.len())];
                    self.sectors[(first + k as u32) as usize][..piece.len()].copy_from_slice(piece);
                }
                segments.push(Segment {
                    lsn: first,
                    count: n as u32,
                });
                done += n;
                if p + 1 < parts {
                    gaps.push(self.take()); // something else in between...
                }
            }
            // ...which isn't, in the end: the gap is free again.
            for gap in gaps {
                self.used[gap as usize] = false;
            }
            segments
        }

        fn write_fd(&mut self, at: u32, attributes: u8, size: usize, segments: &[Segment]) {
            let fd = &mut self.sectors[at as usize];
            fd.fill(0);
            fd[0] = attributes;
            fd[1..3].copy_from_slice(&[0, 7]); // owner 7
            fd[3..8].copy_from_slice(&[98, 3, 14, 16, 20]);
            fd[8] = 1;
            fd[9..13].copy_from_slice(&(size as u32).to_be_bytes());
            fd[13..16].copy_from_slice(&[98, 3, 14]);
            for (i, s) in segments.iter().enumerate() {
                fd[16 + 5 * i..19 + 5 * i].copy_from_slice(&s.lsn.to_be_bytes()[1..]);
                fd[19 + 5 * i..21 + 5 * i].copy_from_slice(&(s.count as u16).to_be_bytes());
            }
        }

        /// A directory whose descriptor is at `fd`, inside `parent`.
        fn dir(&mut self, fd: u32, parent: u32, children: Vec<(&'static str, Node)>) {
            let mut data = Vec::new();
            let mut entry = |name: &[u8; NAME_LEN], at: u32| {
                data.extend_from_slice(name);
                data.extend_from_slice(&at.to_be_bytes()[1..]);
            };
            entry(&stored(".."), parent);
            entry(&stored("."), fd);
            for (name, node) in children {
                let at = self.take();
                match node {
                    Node::File(contents, attributes, parts) => {
                        let segments = self.store(&contents, parts);
                        self.write_fd(at, attributes, contents.len(), &segments);
                    }
                    Node::Dir(inner) => self.dir(at, fd, inner),
                }
                entry(&stored(name), at);
            }
            let segments = self.store(&data, 1);
            self.write_fd(fd, ATTR_DIRECTORY | 0x3F, data.len(), &segments);
        }
    }

    /// A single-sided, 35-track disk (630 sectors) with this root directory.
    /// LSN 1 is the bitmap and LSN 2 the root's descriptor, as OS-9 lays
    /// them out.
    pub fn build(root: Vec<(&'static str, Node)>) -> DiskImage {
        let mut b = Builder {
            sectors: vec![[0; 256]; 630],
            used: vec![false; 630],
        };
        b.used[0] = true; // LSN 0
        b.used[1] = true; // the bitmap
        b.used[2] = true; // the root's descriptor
        b.dir(2, 2, root);
        // LSN 0
        let l = &mut b.sectors[0];
        l[0..3].copy_from_slice(&630u32.to_be_bytes()[1..]);
        l[3] = 18;
        l[4..6].copy_from_slice(&79u16.to_be_bytes());
        l[6..8].copy_from_slice(&1u16.to_be_bytes());
        l[8..11].copy_from_slice(&2u32.to_be_bytes()[1..]);
        l[14..16].copy_from_slice(&0x1234u16.to_be_bytes());
        l[16] = 2;
        l[17..19].copy_from_slice(&18u16.to_be_bytes());
        l[26..31].copy_from_slice(&[98, 3, 14, 16, 20]);
        l[77..79].copy_from_slice(&8u16.to_be_bytes());
        l[31..63].copy_from_slice(&{
            let mut n = [0; 32];
            n[..4].copy_from_slice(b"TEST");
            n[3] |= 0x80;
            n
        });
        // The boot track, cylinder 34, which OS-9's format marks in use.
        b.used[612..630].fill(true);
        // The bitmap
        for (n, used) in b.used.clone().into_iter().enumerate() {
            if used {
                b.sectors[1][n / 8] |= 0x80 >> (n % 8);
            }
        }
        let mut image = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        for (n, s) in b.sectors.iter().enumerate() {
            image.write_sector_at(n as u32, s).unwrap();
        }
        image
    }

    fn sample() -> DiskImage {
        build(vec![
            ("hello", Node::File(b"hello, world".to_vec(), 0x0B, 1)),
            (
                "Games",
                Node::Dir(vec![
                    (
                        "Big",
                        Node::File((0..1000u32).map(|i| (i % 251) as u8).collect(), 0x0B, 3),
                    ),
                    ("empty", Node::File(Vec::new(), 0x03, 1)),
                    (
                        "deep",
                        Node::Dir(vec![("x", Node::File(b"x".to_vec(), 0x03, 1))]),
                    ),
                ]),
            ),
        ])
    }

    #[test]
    fn reads_the_disk_description() {
        let image = sample();
        let os9 = Os9::open(&image).unwrap();
        assert_eq!(os9.lsn0.total, 630);
        assert_eq!((os9.lsn0.cluster, os9.lsn0.dir, os9.lsn0.spt), (1, 2, 18));
        assert_eq!(os9.lsn0.name, b"TEST");
        assert!(os9.root_looks_right());
        let root = os9.root().unwrap();
        assert!(root.is_dir() && root.size == 32 * 4);
        let names: Vec<Vec<u8>> = os9
            .entries(&root)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(
            names,
            [
                b"..".to_vec(),
                b".".to_vec(),
                b"hello".to_vec(),
                b"Games".to_vec()
            ]
        );
    }

    #[test]
    fn finds_files_by_path_without_regard_to_case() {
        let image = sample();
        let os9 = Os9::open(&image).unwrap();
        for path in [
            "hello",
            "HELLO",
            "/hello",
            "Games/Big",
            "games/BIG",
            "/games//big",
            "Games/deep/x",
            "Games/./deep/../Big",
        ] {
            assert!(os9.lookup(path.as_bytes()).is_ok(), "{path}");
        }
        assert_eq!(
            os9.read(&os9.lookup(b"hello").unwrap()).unwrap(),
            b"hello, world"
        );
        assert!(matches!(os9.lookup(b"nope"), Err(Error::NotFound(_))));
        assert!(matches!(
            os9.lookup(b"hello/x"),
            Err(Error::NotADirectory(_))
        ));
        assert!(os9.lookup(b"").unwrap().is_dir());
        assert_eq!(
            os9.lookup(b"hello")
                .unwrap()
                .created_time()
                .unwrap()
                .to_string(),
            "1998-03-14 00:00:00"
        );
        assert_eq!(
            os9.lookup(b"hello")
                .unwrap()
                .modified_time()
                .unwrap()
                .to_string(),
            "1998-03-14 16:20:00"
        );
    }

    #[test]
    fn reads_files_in_several_segments() {
        let image = sample();
        let os9 = Os9::open(&image).unwrap();
        let big = os9.lookup(b"games/big").unwrap();
        assert_eq!(big.segments.len(), 3, "{:?}", big.segments);
        assert_eq!(big.size, 1000);
        let want: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        assert!(os9.read(&big).unwrap() == want);
        assert!(
            os9.read(&os9.lookup(b"games/empty").unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn free_space_comes_from_the_bitmap() {
        let image = sample();
        let os9 = Os9::open(&image).unwrap();
        let free = os9.free_clusters().unwrap();
        // 630 sectors; the boot track's 18 and what the builder took are in use.
        assert!(free < 630 - 18 && free > 560, "{free}");
        let used = 630 - free;
        assert!(used > 18 + 3 + 1 + 2 + 1, "{used}");
    }

    #[test]
    fn rejects_what_is_not_os9() {
        let zeros = DiskImage::new(Container::Raw, 35, 1, 18, 256).unwrap();
        assert!(Os9::open(&zeros).is_err());
        // Damage in a file's records is reported, not followed off the disk.
        let mut image = sample();
        let mut fd = image.sector_at(2).unwrap().to_vec();
        fd[9..13].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF]); // a size no segment holds
        image.write_sector_at(2, &fd).unwrap();
        let os9 = Os9::open(&image).unwrap();
        assert!(matches!(
            os9.read(&os9.root().unwrap()),
            Err(Error::Damaged(_))
        ));
    }
}
