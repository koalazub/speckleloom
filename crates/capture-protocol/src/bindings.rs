#![allow(
    clippy::derivable_impls,
    clippy::extra_unused_lifetimes,
    clippy::missing_safety_doc,
    clippy::struct_excessive_bools,
    clippy::unwrap_used,
    clippy::wrong_self_convention,
    elided_lifetimes_in_paths
)]

mod generated {
    include!(concat!(env!("OUT_DIR"), "/capture_generated.rs"));
}

pub use generated::capture::wire::*;
