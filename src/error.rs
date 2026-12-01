use std::fmt;

/// Errors returned when reading, validating, or parsing a Maven POM document.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PomError {
    /// An underlying I/O error occurred while reading the POM input.
    #[error("I/O error reading POM: {0}")]
    Io(#[from] std::io::Error),

    /// The input exceeded [`crate::ParseLimits::max_bytes`].
    #[error("POM input exceeds maximum size of {limit} bytes")]
    SizeLimitExceeded {
        /// Configured byte limit that was exceeded.
        limit: u64,
    },

    /// XML element nesting exceeded [`crate::ParseLimits::max_depth`].
    #[error("XML nesting depth exceeds maximum of {limit}")]
    DepthLimitExceeded {
        /// Configured nesting depth limit that was exceeded.
        limit: usize,
    },

    /// Total XML element count exceeded [`crate::ParseLimits::max_elements`].
    #[error("XML element count exceeds maximum of {limit}")]
    ElementLimitExceeded {
        /// Configured element count limit that was exceeded.
        limit: usize,
    },

    /// The input stream was not valid UTF-8.
    #[error("POM input is not valid UTF-8: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),

    /// The XML prolog declared an encoding that is not supported.
    #[error("unsupported XML encoding '{encoding}'")]
    UnsupportedEncoding {
        /// The declared encoding label.
        encoding: String,
    },

    /// The input bytes were not valid for the detected or declared encoding.
    #[error("invalid byte sequence for XML encoding '{encoding}'")]
    InvalidEncoding {
        /// The detected or declared encoding name.
        encoding: String,
    },

    /// The XML was malformed or failed to deserialise into a [`crate::Project`].
    #[error(
        "XML syntax or deserialisation error{}: {message}",
        format_pos(*line, *column)
    )]
    XmlSyntax {
        /// 1-based line number where the error occurred, if known.
        line: Option<usize>,
        /// 1-based column number where the error occurred, if known.
        column: Option<usize>,
        /// Human-readable error message.
        message: String,
    },
}

struct PositionDisplay(Option<usize>, Option<usize>);

impl fmt::Display for PositionDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.0, self.1) {
            (Some(line), Some(column)) => write!(f, " at line {}, column {}", line, column),
            (Some(line), None) => write!(f, " at line {}", line),
            _ => Ok(()),
        }
    }
}

fn format_pos(line: Option<usize>, column: Option<usize>) -> PositionDisplay {
    PositionDisplay(line, column)
}

#[cfg(test)]
mod tests {
    use super::PomError;

    fn assert_send_sync_error<T: std::error::Error + Send + Sync + 'static>() {}

    #[test]
    fn pom_error_is_send_sync_static_error() {
        assert_send_sync_error::<PomError>();
    }

    #[test]
    fn xml_syntax_display_includes_position_when_present() {
        let err = PomError::XmlSyntax {
            line: Some(3),
            column: Some(12),
            message: "unexpected EOF".to_string(),
        };
        let rendered = err.to_string();
        assert!(
            rendered.contains("line 3, column 12"),
            "unexpected display: {}",
            rendered
        );
        assert!(rendered.contains("unexpected EOF"), "unexpected display: {}", rendered);
    }
}
