use crate::RawEvt3Error;
use crate::format::{
    ATTACHMENT_MAGIC, BLOCK_BODY_BYTES, BLOCK_MAGIC, COMPLETION_BODY_BYTES, COMPLETION_MAGIC,
    COMPLETION_MARKER, CompletionMarker, ContainerHeader, ContainerVersion, Crc32,
    EvidenceManifest, FILE_HEADER_FIXED_BYTES, FILE_MAGIC, HEADER_FLAG_ATTACHMENTS,
    MAX_MANIFEST_BYTES, MAX_SOURCE_TEXT_BYTES, RECORD_KIND_ATTACHMENTS, RECORD_KIND_BLOCK,
    RECORD_KIND_COMPLETION, RECORD_TRAILER_MAGIC, RawEvt3Attachment,
};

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
    fixed[0..8].copy_from_slice(&FILE_MAGIC);
    fixed[8..10].copy_from_slice(&header.version.to_le_bytes());
    fixed[10..12].copy_from_slice(&header.encoding.code().to_le_bytes());
    let flags = if ContainerVersion::from_code(header.version)
        .is_some_and(ContainerVersion::supports_attachments)
    {
        HEADER_FLAG_ATTACHMENTS
    } else {
        0
    };
    fixed[12..14].copy_from_slice(&flags.to_le_bytes());
    fixed[14..16].copy_from_slice(&0u16.to_le_bytes());
    fixed[16..20].copy_from_slice(&header.geometry.width_px().to_le_bytes());
    fixed[20..24].copy_from_slice(&header.geometry.height_px().to_le_bytes());
    fixed[24..26].copy_from_slice(&header.source.kind.code().to_le_bytes());
    fixed[26..28].copy_from_slice(&header.source.model.code().to_le_bytes());
    fixed[28..36].copy_from_slice(&header.created_unix_ns.to_le_bytes());
    fixed[36..52].copy_from_slice(&header.session_id);
    fixed[52..54].copy_from_slice(&(name.len() as u16).to_le_bytes());
    fixed[54..56].copy_from_slice(&(serial.len() as u16).to_le_bytes());
    fixed[56..60].copy_from_slice(&(manifest_bytes.len() as u32).to_le_bytes());
    let mut crc = Crc32::new();
    crc.update(&fixed[..60]);
    crc.update(name);
    crc.update(serial);
    crc.update(&manifest_bytes);
    fixed[60..64].copy_from_slice(&crc.finish().to_le_bytes());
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
    let body_start = scratch.len();
    scratch.extend_from_slice(&sequence.to_le_bytes());
    scratch.extend_from_slice(&host_receipt_unix_ns.to_le_bytes());
    scratch.extend_from_slice(&host_receipt_monotonic_ns.to_le_bytes());
    scratch.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    scratch.extend_from_slice(payload);
    let mut crc = Crc32::new();
    crc.update(&scratch[body_start..]);
    scratch[12..16].copy_from_slice(&crc.finish().to_le_bytes());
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
    let body_start = scratch.len();
    scratch.extend_from_slice(&(attachments.len() as u32).to_le_bytes());
    for attachment in attachments {
        scratch.extend_from_slice(&attachment.kind.code().to_le_bytes());
        scratch.extend_from_slice(&0u16.to_le_bytes());
        scratch.extend_from_slice(&(attachment.name.len() as u16).to_le_bytes());
        scratch.extend_from_slice(&0u16.to_le_bytes());
        scratch.extend_from_slice(&(attachment.payload.len() as u32).to_le_bytes());
        scratch.extend_from_slice(&attachment.crc32.to_le_bytes());
        scratch.extend_from_slice(attachment.name.as_bytes());
        scratch.extend_from_slice(&attachment.payload);
    }
    let mut crc = Crc32::new();
    crc.update(&scratch[body_start..]);
    scratch[12..16].copy_from_slice(&crc.finish().to_le_bytes());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn encode_completion_record(scratch: &mut Vec<u8>, marker: CompletionMarker) {
    scratch.clear();
    scratch.extend_from_slice(&COMPLETION_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_COMPLETION.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&(COMPLETION_BODY_BYTES as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let body_start = scratch.len();
    scratch.extend_from_slice(&marker.block_count.to_le_bytes());
    scratch.extend_from_slice(&marker.payload_bytes.to_le_bytes());
    scratch.extend_from_slice(&marker.completed_unix_ns.to_le_bytes());
    scratch.extend_from_slice(&marker.payload_crc32.to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    scratch.extend_from_slice(&COMPLETION_MARKER.to_le_bytes());
    let mut crc = Crc32::new();
    crc.update(&scratch[body_start..]);
    scratch[12..16].copy_from_slice(&crc.finish().to_le_bytes());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn session_id_hex(session_id: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(32);
    for byte in session_id {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0F) as usize] as char);
    }
    encoded
}
