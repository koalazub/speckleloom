use std::collections::BTreeMap;

use crate::RawEvt3Error;
use crate::format::session_id_hex;
use crate::format::{
    ATTACHMENT_LAYOUT_PROVENANCE, BLOCK_LAYOUT_PROVENANCE, COMPLETION_PROVENANCE, ContainerHeader,
    ContainerVersion, Evt3InitialState, HOST_RECEIPT_TIME_PROVENANCE, HostClockContract,
    MANIFEST_CONFIG_ENCODING, MANIFEST_EVT3_INITIAL_STATE, MANIFEST_PROVENANCE_ATTACHMENTS,
    MANIFEST_PROVENANCE_BLOCK_LAYOUT, MANIFEST_PROVENANCE_COMPLETION,
    MANIFEST_PROVENANCE_CONTAINER, MANIFEST_PROVENANCE_CREATED, MANIFEST_PROVENANCE_HOST_CLOCK,
    MANIFEST_PROVENANCE_HOST_TIME, MANIFEST_PROVENANCE_SESSION, MANIFEST_PROVENANCE_WRITER,
    MANIFEST_SENSOR_CLOCK_START, MANIFEST_SENSOR_HEIGHT, MANIFEST_SENSOR_WIDTH,
    MANIFEST_SOURCE_KIND, MANIFEST_SOURCE_MODEL, MANIFEST_SOURCE_NAME, MANIFEST_SOURCE_SERIAL,
    MAX_EVT3_SENSOR_TIME_US, MAX_MANIFEST_BYTES, MAX_MANIFEST_ENTRIES, MAX_MANIFEST_KEY_BYTES,
    MAX_MANIFEST_VALUE_BYTES, RawEvt3Spec, SensorClockStartMicros, SourceKind, SourceModel,
    TextContext, WRITER_NAME,
};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ManifestFieldError {
    #[error("manifest key {key:?} is not a bounded lowercase identifier")]
    Key { key: String },
    #[error("manifest value must contain 1 to {MAX_MANIFEST_VALUE_BYTES} bytes")]
    ValueLength,
}

const RESERVED_MANIFEST_KEYS: [&str; 18] = [
    MANIFEST_SOURCE_KIND,
    MANIFEST_SOURCE_MODEL,
    MANIFEST_SOURCE_NAME,
    MANIFEST_SOURCE_SERIAL,
    MANIFEST_CONFIG_ENCODING,
    MANIFEST_SENSOR_WIDTH,
    MANIFEST_SENSOR_HEIGHT,
    MANIFEST_SENSOR_CLOCK_START,
    MANIFEST_EVT3_INITIAL_STATE,
    MANIFEST_PROVENANCE_CONTAINER,
    MANIFEST_PROVENANCE_WRITER,
    MANIFEST_PROVENANCE_CREATED,
    MANIFEST_PROVENANCE_SESSION,
    MANIFEST_PROVENANCE_HOST_TIME,
    MANIFEST_PROVENANCE_HOST_CLOCK,
    MANIFEST_PROVENANCE_BLOCK_LAYOUT,
    MANIFEST_PROVENANCE_COMPLETION,
    MANIFEST_PROVENANCE_ATTACHMENTS,
];

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EvidenceManifest {
    entries: BTreeMap<String, String>,
}

impl EvidenceManifest {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn sensor_clock_start(&self) -> Result<Option<SensorClockStartMicros>, RawEvt3Error> {
        let Some(value) = self.entries.get(MANIFEST_SENSOR_CLOCK_START) else {
            return Ok(None);
        };
        let parsed =
            value
                .parse::<u64>()
                .map_err(|source| RawEvt3Error::InvalidManifestInteger {
                    field: MANIFEST_SENSOR_CLOCK_START,
                    source,
                })?;
        match SensorClockStartMicros::new(parsed) {
            Some(start) => Ok(Some(start)),
            None => Err(RawEvt3Error::InvalidContainer(
                "sensor clock start must be a positive decimal microsecond timestamp".into(),
            )),
        }
    }

    pub fn host_clock_contract(&self) -> Result<HostClockContract, RawEvt3Error> {
        match self.entries.get(MANIFEST_PROVENANCE_HOST_CLOCK) {
            None => Ok(HostClockContract::LegacyProcessLocalOrigins),
            Some(value) => HostClockContract::parse(value).ok_or_else(|| {
                RawEvt3Error::InvalidContainer(format!(
                    "manifest host clock contract {value:?} is unsupported"
                ))
            }),
        }
    }

    pub fn evt3_initial_state(&self) -> Result<Option<Evt3InitialState>, RawEvt3Error> {
        self.entries
            .get(MANIFEST_EVT3_INITIAL_STATE)
            .map(|value| Evt3InitialState::decode(value))
            .transpose()
    }

    pub(crate) fn assemble(spec: &RawEvt3Spec) -> Result<Self, RawEvt3Error> {
        let mut entries = BTreeMap::new();
        for entry in &spec.manifest_entries {
            validate_manifest_key(&entry.key)
                .map_err(|source| RawEvt3Error::InvalidManifestConfiguration { source })?;
            validate_manifest_value(&entry.value)
                .map_err(|source| RawEvt3Error::InvalidManifestConfiguration { source })?;
            if RESERVED_MANIFEST_KEYS.contains(&entry.key.as_str()) {
                return Err(RawEvt3Error::InvalidConfiguration(format!(
                    "manifest key {:?} is reserved by the container",
                    entry.key
                )));
            }
            if entries
                .insert(entry.key.clone(), entry.value.clone())
                .is_some()
            {
                return Err(RawEvt3Error::InvalidConfiguration(format!(
                    "duplicate manifest key {:?}",
                    entry.key
                )));
            }
        }
        for (key, value) in required_manifest_entries(&spec.header())? {
            entries.insert(key.to_owned(), value);
        }
        if let Some(start) = spec.sensor_clock_start {
            entries.insert(
                MANIFEST_SENSOR_CLOCK_START.to_owned(),
                start.get().to_string(),
            );
        }
        if let Some(state) = spec.evt3_initial_state {
            entries.insert(MANIFEST_EVT3_INITIAL_STATE.to_owned(), state.encode());
        }
        if let Some(contract) = spec.host_clock_contract {
            entries.insert(
                MANIFEST_PROVENANCE_HOST_CLOCK.to_owned(),
                contract.as_str().to_owned(),
            );
        }
        if entries.len() > MAX_MANIFEST_ENTRIES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "manifest has more than {MAX_MANIFEST_ENTRIES} entries"
            )));
        }
        let manifest = Self { entries };
        if manifest.encode().len() > MAX_MANIFEST_BYTES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
            )));
        }
        Ok(manifest)
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for (key, value) in &self.entries {
            bytes.extend_from_slice(&(key.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&(value.len() as u16).to_le_bytes());
            bytes.extend_from_slice(key.as_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, RawEvt3Error> {
        let mut cursor = 0;
        let count = read_u32(bytes, &mut cursor)?;
        if count as usize > MAX_MANIFEST_ENTRIES {
            return Err(RawEvt3Error::InvalidContainer(format!(
                "manifest has {count} entries, above the supported {MAX_MANIFEST_ENTRIES}"
            )));
        }
        let mut entries = BTreeMap::new();
        let mut previous_key: Option<String> = None;
        for _ in 0..count {
            let key_length = read_u16(bytes, &mut cursor)? as usize;
            let value_length = read_u16(bytes, &mut cursor)? as usize;
            if key_length == 0 || key_length > MAX_MANIFEST_KEY_BYTES {
                return Err(RawEvt3Error::InvalidContainer(
                    "manifest key length is outside the supported bounds".into(),
                ));
            }
            if value_length == 0 || value_length > MAX_MANIFEST_VALUE_BYTES {
                return Err(RawEvt3Error::InvalidContainer(
                    "manifest value length is outside the supported bounds".into(),
                ));
            }
            let key = read_manifest_text(bytes, &mut cursor, key_length)?;
            let value = read_manifest_text(bytes, &mut cursor, value_length)?;
            validate_manifest_key(&key)
                .map_err(|source| RawEvt3Error::InvalidManifestContainer { source })?;
            validate_manifest_value(&value)
                .map_err(|source| RawEvt3Error::InvalidManifestContainer { source })?;
            if previous_key
                .as_deref()
                .is_some_and(|previous| previous >= key.as_str())
            {
                return Err(RawEvt3Error::InvalidContainer(
                    "manifest keys are not strictly ordered and unique".into(),
                ));
            }
            previous_key = Some(key.clone());
            entries.insert(key, value);
        }
        if cursor != bytes.len() {
            return Err(RawEvt3Error::InvalidContainer(
                "manifest has trailing bytes".into(),
            ));
        }
        Ok(Self { entries })
    }

    pub(crate) fn validate_header(&self, header: &ContainerHeader) -> Result<(), RawEvt3Error> {
        let version = ContainerVersion::from_code(header.version).ok_or_else(|| {
            RawEvt3Error::InvalidContainer(format!(
                "unsupported container version {}",
                header.version
            ))
        })?;
        let kind = self.required(MANIFEST_SOURCE_KIND)?;
        if SourceKind::from_manifest(kind) != Some(header.source.kind) {
            return Err(manifest_mismatch(MANIFEST_SOURCE_KIND));
        }
        let model = self.required(MANIFEST_SOURCE_MODEL)?;
        if SourceModel::from_manifest(model) != Some(header.source.model) {
            return Err(manifest_mismatch(MANIFEST_SOURCE_MODEL));
        }
        if self.required(MANIFEST_SOURCE_NAME)? != header.source.name {
            return Err(manifest_mismatch(MANIFEST_SOURCE_NAME));
        }
        if self.required(MANIFEST_SOURCE_SERIAL)? != header.source.serial {
            return Err(manifest_mismatch(MANIFEST_SOURCE_SERIAL));
        }
        if self.required(MANIFEST_CONFIG_ENCODING)? != header.encoding.as_str() {
            return Err(manifest_mismatch(MANIFEST_CONFIG_ENCODING));
        }
        if self.required(MANIFEST_SENSOR_WIDTH)? != header.geometry.width_px().to_string() {
            return Err(manifest_mismatch(MANIFEST_SENSOR_WIDTH));
        }
        if self.required(MANIFEST_SENSOR_HEIGHT)? != header.geometry.height_px().to_string() {
            return Err(manifest_mismatch(MANIFEST_SENSOR_HEIGHT));
        }
        if self.required(MANIFEST_PROVENANCE_CONTAINER)? != version.container_name() {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_CONTAINER));
        }
        if self.required(MANIFEST_PROVENANCE_WRITER)?.is_empty() {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_WRITER));
        }
        if self.required(MANIFEST_PROVENANCE_CREATED)? != header.created_unix_ns.to_string() {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_CREATED));
        }
        if self.required(MANIFEST_PROVENANCE_SESSION)? != session_id_hex(&header.session_id) {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_SESSION));
        }
        if self.required(MANIFEST_PROVENANCE_HOST_TIME)? != HOST_RECEIPT_TIME_PROVENANCE {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_HOST_TIME));
        }
        if self.required(MANIFEST_PROVENANCE_BLOCK_LAYOUT)? != BLOCK_LAYOUT_PROVENANCE {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_BLOCK_LAYOUT));
        }
        if self.required(MANIFEST_PROVENANCE_COMPLETION)? != COMPLETION_PROVENANCE {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_COMPLETION));
        }
        if version.supports_attachments()
            && self.required(MANIFEST_PROVENANCE_ATTACHMENTS)? != ATTACHMENT_LAYOUT_PROVENANCE
        {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_ATTACHMENTS));
        }
        let state = self.evt3_initial_state()?;
        let _host_clock_contract = self.host_clock_contract()?;
        let start = self.sensor_clock_start()?;
        if let Some(start) = start
            && start.get() > MAX_EVT3_SENSOR_TIME_US
        {
            return Err(RawEvt3Error::InvalidContainer(format!(
                "manifest sensor clock start {} exceeds the 56-bit EVT3 timestamp domain",
                start.get()
            )));
        }
        if let Some(state) = state
            && let Some(start) = start
            && state.sensor_time_us != start.get()
        {
            return Err(RawEvt3Error::InvalidContainer(
                "EVT3 initial state sensor time disagrees with the manifest sensor clock start"
                    .into(),
            ));
        }
        Ok(())
    }

    fn required(&self, key: &str) -> Result<&str, RawEvt3Error> {
        self.get(key)
            .ok_or_else(|| RawEvt3Error::InvalidContainer(format!("manifest is missing {key:?}")))
    }
}

fn read_u16(bytes: &[u8], cursor: &mut usize) -> Result<u16, RawEvt3Error> {
    let end = (*cursor)
        .checked_add(2)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("length cursor overflowed".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("truncated integer field".into()))?;
    let value = match <[u8; 2]>::try_from(slice) {
        Ok(bytes) => u16::from_le_bytes(bytes),
        Err(_) => {
            return Err(RawEvt3Error::InvalidContainer(
                "truncated integer field".into(),
            ));
        }
    };
    *cursor = end;
    Ok(value)
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, RawEvt3Error> {
    let end = (*cursor)
        .checked_add(4)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("length cursor overflowed".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("truncated integer field".into()))?;
    let value = match <[u8; 4]>::try_from(slice) {
        Ok(bytes) => u32::from_le_bytes(bytes),
        Err(_) => {
            return Err(RawEvt3Error::InvalidContainer(
                "truncated integer field".into(),
            ));
        }
    };
    *cursor = end;
    Ok(value)
}

fn read_manifest_text(
    bytes: &[u8],
    cursor: &mut usize,
    length: usize,
) -> Result<String, RawEvt3Error> {
    let end = (*cursor)
        .checked_add(length)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("manifest length overflowed".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("truncated manifest field".into()))?;
    let value = std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|source| RawEvt3Error::InvalidText {
            context: TextContext::Manifest,
            source,
        })?;
    *cursor = end;
    Ok(value)
}

fn validate_manifest_key(key: &str) -> Result<(), ManifestFieldError> {
    let valid = !key.is_empty()
        && key.len() <= MAX_MANIFEST_KEY_BYTES
        && key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(ManifestFieldError::Key {
            key: key.to_owned(),
        })
    }
}

fn validate_manifest_value(value: &str) -> Result<(), ManifestFieldError> {
    if value.is_empty() || value.len() > MAX_MANIFEST_VALUE_BYTES {
        Err(ManifestFieldError::ValueLength)
    } else {
        Ok(())
    }
}

fn required_manifest_entries(
    header: &ContainerHeader,
) -> Result<Vec<(&'static str, String)>, RawEvt3Error> {
    let version = ContainerVersion::from_code(header.version).ok_or_else(|| {
        RawEvt3Error::InvalidConfiguration(format!(
            "unsupported container version {}",
            header.version
        ))
    })?;
    let mut entries = vec![
        (MANIFEST_SOURCE_KIND, header.source.kind.as_str().to_owned()),
        (
            MANIFEST_SOURCE_MODEL,
            header.source.model.as_str().to_owned(),
        ),
        (MANIFEST_SOURCE_NAME, header.source.name.clone()),
        (MANIFEST_SOURCE_SERIAL, header.source.serial.clone()),
        (
            MANIFEST_CONFIG_ENCODING,
            header.encoding.as_str().to_owned(),
        ),
        (
            MANIFEST_SENSOR_WIDTH,
            header.geometry.width_px().to_string(),
        ),
        (
            MANIFEST_SENSOR_HEIGHT,
            header.geometry.height_px().to_string(),
        ),
        (
            MANIFEST_PROVENANCE_CONTAINER,
            version.container_name().to_owned(),
        ),
        (MANIFEST_PROVENANCE_WRITER, WRITER_NAME.to_owned()),
        (
            MANIFEST_PROVENANCE_CREATED,
            header.created_unix_ns.to_string(),
        ),
        (
            MANIFEST_PROVENANCE_SESSION,
            session_id_hex(&header.session_id),
        ),
        (
            MANIFEST_PROVENANCE_HOST_TIME,
            HOST_RECEIPT_TIME_PROVENANCE.to_owned(),
        ),
        (
            MANIFEST_PROVENANCE_BLOCK_LAYOUT,
            BLOCK_LAYOUT_PROVENANCE.to_owned(),
        ),
        (
            MANIFEST_PROVENANCE_COMPLETION,
            COMPLETION_PROVENANCE.to_owned(),
        ),
    ];
    if version.supports_attachments() {
        entries.push((
            MANIFEST_PROVENANCE_ATTACHMENTS,
            ATTACHMENT_LAYOUT_PROVENANCE.to_owned(),
        ));
    }
    Ok(entries)
}

fn manifest_mismatch(key: &str) -> RawEvt3Error {
    RawEvt3Error::InvalidContainer(format!(
        "manifest field {key:?} disagrees with the file header"
    ))
}
