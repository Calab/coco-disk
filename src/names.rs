//! File names as RS-DOS stores them: 8 bytes of name and 3 of extension,
//! each padded on the right with spaces. Written `NAME.EXT`, or `NAME`
//! when the extension is blank.
//!
//! Any byte can be in a name on a real disk. Lower case is fine (it shows
//! as inverse video on the machines of the day), so names are compared
//! exactly, as Disk BASIC does.

use crate::error::{Error, Result};

/// Split `NAME.EXT` into the padded name and extension a directory
/// entry holds. Only the shape is checked here (up to 8 bytes, a dot, up
/// to 3 more), so any name already on a disk can be looked up.
pub(crate) fn split(path: &[u8]) -> Result<([u8; 8], [u8; 3])> {
    let (name, ext) = match path.iter().position(|&b| b == b'.') {
        Some(dot) => (&path[..dot], &path[dot + 1..]),
        None => (path, &path[..0]),
    };
    let shown = || String::from_utf8_lossy(path).into_owned();
    if name.is_empty() {
        return Err(Error::BadName(format!("{:?} has no name", shown())));
    }
    if name.len() > 8 {
        return Err(Error::BadName(format!(
            "{:?}: a name is 8 characters at most",
            shown()
        )));
    }
    if ext.len() > 3 || ext.contains(&b'.') {
        return Err(Error::BadName(format!(
            "{:?}: an extension is 3 characters at most, after one dot",
            shown()
        )));
    }
    let mut n = [b' '; 8];
    let mut e = [b' '; 3];
    n[..name.len()].copy_from_slice(name);
    e[..ext.len()].copy_from_slice(ext);
    Ok((n, e))
}

/// [`split`], plus the checks a name must pass to be given to a new file
/// or as a file's new name: printable ASCII (lower case too) or a graphics
/// block (`$80`-`$FF`, which names on real disks have), none of the
/// characters Disk BASIC uses in file specifications (`:` before a drive
/// number, `/`, `\\`, `*`, `?` and `"`), and no space at the start or end
/// of the name or the extension (they would be lost: names are padded with
/// spaces).
pub(crate) fn split_new(path: &[u8]) -> Result<([u8; 8], [u8; 3])> {
    let shown = || String::from_utf8_lossy(path).into_owned();
    if let Some(&bad) = path
        .iter()
        .find(|&&b| !((0x20..0x7F).contains(&b) || b >= 0x80) || b":/\\*?\"".contains(&b))
    {
        let what = if (0x20..0x7F).contains(&bad) {
            format!("{:?}", bad as char)
        } else {
            format!("${bad:02X}")
        };
        return Err(Error::BadName(format!(
            "{:?} has a character ({what}) that can't be in a file name",
            shown()
        )));
    }
    let (name, ext) = split(path)?;
    let spaced = |part: &[u8]| part.first() == Some(&b' ') || part.last() == Some(&b' ');
    let dot = path.iter().position(|&b| b == b'.').unwrap_or(path.len());
    let (raw_name, raw_ext) = (&path[..dot], path.get(dot + 1..).unwrap_or(&[]));
    if spaced(raw_name) || spaced(raw_ext) {
        return Err(Error::BadName(format!(
            "{:?} has a space at the start or end of its name or extension",
            shown()
        )));
    }
    Ok((name, ext))
}

/// The name as given back to the caller: `NAME.EXT`, with the padding
/// removed, and no dot when the extension is blank.
pub(crate) fn join(name: &[u8; 8], ext: &[u8; 3]) -> Vec<u8> {
    let mut out = trim(name).to_vec();
    let ext = trim(ext);
    if !ext.is_empty() {
        out.push(b'.');
        out.extend_from_slice(ext);
    }
    out
}

/// Without the spaces on the right.
fn trim(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
    &bytes[..end]
}

/// A name as text to show: ASCII as it is, and anything else (the
/// graphics characters, controls) as `?`.
pub(crate) fn to_text(name: &[u8]) -> String {
    name.iter()
        .map(|&b| {
            if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_join() {
        let (n, e) = split(b"HELLO.BAS").unwrap();
        assert_eq!((&n, &e), (b"HELLO   ", b"BAS"));
        assert_eq!(join(&n, &e), b"HELLO.BAS");
        let (n, e) = split(b"README").unwrap();
        assert_eq!((&n, &e), (b"README  ", b"   "));
        assert_eq!(join(&n, &e), b"README");
        // Lower case is kept.
        let (n, e) = split(b"mixed.Txt").unwrap();
        assert_eq!(join(&n, &e), b"mixed.Txt");
        // A name with a space in it keeps it.
        let (n, e) = split(b"A B.C").unwrap();
        assert_eq!(join(&n, &e), b"A B.C");
    }

    #[test]
    fn bad_shapes() {
        for bad in [&b""[..], b".BAS", b"TOOLONGNAME.BAS", b"A.LONG", b"A.B.C"] {
            assert!(matches!(split(bad), Err(Error::BadName(_))), "{bad:?}");
        }
        assert!(split(b"EIGHTCHR.XYZ").is_ok());
    }

    #[test]
    fn new_names() {
        assert!(split_new(b"HELLO.BAS").is_ok());
        assert!(split_new(b"lower.txt").is_ok());
        assert!(split_new(b"A B.C D").is_ok());
        assert!(split_new(b"A-B_C.1").is_ok());
        // Graphics blocks are in names on real disks.
        assert!(split_new(b"CAF\xC9.\x8F\xFF").is_ok());
        for bad in [
            &b"A:B"[..],
            b"A/B",
            b"A*",
            b"WHAT?",
            b"A\"B",
            b" A",
            b"A .TXT",
            b"A. X",
            b"A\x01",
            b"TOO LONGNAME",
        ] {
            assert!(
                matches!(split_new(bad), Err(Error::BadName(_))),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn text() {
        assert_eq!(to_text(b"Ab.C"), "Ab.C");
        assert_eq!(to_text(&[b'A', 0x80, 0x00]), "A??");
    }
}
