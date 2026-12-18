use std::io::{self, Read};

use crate::RawEvt3Error;
use crate::format::{
    ATTACHMENT_ENTRY_HEADER_BYTES, ATTACHMENT_MAGIC, BLOCK_BODY_BYTES, COMPLETION_BODY_BYTES,
    COMPLETION_MAGIC, COMPLETION_MARKER, CompletionMarker, ContainerHeader, ContainerVersion,
    Crc32, EvidenceManifest, Evt3Encoding, FILE_HEADER_FIXED_BYTES, FILE_MAGIC,
    HEADER_FLAG_ATTACHMENTS, MAX_ATTACHMENT_BODY_BYTES, MAX_ATTACHMENT_BYTES,
    MAX_ATTACHMENT_NAME_BYTES, MAX_ATTACHMENTS, MAX_BLOCK_PAYLOAD_BYTES, MAX_MANIFEST_BYTES,
    MAX_SOURCE_TEXT_BYTES, RECORD_HEADER_BYTES, RECORD_KIND_ATTACHMENTS, RECORD_KIND_BLOCK,
    RECORD_KIND_COMPLETION, RECORD_TRAILER_BYTES, RECORD_TRAILER_MAGIC, RawEvt3Attachment,
    SensorGeometry, SourceIdentity, SourceKind, SourceModel, TextContext,
};

use super::{RecoveredBlock, RecoveryIssue};

fn array_at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    let end = offset.checked_add(N)?;
    let slice = bytes.get(offset..end)?;
    let array = match <[u8; N]>::try_from(slice) {
        Ok(array) => array,
        Err(_) => return None,
    };
    Some(array)
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    array_at::<2>(bytes, offset).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    array_at::<4>(bytes, offset).map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    array_at::<8>(bytes, offset).map(u64::from_le_bytes)
}

pub(super) enum ParsedRecord {
    EndOfFile,
    Issue(RecoveryIssue),
    Attachments(Vec<RawEvt3Attachment>, u64),
    Block(RecoveredBlock),
    Completion(CompletionMarker, u64),
}

enum Prefix {
    Full,
    EndOfFile,
    Partial,
}

pub(super) fn read_header(
    file: &mut impl Read,
) -> Result<(ContainerHeader, EvidenceManifest, u64), RawEvt3Error> {
    let mut fixed = [0u8; FILE_HEADER_FIXED_BYTES];
    match read_prefix(file, &mut fixed)? {
        Prefix::Full => {}
        Prefix::EndOfFile | Prefix::Partial => {
            return Err(RawEvt3Error::InvalidContainer(
                "file header is truncated".into(),
            ));
        }
    }
    let invalid = |detail: &str| RawEvt3Error::InvalidContainer(detail.to_owned());
    let magic = fixed
        .get(..8)
        .ok_or_else(|| invalid("file header magic is truncated"))?;
    if magic != FILE_MAGIC.as_slice() {
        return Err(RawEvt3Error::InvalidContainer(
            "file header magic does not match PCAPEV3E".into(),
        ));
    }
    let version = u16_at(&fixed, 8).ok_or_else(|| invalid("file header is truncated"))?;
    let container_version = ContainerVersion::from_code(version).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!("unsupported container version {version}"))
    })?;
    let encoding_code = u16_at(&fixed, 10).ok_or_else(|| invalid("file header is truncated"))?;
    let encoding = Evt3Encoding::from_code(encoding_code).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!(
            "unsupported EVT3 encoding identifier {encoding_code}"
        ))
    })?;
    let flags = u16_at(&fixed, 12).ok_or_else(|| invalid("file header is truncated"))?;
    let reserved = u16_at(&fixed, 14).ok_or_else(|| invalid("file header is truncated"))?;
    let expected_flags = if container_version.supports_attachments() {
        HEADER_FLAG_ATTACHMENTS
    } else {
        0
    };
    if flags != expected_flags {
        return Err(RawEvt3Error::InvalidContainer(format!(
            "file header flags {flags:#x} do not match container version {version}"
        )));
    }
    if reserved != 0 {
        return Err(RawEvt3Error::InvalidContainer(
            "file header reserved field is nonzero".into(),
        ));
    }
    let width_px = u32_at(&fixed, 16).ok_or_else(|| invalid("file header is truncated"))?;
    let height_px = u32_at(&fixed, 20).ok_or_else(|| invalid("file header is truncated"))?;
    let geometry = SensorGeometry::from_header(width_px, height_px)?;
    let kind_code = u16_at(&fixed, 24).ok_or_else(|| invalid("file header is truncated"))?;
    let kind = SourceKind::from_code(kind_code).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!("unsupported source kind identifier {kind_code}"))
    })?;
    let model_code = u16_at(&fixed, 26).ok_or_else(|| invalid("file header is truncated"))?;
    let model = SourceModel::from_code(model_code).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!("unsupported source model identifier {model_code}"))
    })?;
    let created_unix_ns = u64_at(&fixed, 28).ok_or_else(|| invalid("file header is truncated"))?;
    if created_unix_ns == 0 {
        return Err(RawEvt3Error::InvalidContainer(
            "container creation timestamp is zero".into(),
        ));
    }
    let session_id =
        array_at::<16>(&fixed, 36).ok_or_else(|| invalid("file header is truncated"))?;
    if session_id == [0u8; 16] {
        return Err(RawEvt3Error::InvalidContainer(
            "container session identity is zero".into(),
        ));
    }
    let name_length =
        usize::from(u16_at(&fixed, 52).ok_or_else(|| invalid("file header is truncated"))?);
    let serial_length =
        usize::from(u16_at(&fixed, 54).ok_or_else(|| invalid("file header is truncated"))?);
    let manifest_length_raw =
        u32_at(&fixed, 56).ok_or_else(|| invalid("file header is truncated"))?;
    let manifest_length = match usize::try_from(manifest_length_raw) {
        Ok(value) => value,
        Err(_) => return Err(invalid("manifest length exceeds usize")),
    };
    if name_length == 0 || name_length > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidContainer(
            "source name length is outside the supported bounds".into(),
        ));
    }
    if serial_length == 0 || serial_length > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidContainer(
            "source serial length is outside the supported bounds".into(),
        ));
    }
    if manifest_length == 0 || manifest_length > MAX_MANIFEST_BYTES {
        return Err(RawEvt3Error::InvalidContainer(
            "manifest length is outside the supported bounds".into(),
        ));
    }
    let variable_length = name_length
        .checked_add(serial_length)
        .and_then(|length| length.checked_add(manifest_length))
        .ok_or_else(|| RawEvt3Error::InvalidContainer("file header length overflowed".into()))?;
    let header_bytes = FILE_HEADER_FIXED_BYTES
        .checked_add(variable_length)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("file header length overflowed".into()))?;
    let mut variable = vec![0u8; variable_length];
    match file.read_exact(&mut variable) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(RawEvt3Error::InvalidContainer(
                "file header is truncated".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    }
    let serial_end = name_length
        .checked_add(serial_length)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("file header length overflowed".into()))?;
    let name_bytes = variable
        .get(..name_length)
        .ok_or_else(|| invalid("source name is truncated"))?;
    let serial_bytes = variable
        .get(name_length..serial_end)
        .ok_or_else(|| invalid("source serial is truncated"))?;
    let manifest_bytes = variable
        .get(serial_end..)
        .ok_or_else(|| invalid("manifest is truncated"))?;
    let name = std::str::from_utf8(name_bytes)
        .map_err(|source| RawEvt3Error::InvalidText {
            context: TextContext::SourceName,
            source,
        })?
        .to_owned();
    let serial = std::str::from_utf8(serial_bytes)
        .map_err(|source| RawEvt3Error::InvalidText {
            context: TextContext::SourceSerial,
            source,
        })?
        .to_owned();
    let stored_crc = u32_at(&fixed, 60).ok_or_else(|| invalid("file header is truncated"))?;
    let mut crc = Crc32::new();
    let header_prefix = fixed
        .get(..60)
        .ok_or_else(|| invalid("file header checksum span is truncated"))?;
    crc.update(header_prefix);
    crc.update(name_bytes);
    crc.update(serial_bytes);
    crc.update(manifest_bytes);
    if crc.finish() != stored_crc {
        return Err(RawEvt3Error::InvalidContainer(
            "file header checksum does not match".into(),
        ));
    }
    let manifest = EvidenceManifest::decode(manifest_bytes)?;
    let source = SourceIdentity {
        kind,
        model,
        name,
        serial,
    };
    if let Err(source) = source.validate() {
        return Err(RawEvt3Error::InvalidContainerSource {
            source: Box::new(source),
        });
    }
    let header = ContainerHeader {
        version,
        encoding,
        geometry,
        source,
        created_unix_ns,
        session_id,
    };
    manifest.validate_header(&header)?;
    Ok((header, manifest, header_bytes as u64))
}

pub(super) fn read_record(
    file: &mut impl Read,
    offset: u64,
    expected_sequence: u64,
    last_monotonic_ns: Option<u64>,
    version: ContainerVersion,
    allow_attachments: bool,
) -> Result<ParsedRecord, RawEvt3Error> {
    let mut record_header = [0u8; RECORD_HEADER_BYTES];
    match read_prefix(file, &mut record_header)? {
        Prefix::EndOfFile => return Ok(ParsedRecord::EndOfFile),
        Prefix::Partial => {
            return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
                offset_bytes: offset,
            }));
        }
        Prefix::Full => {}
    }
    let truncated = || {
        Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }))
    };
    let Some(magic) = u32_at(&record_header, 0) else {
        return truncated();
    };
    let Some(kind) = u16_at(&record_header, 4) else {
        return truncated();
    };
    let Some(flags) = u16_at(&record_header, 6) else {
        return truncated();
    };
    let Some(body_length) = u32_at(&record_header, 8) else {
        return truncated();
    };
    let Some(stored_crc) = u32_at(&record_header, 12) else {
        return truncated();
    };
    if flags != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordFlags {
            offset_bytes: offset,
            flags,
        }));
    }
    let known_magic = magic == crate::format::BLOCK_MAGIC
        || magic == COMPLETION_MAGIC
        || magic == ATTACHMENT_MAGIC;
    if !known_magic {
        return Ok(ParsedRecord::Issue(RecoveryIssue::UnexpectedRecordMagic {
            offset_bytes: offset,
        }));
    }
    match kind {
        RECORD_KIND_BLOCK if magic == crate::format::BLOCK_MAGIC => parse_block(
            file,
            offset,
            body_length,
            stored_crc,
            expected_sequence,
            last_monotonic_ns,
        ),
        RECORD_KIND_COMPLETION if magic == COMPLETION_MAGIC => {
            parse_completion(file, offset, body_length, stored_crc)
        }
        RECORD_KIND_ATTACHMENTS if magic == ATTACHMENT_MAGIC => {
            if allow_attachments {
                parse_attachments(file, offset, body_length, stored_crc)
            } else if version.supports_attachments() {
                Ok(ParsedRecord::Issue(
                    RecoveryIssue::DuplicateAttachmentTable {
                        offset_bytes: offset,
                    },
                ))
            } else {
                Ok(ParsedRecord::Issue(RecoveryIssue::UnsupportedRecordKind {
                    offset_bytes: offset,
                    kind,
                }))
            }
        }
        _ => Ok(ParsedRecord::Issue(RecoveryIssue::UnsupportedRecordKind {
            offset_bytes: offset,
            kind,
        })),
    }
}

fn parse_block(
    file: &mut impl Read,
    offset: u64,
    body_length: u32,
    stored_crc: u32,
    expected_sequence: u64,
    last_monotonic_ns: Option<u64>,
) -> Result<ParsedRecord, RawEvt3Error> {
    let body_bytes = match usize::try_from(body_length) {
        Ok(value) => value,
        Err(_) => {
            return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
                offset_bytes: offset,
                body_bytes: body_length,
            }));
        }
    };
    if body_bytes < BLOCK_BODY_BYTES {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    let mut metadata = [0u8; BLOCK_BODY_BYTES];
    if !read_record_bytes(file, &mut metadata)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let block_issue = |detail: &str| {
        ParsedRecord::Issue(RecoveryIssue::InvalidBlockField {
            offset_bytes: offset,
            detail: detail.to_owned(),
        })
    };
    let Some(sequence) = u64_at(&metadata, 0) else {
        return Ok(block_issue("block metadata is truncated"));
    };
    let Some(host_receipt_unix_ns) = u64_at(&metadata, 8) else {
        return Ok(block_issue("block metadata is truncated"));
    };
    let Some(host_receipt_monotonic_ns) = u64_at(&metadata, 16) else {
        return Ok(block_issue("block metadata is truncated"));
    };
    let Some(payload_length) = u32_at(&metadata, 24) else {
        return Ok(block_issue("block metadata is truncated"));
    };
    let Some(reserved) = u32_at(&metadata, 28) else {
        return Ok(block_issue("block metadata is truncated"));
    };
    if reserved != 0 {
        return Ok(block_issue("reserved field is nonzero"));
    }
    let payload_bytes = match (
        usize::try_from(payload_length),
        body_bytes.checked_sub(BLOCK_BODY_BYTES),
    ) {
        (Ok(value), Some(expected)) if value == expected => value,
        _ => {
            return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
                offset_bytes: offset,
                body_bytes: body_length,
            }));
        }
    };
    if payload_bytes == 0 || payload_bytes > MAX_BLOCK_PAYLOAD_BYTES || payload_bytes % 2 != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    if sequence != expected_sequence {
        return Ok(ParsedRecord::Issue(RecoveryIssue::SequenceMismatch {
            expected: expected_sequence,
            actual: sequence,
        }));
    }
    if host_receipt_unix_ns == 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidBlockField {
            offset_bytes: offset,
            detail: "host receipt UNIX timestamp is zero".into(),
        }));
    }
    if last_monotonic_ns.is_some_and(|previous| host_receipt_monotonic_ns < previous) {
        return Ok(ParsedRecord::Issue(RecoveryIssue::NonMonotonicReceipt {
            sequence,
        }));
    }
    let mut payload = vec![0u8; payload_bytes];
    if !read_record_bytes(file, &mut payload)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let mut trailer = [0u8; RECORD_TRAILER_BYTES];
    if !read_record_bytes(file, &mut trailer)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let trailer_magic = u32::from_le_bytes(trailer);
    if trailer_magic != RECORD_TRAILER_MAGIC {
        return Ok(ParsedRecord::Issue(RecoveryIssue::BlockTrailerMismatch {
            offset_bytes: offset,
            sequence,
        }));
    }
    let mut crc = Crc32::new();
    crc.update(&metadata);
    crc.update(&payload);
    if crc.finish() != stored_crc {
        return Ok(ParsedRecord::Issue(RecoveryIssue::BlockCrcMismatch {
            offset_bytes: offset,
            sequence,
        }));
    }
    Ok(ParsedRecord::Block(RecoveredBlock {
        sequence,
        host_receipt_unix_ns,
        host_receipt_monotonic_ns,
        payload,
        record_offset_bytes: offset,
        record_bytes: (RECORD_HEADER_BYTES + body_bytes + RECORD_TRAILER_BYTES) as u64,
    }))
}

fn parse_completion(
    file: &mut impl Read,
    offset: u64,
    body_length: u32,
    stored_crc: u32,
) -> Result<ParsedRecord, RawEvt3Error> {
    if body_length != COMPLETION_BODY_BYTES as u32 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    let mut body = [0u8; COMPLETION_BODY_BYTES];
    if !read_record_bytes(file, &mut body)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let mut trailer = [0u8; RECORD_TRAILER_BYTES];
    if !read_record_bytes(file, &mut trailer)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    if u32::from_le_bytes(trailer) != RECORD_TRAILER_MAGIC {
        return Ok(ParsedRecord::Issue(
            RecoveryIssue::CompletionTrailerMismatch {
                offset_bytes: offset,
            },
        ));
    }
    let mut crc = Crc32::new();
    crc.update(&body);
    if crc.finish() != stored_crc {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionCrcMismatch {
            offset_bytes: offset,
        }));
    }
    let completion_body = |detail: &str| {
        ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: detail.to_owned(),
        })
    };
    let Some(block_count) = u64_at(&body, 0) else {
        return Ok(completion_body("completion body is truncated"));
    };
    let Some(payload_bytes) = u64_at(&body, 8) else {
        return Ok(completion_body("completion body is truncated"));
    };
    let Some(completed_unix_ns) = u64_at(&body, 16) else {
        return Ok(completion_body("completion body is truncated"));
    };
    let Some(payload_crc32) = u32_at(&body, 24) else {
        return Ok(completion_body("completion body is truncated"));
    };
    let Some(reserved) = u32_at(&body, 28) else {
        return Ok(completion_body("completion body is truncated"));
    };
    let Some(marker) = u64_at(&body, 32) else {
        return Ok(completion_body("completion body is truncated"));
    };
    if marker != COMPLETION_MARKER {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: "completion marker constant is absent".into(),
        }));
    }
    if reserved != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: "completion record reserved field is nonzero".into(),
        }));
    }
    if completed_unix_ns == 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: "completion timestamp is zero".into(),
        }));
    }
    Ok(ParsedRecord::Completion(
        CompletionMarker {
            block_count,
            payload_bytes,
            payload_crc32,
            completed_unix_ns,
        },
        (RECORD_HEADER_BYTES + COMPLETION_BODY_BYTES + RECORD_TRAILER_BYTES) as u64,
    ))
}

fn parse_attachments(
    file: &mut impl Read,
    offset: u64,
    body_length: u32,
    stored_crc: u32,
) -> Result<ParsedRecord, RawEvt3Error> {
    let body_bytes = match usize::try_from(body_length) {
        Ok(bytes) if (4..=MAX_ATTACHMENT_BODY_BYTES).contains(&bytes) => bytes,
        _ => {
            return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
                offset_bytes: offset,
                body_bytes: body_length,
            }));
        }
    };
    let mut body = vec![0u8; body_bytes];
    if !read_record_bytes(file, &mut body)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let mut trailer = [0u8; RECORD_TRAILER_BYTES];
    if !read_record_bytes(file, &mut trailer)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    if u32::from_le_bytes(trailer) != RECORD_TRAILER_MAGIC {
        return Ok(ParsedRecord::Issue(
            RecoveryIssue::AttachmentRecordTrailerMismatch {
                offset_bytes: offset,
            },
        ));
    }
    let mut crc = Crc32::new();
    crc.update(&body);
    if crc.finish() != stored_crc {
        return Ok(ParsedRecord::Issue(
            RecoveryIssue::AttachmentRecordCrcMismatch {
                offset_bytes: offset,
            },
        ));
    }
    match decode_attachments(&body, offset) {
        Ok(attachments) => Ok(ParsedRecord::Attachments(
            attachments,
            (RECORD_HEADER_BYTES + body_bytes + RECORD_TRAILER_BYTES) as u64,
        )),
        Err(issue) => Ok(ParsedRecord::Issue(issue)),
    }
}

fn decode_attachments(body: &[u8], offset: u64) -> Result<Vec<RawEvt3Attachment>, RecoveryIssue> {
    let field_issue = |detail: &str| RecoveryIssue::AttachmentField {
        offset_bytes: offset,
        detail: detail.to_owned(),
    };
    let count = body
        .get(..4)
        .ok_or_else(|| field_issue("attachment count field is truncated"))?;
    let count = match <[u8; 4]>::try_from(count) {
        Ok(bytes) => u32::from_le_bytes(bytes),
        Err(_) => return Err(field_issue("attachment count field is truncated")),
    };
    let count = match usize::try_from(count) {
        Ok(count) => count,
        Err(_) => return Err(field_issue("attachment count is invalid")),
    };
    if count > MAX_ATTACHMENTS {
        return Err(field_issue(
            "attachment count exceeds the supported maximum",
        ));
    }
    let mut cursor: usize = 4;
    let mut attachments = Vec::with_capacity(count);
    for index in 0..count {
        let header_end = cursor
            .checked_add(ATTACHMENT_ENTRY_HEADER_BYTES)
            .ok_or_else(|| field_issue("attachment length cursor overflowed"))?;
        let header = body
            .get(cursor..header_end)
            .ok_or_else(|| field_issue("attachment entry header is truncated"))?;
        cursor = header_end;
        let Some(kind_code) = u16_at(header, 0) else {
            return Err(field_issue("attachment entry header is truncated"));
        };
        let Some(flags) = u16_at(header, 2) else {
            return Err(field_issue("attachment entry header is truncated"));
        };
        let name_length = usize::from(
            u16_at(header, 4).ok_or_else(|| field_issue("attachment entry header is truncated"))?,
        );
        let Some(reserved) = u16_at(header, 6) else {
            return Err(field_issue("attachment entry header is truncated"));
        };
        let Some(payload_length_raw) = u32_at(header, 8) else {
            return Err(field_issue("attachment entry header is truncated"));
        };
        let Some(payload_crc32) = u32_at(header, 12) else {
            return Err(field_issue("attachment entry header is truncated"));
        };
        if flags != 0 || reserved != 0 {
            return Err(field_issue("attachment entry flags are nonzero"));
        }
        let kind = crate::format::AttachmentKind::from_code(kind_code)
            .ok_or_else(|| field_issue("attachment kind identifier is unsupported"))?;
        if name_length == 0 || name_length > MAX_ATTACHMENT_NAME_BYTES {
            return Err(field_issue("attachment name length is outside the bounds"));
        }
        let payload_length = match usize::try_from(payload_length_raw) {
            Ok(value) => value,
            Err(_) => return Err(field_issue("attachment payload length is invalid")),
        };
        if payload_length == 0 || payload_length > MAX_ATTACHMENT_BYTES {
            return Err(field_issue(
                "attachment payload length is outside the bounds",
            ));
        }
        let name_end = cursor
            .checked_add(name_length)
            .ok_or_else(|| field_issue("attachment name length overflowed"))?;
        let name = body
            .get(cursor..name_end)
            .ok_or_else(|| field_issue("attachment name is truncated"))?;
        cursor = name_end;
        let payload_end = cursor
            .checked_add(payload_length)
            .ok_or_else(|| field_issue("attachment payload length overflowed"))?;
        let payload = body
            .get(cursor..payload_end)
            .ok_or_else(|| field_issue("attachment payload is truncated"))?;
        cursor = payload_end;
        let name = match std::str::from_utf8(name) {
            Ok(name) => name.to_owned(),
            Err(source) => {
                return Err(RecoveryIssue::AttachmentUtf8 {
                    offset_bytes: offset,
                    source,
                });
            }
        };
        if !crate::format::is_valid_attachment_name(&name) {
            return Err(field_issue("attachment name is not a bounded identifier"));
        }
        let mut crc = Crc32::new();
        crc.update(payload);
        if crc.finish() != payload_crc32 {
            return Err(RecoveryIssue::AttachmentCrcMismatch {
                offset_bytes: offset,
                index,
                name,
            });
        }
        if attachments
            .iter()
            .any(|attachment: &RawEvt3Attachment| attachment.kind == kind)
        {
            return Err(field_issue("attachment kind is duplicated"));
        }
        if attachments.iter().any(|attachment| attachment.name == name) {
            return Err(field_issue("attachment name is duplicated"));
        }
        attachments.push(RawEvt3Attachment {
            kind,
            name,
            payload: payload.to_vec(),
            crc32: payload_crc32,
        });
    }
    if cursor != body.len() {
        return Err(field_issue("attachment record has trailing bytes"));
    }
    Ok(attachments)
}

fn read_record_bytes(file: &mut impl Read, buffer: &mut [u8]) -> Result<bool, RawEvt3Error> {
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn read_prefix(file: &mut impl Read, buffer: &mut [u8]) -> Result<Prefix, RawEvt3Error> {
    let mut filled = 0;
    while filled < buffer.len() {
        let Some(target) = buffer.get_mut(filled..) else {
            return Err(RawEvt3Error::InvalidContainer(
                "read buffer cursor exceeded its capacity".into(),
            ));
        };
        match file.read(target) {
            Ok(0) => {
                return Ok(if filled == 0 {
                    Prefix::EndOfFile
                } else {
                    Prefix::Partial
                });
            }
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Prefix::Full)
}
