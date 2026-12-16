mod bias;
mod capabilities;
mod codec;
mod model;
mod validation;

#[cfg(test)]
mod tests;

pub use crate::envelope::{MAX_ENVELOPE_BYTES, MAX_ENVELOPE_PACKET_BYTES, PROTOCOL_VERSION};
pub use bias::{
    BiasBounds, BiasBoundsError, BiasBoundsPolicy, BiasBoundsTable, BiasDescriptorBounds,
    BiasField, BiasFieldDescriptor, BiasWritability, decode_biases, encode_biases,
};
pub use capabilities::{
    NATIVE_DECODER_IDENTITY, NATIVE_DRIVER_NAME, NATIVE_DRIVER_VERSION,
    PATCHED_PYTHON_DRIVER_VERSION, PYTHON_DRIVER_VERSION, evk3_hd_device_capabilities,
    evk4_device_capabilities, evk4_device_capabilities_with_bias_defaults,
    validate_device_capabilities,
};
pub use codec::{
    decode_camera_reconnect_request, decode_configuration_state,
    decode_configuration_state_request, decode_device_capabilities,
    encode_camera_reconnect_request, encode_configuration_state,
    encode_configuration_state_with_versions, encode_device_capabilities,
    encode_device_capabilities_with_versions,
};
pub use model::{
    AttributeCapabilityDescriptor, Biases, CONFIGURATION_SCHEMA_VERSION, CapabilityBounds,
    CapabilityValue, CapabilityValueKind, ConfigurationError, ConfigurationState,
    DeviceCapabilities, DeviceSensorConfiguration, Evk4DeviceCapabilities, FieldError,
    FieldIdentity, FieldProblem, MAX_CAPABILITY_STRING_BYTES, RateLimiter, RecordingState,
    RingConfiguration, TransportOptions, VisualizationSettings,
};
pub use validation::{
    validate_configuration_state, validate_reopen_sensor_configuration,
    validate_sensor_configuration, validate_transport_options,
};
