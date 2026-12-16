#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelSpec {
    pub topic: &'static str,
    pub schema_name: &'static str,
    pub schema: &'static [u8],
}

pub const MESSAGE_ENCODING: &str = "speckle-bin-v1";
pub const EVENT_HEADER_BYTES: usize = 16;
pub const EVENT_RECORD_BYTES: usize = 10;
pub const TRIGGER_RECORD_BYTES: usize = 10;
pub const RATE_RECORD_BYTES: usize = 24;
pub const PIEZO_HEADER_BYTES: usize = 24;
pub const PIEZO_RECORD_BYTES: usize = 12;

pub const EVENT_CHANNEL: ChannelSpec = ChannelSpec {
    topic: "/events",
    schema_name: "speckle.events.v1",
    schema: b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64",
};
pub const TRIGGER_CHANNEL: ChannelSpec = ChannelSpec {
    topic: "/triggers",
    schema_name: "speckle.triggers.v1",
    schema: b"TRG1:t_us:u64,id:u8,rising:u8",
};
pub const RATE_CHANNEL: ChannelSpec = ChannelSpec {
    topic: "/dsp/rates",
    schema_name: "speckle.rates.v1",
    schema: b"RTE1:center_us:u64,total_hz:f32,on_hz:f32,off_hz:f32,trig_rising_hz:f32",
};
pub const FRAME_CHANNEL: ChannelSpec = ChannelSpec {
    topic: "/dsp/frames",
    schema_name: "speckle.frames.v1",
    schema: b"FRM1:frame_center_us:u64,width:u16,height:u16,rgb8",
};
pub const PIEZO_CHANNEL: ChannelSpec = ChannelSpec {
    topic: "/piezo/samples",
    schema_name: "speckle.piezo.v1",
    schema: b"PZO1:count:u32,t_start_device_us:u64,host_start_mono_ns:u64;dt_us:u32,raw:u16,pad:u16,host_dt_us:u32",
};

pub const CHANNELS: [ChannelSpec; 5] = [
    EVENT_CHANNEL,
    TRIGGER_CHANNEL,
    RATE_CHANNEL,
    FRAME_CHANNEL,
    PIEZO_CHANNEL,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_layout_matches_the_evb1_header_and_record_widths() {
        assert_eq!(EVENT_HEADER_BYTES, 16);
        assert_eq!(EVENT_RECORD_BYTES, 10);
        assert!(EVENT_CHANNEL.schema.starts_with(b"EVB1:"));
        assert!(TRIGGER_CHANNEL.schema.starts_with(b"TRG1:"));
        assert!(RATE_CHANNEL.schema.starts_with(b"RTE1:"));
        assert!(FRAME_CHANNEL.schema.starts_with(b"FRM1:"));
        assert_eq!(PIEZO_HEADER_BYTES, 24);
        assert_eq!(PIEZO_RECORD_BYTES, 12);
        assert!(PIEZO_CHANNEL.schema.starts_with(b"PZO1:"));
    }
}
