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
