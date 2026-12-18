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
        let end = start.checked_add(2).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "UUID hexadecimal pair index overflow",
            )
        })?;
        let pair = hex.get(start..end).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "UUID hexadecimal pair is out of range",
            )
        })?;
        *byte = match u8::from_str_radix(pair, 16) {
            Ok(value) => value,
            Err(error) => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("UUID contains a non-hexadecimal pair: {error}"),
                ));
            }
        };
    }
    Ok(bytes)
}

fn patch(path: &Path, uuid: [u8; 16]) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut header = [0u8; 32];
    file.read_exact(&mut header)?;
    let [
        magic_0,
        magic_1,
        magic_2,
        magic_3,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        command_count_0,
        command_count_1,
        command_count_2,
        command_count_3,
        command_bytes_0,
        command_bytes_1,
        command_bytes_2,
        command_bytes_3,
        ..,
    ] = header;
    let magic = u32::from_le_bytes([magic_0, magic_1, magic_2, magic_3]);
    if magic != MH_MAGIC_64 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "{} is not a thin 64-bit little-endian Mach-O file",
                path.display()
            ),
        ));
    }
    let commands = u32::from_le_bytes([
        command_count_0,
        command_count_1,
        command_count_2,
        command_count_3,
    ]) as u64;
    let command_bytes = u32::from_le_bytes([
        command_bytes_0,
        command_bytes_1,
        command_bytes_2,
        command_bytes_3,
    ]) as u64;
    let command_end = MACH_HEADER_64
        .checked_add(command_bytes)
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "load command span overflow"))?;
    let mut offset = MACH_HEADER_64;
    for _ in 0..commands {
        file.seek(SeekFrom::Start(offset))?;
        let mut command = [0u8; 8];
        file.read_exact(&mut command)?;
        let [
            kind_0,
            kind_1,
            kind_2,
            kind_3,
            size_0,
            size_1,
            size_2,
            size_3,
        ] = command;
        let kind = u32::from_le_bytes([kind_0, kind_1, kind_2, kind_3]);
        let size = u32::from_le_bytes([size_0, size_1, size_2, size_3]) as u64;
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
            parse_uuid("50524341-5050-4341-5050-434150545552")
                .expect("patch_lc_uuid test operation"),
            expected
        );
        assert_eq!(
            parse_uuid("50524341505043415050434150545552").expect("patch_lc_uuid test operation"),
            expected
        );
        assert!(parse_uuid("not-a-uuid").is_err());
        assert!(parse_uuid("50524341-5050-4341-5050-43415054555").is_err());
    }

    #[test]
    fn patches_the_lc_uuid_bytes_in_place() {
        let directory = tempdir().expect("patch_lc_uuid test operation");
        let path = directory.path().join("binary");
        fs::write(&path, macho_with_uuid([0xaa; 16])).expect("patch_lc_uuid test operation");
        let replacement = [0x11; 16];
        patch(&path, replacement).expect("patch_lc_uuid test operation");
        let bytes = fs::read(&path).expect("patch_lc_uuid test operation");
        let uuid_offset = MACH_HEADER_64 as usize + 8;
        assert_eq!(&bytes[uuid_offset..uuid_offset + 16], &replacement);
    }

    #[test]
    fn rejects_files_without_an_lc_uuid() {
        let directory = tempdir().expect("patch_lc_uuid test operation");
        let path = directory.path().join("binary");
        let mut bytes = vec![0u8; MACH_HEADER_64 as usize];
        bytes[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        fs::write(&path, bytes).expect("patch_lc_uuid test operation");
        assert!(patch(&path, [0x22; 16]).is_err());
    }
}
