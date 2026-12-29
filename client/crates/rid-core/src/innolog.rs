//! Reads what an Inno Setup uninstaller is going to do from the log beside it (`unins000.dat`).
//!
//! The uninstaller deletes the paths written down when the program was installed, wherever its own
//! folder is now. So the log says two things worth knowing before it is run: the folder the program was
//! installed in, and the folders that are deleted with everything in them.

use std::fs;
use std::path::Path;

use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

/// Logs are a few hundred KB; one of this size is something else.
const LARGEST: u64 = 64 * 1024 * 1024;

const HEADER: usize = 448;
const ID: &[u8] = b"Inno Setup Uninstall Log (b)";
const START_INSTALL: u16 = 0x10;
const DELETE_DIR_OR_FILES: u16 = 0x81;
/// Of a `DELETE_DIR_OR_FILES` record: the files in the folder go, and those in its subfolders.
const FILES_AND_SUBDIRS: u32 = 4 | 8;
/// Set when an administrator installed the program: the uninstaller then asks for one.
const ADMIN_FLAGS: u32 = 1 | 1 << 6;
const UNCHECKED_RECORDS: u32 = 1 << 1;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Log {
    pub app_name: String,
    /// The folder of each installation in this log; more than one after an update.
    pub folders: Vec<String>,
    /// Folders deleted with all their contents, whoever put them there.
    pub wiped: Vec<String>,
    pub admin: bool,
}

/// `None` when the log is missing something the uninstaller itself would insist on.
pub fn read(path: &Path) -> Option<Log> {
    if fs::metadata(path).ok()?.len() > LARGEST {
        return None;
    }
    parse(&fs::read(path).ok()?)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &b| (0..8).fold(crc ^ u32::from(b), |c, _| if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }))
}

fn parse(file: &[u8]) -> Option<Log> {
    let header = file.get(..HEADER)?;
    let id = &header[..64];
    if !id.starts_with(ID) || u32_at(header, HEADER - 4)? != crc32(&header[..HEADER - 4]) {
        return None;
    }
    let (count, end, flags) = (u32_at(header, 324)?, u32_at(header, 328)? as usize, u32_at(header, 332)?);
    let records = blocks(file.get(HEADER..end)?, flags & UNCHECKED_RECORDS == 0)?;

    let mut log = Log { app_name: header_text(&header[192..320]), admin: flags & ADMIN_FLAGS != 0, ..Log::default() };
    let mut rest = records.as_slice();
    for _ in 0..count {
        let kind = u16::from_le_bytes(rest.get(..2)?.try_into().ok()?);
        let extra = u32_at(rest, 2)?;
        let size = u32_at(rest, 6)? as usize;
        let data = rest.get(10..size.checked_add(10)?)?;
        rest = &rest[10 + size..];
        match kind {
            START_INSTALL => log.folders.extend(strings(data)?.into_iter().nth(2).filter(|folder| !folder.is_empty()).map(plain)),
            DELETE_DIR_OR_FILES if extra & FILES_AND_SUBDIRS == FILES_AND_SUBDIRS => log.wiped.extend(strings(data)?.into_iter().next().map(plain)),
            _ => {}
        }
    }
    Some(log)
}

/// Inno Setup 7 writes `\\?\` before its paths.
fn plain(path: String) -> String {
    path.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(path)
}

/// The records are stored in blocks, each with its size (twice, once inverted) and a checksum.
fn blocks(mut bytes: &[u8], checked: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len());
    while !bytes.is_empty() {
        let (size, inverted, crc) = (u32_at(bytes, 0)?, u32_at(bytes, 4)?, u32_at(bytes, 8)?);
        let data = bytes.get(12..(size as usize).checked_add(12)?)?;
        if size != !inverted || (checked && crc != crc32(data)) {
            return None;
        }
        out.extend_from_slice(data);
        bytes = &bytes[12 + data.len()..];
    }
    Some(out)
}

/// The strings of a record: a length each, negative for UTF-16, until `FF`.
fn strings(mut data: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    loop {
        let (&mark, rest) = data.split_first()?;
        let (size, start) = match mark {
            0xFF => return Some(out),
            0xFE => (i32::from_le_bytes(rest.get(..4)?.try_into().ok()?), 4),
            0xFD => (i32::from(u16::from_le_bytes(rest.get(..2)?.try_into().ok()?)), 2),
            short => (i32::from(short), 0),
        };
        let end = start + size.unsigned_abs() as usize;
        let bytes = rest.get(start..end)?;
        out.push(match size < 0 {
            true => String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
            false => ansi(bytes),
        });
        data = &rest[end..];
    }
}

/// Ends at the first zero; a leading `01` marks UTF-8, which newer versions use where ASCII does not do.
fn header_text(field: &[u8]) -> String {
    let text = field.split(|&b| b == 0).next().unwrap_or_default();
    match text.split_first() {
        Some((1, utf8)) => String::from_utf8_lossy(utf8).into_owned(),
        _ => ansi(text),
    }
}

/// In the encoding this Windows uses for programs without Unicode, as the uninstaller itself reads it.
fn ansi(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: both slices are passed with their lengths; no encoding gives more units than bytes.
    let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut wide)) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn record(kind: u16, extra: u32, texts: &[&str]) -> Vec<u8> {
        let mut data = Vec::new();
        for text in texts {
            let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            data.push(0xFE);
            data.extend((-(bytes.len() as i32)).to_le_bytes());
            data.extend(bytes);
        }
        data.push(0xFF);
        [&kind.to_le_bytes()[..], &extra.to_le_bytes(), &(data.len() as u32).to_le_bytes(), &data].concat()
    }

    /// A log as Inno Setup 6 writes it, for a program installed in `folder` that wipes `wiped`.
    pub(crate) fn sample(name: &str, folder: &str, wiped: &[&str]) -> Vec<u8> {
        let mut records = vec![record(START_INSTALL, 0, &["PC", "me", folder, "2026-12-29 10:00:00"]), record(0x82, 0, &[&format!(r"{folder}\app.exe")])];
        records.extend(wiped.iter().map(|w| record(DELETE_DIR_OR_FILES, 2 | FILES_AND_SUBDIRS, &[w])));
        let mut body = Vec::new();
        for block in records.concat().chunks(4096) {
            body.extend((block.len() as u32).to_le_bytes());
            body.extend((!(block.len() as u32)).to_le_bytes());
            body.extend(crc32(block).to_le_bytes());
            body.extend(block);
        }
        let mut header = vec![0u8; HEADER];
        let mut put = |at: usize, bytes: &[u8]| header[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, ID);
        put(192, &[&[1], name.as_bytes()].concat());
        put(324, &(records.len() as u32).to_le_bytes());
        put(328, &((HEADER + body.len()) as u32).to_le_bytes());
        put(332, &1u32.to_le_bytes());
        let crc = crc32(&header[..HEADER - 4]);
        header[HEADER - 4..].copy_from_slice(&crc.to_le_bytes());
        [header, body].concat()
    }

    #[test]
    fn a_log_tells_where_the_program_was_installed_and_what_is_wiped() {
        let long = format!(r"D:\Games\{}", "x".repeat(5000)); // more than one block
        let log = parse(&sample("Jeu d’été 游戏", r"D:\Games\Example Game", &[r"D:\Games\Example Game", &long])).unwrap();
        assert_eq!((log.app_name.as_str(), log.admin), ("Jeu d’été 游戏", true));
        assert_eq!(log.folders, [r"D:\Games\Example Game"]);
        assert_eq!(log.wiped, [r"D:\Games\Example Game".to_string(), long]);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn short_strings_of_older_versions_are_read() {
        assert_eq!(strings(b"\x02PC\xFD\x03\x00abc\xFF").unwrap(), ["PC", "abc"]);
        assert_eq!(strings(b"\x05PC\xFF"), None);
        assert_eq!(strings(b"\x02PC"), None, "no end mark");
    }

    #[test]
    fn a_damaged_log_is_no_log() {
        let good = sample("b", r"D:\b", &[]);
        assert!(parse(&good).is_some());
        for at in [3, 70, 330, HEADER + 5, HEADER + 40] {
            let mut bad = good.clone();
            bad[at] ^= 0x20;
            assert_eq!(parse(&bad), None, "changed at {at}");
        }
        for len in [0, 100, HEADER, good.len() - 1] {
            assert_eq!(parse(&good[..len]), None, "cut to {len}");
        }
    }

    #[test]
    fn long_path_marks_of_inno_setup_7_are_taken_off() {
        let log = parse(&sample("a", r"\\?\D:\Games\A", &[r"\\?\D:\Games\A\cache", r"D:\Games\A\*"])).unwrap();
        assert_eq!((log.folders, log.wiped), (vec![r"D:\Games\A".to_string()], vec![r"D:\Games\A\cache".to_string(), r"D:\Games\A\*".to_string()]));
    }
}
