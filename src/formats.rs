//! How the disk images and file systems are laid out, byte by byte.
//!
//! Facts here were checked against the NitrOS-9 Toolshed and XRoar source
//! and against real disk images.
//!
//! # Containers
//!
//! ## Raw `.dsk`
//! No header: the sectors, 256 bytes each, in order. A single-sided
//! 35-track RS-DOS disk is 35 × 18 × 256 = 161,280 bytes. The file doesn't
//! say how many sides it has; the file system does.
//!
//! ## JVC (`.dsk`, `.jvc`)
//! An optional header whose length is the file's length modulo 256, so a
//! file that is a whole number of 256-byte sectors has none. Each header
//! byte is optional, and a missing one has its default:
//!
//! | Offset | Meaning | Default |
//! |---|---|---|
//! | 0 | sectors a track | 18 |
//! | 1 | sides (1 or 2) | 1 |
//! | 2 | sector size code: size is `128 << code` | 1 (256 bytes) |
//! | 3 | number of the first sector on a track | 1 |
//! | 4 | sector attribute flag: if not 0, a status byte comes before every sector | 0 |
//!
//! This crate reads files without status bytes only. A header is valid when
//! the sectors a track is not 0, the sides are 1 or 2, the size code is 0
//! to 3, the first sector plus the sectors a track is at most 256, and at
//! least one cylinder of sectors follows.
//!
//! ## VDK (Dragon)
//! | Offset | Meaning |
//! |---|---|
//! | 0–1 | `dk` |
//! | 2–3 | header length, little-endian, at least 12 |
//! | 4 | VDK version |
//! | 5 | oldest version that can read the file |
//! | 6–7 | what made the file, and its version |
//! | 8 | tracks |
//! | 9 | sides |
//! | 10 | flags (bit 0: write protected) |
//! | 11 | name length (the name follows) |
//!
//! The sectors, always 256 bytes, start at the header length. The header
//! doesn't give the sectors a track: it is the sectors' length divided by
//! the tracks and sides (normally 18).

//!
//! # RS-DOS (Disk BASIC)
//!
//! A disk is 35 or 40 tracks (or more) of 18 sectors of 256 bytes, read
//! here on its first side only. Track 17 holds the file system:
//!
//! | Sector | Holds |
//! |---|---|
//! | 1 | not used |
//! | 2 | the FAT: one byte for each granule |
//! | 3 to 11 | the directory: 9 sectors of 8 entries, 72 files at most |
//! | 12 to 18 | not used (some tools keep a disk name in 17) |
//!
//! ## Granules
//! Space is given out in granules of 9 sectors (2,304 bytes). Each track
//! holds two: granule *g* starts at track *g* / 2 (plus 1 from granule 34
//! on, to skip track 17), at sector 1 if *g* is even or sector 10 if odd.
//! A 35-track disk has 68 granules, a 40-track disk 78.
//!
//! ## The FAT
//! Byte *g* describes granule *g*:
//! * `$FF`: free;
//! * `$00` to `$BF`: the next granule of the file;
//! * `$C1` to `$C9`: the file's last granule; the low bits are how many of
//!   its sectors the file uses (`$C0`, none, is an empty file's first
//!   granule).
//!
//! Bytes past the disk's granules are left as they were: Disk BASIC always
//! formats a 68-granule FAT, whatever the drive.
//!
//! ## Directory entries (32 bytes)
//! | Offset | Meaning |
//! |---|---|
//! | 0–7 | name, padded with spaces |
//! | 8–10 | extension, padded with spaces |
//! | 11 | file type: 0 BASIC, 1 data, 2 machine code, 3 text editor source (programs use others) |
//! | 12 | `$00` binary, `$FF` ASCII |
//! | 13 | first granule |
//! | 14–15 | bytes used in the file's last sector, big-endian (256 when full) |
//! | 16–31 | not used |
//!
//! A first byte of `$00` is a killed (or never used) entry, and `$FF`
//! ends the directory. KILL sets the first byte to 0 and frees the file's
//! granules in the FAT; the data stays where it was. Lower case is allowed
//! in names, and a name is compared byte for byte.
//!
//! A file's length is the full granules (2,304 bytes each) before its last
//! one, plus 256 for each sector of the last granule but the last, plus the
//! bytes used in the last sector. Two files can have the same name; Disk
//! BASIC finds the first.
//!
//! ## Telling it from other disks
//! Nothing marks an RS-DOS disk. This crate takes a disk to be RS-DOS when
//! the FAT's bytes are all valid for 35, 40 or the image's tracks, and
//! the directory's entries have printable names and a valid ASCII flag, with
//! most files' granule chains ending properly (a few wrong ones are
//! reported as damaged, not refused). A disk with no files is taken to be
//! RS-DOS if its FAT has every granule free. OS-9 and DragonDOS are
//! tested for first.
