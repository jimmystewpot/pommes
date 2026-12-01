#![warn(missing_debug_implementations)]
#![warn(clippy::unwrap_used)]

mod parser;
pub use parser::*;

#[cfg(test)]
mod tests;
