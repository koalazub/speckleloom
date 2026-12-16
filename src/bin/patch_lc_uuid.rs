use std::env;
use std::fs::OpenOptions;
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::path::Path;

const LC_UUID: u32 = 0x1b;
const MH_MAGIC_64: u32 = 0xfeedfacf;
const MACH_HEADER_64: u64 = 32;

fn usage() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "usage: patch_lc_uuid <path> <uuid>",
    )
}

fn parse_uuid(value: &str) -> Result<[u8; 16]> {
    let hex: String = value
        .chars()
        .filter(|character| *character != '-')
        .collect();
    if hex.len() != 32 || !hex.chars().all(|character| character.is_ascii_hexdigit()) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "UUID must be 32 hexadecimal digits with optional hyphens",
        ));
    }
    let mut bytes = [0u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&hex[start..start + 2], 16).map_err(|error| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("UUID contains a non-hexadecimal pair: {error}"),
            )
        })?;
    }
    Ok(bytes)
}

fn patch(path: &Path, uuid: [u8; 16]) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut header = [0u8; 32];
    file.read_exact(&mut header)?;
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic != MH_MAGIC_64 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "{} is not a thin 64-bit little-endian Mach-O file",
                path.display()
            ),
        ));
    }
    let commands = u32::from_le_bytes([header[16], header[17], header[18], header[19]]) as u64;
    let command_bytes = u32::from_le_bytes([header[20], header[21], header[22], header[23]]) as u64;
    let command_end = MACH_HEADER_64
        .checked_add(command_bytes)
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "load command span overflow"))?;
    let mut offset = MACH_HEADER_64;
    for _ in 0..commands {
        file.seek(SeekFrom::Start(offset))?;
        let mut command = [0u8; 8];
        file.read_exact(&mut command)?;
        let kind = u32::from_le_bytes([command[0], command[1], command[2], command[3]]);
        let size = u32::from_le_bytes([command[4], command[5], command[6], command[7]]) as u64;
        let next = offset
            .checked_add(size)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "load command size overflow"))?;
        if size < 8 || next > command_end {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!("invalid load command size in {}", path.display()),
            ));
        }
        if kind == LC_UUID {
            if size < 24 {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    format!("invalid LC_UUID size in {}", path.display()),
                ));
            }
            file.seek(SeekFrom::Start(offset + 8))?;
            file.write_all(&uuid)?;
            file.flush()?;
            return Ok(());
        }
        offset = next;
    }
    Err(Error::new(
        ErrorKind::InvalidData,
        format!("{} has no LC_UUID load command", path.display()),
    ))
}

fn main() -> Result<()> {
    let mut arguments = env::args_os().skip(1);
    let path = arguments.next().ok_or_else(usage)?;
    let uuid = arguments.next().ok_or_else(usage)?;
    if arguments.next().is_some() {
        return Err(usage());
    }
    let uuid = uuid
        .to_str()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "UUID must be valid UTF-8"))?;
    patch(Path::new(&path), parse_uuid(uuid)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn macho_with_uuid(uuid: [u8; 16]) -> Vec<u8> {
        let mut bytes = vec![0u8; MACH_HEADER_64 as usize];
        bytes[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        bytes[16..20].copy_from_slice(&1u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&24u32.to_le_bytes());
        bytes.extend_from_slice(&LC_UUID.to_le_bytes());
        bytes.extend_from_slice(&24u32.to_le_bytes());
        bytes.extend_from_slice(&uuid);
        bytes
    }

    #[test]
    fn parses_hyphenated_and_compact_uuids() {
        let expected = [
            0x50, 0x52, 0x43, 0x41, 0x50, 0x50, 0x43, 0x41, 0x50, 0x50, 0x43, 0x41, 0x50, 0x54,
            0x55, 0x52,
        ];
        assert_eq!(
            parse_uuid("50524341-5050-4341-5050-434150545552").unwrap(),
            expected
        );
        assert_eq!(
            parse_uuid("50524341505043415050434150545552").unwrap(),
            expected
        );
        assert!(parse_uuid("not-a-uuid").is_err());
        assert!(parse_uuid("50524341-5050-4341-5050-43415054555").is_err());
    }

    #[test]
    fn patches_the_lc_uuid_bytes_in_place() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("binary");
        fs::write(&path, macho_with_uuid([0xaa; 16])).unwrap();
        let replacement = [0x11; 16];
        patch(&path, replacement).unwrap();
        let bytes = fs::read(&path).unwrap();
        let uuid_offset = MACH_HEADER_64 as usize + 8;
        assert_eq!(&bytes[uuid_offset..uuid_offset + 16], &replacement);
    }

    #[test]
    fn rejects_files_without_an_lc_uuid() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("binary");
        let mut bytes = vec![0u8; MACH_HEADER_64 as usize];
        bytes[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(patch(&path, [0x22; 16]).is_err());
    }
}
