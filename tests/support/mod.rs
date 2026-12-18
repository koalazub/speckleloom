#![allow(dead_code)]

use std::fmt::{self, Display, Formatter};

pub mod contracts;
pub mod fixtures;
#[path = "../../src/replay_worker_protocol.rs"]
pub mod protocol;
pub mod replay_worker;
pub mod workspace;

pub type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Debug)]
pub struct ContextError {
    context: String,
    source: Box<dyn std::error::Error>,
}

impl Display for ContextError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.context)
    }
}

impl std::error::Error for ContextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.source)
    }
}

pub fn with_context<T, E: std::error::Error + 'static>(
    result: Result<T, E>,
    context: impl FnOnce() -> String,
) -> TestResult<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => Err(Box::new(ContextError {
            context: context(),
            source: Box::new(error),
        })),
    }
}

pub fn expect_error<T, E>(result: Result<T, E>, context: &str) -> TestResult<E> {
    match result {
        Ok(_) => Err(format!("{context}: expected an error but the operation succeeded").into()),
        Err(error) => Ok(error),
    }
}

pub fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "unknown panic payload".to_owned()
    }
}
