# coco-disk: notes for Claude

A standalone Rust library for TRS-80 Color Computer (and Dragon) disk
images and their file systems: RS-DOS (Disk BASIC), OS-9 RBF and
DragonDOS. Built the same way as cbm-disk (`~/Coding/cbm-disk`) and
atari-disk (`~/Coding/atari-disk`): same design, new code. Started
2026-12-02. Licence MIT OR Apache-2.0. Repo (to create):
github.com/Calab/coco-disk. Research, plan and open questions are in
`private/PLAN.md`; once code exists, disk-format facts go in
`src/formats.rs`.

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
- Scope: containers raw/JVC, VDK, DMK; file systems RS-DOS, OS-9 RBF
  (including hard-drive images), DragonDOS (included if it doesn't hold
  things up). FLEX not planned.
- OS-9 write support is a goal before the first publish, but not needed
  at the start: phase 1 is containers + RS-DOS read/write.

## Samples
- NAS: `/mnt/NAS_Storage/Retro Computing & Emulation/TRS-80 Coco; Dragon/`
  (about 3,000 `.dsk`, ~100 `.os9`, 12 `.vdk`, 3 `.dmk`). Copy a selection
  into `samples/` (git-ignored, copyrighted).
- Tools on the NAS (`! Utilities`): rsdos tool, CoCoDskUtilPack, TRSTOOLS.
  Emulators: `/usr/bin/xroar` installed; VCC and XRoar copies on the NAS.
