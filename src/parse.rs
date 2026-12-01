use std::convert::TryFrom;
use std::io::Read;

use xml::common::Position;
use xml::reader::{EventReader, XmlEvent};
use xml::ParserConfig;

use crate::{PomError, Project};

/// Hard limits applied when reading and parsing Maven POM XML documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseLimits {
    /// Maximum allowed input size in bytes.
    pub max_bytes: u64,
    /// Maximum allowed XML element nesting depth.
    pub max_depth: usize,
    /// Maximum allowed total number of XML elements.
    pub max_elements: usize,
    /// Maximum allowed number of attributes on a single XML element.
    pub max_attributes: usize,
    /// Maximum allowed length of a single XML attribute value in bytes.
    pub max_attribute_length: usize,
    /// Maximum allowed length of a single XML character-data chunk in bytes.
    pub max_data_length: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_bytes: 10 * 1024 * 1024, // 10 MiB
            max_depth: 128,
            max_elements: 100_000,
            max_attributes: 256,
            max_attribute_length: 1024 * 1024, // 1 MiB
            max_data_length: 1024 * 1024,      // 1 MiB
        }
    }
}

/// Parses a Maven POM XML string using [`ParseLimits::default()`].
pub fn parse_str(input: &str) -> Result<Project, PomError> {
    parse_str_with_limits(input, &ParseLimits::default())
}

/// Parses a Maven POM XML string enforcing the given [`ParseLimits`].
pub fn parse_str_with_limits(input: &str, limits: &ParseLimits) -> Result<Project, PomError> {
    if (input.len() as u64) > limits.max_bytes {
        return Err(PomError::SizeLimitExceeded {
            limit: limits.max_bytes,
        });
    }

    let input = crate::encoding::strip_utf8_bom(input);

    validate_xml(input, limits)?;

    serde_xml_rs::from_str(input).map_err(|err| PomError::XmlSyntax {
        line: None,
        column: None,
        message: err.to_string(),
    })
}

/// Reads and parses a Maven POM XML document from `reader`, enforcing [`ParseLimits`].
pub fn parse_reader<R: Read>(reader: R, limits: &ParseLimits) -> Result<Project, PomError> {
    let mut buf = Vec::new();
    reader.take(limits.max_bytes.saturating_add(1)).read_to_end(&mut buf)?;

    if (buf.len() as u64) > limits.max_bytes {
        return Err(PomError::SizeLimitExceeded {
            limit: limits.max_bytes,
        });
    }

    let max_decoded_bytes = usize::try_from(limits.max_bytes).unwrap_or(usize::MAX);
    let input = crate::encoding::decode_xml_bytes(&buf, max_decoded_bytes)?;
    parse_str_with_limits(&input, limits)
}

fn validate_xml(input: &str, limits: &ParseLimits) -> Result<(), PomError> {
    let mut config = ParserConfig::new();
    config.max_attributes = limits.max_attributes;
    config.max_attribute_length = limits.max_attribute_length;
    config.max_data_length = limits.max_data_length;

    let reader = EventReader::new_with_config(input.as_bytes(), config);
    let mut depth: usize = 0;
    let mut elements: usize = 0;

    for event in reader {
        match event {
            Ok(XmlEvent::StartElement { .. }) => {
                depth = depth.saturating_add(1);
                if depth > limits.max_depth {
                    return Err(PomError::DepthLimitExceeded {
                        limit: limits.max_depth,
                    });
                }

                elements = elements.saturating_add(1);
                if elements > limits.max_elements {
                    return Err(PomError::ElementLimitExceeded {
                        limit: limits.max_elements,
                    });
                }
            },
            Ok(XmlEvent::EndElement { .. }) => {
                depth = depth.saturating_sub(1);
            },
            Ok(_) => {},
            Err(err) => {
                let pos = err.position();
                let line = usize::try_from(pos.row).ok().and_then(|r| r.checked_add(1));
                let column = usize::try_from(pos.column).ok().and_then(|c| c.checked_add(1));
                return Err(PomError::XmlSyntax {
                    line,
                    column,
                    message: err.msg().to_string(),
                });
            },
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_reader, parse_str, parse_str_with_limits, ParseLimits};
    use crate::PomError;

    const MINIMAL_POM: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.example</groupId>
  <artifactId>demo</artifactId>
  <version>1.0.0</version>
</project>
"#;

    #[test]
    fn parse_str_parses_valid_pom() {
        let project = parse_str(MINIMAL_POM).expect("minimal POM should parse");
        assert_eq!(project.group_id.as_deref(), Some("org.example"));
        assert_eq!(project.artifact_id, "demo");
        assert_eq!(project.version.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn parse_reader_parses_valid_pom() {
        let project =
            parse_reader(MINIMAL_POM.as_bytes(), &ParseLimits::default()).expect("minimal POM reader should parse");
        assert_eq!(project.group_id.as_deref(), Some("org.example"));
        assert_eq!(project.artifact_id, "demo");
        assert_eq!(project.version.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn parse_str_with_limits_rejects_oversized_input() {
        let limits = ParseLimits {
            max_bytes: 16,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(MINIMAL_POM, &limits).expect_err("oversized string should fail");
        match err {
            PomError::SizeLimitExceeded { limit } => assert_eq!(limit, 16),
            other => panic!("expected SizeLimitExceeded, got {:?}", other),
        }
    }

    #[test]
    fn parse_reader_rejects_oversized_input() {
        let limits = ParseLimits {
            max_bytes: 16,
            ..ParseLimits::default()
        };
        let err = parse_reader(MINIMAL_POM.as_bytes(), &limits).expect_err("oversized reader should fail");
        match err {
            PomError::SizeLimitExceeded { limit } => assert_eq!(limit, 16),
            other => panic!("expected SizeLimitExceeded, got {:?}", other),
        }
    }

    #[test]
    fn parse_str_with_limits_allows_exact_size_boundary() {
        let limits = ParseLimits {
            max_bytes: MINIMAL_POM.len() as u64,
            ..ParseLimits::default()
        };
        let project = parse_str_with_limits(MINIMAL_POM, &limits).expect("exact max_bytes boundary should succeed");
        assert_eq!(project.artifact_id, "demo");
    }

    #[test]
    fn parse_str_with_limits_rejects_excessive_depth() {
        let deep_xml = "<project><a><b><c/></b></a></project>";
        let limits = ParseLimits {
            max_depth: 3,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(deep_xml, &limits).expect_err("excessive nesting depth should fail");
        match err {
            PomError::DepthLimitExceeded { limit } => assert_eq!(limit, 3),
            other => panic!("expected DepthLimitExceeded, got {:?}", other),
        }
    }

    #[test]
    fn parse_str_with_limits_rejects_excessive_elements() {
        let limits = ParseLimits {
            max_elements: 3,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(MINIMAL_POM, &limits).expect_err("excessive element count should fail");
        match err {
            PomError::ElementLimitExceeded { limit } => assert_eq!(limit, 3),
            other => panic!("expected ElementLimitExceeded, got {:?}", other),
        }
    }

    #[test]
    fn parse_reader_rejects_invalid_utf8() {
        let invalid: &[u8] = &[0x80, 0x81, 0x82];
        let err = parse_reader(invalid, &ParseLimits::default()).expect_err("invalid UTF-8 should fail");
        match err {
            PomError::InvalidUtf8(_) => {},
            other => panic!("expected InvalidUtf8, got {:?}", other),
        }
    }

    #[test]
    fn parse_str_reports_line_and_column_on_malformed_xml() {
        let malformed = "<project>\n  <groupId>org.example</artifactId>\n</project>";
        let err = parse_str(malformed).expect_err("malformed XML should fail");
        match err {
            PomError::XmlSyntax { line, column, message } => {
                assert_eq!(line, Some(2));
                assert!(column.is_some(), "expected column number, got None");
                assert!(!message.is_empty(), "expected non-empty error message");
            },
            other => panic!("expected XmlSyntax, got {:?}", other),
        }
    }
}
