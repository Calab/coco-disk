//! Check the RS-DOS writer against the real Disk BASIC 1.1 ROM, run in
//! XRoar. Each scenario is a list of changes (write, kill, rename) made
//! to a freshly formatted disk twice: once by this crate, once by typing
//! the BASIC commands into XRoar. The two images must be identical.
//!
//! Needs XRoar and its `disk11.rom`, `bas13.rom`/`extbas11.rom` ROMs, and
//! `private/tools/xr.sh` (not published). Skipped when anything is
//! missing, and ignored unless asked for:
//!
//! ```text
//! cargo test --test xroar -- --ignored --nocapture
//! ```

use coco_disk::{Container, DiskImage, FileType, Layout, Volume, WriteOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
enum Op {
    Write(String, usize),
    /// Write a file that is already there.
    Overwrite(String, usize),
    Kill(String),
    Rename(String, String),
}

/// What a written file holds: 16-byte lines of this, and a shorter last one.
const LINE: &str = "0123456789ABCDEF";

fn content(size: usize) -> Vec<u8> {
    LINE.bytes().cycle().take(size).collect()
}

/// The BASIC that does an op on the real machine.
fn basic(op: &Op) -> String {
    match op {
        Op::Write(name, size) | Op::Overwrite(name, size) => {
            let mut line = format!("OPEN \"O\",#1,\"{name}\":");
            // (A FOR loop to 0 still runs once in BASIC.)
            if size / 16 > 0 {
                line += &format!("FOR I=1 TO {}:PRINT#1,\"{LINE}\";:NEXT:", size / 16);
            }
            if size % 16 > 0 {
                line += &format!("PRINT#1,\"{}\";:", &LINE[..size % 16]);
            }
            line + "CLOSE\r"
        }
        Op::Kill(name) => format!("KILL \"{name}\"\r"),
        Op::Rename(a, b) => format!("RENAME \"{a}\" TO \"{b}\"\r"),
    }
}

/// The same op done by this crate.
fn apply(vol: &mut Volume, op: &Op) {
    match op {
        Op::Write(name, size) => vol
            .write(
                name,
                &content(*size),
                &WriteOptions::rsdos(FileType::Data, true),
            )
            .unwrap(),
        Op::Overwrite(name, size) => {
            vol.set_overwrite(true);
            vol.write(
                name,
                &content(*size),
                &WriteOptions::rsdos(FileType::Data, true),
            )
            .unwrap();
            vol.set_overwrite(false);
        }
        Op::Kill(name) => vol.delete(name).unwrap(),
        Op::Rename(a, b) => vol.rename(a, b).unwrap(),
    }
}

/// A small deterministic random number generator (no dependencies).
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

fn scenario(seed: u64) -> Vec<Op> {
    let mut rng = Rng(seed);
    let mut files: Vec<String> = Vec::new();
    let mut ops = Vec::new();
    let mut counter = 0;
    for _ in 0..(6 + rng.next(6)) {
        let pick = rng.next(12);
        if pick >= 10 && !files.is_empty() {
            let name = files[rng.next(files.len() as u64) as usize].clone();
            ops.push(Op::Overwrite(name, rng.next(7000) as usize));
        } else if pick < 6 || files.is_empty() {
            counter += 1;
            let name = format!("F{counter}.DAT");
            // Sizes around the interesting boundaries as well as random ones.
            let size = match rng.next(6) {
                0 => 0,
                1 => 256 * (1 + rng.next(20)) as usize,
                2 => 2304 * (1 + rng.next(3)) as usize,
                3 => 2304 * (1 + rng.next(3)) as usize + 1 + rng.next(300) as usize,
                _ => rng.next(7000) as usize,
            };
            files.push(name.clone());
            ops.push(Op::Write(name, size));
        } else if pick < 8 {
            let name = files.remove(rng.next(files.len() as u64) as usize);
            ops.push(Op::Kill(name));
        } else {
            let at = rng.next(files.len() as u64) as usize;
            counter += 1;
            let new = format!("R{counter}.DAT");
            ops.push(Op::Rename(files[at].clone(), new.clone()));
            files[at] = new;
        }
    }
    ops
}

/// The unused end of each file's last sector, and the bytes of the files' data.
///
/// (The first are the bytes of an image that are the unused end of a file's last sector. The
/// real ROM fills them from its I/O buffer (the sector before's bytes, or
/// whatever RAM held); this crate leaves what the sector held. Neither
/// matters to the file, so the comparison ignores them. Read from the raw
/// bytes (the FAT, the directory), not through the library.)
fn file_regions(image: &[u8]) -> (Vec<bool>, Vec<bool>) {
    let sector = |track: usize, s: usize| (track * 18 + s - 1) * 256;
    let fat = &image[sector(17, 2)..sector(17, 2) + 256];
    let mut ignore = vec![false; image.len()];
    let mut data = vec![false; image.len()];
    for d in 0..72 {
        let at = sector(17, 3) + d * 32;
        let e = &image[at..at + 32];
        if e[0] == 0xFF {
            break;
        }
        if e[0] == 0 {
            continue;
        }
        let mut chain = vec![e[13] as usize];
        while fat[chain[chain.len() - 1]] < 0xC0 {
            chain.push(fat[chain[chain.len() - 1]] as usize);
        }
        let last_sectors = (fat[chain[chain.len() - 1]] & 0x3F) as usize;
        let last_bytes = u16::from_be_bytes([e[14], e[15]]) as usize;
        let size = (chain.len() - 1) * 2304 + last_sectors.saturating_sub(1) * 256 + last_bytes;
        // The sector holding the file's end, from just after its last byte.
        let n = size / 256;
        let g = chain[n / 9];
        let track = g / 2 + usize::from(g >= 34);
        let first = (g % 2) * 9 + 1;
        let from = sector(track, first + n % 9) + size % 256;
        let to = sector(track, first + n % 9) + 256;
        ignore[from..to].fill(true);
        // Every byte of the file's own data, whatever sector it is in.
        for k in 0..size {
            let g = chain[k / 2304];
            let track = g / 2 + usize::from(g >= 34);
            let first = (g % 2) * 9 + 1;
            data[sector(track, first + (k % 2304) / 256) + k % 256] = true;
        }
    }
    (ignore, data)
}

fn tools() -> Option<(PathBuf, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = root.join("private/tools/xr.sh");
    let rom = Path::new(&std::env::var("HOME").ok()?).join(".xroar/roms/disk11.rom");
    (script.exists() && rom.exists()).then_some((script, root.join("private/tmp/xroar-test")))
}

/// Every sector of an image, in order, as one run of bytes: what a raw
/// image is, and a way to compare images stored differently (XRoar writes
/// a DMK file's tracks afresh, so its gaps needn't match ours).
fn flat(bytes: &[u8]) -> Vec<u8> {
    let image = DiskImage::from_bytes(bytes).unwrap();
    (0..image.sector_count())
        .flat_map(|i| image.read_sector_at(i).unwrap().into_owned())
        .collect()
}

/// Replay random scenarios on a freshly formatted disk of this container,
/// in this crate and in the real Disk BASIC (XRoar picks the disk format
/// from the extension, so `ext` matters), and compare the sectors.
fn replay(container: Container, ext: &str, seeds: std::ops::RangeInclusive<u64>) {
    let Some((script, work)) = tools() else {
        println!("XRoar or its ROMs not found: skipped");
        return;
    };
    std::fs::create_dir_all(&work).unwrap();
    let mut failures = 0;
    for seed in seeds {
        let ops = scenario(seed);
        let mut vol = Volume::format(Layout::RsDos35, container).unwrap();
        let blank = vol.image().to_bytes();
        // The unused tails of every file written, even if killed since; but
        // not bytes a later file has used for its data.
        let mut ignore = vec![false; flat(&blank).len()];
        for op in &ops {
            apply(&mut vol, op);
            let (tails, data) = file_regions(&flat(&vol.image().to_bytes()));
            for i in 0..ignore.len() {
                ignore[i] = (ignore[i] || tails[i]) && !data[i];
            }
        }
        let ours = flat(&vol.image().to_bytes());

        let path = work.join(format!("scenario{seed}.{ext}"));
        std::fs::write(&path, &blank).unwrap();
        let typed: String = ops.iter().map(basic).collect();
        let status = Command::new(&script)
            .arg(&path)
            .arg(&typed)
            .arg("900")
            .status()
            .unwrap();
        assert!(status.success());
        let theirs_file = std::fs::read(&path).unwrap();
        let theirs = flat(&theirs_file);
        assert_eq!(theirs.len(), ours.len());
        let differing: Vec<usize> = (0..ours.len())
            .filter(|&i| ours[i] != theirs[i] && !ignore[i])
            .map(|i| i / 256)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if differing.is_empty() {
            println!(
                "{container:?} scenario {seed}: identical ({} ops)",
                ops.len()
            );
        } else {
            failures += 1;
            println!("{container:?} scenario {seed}: DIFFERENT in sectors {differing:?}");
            println!("  ops: {ops:?}");
            std::fs::write(work.join(format!("scenario{seed}.ours")), &ours).unwrap();
        }
        // The disk should read back through the library too.
        let again = Volume::open(DiskImage::from_bytes(&theirs_file).unwrap()).unwrap();
        assert!(again.list("").is_ok());
        // What the real machine wrote is sound, as far as validate can tell,
        // and so is what this crate wrote.
        assert_eq!(
            again.validate().unwrap(),
            [],
            "scenario {seed}: real ROM's disk"
        );
        assert_eq!(vol.validate().unwrap(), [], "scenario {seed}: our disk");
    }
    assert_eq!(failures, 0, "{failures} scenarios differ from the real ROM");
}

#[test]
#[ignore = "needs XRoar and the Disk BASIC ROM"]
fn writer_matches_real_disk_basic() {
    replay(Container::Raw, "dsk", 1..=16);
}

/// The same on DMK disks: the real ROM reads and writes the DMK file this
/// crate made, through XRoar's disk controller (which checks every CRC).
#[test]
#[ignore = "needs XRoar and the Disk BASIC ROM"]
fn writer_matches_real_disk_basic_on_dmk() {
    replay(Container::Dmk, "dmk", 1..=8);
}

/// A DMK disk made by this crate is, byte for byte, the file the real
/// DSKINI makes when it formats an empty DMK file.
#[test]
#[ignore = "needs XRoar and the Disk BASIC ROM"]
fn dmk_format_matches_real_dskini() {
    let Some((script, work)) = tools() else {
        println!("XRoar or its ROMs not found: skipped");
        return;
    };
    std::fs::create_dir_all(&work).unwrap();
    for (layout, tracks) in [(Layout::RsDos35, 35usize), (Layout::RsDos40, 40)] {
        // An unformatted DMK file: header, then tracks with nothing recorded.
        let mut empty = vec![0, tracks as u8, 0x00, 0x19, 0x10];
        empty.resize(16 + tracks * 6400, 0);
        let path = work.join(format!("dskini{tracks}.dmk"));
        std::fs::write(&path, &empty).unwrap();
        let status = Command::new(&script)
            .arg(&path)
            .arg("DSKINI0\r")
            .arg("900")
            .status()
            .unwrap();
        assert!(status.success());
        let real = std::fs::read(&path).unwrap();
        let ours = Volume::format(layout, Container::Dmk)
            .unwrap()
            .image()
            .to_bytes();
        // (DSKINI formats the 35 tracks of a standard disk and no more.)
        let formatted = 16 + 35 * 6400;
        assert_eq!(real.len(), ours.len(), "{tracks} tracks");
        assert!(
            real[..formatted] == ours[..formatted],
            "{tracks} tracks: first 35 differ"
        );
        println!(
            "{tracks}-track DMK: the 35 tracks DSKINI formats are identical ({} bytes)",
            formatted
        );
    }
}

/// The scenarios the real-ROM test runs cover every kind of change, and
/// sizes at the boundaries (this one needs no XRoar).
#[test]
fn scenarios_cover_every_kind_of_change() {
    let ops: Vec<Op> = (1..=16).flat_map(scenario).collect();
    let count = |f: fn(&Op) -> bool| ops.iter().filter(|o| f(o)).count();
    let writes = count(|o| matches!(o, Op::Write(..)));
    let overwrites = count(|o| matches!(o, Op::Overwrite(..)));
    let kills = count(|o| matches!(o, Op::Kill(..)));
    let renames = count(|o| matches!(o, Op::Rename(..)));
    println!("{writes} writes, {overwrites} overwrites, {kills} kills, {renames} renames");
    assert!(writes >= 40 && overwrites >= 8 && kills >= 8 && renames >= 8);
    let size = |o: &Op| match o {
        Op::Write(_, n) | Op::Overwrite(_, n) => Some(*n),
        _ => None,
    };
    let sizes: Vec<usize> = ops.iter().filter_map(size).collect();
    assert!(sizes.contains(&0));
    assert!(sizes.iter().any(|n| n % 256 == 0 && *n > 0));
    assert!(sizes.iter().any(|n| n % 2304 == 0 && *n > 0));
    assert!(sizes.iter().any(|n| *n > 2304 * 2));
}
