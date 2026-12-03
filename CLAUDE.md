# coco-disk: notes for Claude

A standalone Rust library for TRS-80 Color Computer (and Dragon) disk
images and their file systems: RS-DOS (Disk BASIC), OS-9 RBF and
DragonDOS. Built the same way as cbm-disk (`~/Coding/cbm-disk`) and
atari-disk (`~/Coding/atari-disk`): same design, new code. Started
2026-12-02. Licence MIT OR Apache-2.0. Repo: github.com/Calab/coco-disk
(0.1.0 released on GitHub 2026-12-02, tag v0.1.0; not on crates.io until
cbm-disk and atari-disk have been updated from what was learned here, and
published). Research, plan and open
questions are in `private/PLAN.md`; disk-format facts go in `src/formats.rs`.

## Working with Steve
- Steve Norton is the author, new to Rust: explain cargo steps plainly.
  Uses VS Code on Ubuntu.
- Commit only when asked; end messages with the Co-Authored-By line. Only
  push after confirming. `gh` is installed.
- `private/` (git-ignored) holds what we keep but don't publish: notes,
  plans, tools. `private/tmp/` is scratch. No `tmp/` in the project root.
- Discuss and agree a plan before starting work on anything new.
- CI must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D
  warnings` and `cargo test`. No dependencies.
- `#![warn(missing_docs)]`; key calls have runnable examples; disk-format
  facts go in `src/formats.rs`.

## Design (agreed with Steve, 2026-12-02)
- Copy cbm-disk's / atari-disk's approach (`Volume`, `DiskImage`,
  `DirEntry`, `Features`, `validate`, `sector_map`); no file I/O; every
  change all or nothing. Note shortcomings in `private/PLAN.md` and fix the
  sibling crates too.
- Mimic the real machines: XRoar (Disk BASIC, DragonDOS) and the
  NitrOS-9 / OS-9 tools are the references.
- Scope (done): containers raw/JVC, VDK, DMK, SDF (CocoSDC); file systems
  RS-DOS (35/40/80 tracks, each side of a double-sided image a disk of its
  own: `Volume::open_side`), OS-9 RBF (floppies and hard-disk images, read,
  write, format) and DragonDOS (40/80 tracks, one or two sides). FLEX is
  recognised only; HFE and GIMIX-native are not planned.
- Every write and format is checked against the real thing run in XRoar
  where one exists (`tests/xroar.rs` Disk BASIC, `tests/os9_oracle.rs` OS-9
  Level 1, `tests/dragondos_oracle.rs` the DragonDOS ROMs,
  `tests/ados_oracle.rs` ADOS for 80-track and double-sided RS-DOS); those
  tests are `#[ignore]` and need `private/tools/*` and ROMs under
  `private/tmp/` (not published). Reference ROM versions and quirks are in
  `src/formats.rs` and `private/PLAN.md`.

## To do (next release)
- **One call for the number of sides.** Edit CoCo has to do three things
  to open a raw two-sided RS-DOS image: ask `Volume::volumes(&image)`,
  call `image.set_sides(2)` itself when it says 2 (a raw image doesn't
  record its sides, and `open_side(image, 0)` still reads side 0 as
  single-sided), then `Volume::open_side`. Make that one call, e.g. an
  image that knows its sides after `DiskImage::from_bytes` (guessing as
  `volumes` does), or `Volume::open_volume(image, n)` that does the
  `set_sides` itself for side 0 as well as 1. Blank raw disks are
  ambiguous (80 tracks of one side or 40 of two): see the size rule in
  `Volume::volumes`. Then drop the workaround in
  `apps/edit-coco/src/disk.rs` (`open_side`) and tell cbm-disk and
  atari-disk about the idea.

## Samples
- NAS: `/mnt/NAS_Storage/Retro Computing & Emulation/TRS-80 Coco; Dragon/`
  (about 3,000 `.dsk`, ~100 `.os9`, 12 `.vdk`, 3 `.dmk`). Copy a selection
  into `samples/` (git-ignored, copyrighted).
- Tools on the NAS (`! Utilities`): rsdos tool, CoCoDskUtilPack, TRSTOOLS.
  Emulators: `/usr/bin/xroar` installed; VCC and XRoar copies on the NAS.
