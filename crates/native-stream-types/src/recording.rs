#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeRecordingConfiguration {
    pub attachments: Vec<(String, String, Vec<u8>)>,
    pub metadata: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRecordingReceipt {
    pub events_written: u64,
    pub triggers_written: u64,
    pub piezo_samples_written: u64,
    pub lvdt_samples_written: u64,
    pub bytes_written: u64,
}
