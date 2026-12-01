#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
#![warn(clippy::unwrap_used)]

mod encoding;
mod error;
mod interpolate;
mod parse;
mod parser;

pub use error::PomError;
pub use interpolate::{InterpolationError, InterpolationLimits, PropertyContext};
pub use parse::{parse_reader, parse_str, parse_str_with_limits, ParseLimits};
pub use parser::*;

#[cfg(test)]
mod tests;
