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
//! ## DMK (`.dmk`, and many `.dsk` files)
//! A DMK file keeps what a disk controller sees: the bytes of each track,
//! gaps and all, so it can hold copy-protected disks that sector images
//! can't. XRoar picks the reader from the file name's extension, so plenty of
//! DMK files are named `.dsk`; this crate looks at what is in the file.
//!
//! | Header offset | Meaning |
//! |---|---|
//! | 0 | `$FF` if write protected, else `$00` |
//! | 1 | tracks |
//! | 2–3 | length of each track record, little-endian (6,400 is usual; 6,378 and 6,528 turn up) |
//! | 4 | flags: bit 4 one side only; bit 6 or 7: a single-density byte is stored once, not twice |
//! | 5–11 | not used |
//! | 12–15 | zero (anything else is a specification for a real drive) |
//!
//! Then one record for each track and side, in the order cylinder 0 side 0,
//! cylinder 0 side 1, cylinder 1 side 0, … (just the sides there are). A
//! file can end early, with its last records missing. Each record starts
//! with a table of 64 little-endian pointers, one for each sector's ID mark:
//! 0 ends the table; bit 15 says the sector is double density (MFM);
//! the low 14 bits are the offset from the start of the record to the
//! `$FE` of the ID mark (so 128 or more). The rest of the record is the track
//! as recorded; a single-density track stores every byte twice.
//!
//! A sector is its **ID field** (`$FE`, cylinder, side, sector number, size
//! code, CRC; the size is `128 << code`) and, within 43 bytes of it in
//! double density or 30 in single, its **data field**: a data mark (`$A1 $A1
//! $A1` then `$F8` to `$FB` in double density, `$F8` to `$FB` alone in single;
//! `$F8` and `$F9` mean deleted), the data, and a CRC. The CRC is CRC-CCITT
//! (polynomial `$1021`) over the mark and data, or the ID mark and the four
//! ID bytes; it starts from `$FFFF`, or in double density from `$CDB4`,
//! which is what three `$A1` leave behind.
//!
//! **Finding a sector.** A controller looks for the first ID field in the
//! track with the right sector number, the right cylinder and a good CRC
//! (the drive's controller doesn't compare the side). A protected disk can
//! use that: a second sector of the same number, a sector whose ID names
//! another cylinder (never found), sectors of 1,024 bytes among the 256s,
//! or data with a wrong CRC (found, but Disk BASIC gets an I/O error). This
//! crate finds sectors the same way and keeps every byte of the file as it
//! read it. The disk's usual sector size, sectors a track and first sector
//! number are the commonest among its tracks, so a few protected tracks
//! don't change them. Sectors are returned at their own size, but the file
//! systems here only use 256-byte ones.
//!
//! **Writing a sector** puts the new data where the old was and works out
//! the CRC again, as a controller does, and changes nothing else: not the
//! data mark (a deleted sector stays deleted), the ID field, the gaps, or any
//! other sector. A single-density sector is written with each byte twice,
//! CRC included. [`crate::DiskImage::write_sector_crc`] can instead leave
//! the stored CRC alone or store one given (`Crc::Keep`, `Crc::Set`), to
//! keep or make a protected disk's wrong CRCs. Tested by running the real
//! Disk BASIC ROM in XRoar on disks this crate wrote to: it reads the files,
//! including on a copy-protected disk, and it cannot read a sector given a
//! wrong CRC on purpose. (XRoar can't write to some protected disks, such as
//! `MAKZANTH` and `wild1` in the sample set, even unmodified.)
//!
//! **What a track says about a sector.** [`crate::DiskImage::sector_info`]
//! gives the sector a read would return its size, density, deleted mark and
//! CRC state; [`crate::DiskImage::track_sectors`] lists everything a
//! track records in the order recorded, including what a controller
//! couldn't find: an ID field naming another cylinder or with a wrong CRC, a
//! number given twice, an ID field with no data after it. A pointer in the
//! track's table that doesn't point at an `$FE` ID mark is no sector and
//! isn't listed (the sample `gofdgame` has 1,821 of them, padding its
//! tables). Other kinds of image record none of this, and report every
//! sector as an ordinary one.
//!
//! **Making a disk.** [`crate::DiskImage::new`] with `Container::Dmk` (and
//! so [`crate::Volume::format`]) formats every track as Disk BASIC's DSKINI
//! does, which was found by having the real ROM format an empty DMK file
//! in XRoar, and is reproduced byte for byte: track records of 6,400 bytes,
//! each a pointer table and then `$4E` × 32; and for each sector `$00` × 8,
//! `$A1` × 3, the ID field (`$FE`, cylinder, side, sector, size code, CRC),
//! `$4E` × 22, `$00` × 12, `$A1` × 3, `$FB`, the data, its CRC and `$4E` × 24
//! (338 bytes for 256 of data); the rest of the track `$4E`. The 18
//! sectors are laid down interleaved by 11 (1, 12, 5, 16, 9, 2, 13, …),
//! the same on every track and side. The header is `00`, the tracks, `00 19`
//! and `10` for one side (else `00`). Other sector counts and sizes (128
//! to 1,024 bytes, as many as fit in the track: 18 of 256, 10 of 512) use
//! the same gaps in order, which no real machine was asked about. The data
//! of a new disk is zeros, or `$FF` once formatted by [`crate::Volume::format`],
//! as DSKINI leaves it.
//!
//! ## SDF (`.sdf`, the CocoSDC's format)
//! Made for the CocoSDC (the SD-card disk controller) to hold disks that
//! need a controller's view of the tracks, as DMK does, but in records of a
//! fixed size that a small microcontroller can read. It is a close cousin,
//! and this crate reads it into the same model of sectors as DMK. The layout
//! is from the CocoSDC site and was checked against the 22 SDF disks in the
//! sample set (all of which read and write back byte for byte).
//!
//! | Header offset | Meaning |
//! |---|---|
//! | 0–3 | `SDF1` |
//! | 4 | cylinders (80 at most) |
//! | 5 | sides (1 or 2) |
//! | 6 | `$FF` if write protected, else `$00` |
//! | 7 | `$01` if some sector's ID field lies inside another's data (a protection scheme), else `$00` |
//! | 8–511 | zero |
//!
//! The file is 512 bytes of header and then one record of **6,656 bytes** for
//! each track, cylinder by cylinder and side by side, so 512 + 6,656 × tracks
//! bytes (266,752 for 40 cylinders, one side; the samples are that and 233,472
//! and 240,128). A file may lack its last tracks. Each record is:
//!
//! * a **256-byte track header**: byte 0 the number of sectors the track
//!   lists (31 at most), bytes 8 onwards a table of 8-byte entries (248
//!   bytes, unused ones zero);
//! * **6,250 bytes of the track** as a controller sees it (a double-density
//!   track at 250 kbit/s and 300 rpm), gaps, sync bytes, address marks and
//!   CRCs included;
//! * 150 bytes of padding, `$EE` in every sample. (A few samples have a
//!   sector whose last bytes reach into it, so offsets are trusted up to the
//!   end of the record; a sector that runs off the end of the record is
//!   listed with no data.)
//!
//! **A table entry** (offsets are from the start of the record, so the first
//! byte of the track is at 256):
//!
//! | Entry bytes | Meaning |
//! |---|---|
//! | 0–1 | little-endian: the offset of the **first byte of the ID field after its `$FE` mark** (the cylinder), in the low 14 bits; bit 14 single density (each byte stored twice, as in DMK); bit 15 the ID field's CRC is bad |
//! | 2–3 | the offset of the **first byte of the data after its data mark**, low 14 bits (0 if the sector has no data field); bit 14 the data mark says deleted; bit 15 the data's CRC is bad |
//! | 4–7 | the cylinder, side, sector number and size code from the ID field |
//!
//! **The two bad-CRC flags are what a controller is made to report**, not a
//! summary of the bytes: the 22 samples have 42 sectors (on `SHAMUS`'s track
//! 17) flagged bad whose stored CRC bytes are right, which is how the disk
//! keeps its protection. This crate goes by the flags: reading a sector
//! flagged bad in its ID field finds no sector, and writing a sector keeps the
//! flag in step (`Recalculate` clears it; `Keep` leaves a bad sector bad,
//! whatever the data; `Set` flags the sector unless the CRC given is right).
//!
//! **Differences from DMK.** Offsets are explicit, so a sector's data can lie
//! anywhere on the track; a DMK reader finds data only within a short window
//! after the ID field. A DMK track has 128 bytes of table and any length;
//! SDF's is 256 and fixed. Everything else (gap bytes, marks, CRC-CCITT) is
//! the same, and a track laid out by DSKINI has the same bytes, 128 further
//! on: 220 of the samples' tracks have exactly the table this crate makes.
//!
//! **Making and converting.** [`crate::DiskImage::new`] with
//! `Container::Sdf` formats every track as DSKINI does (the DMK track, trimmed
//! to 6,250 bytes: its last 22 bytes are gap) with the same table the
//! samples have, and [`crate::DiskImage::convert`] changes a DMK image
//! into an SDF one and back, as the CocoSDC site's `dmk2sdf` does (this
//! crate's output was not compared with that tool's). Every sector keeps its
//! ID, data, deleted mark and CRC state; an image that can't be held (a
//! sector that doesn't fit in the record, or an SDF disk whose data lies
//! where a DMK reader would not find it, as on two protected samples, `SHAMUS` and
//! `scene`) is refused, not changed. Single-density tracks follow the DMK
//! rule of every byte twice; no sample has one.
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
//! ## More than 35 tracks, and double-sided disks
//! Disk BASIC 1.1 formats and uses 35 tracks (68 granules) whatever the drive.
//! Other DOSes go further, and this crate follows them; the facts below come
//! from ADOS (SpectroSystems), which patches Disk BASIC in RAM and was run in XRoar
//! on a CoCo with its own customiser's settings (`TRKS`, `GRNS` and the drive
//! assignments: see its `CUST.BAS`, on the ADOS disk), and from Toolshed.
//!
//! * **40 tracks** have 78 granules (2 for each track but the directory's).
//!   Tracks 17's FAT and directory are where they are for 35 tracks.
//! * **80 tracks**: ADOS formats all 80 but keeps **128 granules** (its customiser
//!   says "you cannot get more than 128 grans"), so only the first 65 tracks
//!   hold files, and whenever it writes the FAT sector it leaves the bytes after
//!   the 128th zero (a blank disk, as its `DSKINI` leaves it, is all `$FF`).
//!   Toolshed's `decb dskini -8` marks 156 granules free. Detection accepts both: a
//!   FAT of `$FF` for 128 granules and zeros after is a disk of 128 granules, the
//!   zero bytes never taken for free space. [`crate::Layout::RsDos80`] formats the
//!   whole disk (156 granules free). Writes follow the same granule search as
//!   on 35 tracks, which matched ADOS on random scenarios that filled the disk
//!   well past track 35.
//! * **Double-sided drives**: ADOS makes drive 2 the back of drive 0 and drive 3
//!   the back of drive 1, and the usual convention is the same: **each side is a
//!   disk of its own**, with its own FAT and directory on its own cylinder 17,
//!   and its own granules. On a double-sided image the sectors are stored a
//!   cylinder at a time, side 0 then side 1. [`crate::Volume::open`] is the front;
//!   [`crate::Volume::open_side`] opens either, and writing to one side
//!   leaves the other alone. (Some other DOSes use a double-sided disk as one
//!   volume with tracks numbered up to the second side; none was found, and
//!   nothing in the sample set is one.) Random scenarios on both sides of
//!   40-track double-sided disks matched ADOS's drives 1 and 3.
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
//! ## DragonDOS
//! The Dragon 32 and 64's disk system. Facts found by running the real
//! DragonDOS ROMs (1.0, 1.1c, 1.2a, 4.0 and 4.2, all of which gave the same
//! disk for the same commands) in XRoar, and by reading Toolshed's
//! `libdragondos`, which follows the 1.0 ROM.
//!
//! * **Geometry**: 256-byte sectors, 18 a track a side; logical sector
//!   numbers (LSNs) go cylinder by cylinder, side 0 then side 1, so the
//!   image's sector index is the LSN. A 40-track single-sided disk has 720.
//!   A double-sided disk counts 36 sectors a track.
//! * **The directory track** is track 20 (LSN 360 on a single-sided disk) and
//!   **track 16 holds a copy of it**: the real DSKINIT writes both, and every
//!   change the ROM makes to the allocation bitmap or directory is made to
//!   both (checked by comparing the two tracks after a `SAVE`). Reading uses
//!   the directory track and falls back to the copy for a sector that can't be
//!   read. Both tracks are marked in use in the bitmap.
//! * **Directory track sectors**: the first two are the **allocation bitmap**,
//!   the next sixteen the directory. A set bit in the bitmap is a free sector
//!   (the opposite of OS-9), bit *n* mod 8 of byte *n* / 8 for LSN *n*; the
//!   first sector covers LSNs 0 to 1439 in its first 180 bytes. Its last four
//!   bytes ($FC to $FF) are the number of tracks, the sectors a track (18, or
//!   36 double-sided), and the complement of each; that is how a DragonDOS
//!   disk is recognised.
//! * **Directory entries** are 25 bytes, ten to a sector, 160 in all:
//!   flags, then in a header entry the name (8 bytes) and extension (3),
//!   left-justified and **filled with zero bytes**, and four extents; in a
//!   continuation entry seven extents (and two unused bytes); and a last
//!   byte. An extent is a 16-bit big-endian LSN and a one-byte count of
//!   sectors. Flags: $80 deleted, $20 continued (the last byte is the slot of
//!   the next entry), $08 the end of the directory (this and every later
//!   entry is unused), $02 protected, $01 a continuation entry. A file's last
//!   entry holds the number of bytes in its last sector (0 means all 256).
//!   An unused entry is $89 (deleted, end, continuation) at the end of a
//!   directory the real DSKINIT makes; $88 does as well.
//! * **Names** are up to 8 of `A-Z`, `0-9` and `-`, then `.` or `/` and up to
//!   3 more; lower case is made upper case.
//! * **Files hold no type in the directory**; a BASIC or machine-code file
//!   starts with a nine-byte header in its data: `$55`, a type (1 BASIC, 2
//!   machine code), the load address, the length and the execution address
//!   (16 bits each, big-endian) and `$AA`. The machine treats it as part of the
//!   file, and so does this crate: it reads the header for display only.
//! * A file may begin in LSN 0, the boot sector: the SDCX disk keeps
//!   `SDCX.BAS` there.
//! * **Other geometries** are made with `DSKINIT drive,sides,tracks` (drive 1 is
//!   the first drive; `DSKINIT 1` is 40 tracks one side, `1,2` 40 tracks two
//!   sides, `1,2,80` 80 tracks two sides). A double-sided disk counts 36
//!   sectors a track, so its directory track is at LSN 720 and the copy at 576, and
//!   its geometry bytes are the tracks and 36; the bitmap's second sector (LSNs
//!   1,440 to 2,879, so an 80-track double-sided disk) has no geometry bytes.
//!   Formatted by this crate they are the same as the ROM's, byte for byte, for 40
//!   tracks two sides and 80 tracks two sides (DragonDOS 1.0) and 80 tracks one
//!   side (DragonDOS 4.2: 1.0 and 1.1c mark only the first 720 sectors of such a
//!   disk free). Replays of random changes on all three match the ROM's
//!   directory track and copy. DragonDOS 1.0 has a bug freeing sectors above
//!   LSN 1,440 (Toolshed's notes), so the second bitmap sector is checked
//!   against 4.2. (Both ROMs start a new extent at LSN 1,440 when a file's
//!   run carries on past the end of the first bitmap sector, rather than
//!   lengthening the old one.)
//! * **`DSKINIT`** fills every sector with $E5 (not $FF as DSKINI does on
//!   RS-DOS), then writes the directory track and its copy.
//! ## What DragonDOS does when it writes
//! Found by replaying random changes (`CREATE`, `SAVE`, `KILL`, `RENAME`,
//! `PROTECT`) on the real ROMs in XRoar and comparing the directory track
//! (and its copy) with this crate's, until they were identical: the writer
//! follows Toolshed's transcription of the DragonDOS 1.0 routines, with one
//! correction (below). DragonDOS 1.0, 1.1c, 4.0 and 4.2 write the same disks;
//! **1.2a does not** (a `KILL` of a file with a continuation entry deletes
//! only its first entry, and `PROTECT ON` has no effect), so it is not
//! followed.
//!
//! * **A new file** takes the first entry that is marked deleted (which an
//!   unused entry at the end of the directory is too); the entry is cleared
//!   and given the name. A file of no bytes is that entry and no extents.
//! * **Where its sectors go**: the allocator takes a *run* of free sectors,
//!   at most 255 and not past the end of a bitmap sector. With no sector in
//!   mind to continue from: going from the directory track towards track 0, the
//!   first track whose first sector is free, if the first sector of the next
//!   track out is free too (then it is that next one), else the lowest such
//!   track; failing that, going from the directory track to the end of the disk;
//!   failing that, the longest run of bytes in the bitmap. The first file on a
//!   blank disk is on track 18 (LSN 324); a second goes to LSN 252, and so on
//!   down the disk. When a file needs more sectors than a run gave it, the
//!   sector after its last extent is tried first, so it continues in place
//!   if that is free (a new extent when the old one has 255 sectors), and
//!   otherwise anywhere by the same rules. Sectors taken and not needed are given
//!   back.
//! * **Extents and entries**: each run is an extent (a header entry holds 4;
//!   a continuation 7, taken from the first deleted entry after slot 0, with
//!   the file's last entry marked continued and holding the next slot). The
//!   last byte of a file's last entry is its length modulo 256.
//! * **Writing a name that is there** (a `CREATE` or `SAVE` onto it): **the old
//!   file becomes `NAME.BAK`**, and the new file is made. Any `NAME.BAK` is
//!   deleted first, *even if `NAME.EXT` isn't there* (so `NAME.BAK` is also
//!   the name that is deleted when `NAME.BAK` itself is written again).
//!   [`Volume::set_overwrite`](crate::Volume::set_overwrite) turns this on; with it off
//!   this crate refuses a name that is there and, unlike the ROM, leaves a
//!   `NAME.BAK` alone when `NAME.EXT` isn't.
//! * **`KILL`** marks each entry of the file `$81` (deleted and
//!   continuation: the name stays, never found again) and frees its sectors;
//!   **`RENAME`** overwrites the 8 + 3 name bytes; **`PROTECT ON`** sets
//!   flag $02 and **`PROTECT OFF`** clears it. A protected file can't be
//!   killed, renamed or written over (`?PT ERROR`) and nothing changes.
//! * **A disk or directory too full**: the ROM makes the file's entry
//!   first, then runs out, and leaves the entry with the sectors it got; this
//!   crate checks first and changes nothing. The 161st file isn't made.
//! * Every change to the bitmap or the directory is made to the copy on
//!   track 16 too.
//! * **Past about 100 entries the ROM's own buffer handling goes wrong**
//!   (Toolshed's notes list such bugs): in a run that made 160 files the ROM
//!   left entries empty and others turned into end markers. Replays match the
//!   ROM up to 100 entries and a disk filled to the last sector; this crate
//!   does not copy the bugs.
//!
//! ## What OS-9's `format` makes
//! The real Tandy Level 1 `format` (`format /d1 R "name"`, answers piped
//! in) was run in XRoar on a 35-track single-sided disk, and this crate's
//! `Volume::format` made the same disk byte for byte, but for the two bytes
//! of `DD.DSK` (the disk's random identifier, which `FormatOptions::id` sets)
//! and two bytes (93 and 94) at the end of the option area, which hold
//! whatever was in the formatter's memory and are zeros here.
//!
//! * **Every sector is zero** but four: LSN 0, the bitmap (LSN 1), the root
//!   directory's descriptor (LSN 2) and the first sector of the root
//!   directory (LSN 3; the root's other six sectors are zero). The boot track
//!   (cylinder 34) is *not* set aside by `format`: on the sampled disks that
//!   comes from the tool that installs a boot (`os9gen`).
//! * **LSN 0**: `DD.TOT` the sectors, `DD.TKS` and `DD.SPT` the sectors a
//!   track (18), `DD.MAP` the bitmap's bytes (the sectors divided by 8, rounded
//!   up), `DD.BIT` 1 (a sector to a cluster), `DD.DIR` the root descriptor's
//!   sector (1 + the bitmap's sectors), `DD.ATT` `$FF`, `DD.FMT` 2 (double
//!   density) plus 1 for two sides plus 4 for more than 40 tracks, `DD.DAT`
//!   the date, `DD.NAM` the name (last character with the top bit set), and
//!   at offset 63 a copy of the device's options: drive 1, step rate 1,
//!   type `$20`, density 1, the cylinders, the sides, verify 1, the sectors a
//!   track twice, interleave 3 and segment allocation size 8.
//! * **The bitmap** has a bit set for every sector in use (LSN 0, the bitmap,
//!   the descriptor and the root directory's sectors), and every bit past the
//!   end of the disk, up to the end of the bitmap's last sector, set too.
//! * **The root directory** has a descriptor with attributes `$BF`
//!   (`d-ewrewr`), a link count of 2, a size of 64 bytes (`..` and `.`, both
//!   the root) and 7 sectors in one segment (8 on the hard disk image
//!   sampled). The date is that of the disk, and the creation date is zero.
//!
//! Layouts other than 35 tracks, one side were not made by the real `format`
//! (the Level 1 disk has no descriptor for them): they follow the same rules,
//! agree with the sampled disks (floppy and hard disk) of those sizes, and
//! read and take files through Toolshed.
//!
//! ## Telling it from other disks
//! Nothing marks an RS-DOS disk, so [`crate::Volume::open`] has to decide
//! from what is on track 17. OS-9 and DragonDOS are tested for first, then
//! RS-DOS, which a disk is taken to be when all of these hold:
//!
//! * the FAT table, taken first as one granule pair for each track of the
//!   image (after the directory track), then as 40 tracks, then as 35, has
//!   no more than one bad byte in 16 (a byte that is no granule number, no
//!   end of chain and not `$FF`). The first that passes is the disk's
//!   granule count;
//! * every entry in the directory, up to the end marker, has a printable
//!   name and `$00` or `$FF` for its ASCII flag. The file type isn't
//!   checked: programs use types beyond 0 to 3;
//! * at least one file's granule chain ends properly, and no more than a
//!   quarter of the files (but always allowed one) have chains that don't.
//!
//! These are looser than the Toolshed tools' checks, on purpose: real disks
//! are damaged or copy-protected, and a disk that is refused can't be
//! listed or checked at all. So a damaged disk opens, with its files marked
//! [`crate::DirEntry::damaged`] and the faults reported by
//! [`crate::Volume::validate`]. The price is that a disk that is mostly
//! something else could occasionally be taken for RS-DOS; none of the
//! sample disks was. A disk with only damaged files, too many bad FAT
//! bytes, or too many files with bad chains is not taken to be RS-DOS, and
//! is read as raw sectors ([`crate::Volume::open_raw`] opens any disk that
//! way).
//!
//! A disk with no files is RS-DOS if its FAT shows every granule free (or
//! the "skitzo" pattern of 34 zeros then free: [`crate::Volume::format`]
//! doesn't make it, but Toolshed does). One whose directory has only killed
//! entries is the same. A track 17 of nothing but `$FF`, which is what
//! DSKINI writes, counts as a new empty disk only if every byte of the whole
//! image is `$FF`, as a track 17 left unused on some other disk looks the
//! same.
//!
//! ## What Disk BASIC does when it writes
//! Found by running the real Disk BASIC 1.1 ROM in XRoar on many disks and
//! comparing the images byte for byte with this crate's.
//!
//! * **DSKINI** fills every byte of the disk with `$FF`: the FAT sector
//!   (all of it), the directory, everything. That is a new, empty disk.
//!   (Toolshed's `decb dskini` writes zeros in sector 1 and the end of
//!   the FAT, which the ROM doesn't.) The first time the FAT is written
//!   back, bytes from the 68th on become zeros.
//! * **Which granule a file gets.** Number the track pairs from 0, so that
//!   granules 2*p* and 2*p*+1 are pair *p* (the directory track is not
//!   counted: pair 16 is track 16, pair 17 is track 18). The search for a
//!   free granule goes through the pairs in the order *p*, *p*+1, *p*−1,
//!   *p*+2, *p*−2, … (lower granule first in a pair), out to both ends of the
//!   disk. A new file starts the search at pair 16, so the first files on
//!   an empty disk get granules 32, 33, 34, 35, then 30, 31, 36, 37 … Each
//!   further granule of a file starts the search again at the pair of the
//!   one before. (Toolshed's search starts at granule 34 and goes down
//!   first, and so differs.) Tested against the real ROM on 76 random
//!   free maps, including nearly full disks and the ends of the disk.
//! * **A file always ends in a partly filled sector.** It takes
//!   `size / 256 + 1` sectors; the last holds `size % 256` bytes of the file,
//!   which can be none. So a file of exactly 256 bytes has two sectors (FAT
//!   byte `$C2`, 0 bytes in the last), one of exactly 2,304 bytes has two
//!   granules, and an empty file has one granule with `$C1` and 0 bytes.
//!   The directory never holds 256 for the bytes in the last sector. (Other
//!   tools write 256; either reads back the same.)
//! * **The directory entry** goes in the first slot whose first byte is `$00`
//!   (killed) or `$FF` (unused). Its 16 spare bytes are zeros.
//! * **Replacing a file** (OPEN for output or SAVE to a name that exists)
//!   keeps the file's directory slot, frees its granules first, and
//!   allocates new ones with the search above, so the first granule can
//!   change. It does not kill the entry and make a new one.
//! * **KILL** sets the entry's first byte to `$00` and sets the file's
//!   granules to `$FF` in the FAT, nothing else.
//! * **Where this crate differs from the ROM, on purpose.** Deleting a
//!   file doesn't free a granule another file's chain uses (only a damaged
//!   disk has any), so no other file loses its data; the real KILL frees
//!   it. A 40-track disk is given 78 granules and the same search over
//!   them; the real Disk BASIC 1.1 only uses 68 whatever the drive, so
//!   that part follows Toolshed, not a real ROM. Disks of 80 tracks or two
//!   sides can be read but not changed.
//! * **What isn't reproduced:** the unused end of a file's last sector. The
//!   ROM fills it from its I/O buffer (the sector before it, or whatever RAM
//!   held), which isn't the same from one call to the next. This crate
//!   leaves what the sector held.
//!
//! ## Damage and irregularities
//! [`crate::Volume::validate`] reports damage: what can lose or hide data,
//! waste space, or stop the real system reading a file. A
//! [`crate::Volume::validate_strict`] reports everything unusual too, tagged
//! [`crate::Severity::Irregularity`]. A finding is an irregularity only where
//! the real system was tried on it. For RS-DOS the real Disk BASIC 1.1 was
//! run in XRoar on disks made to have each, and read the file (and wrote the
//! next one) as if nothing were odd:
//!
//! * the 16 spare bytes of a directory entry set (some DOSes use them);
//! * a file type of 5 or `$80`, not 0 to 3 (Disk BASIC doesn't check it);
//! * a last sector recorded as 256 bytes, as Toolshed writes it, not the
//!   partly filled one Disk BASIC writes;
//! * FAT bytes past the granules set (Disk BASIC never reads them, and
//!   writes them as zeros);
//! * anything after the directory's end marker, an entry starting `$FF`. This
//!   one was a surprise in kind: Disk BASIC *stops* at that marker, so an entry
//!   after it, even a perfectly good one, cannot be found. It is harmless to the
//!   rest of the disk, and a disk can keep its own data there (a FLEX disk
//!   that boots from Disk BASIC does); but a file there is hidden.
//!
//! A sector the controller can't read (a DMK sector with a wrong data CRC, or
//! one missing from its track) is **damage** if it is in a file, the directory
//! or the FAT, since the real system reports an I/O error reading it. If it is
//! in free space, in the unused end of a file's last granule, or in a granule
//! marked in use that no file uses, it is an irregularity: a bad block marked
//! out of use, or what copy protection leaves, which Disk BASIC never touches.
//! Space marked in use that no file uses is an irregularity too, whether it
//! is lost, reserved on purpose, or a bad block marked out of use: it only
//! reduces the space there is, and this crate never writes to it. (That was
//! a choice. Nothing on a disk shows whether a reservation was deliberate,
//! and lost space can be an orphaned file, but nothing more can be lost from
//! a file nothing leads to.)
//! The image file being shorter than the disk it describes (the DriveWire and
//! Becker tools store only the sectors in use, 46 of the 71 sample OS-9 disks)
//! is an irregularity too.
//!
//! ## What `validate` checks
//! Each file's granule chain is followed from its entry: it must stay on the
//! disk, not loop, never reach a granule the FAT calls free, end in a byte
//! from `$C1` to `$C9`, and the last sector must hold 256 bytes at most.
//! Then no granule may belong to two files, none may be marked in use that no
//! file uses, and no two files may share a name. A FAT longer than 68
//! granules is taken to end where its trailing zeros start, since Disk BASIC
//! writes back 68 granules and zeros whatever the disk. Real disks do have
//! these problems: copy-protected ones mark granules used on purpose, and a
//! FLEX disk made to boot from Disk BASIC fills the FAT with its own
//! data. Reporting them changes nothing.
//!
//! # OS-9 (RBF)
//!
//! The Random Block File manager's disks, as made by OS-9 Level 1, Level 2
//! and NitrOS-9 on the Color Computer, floppy or hard disk. Sectors are 256
//! bytes and are addressed by *logical sector number* (LSN), counted from 0.
//! On every disk this crate reads, track 0 holds as many sectors as the
//! others, so an LSN is the sector's index in the image
//! ([`crate::DiskImage::read_sector_at`]), whether the image is raw, JVC,
//! VDK or DMK, and for a double-sided disk whatever the order of its sides,
//! which is track by track, side 0 then side 1. (A disk whose track 0 has
//! a different number of sectors, as on some non-Color Computer systems,
//! isn't supported.) An image file can be shorter than the disk it
//! describes: the Becker and DriveWire images of large virtual disks hold
//! only as many sectors as are in use.
//!
//! ## LSN 0, the identification sector
//! | Offset | Name | Meaning |
//! |---|---|---|
//! | 0–2 | DD.TOT | sectors on the disk |
//! | 3 | DD.TKS | sectors a track, as OS-9's `format` wrote it |
//! | 4–5 | DD.MAP | bytes in the allocation bitmap |
//! | 6–7 | DD.BIT | sectors in a cluster, the unit of allocation (nearly always 1) |
//! | 8–10 | DD.DIR | the root directory's file descriptor sector (2 on a floppy, usually) |
//! | 11–12 | DD.OWN | the disk's owner |
//! | 13 | DD.ATT | the disk's attributes |
//! | 14–15 | DD.DSK | a disk ID |
//! | 16 | DD.FMT | bit 0 two sides, bit 1 double density, bit 2 96 tpi |
//! | 17–18 | DD.SPT | sectors a track |
//! | 21–23 | DD.BT | the first sector of the boot file (`OS9Boot`) |
//! | 24–25 | DD.BSZ | the boot file's size in bytes |
//! | 26–30 | DD.DAT | when the disk was made: year from 1900, month, day, hour, minute |
//! | 31–62 | DD.NAM | the disk's name, its last character with the top bit set |
//! | 63– | DD.OPT | the device's path options (sides, cylinders, `T0S` sectors on track 0, `SAS` segment allocation size, interleave) |
//!
//! ## The allocation bitmap
//! From LSN 1, `DD.MAP` bytes (a 134 MB hard disk's is 65,534 bytes, 256
//! sectors). One bit for each cluster, the most significant bit of byte 0
//! being cluster 0; a set bit is in use. Only the first `DD.TOT` ÷ `DD.BIT`
//! bits, or as many as the bitmap holds if fewer, are part of the map. This
//! crate's count of free space agrees with Toolshed's on every sample disk.
//!
//! ## A file descriptor sector
//! | Offset | Name | Meaning |
//! |---|---|---|
//! | 0 | FD.ATT | attributes: bit 7 directory, 6 non-sharable, 5 public execute, 4 public write, 3 public read, 2 execute, 1 write, 0 read (written `d s e w r e w r`, as `dir -e` shows) |
//! | 1–2 | FD.OWN | the owner's user number |
//! | 3–7 | FD.DAT | when last changed: year from 1900, month, day, hour, minute |
//! | 8 | FD.LNK | links to it |
//! | 9–12 | FD.SIZ | the file's size in bytes |
//! | 13–15 | FD.DCR | when it was made: year from 1900, month, day |
//! | 16– | FD.SEG | up to 48 segments of 5 bytes: first sector (3 bytes), sectors (2 bytes) |
//!
//! A file's bytes are its segments in order, up to `FD.SIZ`. The list ends
//! at the first segment starting at sector 0. A disk's dates mean nothing when
//! the month or day is 0; a system with no clock gives files the date
//! 2002/08/01 (as OS-9 Level 1 v2.01 does).
//!
//! ## Directories
//! A directory is a file of 32-byte entries: 29 bytes of name, its last
//! character with the top bit set, then the 3-byte sector of the file's
//! descriptor. A deleted or unused entry starts with a zero byte. The first
//! two entries are `..` and `.`; the root's `..` is the root. Paths are
//! names between `/`, and names are compared without regard to case.
//!
//! ## The boot track
//! Disk BASIC's `DOS` command boots OS-9 by loading its bootstrap from
//! cylinder 34, side 0: LSN 612 on a single-sided disk of 18 sectors a
//! track, 1,224 on a double-sided one (`34 × sides × DD.SPT`). OS-9's
//! `format` marks that track's sectors in use in the bitmap, on a bootable
//! disk with the signature `OS` at the start of its first sector, and on
//! nearly every other disk too (56 of the sample disks are bootable, a few
//! more only reserve it). `validate` calls them the boot track, not lost
//! space. The boot file, named by `DD.BT` and `DD.BSZ`, is an ordinary file
//! (`OS9Boot`) in the root directory.
//!
//! ## What `validate` checks on OS-9
//! That every file and directory can be followed: its descriptor can be
//! read, its segments are within the disk (and the image), its size is
//! within its segments. That a directory begins with `..` and `.` naming
//! its parent and itself. That no two names in a directory differ only in
//! case. That no sector is claimed by two files, or by a file and the disk's
//! own tables. That the allocation bitmap marks every sector a file uses. And
//! that a link count, where a disk keeps one, equals the number of directory
//! entries that name the file: a count of 0 means a tool that doesn't keep
//! them (the DriveWire and Becker tools don't: 714 files on 48 sample
//! disks), and the root's may be 1 or 2. What the strict check adds: sectors
//! marked in use that nothing uses, apart from the boot track. Real disks have
//! these: three of the 71 sample disks have runs of them (orphaned files,
//! left when something deleted their entries without freeing them).
//!
//! ## What OS-9 does when it writes
//! Found by running the real OS-9 Level 1 v2.01 (Tandy) in XRoar, with the
//! allocation bitmap of a blank disk set to many free maps (OS-9 trusts the
//! bitmap, as Disk BASIC trusts the FAT), and `copy`, `makdir`, `del`,
//! `rename` and `attr` doing the work. See `private/tools/os9oracle.py`.
//!
//! * **A new file's descriptor** goes in the lowest free sector (cluster).
//! * **A file's data** is asked for in one request for the whole file when
//!   its size is known (as `copy` does; a program that writes line by line
//!   extends the file 8 sectors at a time instead, and, where the next
//!   sectors are free, in place, so lays it out differently). With *N* sectors
//!   to place and *SAS* the segment allocation size (`SAS` in the disk's path
//!   options, 8 on every sample): take the **first run of free sectors of at
//!   least max(*N*, *SAS*)**, and use *N* of it, from its start (the rest
//!   stays free). If no run is that long, take the **largest run**, the
//!   first if several are, whole if it is shorter than *N*, and ask again for
//!   what is left. So a 4-sector file skips every free run of fewer than 8
//!   sectors, and a file longer than any run is spread over the largest runs.
//!   A file of no bytes has a descriptor and no segment.
//! * **A directory** made by `makdir` gets its descriptor in the lowest free
//!   sector and a segment of *SAS* sectors by the same rule, kept whole (a
//!   directory is not trimmed to the sectors it uses). It starts with `..`
//!   (its parent) and `.` (itself), 64 bytes. A full directory is given a
//!   further segment of *SAS* sectors (the 65th entry of a 8-sector one, the
//!   57th of the root's 7). The directory's size is its entries, 32 bytes
//!   each, and never shrinks.
//! * **A new directory entry** goes in the first slot whose name starts with
//!   a zero byte (a deleted file's), else at the end.
//! * **Deleting a file** zeroes the *first byte* of its directory entry's
//!   name (the rest of the name and the 3-byte descriptor sector stay; found
//!   by comparing whole disks with this crate's), sets the descriptor's size to 0 and
//!   the first segment's count to 0 (its sector number stays) and zeroes the
//!   rest of the segment list, then frees the descriptor's sector and every
//!   sector of the segments in the bitmap. Attributes, owner, dates and link
//!   count in the descriptor are left. The directory doesn't shrink.
//! * **Renaming** overwrites only as many bytes of the entry as the new name
//!   has, so the end of a longer old name stays behind, unseen, after the new
//!   name's last character (names end at the first character with its top
//!   bit set). **`attr`** changes only the attribute bits asked for.
//! * A descriptor with **no dates** (all zeros) is how a file made without a
//!   clock is left; this crate does not count it as an oddity.
//! * **Writing to a name that exists** is an error (OS-9 error 218): `copy`
//!   and a shell redirection both refuse. Replacing a file is deleting it and
//!   writing it again.
//! * A descriptor's **link count** is 1 for a file, and when a name is
//!   deleted OS-9 counts it down and frees the file only if it reaches 0. A
//!   count too high, or 0, leaves the space allocated when the name is
//!   deleted (tried: both removed the entry and freed nothing); one too low
//!   frees the file while another name still leads to it.
//! * Dates: OS-9 stamps the descriptor with the system's time; without a
//!   clock it is whatever the system holds.
//! * The shell **stops a script at the first command that fails**.
//!
//! These OS-9 oddities were tried on the real system, and `copy` and `del`
//! worked as if nothing were wrong: file descriptor dates that aren't dates,
//! a disk date that isn't one, `DD.TKS` differing from `DD.SPT`, a bitmap that
//! covers fewer sectors than the disk, unknown bits in `DD.FMT`. They are
//! irregularities. (A link count of 0 or too high is not harmless to the
//! space, as above, but costs no data: an irregularity too. 48 of the sample
//! disks have link counts of 0.)
//!
//! ## Telling it from other disks
//! A disk is taken to be OS-9 when LSN 0 describes one (a cluster of a power
//! of two sectors, a root directory within the disk) and the first sector of
//! the root directory begins with the entries for `..` and `.`. OS-9 is
//! tested for before RS-DOS and DragonDOS.
