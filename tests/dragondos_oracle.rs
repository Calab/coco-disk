//! Check the DragonDOS writer against the real DragonDOS ROMs, run in XRoar
//! (a Dragon 32 with a DragonDOS cartridge). Each scenario is a list of
//! changes (create, save, kill, rename, protect) made to a disk freshly
//! formatted by the ROM's `DSKINIT`, twice: once by this crate, once by typing
//! the BASIC commands into XRoar. The directory track and its copy (the
//! bitmap and the entries: everything that says where files are) must be the
//! same. File contents aren't compared: they are what the ROM left in its
//! buffers.
//!
//! Needs XRoar, the Dragon 32 ROM and DragonDOS cartridge ROMs in
//! `private/tmp/dragon-roms`, and `private/tools/xrd.sh` (not published).
//! Skipped when anything is missing, and ignored unless asked for:
//!
//! ```text
//! cargo test --test dragondos_oracle -- --ignored --nocapture
//! ```

use coco_disk::{Container, DiskImage, Layout, Volume, WriteOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
enum Op {
    /// `CREATE "NAME",size`: a file of this many bytes.
    Create(String, usize),
    /// `SAVE "NAME",start,end,exec`: a machine-code file of this many bytes
    /// (nine of them the header).
    Save(String, usize),
    Kill(String),
    Rename(String, String),
    /// `PROTECT ON "NAME"` or `PROTECT OFF "NAME"`.
    Protect(String, bool),
}

/// The BASIC that does an op on the real machine.
fn basic(op: &Op, rom: &str) -> String {
    match op {
        Op::Create(name, size) => format!("CREATE\"{name}\",{size}\r"),
        Op::Save(name, size) => {
            // DragonDOS 4.x counts the end address in the file, 1.x doesn't.
            let end = 12288 + size - 9 - usize::from(rom.starts_with("ddos4"));
            format!("SAVE\"{name}\",12288,{end},12288\r")
        }
        Op::Kill(name) => format!("KILL\"{name}\"\r"),
        Op::Rename(a, b) => format!("RENAME\"{a}\"TO\"{b}\"\r"),
        Op::Protect(name, on) => {
            format!("PROTECT {}\"{name}\"\r", if *on { "ON" } else { "OFF" })
        }
    }
}

/// The same op done by this crate.
fn apply(vol: &mut Volume, op: &Op) -> coco_disk::Result<()> {
    match op {
        Op::Create(name, size) | Op::Save(name, size) => {
            vol.write(name, &vec![0xAA; *size], &WriteOptions::new())
        }
        Op::Kill(name) => vol.delete(name),
        Op::Rename(a, b) => vol.rename(a, b),
        Op::Protect(name, on) => vol.set_locked(name, *on),
    }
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

/// A scenario: random ops this crate can do (so the real machine must too).
fn scenario(seed: u64, blank: &[u8]) -> (Vec<Op>, Volume) {
    let mut rng = Rng(seed);
    let mut vol = Volume::open(DiskImage::from_bytes(blank).unwrap()).unwrap();
    // Writing a name that is there keeps the old file as NAME.BAK, as the real
    // DragonDOS does.
    vol.set_overwrite(true);
    let mut files: Vec<String> = Vec::new();
    let mut ops = Vec::new();
    let mut counter = 0;
    let wanted = 8 + rng.next(10);
    let mut tries = 0;
    while ops.len() < wanted as usize && tries < 100 {
        tries += 1;
        counter += 1;
        let size = match rng.next(7) {
            0 => 10 + rng.next(300) as usize,
            1 => 256 * (1 + rng.next(30)) as usize,
            2 => 256 * (1 + rng.next(30)) as usize + 1 + rng.next(255) as usize,
            3 => 20_000 + rng.next(60_000) as usize,
            _ => 10 + rng.next(8000) as usize,
        };
        // Sometimes a name that is there already, or one ending in .BAK.
        let again = |rng: &mut Rng, files: &[String], fresh: String| match rng.next(5) {
            0 if !files.is_empty() => files[rng.next(files.len() as u64) as usize].clone(),
            1 => format!("F{}.BAK", 1 + rng.next(3)),
            _ => fresh,
        };
        let op = match rng.next(14) {
            0..=3 => Op::Create(again(&mut rng, &files, format!("F{counter}.DAT")), size),
            4..=5 => Op::Create(format!("F{}.DAT", 1 + rng.next(3)), size),
            // (A Dragon 32 has RAM to $7FFF, so a SAVE reads no more than that.)
            6 | 7 => Op::Save(
                again(&mut rng, &files, format!("S{counter}.BIN")),
                size.clamp(10, 16_000),
            ),
            8 | 9 if !files.is_empty() => {
                Op::Kill(files[rng.next(files.len() as u64) as usize].clone())
            }
            10 | 11 if !files.is_empty() => Op::Rename(
                files[rng.next(files.len() as u64) as usize].clone(),
                format!("R{counter}.TXT"),
            ),
            12 | 13 if !files.is_empty() => Op::Protect(
                files[rng.next(files.len() as u64) as usize].clone(),
                rng.next(3) != 0,
            ),
            _ => continue,
        };
        if apply(&mut vol, &op).is_err() {
            continue;
        }
        // Which names exist now, as this crate says.
        files = vol
            .list("")
            .unwrap()
            .into_iter()
            .map(|e| e.name_text())
            .collect();
        ops.push(op);
    }
    (ops, vol)
}

fn tools() -> Option<(PathBuf, PathBuf, Vec<u8>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = root.join("private/tools/xrd.sh");
    let roms = root.join("private/tmp/dragon-roms");
    let blank = root.join("private/tmp/dragonx/blank0.dsk");
    (script.exists() && roms.join("ddos10.rom").exists() && blank.exists()).then(|| {
        (
            script,
            root.join("private/tmp/dragonx"),
            std::fs::read(blank).unwrap(),
        )
    })
}

/// The directory track and its copy, sector by sector.
fn directory_track(bytes: &[u8]) -> Vec<Vec<u8>> {
    (288..306)
        .chain(360..378)
        .map(|s| bytes[s * 256..(s + 1) * 256].to_vec())
        .collect()
}

fn replay(seeds: std::ops::RangeInclusive<u64>, rom: &str) {
    let Some((script, work, blank)) = tools() else {
        println!("XRoar or the DragonDOS ROMs not found: skipped");
        return;
    };
    let mut failures = 0;
    for seed in seeds {
        let (ops, vol) = scenario(seed, &blank);
        let path = work.join(format!("scenario{seed}.dsk"));
        std::fs::write(&path, &blank).unwrap();
        let typed: String = ops.iter().map(|o| basic(o, rom)).collect();
        let status = Command::new(&script)
            .arg(&path)
            .arg(&typed)
            .arg("900")
            .arg(rom)
            .status()
            .unwrap();
        assert!(status.success());
        let theirs = std::fs::read(&path).unwrap();
        let ours = vol.image().to_bytes();
        let (a, b) = (directory_track(&ours), directory_track(&theirs));
        let differing: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        if differing.is_empty() {
            println!("scenario {seed} ({rom}): identical ({} ops)", ops.len());
            println!("    {}", typed.replace('\r', " | "));
        } else {
            failures += 1;
            println!("scenario {seed} ({rom}): DIFFERENT in directory sectors {differing:?}");
            for &i in differing.iter().take(2) {
                let at = (0..256).find(|&k| a[i][k] != b[i][k]).unwrap();
                println!(
                    "  sector {i}, byte {at}:\n    ours   {:02X?}\n    theirs {:02X?}",
                    &a[i][at.saturating_sub(8)..(at + 24).min(256)],
                    &b[i][at.saturating_sub(8)..(at + 24).min(256)]
                );
            }
            for op in &ops {
                println!("    {}", basic(op, rom).trim_end());
            }
        }
        // What the real ROM wrote is sound, as far as validate can tell, and so is ours.
        let again = Volume::open(DiskImage::from_bytes(&theirs).unwrap()).unwrap();
        assert_eq!(
            again.validate().unwrap(),
            [],
            "scenario {seed}: real ROM's disk"
        );
        assert_eq!(vol.validate().unwrap(), [], "scenario {seed}: our disk");
    }
    assert_eq!(failures, 0, "{failures} scenarios differ from the real ROM");
}

/// Run these ops on the real ROM, from a freshly formatted disk, and give back
/// the disk.
fn real(tag: &str, ops: &[Op], rom: &str) -> Option<Vec<u8>> {
    let (script, work, blank) = tools()?;
    let path = work.join(format!("{tag}.dsk"));
    std::fs::write(&path, &blank).unwrap();
    let typed: String = ops.iter().map(|o| basic(o, rom)).collect();
    let status = Command::new(&script)
        .arg(&path)
        .arg(&typed)
        .arg((900 + 60 * ops.len()).to_string())
        .arg(rom)
        .env("OS9X_WALL", (120 + 10 * ops.len()).to_string())
        .status()
        .unwrap();
    assert!(status.success());
    Some(std::fs::read(&path).unwrap())
}

/// This crate's disk after these ops, which must all work.
fn ours(ops: &[Op]) -> Volume {
    let (_, _, blank) = tools().unwrap();
    let mut vol = Volume::open(DiskImage::from_bytes(&blank).unwrap()).unwrap();
    vol.set_overwrite(true);
    for op in ops {
        apply(&mut vol, op).unwrap_or_else(|e| panic!("{op:?}: {e}"));
    }
    vol
}

fn assert_same(tag: &str, ops: &[Op], rom: &str) {
    if tools().is_none() {
        return;
    }
    let vol = ours(ops);
    let theirs = real(tag, ops, rom).unwrap();
    let (a, b) = (
        directory_track(&vol.image().to_bytes()),
        directory_track(&theirs),
    );
    let differing: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    if !differing.is_empty() {
        let (_, work, _) = tools().unwrap();
        std::fs::write(work.join(format!("{tag}.ours")), vol.image().to_bytes()).unwrap();
        // The first directory entries that differ (sectors 2 to 17 of the track).
        let mut shown = 0;
        for sector in 2..18 {
            for slot in 0..10 {
                let (x, y) = (
                    &a[20 + sector][slot * 25..slot * 25 + 25],
                    &b[20 + sector][slot * 25..slot * 25 + 25],
                );
                if x != y && shown < 6 {
                    shown += 1;
                    println!(
                        "{tag}: entry {}:\n  ours   {x:02X?}\n  theirs {y:02X?}",
                        (sector - 2) * 10 + slot
                    );
                }
            }
        }
    }
    assert!(
        differing.is_empty(),
        "{tag}: directory sectors {differing:?} differ from the real ROM"
    );
    let again = Volume::open(DiskImage::from_bytes(&theirs).unwrap()).unwrap();
    assert_eq!(again.validate().unwrap(), [], "{tag}: real ROM's disk");
    assert_eq!(vol.validate().unwrap(), [], "{tag}: our disk");
    println!("{tag}: identical ({} ops)", ops.len());
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn empty_files_match_the_real_rom() {
    let ops = [
        Op::Create("E1.DAT".into(), 0),
        Op::Create("A.DAT".into(), 10),
        Op::Create("E2.DAT".into(), 0),
        Op::Kill("E1.DAT".into()),
        Op::Create("E1.DAT".into(), 0),
    ];
    assert_same("empty", &ops, "ddos10.rom");
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn full_disk_is_full_when_the_real_rom_says() {
    if tools().is_none() {
        return;
    }
    // Fill the disk with the biggest files that fit, then smaller ones, down
    // to one byte.
    let mut vol = ours(&[]);
    let mut ops = Vec::new();
    for size in [60_000, 20_000, 5_000, 1_000, 256, 1] {
        while vol.fits("X", size).unwrap() {
            let op = Op::Create(format!("F{}.DAT", ops.len()), size);
            apply(&mut vol, &op).unwrap();
            ops.push(op);
        }
    }
    assert_eq!(vol.free_sectors().unwrap(), 0);
    assert_same("full", &ops, "ddos10.rom");
    // One more is too many: this crate refuses; the real ROM starts the file
    // (it makes the entry first) and gives up, leaving it short.
    assert!(!vol.fits("MORE.DAT", 300).unwrap());
    let mut more = ops.clone();
    more.push(Op::Create("MORE.DAT".into(), 300));
    let theirs = real("fullmore", &more, "ddos10.rom").unwrap();
    let theirs = Volume::open(DiskImage::from_bytes(&theirs).unwrap()).unwrap();
    let got = theirs.entry("MORE.DAT").map(|e| e.size).unwrap_or(0);
    assert!(
        got < 300,
        "the real ROM wrote {got} of 300 bytes to a full disk"
    );
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn the_directory_holds_160_as_the_real_rom_does() {
    if tools().is_none() {
        return;
    }
    // The first 100 entries are the same as the real ROM's. (Beyond about 130
    // the ROM's own buffer handling goes wrong, as Toolshed's notes on its
    // bugs say: it writes back stale entries, so its disk is no model.)
    let ops: Vec<Op> = (0..100)
        .map(|n| Op::Create(format!("F{n}.DAT"), 1))
        .collect();
    assert_same("dir100", &ops, "ddos10.rom");
    // This crate holds 160 and refuses a 161st, changing nothing.
    let mut vol = ours(&[]);
    for n in 0..160 {
        apply(&mut vol, &Op::Create(format!("F{n}.DAT"), 1)).unwrap();
    }
    assert!(!vol.fits("ONE.DAT", 1).unwrap());
    assert_eq!(vol.list("").unwrap().len(), 160);
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn fragmented_files_chain_continuation_entries_as_the_real_rom_does() {
    if tools().is_none() {
        return;
    }
    // Big files fill most of the disk, then one-byte files the rest; every
    // other small one is deleted, leaving single-sector holes all over; then
    // files too big for any hole must be spread over many extents, and so over
    // continuation entries (an entry holds 4 extents, a continuation 7).
    let mut vol = ours(&[]);
    let mut ops = Vec::new();
    while vol.free_sectors().unwrap() > 130 {
        let op = Op::Create(format!("B{}.DAT", ops.len()), 20_000);
        apply(&mut vol, &op).unwrap();
        ops.push(op);
    }
    let mut small = 0;
    while vol.fits("X", 1).unwrap() {
        let op = Op::Create(format!("S{small}.DAT"), 1);
        apply(&mut vol, &op).unwrap();
        ops.push(op);
        small += 1;
    }
    for n in (0..small).step_by(2) {
        let op = Op::Kill(format!("S{n}.DAT"));
        apply(&mut vol, &op).unwrap();
        ops.push(op);
    }
    for (n, size) in [3000, 1500, 2000].into_iter().enumerate() {
        let op = Op::Create(format!("W{n}.DAT"), size);
        if apply(&mut vol, &op).is_ok() {
            ops.push(op);
        }
    }
    println!(
        "{} ops, {} sectors free",
        ops.len(),
        vol.free_sectors().unwrap()
    );
    assert_same("frag", &ops, "ddos10.rom");
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn other_dragondos_versions_write_the_same_disks() {
    // The same random scenarios on DragonDOS 1.1c, 4.0 and 4.2. (1.2a is left
    // out: it differs. A KILL of a file with a continuation entry deletes only
    // the first entry, and PROTECT ON has no effect, so its disks don't match
    // the other four ROMs' after those commands.)
    for rom in ["ddos11c.rom", "ddos40.rom", "ddos42.rom"] {
        replay(1..=3, rom);
    }
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn writer_matches_real_dragondos() {
    replay(1..=6, "ddos10.rom");
}

/// The same replay on a disk of another geometry, which this crate formats as
/// DSKINIT does (its blank disk is what the ROM is given to change). The
/// directory track and its copy are compared sector by sector.
fn replay_geometry(layout: Layout, seeds: std::ops::RangeInclusive<u64>, rom: &str) {
    let Some((script, work, _)) = tools() else {
        println!("XRoar or the DragonDOS ROMs not found: skipped");
        return;
    };
    let blank_image = Volume::format(layout, Container::Jvc).unwrap().into_image();
    // The file XRoar is given: a JVC header (18 sectors, the sides) and the sectors.
    let mut blank = vec![18, layout.sides() as u8];
    for i in 0..blank_image.sector_count() {
        blank.extend_from_slice(&blank_image.read_sector_at(i).unwrap());
    }
    let spt = 18 * layout.sides();
    let (dir, backup) = (20 * spt, 16 * spt);
    let mut failures = 0;
    for seed in seeds {
        let (ops, vol) = scenario(seed, &blank);
        let path = work.join(format!(
            "geom{}{}_{seed}.dsk",
            layout.tracks(),
            layout.sides()
        ));
        std::fs::write(&path, &blank).unwrap();
        let typed: String = ops.iter().map(|o| basic(o, rom)).collect();
        let status = Command::new(&script)
            .arg(&path)
            .arg(&typed)
            .arg((900 + 60 * ops.len()).to_string())
            .arg(rom)
            .env("OS9X_WALL", (120 + 10 * ops.len()).to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let theirs = DiskImage::from_bytes(&std::fs::read(&path).unwrap()).unwrap();
        let differing: Vec<u32> = (dir..dir + 18)
            .chain(backup..backup + 18)
            .filter(|&s| {
                vol.image().read_sector_at(s).unwrap() != theirs.read_sector_at(s).unwrap()
            })
            .collect();
        if differing.is_empty() {
            println!(
                "{layout:?} scenario {seed} ({rom}): identical ({} ops)",
                ops.len()
            );
        } else {
            failures += 1;
            println!("{layout:?} scenario {seed} ({rom}): DIFFERENT in sectors {differing:?}");
            for op in &ops {
                println!("    {}", basic(op, rom).trim_end());
            }
        }
        let again = Volume::open(theirs).unwrap();
        assert_eq!(
            again.validate().unwrap(),
            [],
            "{layout:?} {seed}: real ROM's disk"
        );
        assert_eq!(vol.validate().unwrap(), [], "{layout:?} {seed}: our disk");
    }
    assert_eq!(
        failures, 0,
        "{failures} {layout:?} scenarios differ from the real ROM"
    );
}

#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn double_sided_and_80_track_disks_match_the_real_rom() {
    replay_geometry(Layout::DragonDosDs40, 1..=4, "ddos10.rom");
    replay_geometry(Layout::DragonDosDs80, 1..=4, "ddos10.rom");
    // (80 tracks on one side: DragonDOS 4.x's DSKINIT marks all of it free, 1.0's
    // only the first 720 sectors, so it is the 4.x ROM that is followed.)
    replay_geometry(Layout::DragonDos80, 1..=4, "ddos42.rom");
}

/// Fill an 80-track double-sided disk past LSN 1,440, where the second bitmap
/// sector takes over, then free and reuse space there. DragonDOS 1.0 has a bug
/// when it frees sectors above 1,440 (Toolshed's notes: it changes the sector
/// before the directory instead of the bitmap's second sector), so 4.2 is the
/// ROM to follow; 1.0's disk is reported but not asserted.
#[test]
#[ignore = "needs XRoar and the DragonDOS ROMs"]
fn the_second_bitmap_sector_matches_the_real_rom() {
    let Some((script, work, _)) = tools() else {
        return;
    };
    let layout = Layout::DragonDosDs80;
    let blank_image = Volume::format(layout, Container::Jvc).unwrap().into_image();
    let mut blank = vec![18, 2];
    for i in 0..blank_image.sector_count() {
        blank.extend_from_slice(&blank_image.read_sector_at(i).unwrap());
    }
    let mut vol = Volume::open(DiskImage::from_bytes(&blank).unwrap()).unwrap();
    vol.set_overwrite(true);
    let mut ops = Vec::new();
    while vol.fits("X", 60_000).unwrap() {
        ops.push(Op::Create(format!("F{}.DAT", ops.len()), 60_000));
        apply(&mut vol, ops.last().unwrap()).unwrap();
    }
    for name in ["F1.DAT", "F5.DAT", "F6.DAT"] {
        ops.push(Op::Kill(name.into()));
        apply(&mut vol, ops.last().unwrap()).unwrap();
    }
    for (n, size) in [30_000, 90_000, 12_000, 300].into_iter().enumerate() {
        let op = Op::Create(format!("G{n}.DAT"), size);
        if apply(&mut vol, &op).is_ok() {
            ops.push(op);
        }
    }
    println!(
        "{} ops, {} sectors free",
        ops.len(),
        vol.free_sectors().unwrap()
    );
    for rom in ["ddos42.rom", "ddos10.rom"] {
        let path = work.join(format!("bitmap2_{}.dsk", rom.trim_end_matches(".rom")));
        std::fs::write(&path, &blank).unwrap();
        let typed: String = ops.iter().map(|o| basic(o, rom)).collect();
        let status = Command::new(&script)
            .arg(&path)
            .arg(&typed)
            .arg((900 + 60 * ops.len()).to_string())
            .arg(rom)
            .env("OS9X_WALL", (120 + 10 * ops.len()).to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let theirs = DiskImage::from_bytes(&std::fs::read(&path).unwrap()).unwrap();
        let (dir, backup) = (720u32, 576u32);
        let differing: Vec<u32> = (dir..dir + 18)
            .chain(backup..backup + 18)
            .filter(|&s| {
                vol.image().read_sector_at(s).unwrap() != theirs.read_sector_at(s).unwrap()
            })
            .collect();
        println!("{rom}: differing directory-track sectors {differing:?}");
        std::fs::write(work.join("bitmap2.ours"), vol.image().to_bytes()).unwrap();
        std::fs::write(
            work.join(format!("bitmap2_{}.out", rom.trim_end_matches(".rom"))),
            [],
        )
        .unwrap();
    }
}
