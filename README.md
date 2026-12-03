# coco-disk

A Rust library for TRS-80 Color Computer (and Dragon) disk images: raw
`.DSK`, JVC, VDK, DMK and CocoSDC SDF files, and the files on them under **RS-DOS**
(Disk BASIC), **OS-9** (RBF, floppy and hard disk images) and
**DragonDOS**. No dependencies.

It behaves like the real machines: new files get their sectors the way
Disk BASIC, OS-9 and DragonDOS choose them, and disks it writes have been
checked in XRoar against the real Disk BASIC ROM, the real OS-9 and the
real DragonDOS ROMs, and ADOS for 80-track and double-sided RS-DOS (sector
for sector against what they write, DMK tracks included for RS-DOS).

**Status:** version 0.2.0, on GitHub (not on crates.io yet). RS-DOS, OS-9
and DragonDOS are done. The API may still change before 1.0. Needs Rust
1.88 or later.

> **Warning:** use at your own risk. There is no warranty. You are
> responsible for your own files: keep backups. The authors are not
> responsible for lost or damaged files, disk images or data.

## Using it

Add it to your `Cargo.toml`:

```toml
[dependencies]
coco-disk = { git = "https://github.com/Calab/coco-disk", tag = "v0.2.0" }
```

(Once it is on crates.io: `coco-disk = "0.2"`.)

Then:

```rust
use coco_disk::{DiskImage, FileType, Volume, WriteOptions};

let bytes = std::fs::read("GAMES.DSK")?;
let mut vol = Volume::open(DiskImage::from_bytes(&bytes)?)?;

for entry in vol.list("")? {             // "" is the main directory
    println!("{:12} {:6} bytes", entry.name_text(), entry.size);
}
let program = vol.read("HELLO.BAS")?;
vol.write("COPY.BAS", &program, &WriteOptions::rsdos(FileType::Basic, false))?;

std::fs::write("GAMES.DSK", vol.image().to_bytes())?;
```

The library works on the image in memory and does no file I/O of its
own: your program reads the file, and saves `vol.image().to_bytes()`
the way it prefers. Every change either succeeds completely or leaves
the disk as it was.

To see it on a real disk:

```text
cargo run --example ls -- GAMES.DSK
```

lists the files, with sizes and types (and on OS-9 attributes, owners and
dates, and `/`-separated directories), and any problems found on the disk.

## What it does

`Volume` is the main type. For every file system it can:

- list directories, read files (all or a byte range), write, rename and
  delete files;
- on OS-9, make directories and set attributes, owners and dates; on
  DragonDOS, protect and unprotect files;
- check a name before using it, and say whether a file would fit;
- format blank disks: RS-DOS with 35, 40 or 80 tracks (and double-sided: each side
  is a disk of its own: `Volume::volumes` counts them, `Volume::open_volume` opens one); OS-9 with 35 or 40
  tracks single-sided, 40 or 80 tracks double-sided, or a hard disk image
  of up to 524,280 sectors; DragonDOS with 40 or 80 tracks, one side or two; in
  any container;
- validate a disk and say what every sector holds (`validate()` reports
  what would lose data; `validate_strict()` reports every irregularity,
  with copy-protected disks and the usual oddities of real disks graded
  apart);
- say what a disk's file system supports (`features()`).

`DiskImage` gives sector-by-sector access for anything else, and handles
the containers: raw, JVC (with its header), VDK, and DMK and the CocoSDC's
SDF, which are kept lossless (sector tables, CRCs, protected tracks) and
can be written with the CRC recalculated, kept or set. A DMK image can be
converted to SDF and back (`DiskImage::convert`). **FLEX** disks are recognised, and give
sector access only.

Not covered: FLEX, HFE and the GIMIX native formats, single-density SDF
tracks (no sample has one), double-sided RS-DOS disks that are one volume
across both sides (none found),
OS-9 clusters of more than one sector when making a disk, and NitrOS-9 or
OS-9 Level 2 allocation (disks from them are read and checked, but writes
follow what OS-9 Level 1 does).

## Running the examples and tests

Short examples, in `examples/`, each a complete program:

```sh
cargo run --example ls -- GAMES.DSK                    # list a disk and check it
cargo run --example extract -- GAMES.DSK HELLO.BAS h.bas  # read a file
cargo run --example add -- GAMES.DSK HELLO.BAS h.bas   # write a file
cargo run --example sectors -- GAMES.DSK 17 3          # look at a sector
cargo run --example new-disk -- NEW.DSK                # make a new disk
cargo run --example convert -- GAME.DMK GAME.SDF       # DMK <-> CocoSDC SDF
```

And:

```sh
cargo test                            # the tests
cargo doc --open                      # the documentation
```

## Documentation

Every public type and call is documented, most with examples:

```text
cargo doc --open
```

The `formats` page in those docs describes the containers and each file
system byte by byte, including what the real Disk BASIC and OS-9 do when
they write, and details found on real disks.

## Testing

`cargo test` runs the built-in tests. The tests in `tests/samples.rs`
also read real disk images from `samples/`. Those images are
copyrighted, so they aren't in the repository, and a missing folder is
skipped. The tests in `tests/xroar.rs`, `tests/os9_oracle.rs`,
`tests/dragondos_oracle.rs` and `tests/ados_oracle.rs` replay random changes on
the real Disk BASIC, OS-9, DragonDOS and ADOS running in XRoar and compare the disks; they need XRoar, its ROMs and some tools that aren't
in the repository, so they are ignored unless asked for.

## Support

This is maintained in spare time, on a best-effort basis, with no
promised response times. Bug reports are welcome as GitHub issues; the
most useful ones say what you did, what you expected, and include a
small disk image that shows the problem. See `CONTRIBUTING.md` and
`SECURITY.md`.

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT licence ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
licence, shall be dual licensed as above, without any additional terms or
conditions.
