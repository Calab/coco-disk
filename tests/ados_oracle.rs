//! Check the RS-DOS writer on disks of more than 35 tracks, and on both sides
//! of double-sided ones, against ADOS (SpectroSystems' replacement for Disk
//! BASIC, which patches the ROM image in RAM and can be set for 40 or 80
//! tracks and for double-sided drives), run in XRoar on a CoCo with the Disk
//! BASIC 1.1 ROM. The disk ADOS is run from, and the pokes it needs (the ones
//! ADOS's own customiser makes), are in `private/tmp/ADOS` and not published.
//! Each scenario is a list of changes made to a blank disk in drive 1 (and, when
//! double-sided, drive 3, which ADOS makes the back side of drive 1), twice:
//! once by this crate, once by typing the BASIC commands into XRoar. The FAT
//! and the directory of each side (everything that says where files are) must
//! be the same; file contents aren't compared.
//!
//! ADOS keeps 128 granules on an 80-track disk (its customiser says "you
//! cannot get more than 128 grans"), writing zeros to the rest of the FAT
//! sector whenever it writes it; so only the first 128 are compared, and
//! scenarios are kept to fewer granules than that.
//!
//! ```text
//! cargo test --test ados_oracle -- --ignored --nocapture
//! ```

use coco_disk::{Container, DiskImage, FileType, Layout, Volume, WriteOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
enum Kind {
    /// An ASCII data file written a line at a time.
    Write(String, usize),
    /// A machine-code file of this many bytes, saved from memory with SAVEM.
    Save(String, usize),
    Kill(String),
    Rename(String, String),
}

/// A change to the disk on one side: side 0 is drive 1, side 1 drive 3.
#[derive(Debug, Clone)]
struct Op {
    side: u32,
    kind: Kind,
}

const LINE: &str = "0123456789ABCDEF";

fn content(size: usize) -> Vec<u8> {
    LINE.bytes().cycle().take(size).collect()
}

/// Where SAVEM saves from: RAM that nothing else in a CoCo 64K uses.
const SAVE_FROM: usize = 0x4000;
/// The bytes SAVEM adds to a file: a 5-byte preamble and a 5-byte postamble.
const SAVE_EXTRA: usize = 10;

/// The BASIC that does an op on the real machine.
fn basic(op: &Op) -> String {
    let drive = if op.side == 0 { 1 } else { 3 };
    match &op.kind {
        Kind::Write(name, size) => {
            let mut line = format!("OPEN \"O\",#1,\"{name}:{drive}\":");
            if size / 16 > 0 {
                line += &format!("FOR I=1 TO {}:PRINT#1,\"{LINE}\";:NEXT:", size / 16);
            }
            if size % 16 > 0 {
                line += &format!("PRINT#1,\"{}\";:", &LINE[..size % 16]);
            }
            line + "CLOSE\r"
        }
        Kind::Save(name, size) => {
            let end = SAVE_FROM + size - SAVE_EXTRA - 1;
            format!("SAVEM\"{name}:{drive}\",{SAVE_FROM},{end},{SAVE_FROM}\r")
        }
        Kind::Kill(name) => format!("KILL \"{name}:{drive}\"\r"),
        Kind::Rename(a, b) => format!("RENAME \"{a}:{drive}\" TO \"{b}:{drive}\"\r"),
    }
}

/// The same op done by this crate, on the side's disk. `Err` and no change if
/// it can't be done.
fn apply(image: &mut DiskImage, op: &Op) -> coco_disk::Result<()> {
    let mut vol = Volume::open_side(image.clone(), op.side)?;
    match &op.kind {
        Kind::Write(name, size) => vol.write(
            name,
            &content(*size),
            &WriteOptions::rsdos(FileType::Data, true),
        ),
        Kind::Save(name, size) => vol.write(
            name,
            &vec![0; *size],
            &WriteOptions::rsdos(FileType::MachineCode, false),
        ),
        Kind::Kill(name) => vol.delete(name),
        Kind::Rename(a, b) => vol.rename(a, b),
    }?;
    *image = vol.into_image();
    Ok(())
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

/// What a replay is run on.
struct Config {
    name: &'static str,
    tracks: u32,
    sides: u32,
    /// Granules ADOS is told to use, and how many of them scenarios may fill.
    granules: u32,
    fill_limit: u32,
}

/// A scenario: random ops this crate can do, on both sides if there are two.
fn scenario(seed: u64, blank: &DiskImage, cfg: &Config) -> (Vec<Op>, DiskImage) {
    let mut rng = Rng(seed);
    let mut image = blank.clone();
    let mut files: Vec<Vec<String>> = vec![Vec::new(); cfg.sides as usize];
    let mut ops = Vec::new();
    let mut counter = 0;
    let wanted = 10 + rng.next(8);
    let mut tries = 0;
    while ops.len() < wanted as usize && tries < 100 {
        tries += 1;
        counter += 1;
        let side = rng.next(u64::from(cfg.sides)) as u32;
        let list = &files[side as usize];
        let kind = match rng.next(14) {
            0..=2 => Kind::Write(format!("F{counter}.DAT"), rng.next(5000) as usize),
            3..=8 => Kind::Save(
                format!("S{counter}.BIN"),
                [100, 2304, 2305, 9000, 14_000, 20_000, 24_000, 3 * 2304 + 7][rng.next(8) as usize]
                    + SAVE_EXTRA,
            ),
            9 | 10 if !list.is_empty() => {
                Kind::Kill(list[rng.next(list.len() as u64) as usize].clone())
            }
            11 | 12 if !list.is_empty() => Kind::Rename(
                list[rng.next(list.len() as u64) as usize].clone(),
                format!("R{counter}.TXT"),
            ),
            _ => continue,
        };
        let op = Op { side, kind };
        let mut next = image.clone();
        if apply(&mut next, &op).is_err() {
            continue;
        }
        // (Stay within ADOS's granules: ours would go on to use more.)
        let used = Volume::open_side(next.clone(), side)
            .unwrap()
            .free_granules()
            .unwrap();
        let total = (cfg.tracks.min(80) - 1) * 2;
        if total - used > cfg.fill_limit {
            continue;
        }
        image = next;
        files[side as usize] = Volume::open_side(image.clone(), side)
            .unwrap()
            .list("")
            .unwrap()
            .into_iter()
            .map(|e| e.name_text())
            .collect();
        ops.push(op);
    }
    (ops, image)
}

struct Tools {
    script: PathBuf,
    work: PathBuf,
    rom: PathBuf,
    ados: Vec<u8>,
}

fn tools() -> Option<Tools> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = root.join("private/tools/xra.sh");
    let rom = Path::new(&std::env::var("HOME").ok()?).join(".xroar/roms/disk11.rom");
    let ados = root.join("private/tmp/ADOS/ADOS (SpectroSystems)/ADOS.DSK");
    (script.exists() && rom.exists() && ados.exists()).then(|| Tools {
        script,
        work: root.join("private/tmp/ados_x"),
        rom,
        ados: std::fs::read(ados).unwrap(),
    })
}

/// What to type to load ADOS set for this many tracks and granules (the pokes
/// ADOS's own customiser makes), and for drive 3 to be the back of drive 1,
/// before running ADOS's loader.
fn setup(cfg: &Config) -> String {
    let (t, g) = (cfg.tracks, cfg.granules);
    let mx = 18 * (t - 1);
    let sm = (2 + (g - 1) / 8 + 1).min(18);
    let mut s = String::from("LOAD\"ADOS\"\r");
    s += &format!("125 POKE&H31B0,{t}:POKE&H3572,{t}:POKE&H3595,{t}\r");
    s += &format!("126 POKE&H335F,{g}:POKE&H2708,{g}:POKE&H278B,{g}:POKE&H27A0,{g}\r");
    s += &format!("127 POKE&H27BF,{g}:POKE&H2C4C,{g}:POKE&H2DD9,{g}\r");
    s += &format!(
        "128 POKE&H3446,{}:POKE&H272A,1:POKE&H22E9,{}:POKE&H22EA,{}:POKE&H26A5,{sm}\r",
        t - 1,
        mx / 256,
        mx % 256
    );
    if cfg.sides == 2 {
        s += "129 POKE&H37AD,&H42\r";
    }
    s + "RUN\r"
}

/// The FAT (its first 128 granules: ADOS zeroes the rest when it writes it) and
/// the directory sectors of one side, for comparing.
fn structure(image: &DiskImage, side: u32) -> Vec<Vec<u8>> {
    let mut sectors: Vec<Vec<u8>> = (2..=11)
        .map(|s| image.read_sector(17, side, s).unwrap().into_owned())
        .collect();
    sectors[0].truncate(128);
    sectors
}

fn replay(cfg: &Config, seeds: std::ops::RangeInclusive<u64>) {
    let Some(t) = tools() else {
        println!("XRoar, ADOS or the ROM not found: skipped");
        return;
    };
    let layout = match (cfg.tracks, cfg.sides) {
        (80, 1) => Layout::RsDos80,
        (40, 2) => Layout::RsDosDs40,
        other => panic!("{other:?}"),
    };
    let blank = Volume::format(layout, Container::Jvc).unwrap().into_image();
    // The file XRoar is given for drive 1: a JVC header (18 sectors, the sides) and the sectors.
    let mut file = vec![18, cfg.sides as u8];
    for i in 0..blank.sector_count() {
        file.extend_from_slice(&blank.read_sector_at(i).unwrap());
    }
    let mut failures = 0;
    for seed in seeds {
        let (ops, ours) = scenario(seed, &blank, cfg);
        let (d0, d1) = (
            t.work.join(format!("{}{seed}_0.dsk", cfg.name)),
            t.work.join(format!("{}{seed}_1.dsk", cfg.name)),
        );
        std::fs::write(&d0, &t.ados).unwrap();
        std::fs::write(&d1, &file).unwrap();
        let typed: String = setup(cfg) + &ops.iter().map(basic).collect::<String>();
        let status = Command::new(&t.script)
            .arg(&t.rom)
            .arg(&d0)
            .arg(&typed)
            .arg((1500 + 120 * ops.len()).to_string())
            .arg(&d1)
            .env("OS9X_WALL", (200 + 40 * ops.len()).to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let theirs = DiskImage::from_bytes(&std::fs::read(&d1).unwrap()).unwrap();
        let mut same = true;
        for side in 0..cfg.sides {
            let (a, b) = (structure(&ours, side), structure(&theirs, side));
            let differing: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
            if !differing.is_empty() {
                same = false;
                println!(
                    "{} scenario {seed}: DIFFERENT on side {side} in track 17 sectors {:?}",
                    cfg.name,
                    differing.iter().map(|i| i + 2).collect::<Vec<_>>()
                );
                for &i in differing.iter().take(2) {
                    let at = (0..a[i].len().min(b[i].len()))
                        .find(|&k| a[i][k] != b[i][k])
                        .unwrap();
                    println!(
                        "  sector {}, byte {at}:\n    ours   {:02X?}\n    theirs {:02X?}",
                        i + 2,
                        &a[i][at.saturating_sub(4)..(at + 28).min(a[i].len())],
                        &b[i][at.saturating_sub(4)..(at + 28).min(b[i].len())]
                    );
                }
            }
            assert_eq!(
                Volume::open_side(ours.clone(), side)
                    .unwrap()
                    .validate()
                    .unwrap(),
                [],
                "{} {seed} side {side}: our disk",
                cfg.name
            );
        }
        if same {
            println!(
                "{} scenario {seed}: identical ({} ops)",
                cfg.name,
                ops.len()
            );
        } else {
            failures += 1;
            for op in &ops {
                println!("    side {}: {}", op.side, basic(op).trim_end());
            }
        }
    }
    assert_eq!(
        failures, 0,
        "{failures} {} scenarios differ from ADOS",
        cfg.name
    );
}

#[test]
#[ignore = "needs XRoar and the ADOS disk"]
fn eighty_track_writes_match_ados() {
    replay(
        &Config {
            name: "t80",
            tracks: 80,
            sides: 1,
            granules: 128,
            fill_limit: 120,
        },
        1..=4,
    );
}

#[test]
#[ignore = "needs XRoar and the ADOS disk"]
fn each_side_of_a_double_sided_disk_matches_ados() {
    replay(
        &Config {
            name: "ds40",
            tracks: 40,
            sides: 2,
            granules: 78,
            fill_limit: 70,
        },
        1..=4,
    );
}
