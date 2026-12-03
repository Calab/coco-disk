# Contributing

coco-disk is maintained by one person in spare time, on a best-effort
basis. There are no promised response times.

## Bug reports

Please open a GitHub issue. The most useful reports include:

- what you did, and what you expected to happen;
- the coco-disk version and Rust version;
- a small disk image that shows the problem (only if you're free to
  share it; don't attach copyrighted software).

## Feature requests

Please open an issue. The scope is deliberate: TRS-80 Color Computer and
Dragon disk images (raw, JVC, VDK, DMK and CocoSDC SDF files), with RS-DOS,
OS-9 (RBF) and DragonDOS file systems, behaving like the real machines.
FLEX, HFE and the GIMIX native formats are not planned. A request outside
that scope may be declined.

## Pull requests

Please don't open a pull request: they are limited to collaborators on
this repository. Open an issue instead, describing the problem or the
change you'd like, and include any code or a patch in the issue if it
helps. If a change is accepted, the maintainer will make it.

Any change made here must pass `cargo fmt --check`, `cargo clippy
--all-targets -- -D warnings` and `cargo test`, and keep the crate free
of dependencies. Code you share in an issue is taken to be licensed
under MIT OR Apache-2.0, as the rest of the crate is.
