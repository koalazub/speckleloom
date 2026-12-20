use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use native_stream_types::clock::ClockAlignmentStatus;
use native_stream_types::{LvdtChannel, NativeEvent, NativeTrigger};

use crate::mcap::{
    EVENT_DTYPE, INCOMPLETE_MARKER, MAX_MCAP_RECORD_BYTES, MAX_ZSTD_WINDOW_BYTES, TRIGGER_DTYPE,
};
use crate::{DeviceGeometry, RecordingStats, files::hex_digest, mcap::recording_provenance_json};

pub(crate) struct OutputDirectory {
    pub(crate) path: PathBuf,
    marker: PathBuf,
    committed: bool,
}

impl OutputDirectory {
    pub(crate) fn reserve(path: &Path) -> Result<Self, String> {
        fs::create_dir(path).map_err(|error| {
            format!(
                "cannot exclusively create export directory {}: {error}",
                path.display()
            )
        })?;
        let marker = path.join(INCOMPLETE_MARKER);
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
                .map_err(|error| format!("cannot create incomplete-output marker: {error}"))?;
            file.write_all(b"This export is incomplete. Do not consume its arrays.\n")
                .map_err(|error| format!("cannot write incomplete-output marker: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("cannot sync incomplete-output marker: {error}"))?;
            File::open(path)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("cannot sync export directory: {error}"))?;
            Ok(())
        })();
        if let Err(error) = result {
            return Err(match fs::remove_dir_all(path) {
                Ok(()) => error,
                Err(cleanup) => {
                    format!("{error}; cannot remove incomplete export directory: {cleanup}")
                }
            });
        }
        Ok(Self {
            path: path.to_path_buf(),
            marker,
            committed: false,
        })
    }

    pub(crate) fn commit(&mut self) -> Result<(), String> {
        File::open(&self.path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("cannot sync completed NPY files: {error}"))?;
        fs::remove_file(&self.marker)
            .map_err(|error| format!("cannot remove incomplete-output marker: {error}"))?;
        File::open(&self.path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("cannot sync completed export directory: {error}"))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for OutputDirectory {
    fn drop(&mut self) {
        if !self.committed
            && let Err(error) = fs::remove_dir_all(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "prophesee-events: cannot remove incomplete export directory {}: {error}",
                self.path.display()
            );
        }
    }
}

pub(crate) struct NpyOutput {
    events: BufWriter<File>,
    triggers: BufWriter<File>,
    expected_events: u64,
    expected_triggers: u64,
    events_written: u64,
    triggers_written: u64,
}

impl NpyOutput {
    pub(crate) fn create(path: &Path, stats: &RecordingStats) -> Result<Self, String> {
        let event_file = create_new_file(&path.join("events.npy"))?;
        let trigger_file = create_new_file(&path.join("triggers.npy"))?;
        let mut events = BufWriter::with_capacity(256 * 1024, event_file);
        let mut triggers = BufWriter::with_capacity(64 * 1024, trigger_file);
        events
            .write_all(&npy_header(EVENT_DTYPE, stats.events.count)?)
            .map_err(|error| format!("cannot write events.npy header: {error}"))?;
        triggers
            .write_all(&npy_header(TRIGGER_DTYPE, stats.triggers.count)?)
            .map_err(|error| format!("cannot write triggers.npy header: {error}"))?;
        Ok(Self {
            events,
            triggers,
            expected_events: stats.events.count,
            expected_triggers: stats.triggers.count,
            events_written: 0,
            triggers_written: 0,
        })
    }

    pub(crate) fn write_event(&mut self, event: NativeEvent) -> Result<(), String> {
        if self.events_written >= self.expected_events {
            return Err("MCAP event count changed between export passes".into());
        }
        self.events
            .write_all(&event.t_us.to_le_bytes())
            .and_then(|()| self.events.write_all(&event.x.to_le_bytes()))
            .and_then(|()| self.events.write_all(&event.y.to_le_bytes()))
            .and_then(|()| self.events.write_all(&[u8::from(event.on)]))
            .map_err(|error| format!("cannot write events.npy record: {error}"))?;
        self.events_written += 1;
        Ok(())
    }

    pub(crate) fn write_trigger(&mut self, trigger: NativeTrigger) -> Result<(), String> {
        if self.triggers_written >= self.expected_triggers {
            return Err("MCAP trigger count changed between export passes".into());
        }
        self.triggers
            .write_all(&trigger.t_us.to_le_bytes())
            .and_then(|()| self.triggers.write_all(&[trigger.id]))
            .and_then(|()| self.triggers.write_all(&[u8::from(trigger.rising)]))
            .map_err(|error| format!("cannot write triggers.npy record: {error}"))?;
        self.triggers_written += 1;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<(), String> {
        if self.events_written != self.expected_events
            || self.triggers_written != self.expected_triggers
        {
            return Err(format!(
                "MCAP counts changed between export passes: events {}/{}, triggers {}/{}",
                self.events_written,
                self.expected_events,
                self.triggers_written,
                self.expected_triggers
            ));
        }
        self.events
            .flush()
            .map_err(|error| format!("cannot flush events.npy: {error}"))?;
        self.events
            .get_ref()
            .sync_all()
            .map_err(|error| format!("cannot sync events.npy: {error}"))?;
        self.triggers
            .flush()
            .map_err(|error| format!("cannot flush triggers.npy: {error}"))?;
        self.triggers
            .get_ref()
            .sync_all()
            .map_err(|error| format!("cannot sync triggers.npy: {error}"))?;
        Ok(())
    }
}

pub(crate) fn create_new_file(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("cannot exclusively create {}: {error}", path.display()))
}

fn npy_header(dtype: &str, count: u64) -> Result<Vec<u8>, String> {
    let mut header =
        format!("{{'descr': {dtype}, 'fortran_order': False, 'shape': ({count},), }}").into_bytes();
    let padding = (16 - ((10 + header.len() + 1) % 16)) % 16;
    header.extend(std::iter::repeat_n(b' ', padding));
    header.push(b'\n');
    let length = u16::try_from(header.len())
        .map_err(|error| format!("NumPy v1 header exceeds uint16: {error}"))?;
    let mut output = Vec::with_capacity(10 + header.len());
    output.extend_from_slice(b"\x93NUMPY\x01\x00");
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(&header);
    Ok(output)
}

fn optional_timestamp(value: Option<u64>) -> String {
    value.map_or_else(|| "null".into(), |timestamp| format!("\"{timestamp}\""))
}

fn optional_lvdt_channel(value: Option<LvdtChannel>) -> String {
    value.map_or_else(
        || "null".into(),
        |channel| format!("\"{}\"", channel.label()),
    )
}

pub(crate) fn metadata_json(
    stats: &RecordingStats,
    source_sha256: &[u8; 32],
) -> Result<String, String> {
    let geometry = stats
        .geometry
        .ok_or_else(|| "MCAP recording geometry is unavailable".to_string())?;
    let device_attachment_crc = stats
        .device_attachment_crc
        .ok_or_else(|| "MCAP device attachment checksum is unavailable".to_string())?;
    let data_section_crc = stats
        .data_section_crc
        .ok_or_else(|| "MCAP data-section checksum is unavailable".to_string())?;
    let summary_section_crc = stats
        .summary_section_crc
        .ok_or_else(|| "MCAP summary-section checksum is unavailable".to_string())?;
    Ok(metadata_json_fields(
        stats,
        source_sha256,
        geometry,
        device_attachment_crc.label(),
        data_section_crc.label(),
        summary_section_crc.label(),
    ))
}

fn metadata_json_fields(
    stats: &RecordingStats,
    source_sha256: &[u8; 32],
    geometry: DeviceGeometry,
    device_attachment_crc: &'static str,
    data_section_crc: &'static str,
    summary_section_crc: &'static str,
) -> String {
    let piezo = &stats.piezo;
    let lvdt = &stats.lvdt;
    let anchors = &stats.clock_anchors;
    let alignment = anchors.alignment_status();
    let cross_modal = alignment == ClockAlignmentStatus::CrossModal;
    format!(
        concat!(
            "{{\n",
            "  \"format\": \"prophesee-events-npy-v1\",\n",
            "  \"source_format\": \"MCAP speckle-bin-v1\",\n",
            "  \"source_sha256\": \"{}\",\n",
            "  \"recording_provenance\": {},\n",
            "  \"recording_completion\": {},\n",
            "  \"sensor_time_unit\": \"microseconds\",\n",
            "  \"sensor_time_domain\": \"absolute sensor clock\",\n",
            "  \"sensor_geometry\": {{\"width\": {}, \"height\": {}}},\n",
            "  \"events\": {{\"file\": \"events.npy\", \"dtype\": ",
            "[\"t:<u8\", \"x:<u2\", \"y:<u2\", \"on:bool\"], ",
            "\"count\": \"{}\", \"t_min_us\": {}, \"t_max_us\": {}}},\n",
            "  \"triggers\": {{\"file\": \"triggers.npy\", \"dtype\": ",
            "[\"t:<u8\", \"ids:u1\", \"rising:bool\"], ",
            "\"count\": \"{}\", \"t_min_us\": {}, \"t_max_us\": {}}},\n",
            "  \"piezo_samples\": {{\"count\": \"{}\", ",
            "\"device_time_domain\": \"piezo_device_clock\", ",
            "\"device_time_unit\": \"microseconds\", ",
            "\"host_time_domain\": \"host_monotonic_ns\", ",
            "\"host_time_unit\": \"nanoseconds\", ",
            "\"device_t_min_us\": {}, \"device_t_max_us\": {}, ",
            "\"host_monotonic_min_ns\": {}, \"host_monotonic_max_ns\": {}}},\n",
            "  \"lvdt_samples\": {{\"count\": \"{}\", ",
            "\"channel\": {}, ",
            "\"time_domain\": \"host_monotonic_ns\", ",
            "\"time_unit\": \"nanoseconds\", ",
            "\"host_time_domain\": \"host_monotonic_ns\", ",
            "\"host_time_unit\": \"nanoseconds\", ",
            "\"host_monotonic_min_ns\": {}, \"host_monotonic_max_ns\": {}}},\n",
            "  \"clock_anchors\": {{\"count\": \"{}\", \"camera_count\": \"{}\", ",
            "\"piezo_count\": \"{}\", ",
            "\"camera_batch_receipt_count\": \"{}\", ",
            "\"piezo_sample_pair_count\": \"{}\", ",
            "\"raw_block_receipt_count\": \"{}\", ",
            "\"camera_source_t_min_us\": {}, \"camera_source_t_max_us\": {}, ",
            "\"piezo_source_t_min_us\": {}, \"piezo_source_t_max_us\": {}, ",
            "\"host_monotonic_min_ns\": {}, \"host_monotonic_max_ns\": {}, ",
            "\"host_wall_min_ns\": {}, \"host_wall_max_ns\": {}, ",
            "\"alignment_status\": \"{}\", ",
            "\"camera_sensor_host_anchored\": {}, ",
            "\"piezo_device_host_anchored\": {}, ",
            "\"cross_modal_clock_alignment\": {}}},\n",
            "  \"validation\": {{\"chunk_crc\": \"checked_when_nonzero\", ",
            "\"device_attachment_crc\": \"{}\", ",
            "\"data_section_crc\": \"{}\", ",
            "\"summary_section_crc\": \"{}\"}},\n",
            "  \"publication\": {{\"mode\": \"marker-gated-after-sync\", ",
            "\"rename_atomic\": false, ",
            "\"consumer_rule\": \"reject while INCOMPLETE.txt exists\"}},\n",
            "  \"limits\": {{\"record_and_chunk_bytes\": {}, ",
            "\"zstd_decoder_window_bytes\": {}}}\n",
            "}}\n"
        ),
        hex_digest(source_sha256),
        recording_provenance_json(&stats.recording_provenance),
        stats.recording_completion.json(),
        geometry.width,
        geometry.height,
        stats.events.count,
        optional_timestamp(stats.events.first_us),
        optional_timestamp(stats.events.last_us),
        stats.triggers.count,
        optional_timestamp(stats.triggers.first_us),
        optional_timestamp(stats.triggers.last_us),
        piezo.count,
        optional_timestamp(piezo.first_device_us),
        optional_timestamp(piezo.last_device_us),
        optional_timestamp(piezo.first_host_mono_ns),
        optional_timestamp(piezo.last_host_mono_ns),
        lvdt.count,
        optional_lvdt_channel(lvdt.channel),
        optional_timestamp(lvdt.first_host_mono_ns),
        optional_timestamp(lvdt.last_host_mono_ns),
        anchors.count,
        anchors.camera_count,
        anchors.piezo_count,
        anchors.camera_batch_receipt_count,
        anchors.piezo_sample_pair_count,
        anchors.raw_block_receipt_count,
        optional_timestamp(anchors.camera_source_first_us),
        optional_timestamp(anchors.camera_source_last_us),
        optional_timestamp(anchors.piezo_source_first_us),
        optional_timestamp(anchors.piezo_source_last_us),
        optional_timestamp(anchors.host_monotonic_first_ns),
        optional_timestamp(anchors.host_monotonic_last_ns),
        optional_timestamp(anchors.host_wall_first_ns),
        optional_timestamp(anchors.host_wall_last_ns),
        alignment.as_str(),
        alignment.has_camera_clock(),
        alignment.has_piezo_clock(),
        cross_modal,
        device_attachment_crc,
        data_section_crc,
        summary_section_crc,
        MAX_MCAP_RECORD_BYTES,
        MAX_ZSTD_WINDOW_BYTES
    )
}
