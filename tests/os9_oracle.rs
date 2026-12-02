//! Check the OS-9 writer against real OS-9 Level 1 v2.01, run in XRoar. Each
//! scenario is a list of changes (copy a file in, delete, makdir, rename,
//! attr) made to a freshly formatted disk twice: once by this crate, once by
//! the OS-9 shell reading the same commands from its `startup` file. The disk
//! structures must then match: the bitmap, every file descriptor (but for the
//! dates, which the real thing takes from a clock that isn't there), every
//! directory and every file's contents. (The unused end of a file's last
//! sector isn't compared.)
//!
//! Needs XRoar, the Disk BASIC and OS-9 ROMs, and the (unpublished) tools and
//! disks in `private/tmp/os9x` (`base.dsk`, a boot disk; `blank.dsk`, a disk
//! made by OS-9's `format`) and Toolshed's `os9` in
//! `private/tmp/toolshed`. Skipped when anything is missing, and ignored
//! unless asked for:
//!
//! ```text
//! cargo test --test os9_oracle -- --ignored --nocapture
//! ```

use coco_disk::{Attributes, DiskImage, Volume, WriteOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Sizes of the source files on the boot disk, `/d0/S<size>`.
const SIZES: [usize; 10] = [1, 100, 256, 257, 512, 1000, 2000, 5000, 12000, 30000];

#[derive(Debug, Clone)]
enum Op {
    /// Copy source `/d0/S<size>` to this path.
    Copy(String, usize),
    Del(String),
    Makdir(String),
    /// Rename the file at the path to a new name in the same directory.
    Rename(String, String),
    /// Turn on these attribute bits (`attr` leaves the others as they are).
    Attr(String, u8),
}

/// What a source file holds.
fn source(size: usize) -> Vec<u8> {
    (0..size).map(|i| ((i * 7 + size) % 251) as u8).collect()
}

/// The `attr` words that turn on these bits.
fn attr_words(bits: u8) -> String {
    [
        (0x01, "r"),
        (0x02, "w"),
        (0x04, "e"),
        (0x08, "pr"),
        (0x10, "pw"),
        (0x20, "pe"),
    ]
    .iter()
    .filter(|(b, _)| bits & b != 0)
    .map(|(_, w)| *w)
    .collect::<Vec<_>>()
    .join(" ")
}

/// The shell line that does an op on the real thing.
fn shell(op: &Op) -> String {
    match op {
        Op::Copy(path, size) => format!("copy /d0/S{size} /d1/{path}"),
        Op::Del(path) => format!("del /d1/{path}"),
        Op::Makdir(path) => format!("makdir /d1/{path}"),
        Op::Rename(path, new) => format!("rename /d1/{path} {new}"),
        Op::Attr(path, bits) => format!("attr /d1/{path} {}", attr_words(*bits)),
    }
}

/// The same op done by this crate. `Err` if it can't be done (a full disk,
/// say), in which case it isn't part of the scenario.
fn apply(vol: &mut Volume, op: &Op, copy_attributes: u8) -> coco_disk::Result<()> {
    match op {
        Op::Copy(path, size) => vol.write(
            path,
            &source(*size),
            &WriteOptions::new().attributes(Attributes::from_byte(copy_attributes)),
        ),
        Op::Del(path) => vol.delete(path),
        Op::Makdir(path) => vol.make_dir(
            path,
            &WriteOptions::new().attributes(Attributes::from_byte(0x3F)),
        ),
        Op::Rename(path, new) => vol.rename(path, new),
        Op::Attr(path, bits) => {
            let old = vol
                .entry(path)?
                .attributes
                .expect("OS-9 attributes")
                .to_byte();
            vol.set_attributes(path, Attributes::from_byte(old | bits))
        }
    }
}

/// Run these shell lines on real OS-9 (from `startup`, with `/d0` the boot disk
/// holding the sources and `/d1` a blank formatted disk) and give back `/d1`.
fn real(t: &Tools, tag: &str, lines: &[String]) -> DiskImage {
    std::fs::create_dir_all(&t.work).unwrap();
    let (d0, d1) = (
        t.work.join(format!("{tag}_0.dsk")),
        t.work.join(format!("{tag}_1.dsk")),
    );
    std::fs::write(&d0, &t.base).unwrap();
    std::fs::write(&d1, &t.blank).unwrap();
    let toolshed = |args: &[&str]| {
        let s = Command::new(&t.os9).args(args).output().unwrap();
        assert!(
            s.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&s.stderr)
        );
    };
    for n in SIZES {
        let src = t.work.join(format!("S{n}"));
        std::fs::write(&src, source(n)).unwrap();
        toolshed(&[
            "copy",
            src.to_str().unwrap(),
            &format!("{},S{n}", d0.display()),
        ]);
    }
    let startup = t.work.join(format!("{tag}.startup"));
    std::fs::write(
        &startup,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
    toolshed(&[
        "copy",
        "-l",
        "-r",
        startup.to_str().unwrap(),
        &format!("{},startup", d0.display()),
    ]);
    let status = Command::new(&t.script)
        .arg(&d0)
        .arg(&d1)
        .arg((900 + 20 * lines.len()).to_string())
        .env("OS9X_WALL", (120 + 10 * lines.len()).to_string())
        .status()
        .unwrap();
    assert!(status.success());
    DiskImage::from_bytes(&std::fs::read(&d1).unwrap()).unwrap()
}

/// This crate's disk after these ops, which must all work.
fn ours(t: &Tools, ops: &[Op]) -> Volume {
    let mut vol = Volume::open(DiskImage::from_bytes(&t.blank).unwrap()).unwrap();
    for op in ops {
        apply(&mut vol, op, 0x0B).unwrap_or_else(|e| panic!("{op:?}: {e}"));
    }
    vol
}

/// Compare this crate's disk with the real one after the same ops; panic with
/// the first differences if they aren't the same.
fn assert_same(t: &Tools, tag: &str, ops: &[Op]) {
    let vol = ours(t, ops);
    let lines: Vec<String> = ops.iter().map(shell).collect();
    let theirs = real(t, tag, &lines);
    let (a, b) = (describe(vol.image()), describe(&theirs));
    for (x, y) in a.iter().zip(&b).filter(|(x, y)| x != y) {
        let at = x
            .bytes()
            .zip(y.bytes())
            .position(|(p, q)| p != q)
            .unwrap_or(0);
        let from = at.saturating_sub(60);
        let show = |z: &str| z[from..(at + 60).min(z.len())].to_string();
        println!(
            "{tag}: {} differs at {at}\n  ours:   {}\n  theirs: {}",
            &x[..x.len().min(30)],
            show(x),
            show(y)
        );
    }
    assert_eq!(a.len(), b.len(), "{tag}: number of files and directories");
    assert!(a == b, "{tag}: differs from the real OS-9");
    assert_eq!(vol.validate_strict().unwrap(), [], "{tag}: our disk");
    assert_eq!(
        Volume::open(theirs).unwrap().validate_strict().unwrap(),
        [],
        "{tag}: real disk"
    );
    println!("{tag}: identical ({} ops)", ops.len());
}

/// Whether the real OS-9 failed at the op it was given last: a `makdir MARK`
/// after it (which the shell never reaches once a command fails) is missing.
fn real_stops_at(t: &Tools, tag: &str, ops: &[Op], failing: &Op) -> bool {
    let mut lines: Vec<String> = ops.iter().map(shell).collect();
    lines.push(shell(failing));
    lines.push("makdir /d1/MARK".into());
    let theirs = real(t, tag, &lines);
    !Volume::open(theirs).unwrap().exists("MARK")
}

#[test]
#[ignore = "needs XRoar and the OS-9 oracle disks"]
fn directories_grow_as_real_os9_grows_them() {
    let Some(t) = tools() else { return };
    // The root holds 7 sectors of 8 entries, 2 of them `..` and `.`: the 55th
    // name makes it grow. A new directory grows from 8 sectors at the 65th.
    let mut ops: Vec<Op> = (0..60).map(|n| Op::Copy(format!("f{n}"), 1)).collect();
    ops.push(Op::Makdir("D".into()));
    ops.extend((0..70).map(|n| Op::Copy(format!("D/g{n}"), 1)));
    ops.extend((0..30).step_by(3).map(|n| Op::Del(format!("f{n}"))));
    ops.extend((0..5).map(|n| Op::Copy(format!("h{n}"), 100)));
    assert_same(&t, "growth", &ops);
}

#[test]
#[ignore = "needs XRoar and the OS-9 oracle disks"]
fn full_disk_is_full_when_real_os9_says() {
    let Some(t) = tools() else { return };
    // Fill the disk as far as it goes, with the biggest files that fit, then
    // smaller ones, down to a file of one byte.
    let mut vol = Volume::open(DiskImage::from_bytes(&t.blank).unwrap()).unwrap();
    let mut ops = Vec::new();
    for size in [12000, 5000, 2000, 1000, 512, 257, 256, 100, 1] {
        while vol.fits("x", size).unwrap() {
            let op = Op::Copy(format!("F{}", ops.len()), size);
            apply(&mut vol, &op, 0x0B).unwrap();
            ops.push(op);
        }
    }
    assert_eq!(vol.free_sectors().unwrap(), 0, "filled to the last sector");
    assert_same(&t, "full", &ops);
    // One more file is too many, for the real OS-9 as for this crate.
    let more = Op::Copy("ONE_MORE".into(), 1);
    assert!(!vol.fits("ONE_MORE", 1).unwrap());
    assert!(real_stops_at(&t, "fullmore", &ops, &more));
    // And one that doesn't fit although there's room for part of it.
    let vol = ours(&t, &ops[..ops.len() - 3]);
    let free = vol.free_sectors().unwrap();
    let too_big = Op::Copy("BIG".into(), 12000);
    assert!(free < 48 && !vol.fits("BIG", 12000).unwrap(), "{free}");
    assert!(real_stops_at(
        &t,
        "fullbig",
        &ops[..ops.len() - 3],
        &too_big
    ));
}

#[test]
#[ignore = "needs XRoar and the OS-9 oracle disks"]
fn too_fragmented_is_too_fragmented_for_real_os9() {
    let Some(t) = tools() else { return };
    // Big files fill most of the disk, then one-byte files (a descriptor and a
    // sector each) the rest; every other one of those is deleted. That leaves
    // holes of 2 sectors all over, and none of 8: a file of 118 sectors
    // would need more than 48 segments of them.
    let mut vol = Volume::open(DiskImage::from_bytes(&t.blank).unwrap()).unwrap();
    let mut ops = Vec::new();
    while vol.free_sectors().unwrap() > 300 {
        let op = Op::Copy(format!("B{}", ops.len()), 12000);
        apply(&mut vol, &op, 0x0B).unwrap();
        ops.push(op);
    }
    let mut small = Vec::new();
    while vol.fits("x", 1).unwrap() {
        let op = Op::Copy(format!("s{}", small.len()), 1);
        apply(&mut vol, &op, 0x0B).unwrap();
        small.push(op.clone());
        ops.push(op);
    }
    for n in (0..small.len()).step_by(2) {
        let op = Op::Del(format!("s{n}"));
        apply(&mut vol, &op, 0x0B).unwrap();
        ops.push(op);
    }
    println!(
        "{} ops, {} sectors free",
        ops.len(),
        vol.free_sectors().unwrap()
    );
    assert_same(&t, "frag", &ops);
    let big = Op::Copy("BIG".into(), 30000);
    let fits = vol.fits("BIG", 30000).unwrap();
    assert!(!fits, "this crate should find it too fragmented");
    assert!(real_stops_at(&t, "fragbig", &ops, &big));
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// A scenario: random ops that this crate can do, so (it being the model of
/// what is valid) ones the real shell will do too.
fn scenario(seed: u64, blank: &[u8], copy_attributes: u8) -> (Vec<Op>, Volume) {
    let mut rng = Rng(seed);
    let mut vol = Volume::open(DiskImage::from_bytes(blank).unwrap()).unwrap();
    let mut files: Vec<String> = Vec::new();
    let mut dirs: Vec<String> = vec![String::new()];
    let mut ops = Vec::new();
    let mut counter = 0;
    let wanted = 10 + rng.next(14);
    let mut tries = 0;
    while ops.len() < wanted as usize && tries < 200 {
        tries += 1;
        let dir = dirs[rng.next(dirs.len() as u64) as usize].clone();
        let in_dir = |name: &str| {
            if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            }
        };
        counter += 1;
        let op = match rng.next(14) {
            0..=6 => Op::Copy(
                in_dir(&format!(
                    "{}{counter}",
                    ["Alpha", "beta", "GAMMA", "d.", "x_"][rng.next(5) as usize]
                )),
                SIZES[rng.next(SIZES.len() as u64) as usize],
            ),
            7 | 8 if !files.is_empty() => {
                Op::Del(files[rng.next(files.len() as u64) as usize].clone())
            }
            9 => Op::Makdir(in_dir(&format!("Dir{counter}"))),
            10 | 11 if !files.is_empty() => {
                let at = files[rng.next(files.len() as u64) as usize].clone();
                Op::Rename(at, format!("Ren{counter}"))
            }
            12 | 13 if !files.is_empty() => Op::Attr(
                files[rng.next(files.len() as u64) as usize].clone(),
                [0x04, 0x10, 0x20, 0x14][rng.next(4) as usize],
            ),
            _ => continue,
        };
        if apply(&mut vol, &op, copy_attributes).is_err() {
            continue;
        }
        match &op {
            Op::Copy(p, _) => files.push(p.clone()),
            Op::Makdir(p) => dirs.push(p.clone()),
            Op::Del(p) => files.retain(|f| f != p),
            Op::Rename(p, new) => {
                for f in files.iter_mut().chain(dirs.iter_mut()) {
                    if f == p {
                        *f = match p.rsplit_once('/') {
                            Some((d, _)) => format!("{d}/{new}"),
                            None => new.clone(),
                        };
                    }
                }
            }
            Op::Attr(..) => {}
        }
        ops.push(op);
    }
    (ops, vol)
}

struct Tools {
    work: PathBuf,
    os9: PathBuf,
    script: PathBuf,
    base: Vec<u8>,
    blank: Vec<u8>,
}

fn tools() -> Option<Tools> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let t = root.join("private/tmp/os9x");
    let os9 = root.join("private/tmp/toolshed/build/unix/os9/os9");
    let script = root.join("private/tools/os9x2.sh");
    if !(os9.exists() && script.exists()) {
        return None;
    }
    Some(Tools {
        work: root.join("private/tmp/os9oracle"),
        base: std::fs::read(t.join("base.dsk")).ok()?,
        blank: std::fs::read(t.join("blank.dsk")).ok()?,
        os9,
        script,
    })
}

/// Everything about a disk's files that should match, as lines of text: for
/// every file and directory its path, descriptor sector, descriptor bytes (the
/// dates zeroed), and the bytes of its directory entries or contents.
fn describe(image: &DiskImage) -> Vec<String> {
    let sector = |n: u32| image.read_sector_at(n).unwrap().into_owned();
    let lsn0 = sector(0);
    let map_bytes = u16::from_be_bytes([lsn0[4], lsn0[5]]) as usize;
    let root = u32::from_be_bytes([0, lsn0[8], lsn0[9], lsn0[10]]);
    let mut out = vec![format!("lsn0 {:02X?}", &lsn0[..63])];
    let mut bitmap = Vec::new();
    for n in 0..map_bytes.div_ceil(256) as u32 {
        bitmap.extend(sector(1 + n));
    }
    bitmap.truncate(map_bytes);
    out.push(format!("bitmap {bitmap:02X?}"));
    let mut todo = vec![(String::from("/"), root)];
    while let Some((path, lsn)) = todo.pop() {
        let mut fd = sector(lsn);
        fd[3..8].fill(0);
        fd[13..16].fill(0);
        let size = u32::from_be_bytes([fd[9], fd[10], fd[11], fd[12]]) as usize;
        out.push(format!("{path} @{lsn} {:02X?}", &fd[..16 + 5 * 8]));
        let mut data = Vec::new();
        for s in 0..48 {
            let at = 16 + 5 * s;
            let first = u32::from_be_bytes([0, fd[at], fd[at + 1], fd[at + 2]]);
            let count = u16::from_be_bytes([fd[at + 3], fd[at + 4]]) as u32;
            if first == 0 {
                break;
            }
            for n in first..first + count {
                data.extend(sector(n));
            }
        }
        data.truncate(size);
        if fd[0] & 0x80 != 0 {
            out.push(format!("{path} entries {data:02X?}"));
            for e in data.chunks(32).skip(2) {
                if e[0] != 0 {
                    let mut name = Vec::new();
                    for &b in &e[..29] {
                        name.push(b & 0x7F);
                        if b & 0x80 != 0 {
                            break;
                        }
                    }
                    let target = u32::from_be_bytes([0, e[29], e[30], e[31]]);
                    let name = String::from_utf8_lossy(&name).into_owned();
                    todo.push((format!("{}/{name}", path.trim_end_matches('/')), target));
                }
            }
        } else {
            out.push(format!("{path} data {data:02X?}"));
        }
    }
    out
}

fn replay(seeds: std::ops::RangeInclusive<u64>) {
    let Some(t) = tools() else {
        println!("the OS-9 oracle tools aren't there: skipped");
        return;
    };
    std::fs::create_dir_all(&t.work).unwrap();
    // What `copy` gives a new file: found by asking, once.
    let copy_attributes = 0x0B;
    let mut failures = 0;
    for seed in seeds {
        let (ops, vol) = scenario(seed, &t.blank, copy_attributes);
        let lines: Vec<String> = ops.iter().map(shell).collect();
        let theirs = real(&t, &format!("s{seed}"), &lines);
        let (a, b) = (describe(vol.image()), describe(&theirs));
        if a == b {
            println!("scenario {seed}: identical ({} ops)", ops.len());
        } else {
            failures += 1;
            println!("scenario {seed}: DIFFERENT");
            for (x, y) in a.iter().zip(&b).filter(|(x, y)| x != y) {
                let at = x
                    .bytes()
                    .zip(y.bytes())
                    .position(|(p, q)| p != q)
                    .unwrap_or(0);
                let from = at.saturating_sub(60);
                let show = |z: &str| z[from..(at + 60).min(z.len())].to_string();
                println!(
                    "  {} (differs at char {at})\n    ours:   ...{}\n    theirs: ...{}",
                    &x[..x.len().min(30)],
                    show(x),
                    show(y)
                );
            }
            if a.len() != b.len() {
                println!("  {} lines ours, {} theirs", a.len(), b.len());
            }
            for op in &ops {
                println!("    {}", shell(op));
            }
        }
        let again = Volume::open(theirs).unwrap();
        assert_eq!(
            again.validate().unwrap(),
            [],
            "scenario {seed}: real OS-9's disk"
        );
        assert_eq!(vol.validate().unwrap(), [], "scenario {seed}: our disk");
    }
    assert_eq!(
        failures, 0,
        "{failures} scenarios differ from the real OS-9"
    );
}

#[test]
#[ignore = "needs XRoar and the OS-9 oracle disks"]
fn writer_matches_real_os9() {
    replay(1..=6);
}

/// A disk made by this crate's `format` against one made by OS-9's `format`
/// (35 tracks, one side, the only kind the Tandy Level 1 descriptors for
/// `/d1` make). Two things the real `format` chooses itself are masked: the
/// disk's random identifier (bytes 14-15) and two bytes at the end of the
/// option area (93-94) that look like uninitialised memory.
#[test]
#[ignore = "needs XRoar and the OS-9 oracle disks"]
fn format_matches_real_os9() {
    let Some(t) = tools() else {
        println!("the OS-9 oracle tools aren't there: skipped");
        return;
    };
    std::fs::create_dir_all(&t.work).unwrap();
    let (d0, d1) = (t.work.join("fmt_0.dsk"), t.work.join("fmt_1.dsk"));
    std::fs::write(&d0, &t.base).unwrap();
    // A JVC file (18 sectors, one side) for the second drive, all zeros.
    let mut blank = vec![18, 1];
    blank.extend(vec![0; 35 * 18 * 256]);
    std::fs::write(&d1, blank).unwrap();
    let toolshed = |args: &[&str]| {
        let s = Command::new(&t.os9).args(args).output().unwrap();
        assert!(
            s.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&s.stderr)
        );
    };
    let (answers, startup) = (t.work.join("yes"), t.work.join("fmt.startup"));
    std::fs::write(&answers, "y\ny\ny\ny\n").unwrap();
    std::fs::write(&startup, "format /d1 R \"TESTA\" <yes\n").unwrap();
    toolshed(&[
        "copy",
        answers.to_str().unwrap(),
        &format!("{},yes", d0.display()),
    ]);
    toolshed(&[
        "copy",
        "-l",
        "-r",
        startup.to_str().unwrap(),
        &format!("{},startup", d0.display()),
    ]);
    assert!(
        Command::new(&t.script)
            .arg(&d0)
            .arg(&d1)
            .arg("900")
            .status()
            .unwrap()
            .success()
    );
    // XRoar has made the disk two-sided (a header of 18 sectors, 2 sides) and
    // formatted the second side too: take side 0 of each cylinder.
    let file = std::fs::read(&d1).unwrap();
    assert_eq!(&file[..2], &[18, 2], "XRoar's idea of the disk");
    let real: Vec<u8> = (0..35)
        .flat_map(|c| file[2 + c * 2 * 4608..2 + c * 2 * 4608 + 4608].to_vec())
        .collect();
    let ours = Volume::format_with(
        coco_disk::Layout::Os9Ss35,
        coco_disk::Container::Raw,
        &coco_disk::FormatOptions {
            name: b"TESTA".to_vec(),
            when: Some(coco_disk::Timestamp::new(2002, 8, 1, 0, 0, 0).unwrap()),
            id: 0,
        },
    )
    .unwrap()
    .image()
    .to_bytes();
    assert_eq!(ours.len(), real.len());
    let differing: Vec<usize> = (0..ours.len())
        .filter(|&i| ours[i] != real[i] && !matches!(i, 14 | 15 | 93 | 94))
        .collect();
    assert_eq!(
        differing,
        Vec::<usize>::new(),
        "bytes that differ from the real format"
    );
}
