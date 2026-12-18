use crate::RawEvt3Error;
use crate::format::{
    ATTACHMENT_MAGIC, BLOCK_BODY_BYTES, BLOCK_MAGIC, COMPLETION_BODY_BYTES, COMPLETION_MAGIC,
    COMPLETION_MARKER, CompletionMarker, ContainerHeader, ContainerVersion, Crc32,
    EvidenceManifest, FILE_HEADER_FIXED_BYTES, FILE_MAGIC, HEADER_FLAG_ATTACHMENTS,
    MAX_MANIFEST_BYTES, MAX_SOURCE_TEXT_BYTES, RECORD_KIND_ATTACHMENTS, RECORD_KIND_BLOCK,
    RECORD_KIND_COMPLETION, RECORD_TRAILER_MAGIC, RawEvt3Attachment,
};

fn write_at(target: &mut [u8], offset: usize, bytes: &[u8]) -> Result<(), RawEvt3Error> {
    let end = offset.checked_add(bytes.len()).ok_or_else(|| {
        RawEvt3Error::InvalidConfiguration("container field offset overflowed".into())
    })?;
    let slot = target.get_mut(offset..end).ok_or_else(|| {
        RawEvt3Error::InvalidConfiguration("container field exceeds record capacity".into())
    })?;
    slot.copy_from_slice(bytes);
    Ok(())
}

fn append_hashed(scratch: &mut Vec<u8>, crc: &mut Crc32, bytes: &[u8]) {
    crc.update(bytes);
    scratch.extend_from_slice(bytes);
}

fn overwrite_crc_field(scratch: &mut Vec<u8>, crc: u32) {
    for (target, byte) in scratch.iter_mut().skip(12).zip(crc.to_le_bytes()) {
        *target = byte;
    }
}

pub(crate) fn encode_header(
    header: &ContainerHeader,
    manifest: &EvidenceManifest,
) -> Result<Vec<u8>, RawEvt3Error> {
    let name = header.source.name.as_bytes();
    let serial = header.source.serial.as_bytes();
    let manifest_bytes = manifest.encode();
    if name.is_empty() || name.len() > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidConfiguration(
            "source name is outside the supported bounds".into(),
        ));
    }
    if serial.is_empty() || serial.len() > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidConfiguration(
            "source serial is outside the supported bounds".into(),
        ));
    }
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(RawEvt3Error::InvalidConfiguration(
            "manifest exceeds the supported bounds".into(),
        ));
    }
    let mut fixed = [0u8; FILE_HEADER_FIXED_BYTES];
    write_at(&mut fixed, 0, &FILE_MAGIC)?;
    write_at(&mut fixed, 8, &header.version.to_le_bytes())?;
    write_at(&mut fixed, 10, &header.encoding.code().to_le_bytes())?;
    let flags = if ContainerVersion::from_code(header.version)
        .is_some_and(ContainerVersion::supports_attachments)
    {
        HEADER_FLAG_ATTACHMENTS
    } else {
        0
    };
    write_at(&mut fixed, 12, &flags.to_le_bytes())?;
    write_at(&mut fixed, 14, &0u16.to_le_bytes())?;
    write_at(&mut fixed, 16, &header.geometry.width_px().to_le_bytes())?;
    write_at(&mut fixed, 20, &header.geometry.height_px().to_le_bytes())?;
    write_at(&mut fixed, 24, &header.source.kind.code().to_le_bytes())?;
    write_at(&mut fixed, 26, &header.source.model.code().to_le_bytes())?;
    write_at(&mut fixed, 28, &header.created_unix_ns.to_le_bytes())?;
    write_at(&mut fixed, 36, &header.session_id)?;
    write_at(&mut fixed, 52, &(name.len() as u16).to_le_bytes())?;
    write_at(&mut fixed, 54, &(serial.len() as u16).to_le_bytes())?;
    write_at(&mut fixed, 56, &(manifest_bytes.len() as u32).to_le_bytes())?;
    let mut crc = Crc32::new();
    let prefix = fixed.get(..60).ok_or_else(|| {
        RawEvt3Error::InvalidConfiguration("file header checksum span is unavailable".into())
    })?;
    crc.update(prefix);
    crc.update(name);
    crc.update(serial);
    crc.update(&manifest_bytes);
    write_at(&mut fixed, 60, &crc.finish().to_le_bytes())?;
    let mut bytes = Vec::with_capacity(
        FILE_HEADER_FIXED_BYTES + name.len() + serial.len() + manifest_bytes.len(),
    );
    bytes.extend_from_slice(&fixed);
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(serial);
    bytes.extend_from_slice(&manifest_bytes);
    Ok(bytes)
}

pub(crate) fn encode_block_record(
    scratch: &mut Vec<u8>,
    sequence: u64,
    host_receipt_unix_ns: u64,
    host_receipt_monotonic_ns: u64,
    payload: &[u8],
) {
    scratch.clear();
    let body_length = BLOCK_BODY_BYTES as u32 + payload.len() as u32;
    scratch.extend_from_slice(&BLOCK_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_BLOCK.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&body_length.to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let mut crc = Crc32::new();
    append_hashed(scratch, &mut crc, &sequence.to_le_bytes());
    append_hashed(scratch, &mut crc, &host_receipt_unix_ns.to_le_bytes());
    append_hashed(scratch, &mut crc, &host_receipt_monotonic_ns.to_le_bytes());
    append_hashed(scratch, &mut crc, &(payload.len() as u32).to_le_bytes());
    append_hashed(scratch, &mut crc, &0u32.to_le_bytes());
    append_hashed(scratch, &mut crc, payload);
    overwrite_crc_field(scratch, crc.finish());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn encode_attachment_record(scratch: &mut Vec<u8>, attachments: &[&RawEvt3Attachment]) {
    scratch.clear();
    let body_length = attachments.iter().fold(4usize, |bytes, attachment| {
        bytes
            .saturating_add(crate::format::ATTACHMENT_ENTRY_HEADER_BYTES)
            .saturating_add(attachment.name.len())
            .saturating_add(attachment.payload.len())
    });
    scratch.extend_from_slice(&ATTACHMENT_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_ATTACHMENTS.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&(body_length as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let mut crc = Crc32::new();
    append_hashed(scratch, &mut crc, &(attachments.len() as u32).to_le_bytes());
    for attachment in attachments {
        append_hashed(scratch, &mut crc, &attachment.kind.code().to_le_bytes());
        append_hashed(scratch, &mut crc, &0u16.to_le_bytes());
        append_hashed(
            scratch,
            &mut crc,
            &(attachment.name.len() as u16).to_le_bytes(),
        );
        append_hashed(scratch, &mut crc, &0u16.to_le_bytes());
        append_hashed(
            scratch,
            &mut crc,
            &(attachment.payload.len() as u32).to_le_bytes(),
        );
        append_hashed(scratch, &mut crc, &attachment.crc32.to_le_bytes());
        append_hashed(scratch, &mut crc, attachment.name.as_bytes());
        append_hashed(scratch, &mut crc, &attachment.payload);
    }
    overwrite_crc_field(scratch, crc.finish());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn encode_completion_record(scratch: &mut Vec<u8>, marker: CompletionMarker) {
    scratch.clear();
    scratch.extend_from_slice(&COMPLETION_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_COMPLETION.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&(COMPLETION_BODY_BYTES as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let mut crc = Crc32::new();
    append_hashed(scratch, &mut crc, &marker.block_count.to_le_bytes());
    append_hashed(scratch, &mut crc, &marker.payload_bytes.to_le_bytes());
    append_hashed(scratch, &mut crc, &marker.completed_unix_ns.to_le_bytes());
    append_hashed(scratch, &mut crc, &marker.payload_crc32.to_le_bytes());
    append_hashed(scratch, &mut crc, &0u32.to_le_bytes());
    append_hashed(scratch, &mut crc, &COMPLETION_MARKER.to_le_bytes());
    overwrite_crc_field(scratch, crc.finish());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn session_id_hex(session_id: &[u8; 16]) -> String {
    let mut encoded = String::with_capacity(32);
    for &byte in session_id {
        encoded.push(hex_digit(byte >> 4));
        encoded.push(hex_digit(byte & 0x0F));
    }
    encoded
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0' + nibble),
        10..=15 => char::from(b'a' + nibble - 10),
        _ => '?',
    }
}
