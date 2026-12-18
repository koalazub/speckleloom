#[derive(Clone, Copy)]
pub struct SvgWritten;

macro_rules! write {
    ($target:expr, $($arg:tt)*) => {{
        match ($target).write_fmt(format_args!($($arg)*)) {
            Ok(()) => {}
            Err(std::fmt::Error) => {}
        }
        crate::render::SvgWritten
    }};
}

macro_rules! writeln {
    ($target:expr, $($arg:tt)*) => {{
        match ($target).write_fmt(format_args!($($arg)*)) {
            Ok(()) => match ($target).write_str("\n") {
                Ok(()) => {}
                Err(std::fmt::Error) => {}
            },
            Err(std::fmt::Error) => {}
        }
        crate::render::SvgWritten
    }};
}
