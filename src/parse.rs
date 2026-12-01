use std::convert::TryFrom;
use std::io::Read;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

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

    let mut project: Project = quick_xml::de::from_str(input).map_err(|err| PomError::XmlSyntax {
        line: None,
        column: None,
        message: err.to_string(),
    })?;

    normalize_project(&mut project);

    Ok(project)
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

/// Computes 1-based `(line, column)` from a byte offset within `input`.
fn byte_offset_to_line_col(input: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(input.len());
    // Ensure we slice on a valid UTF-8 char boundary.
    let mut boundary = clamped;
    while boundary > 0 && !input.is_char_boundary(boundary) {
        boundary -= 1;
    }

    let prefix = &input[..boundary];
    let mut line: usize = 1;
    let mut col: usize = 1;
    for ch in prefix.chars() {
        if ch == '\n' {
            line = line.saturating_add(1);
            col = 1;
        } else {
            col = col.saturating_add(1);
        }
    }
    (line, col)
}

fn validate_attributes(
    elem: &BytesStart<'_>,
    input: &str,
    error_pos: usize,
    limits: &ParseLimits,
) -> Result<(), PomError> {
    let mut attr_count: usize = 0;
    for attr_res in elem.attributes() {
        let attr = attr_res.map_err(|err| {
            let (line, column) = byte_offset_to_line_col(input, error_pos);
            PomError::XmlSyntax {
                line: Some(line),
                column: Some(column),
                message: err.to_string(),
            }
        })?;
        attr_count = attr_count.saturating_add(1);
        if attr_count > limits.max_attributes {
            let (line, column) = byte_offset_to_line_col(input, error_pos);
            return Err(PomError::XmlSyntax {
                line: Some(line),
                column: Some(column),
                message: format!("XML attribute count exceeds maximum of {}", limits.max_attributes),
            });
        }
        if attr.value.len() > limits.max_attribute_length {
            let (line, column) = byte_offset_to_line_col(input, error_pos);
            return Err(PomError::XmlSyntax {
                line: Some(line),
                column: Some(column),
                message: format!(
                    "XML attribute value length exceeds maximum of {} bytes",
                    limits.max_attribute_length
                ),
            });
        }
    }
    Ok(())
}

fn validate_xml(input: &str, limits: &ParseLimits) -> Result<(), PomError> {
    let mut reader = Reader::from_str(input);
    let mut depth: usize = 0;
    let mut elements: usize = 0;
    let mut current_data_len: usize = 0;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref elem)) => {
                current_data_len = 0;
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

                let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                validate_attributes(elem, input, pos, limits)?;
            },
            Ok(Event::Empty(ref elem)) => {
                current_data_len = 0;
                let empty_depth = depth.saturating_add(1);
                if empty_depth > limits.max_depth {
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

                let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                validate_attributes(elem, input, pos, limits)?;
            },
            Ok(Event::End(_)) => {
                current_data_len = 0;
                depth = depth.saturating_sub(1);
            },
            Ok(Event::Text(ref text)) => {
                current_data_len = current_data_len.saturating_add(text.len());
                if current_data_len > limits.max_data_length {
                    let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                    let (line, column) = byte_offset_to_line_col(input, pos);
                    return Err(PomError::XmlSyntax {
                        line: Some(line),
                        column: Some(column),
                        message: format!(
                            "XML text data length exceeds maximum of {} bytes",
                            limits.max_data_length
                        ),
                    });
                }
            },
            Ok(Event::CData(ref cdata)) => {
                current_data_len = current_data_len.saturating_add(cdata.len());
                if current_data_len > limits.max_data_length {
                    let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                    let (line, column) = byte_offset_to_line_col(input, pos);
                    return Err(PomError::XmlSyntax {
                        line: Some(line),
                        column: Some(column),
                        message: format!("XML CDATA length exceeds maximum of {} bytes", limits.max_data_length),
                    });
                }
            },
            Ok(Event::GeneralRef(ref entity)) => {
                let decoded_len = match entity.resolve_char_ref() {
                    Ok(Some(ch)) => ch.len_utf8(),
                    Ok(None) => match entity.as_ref() {
                        "amp" | "lt" | "gt" | "quot" | "apos" => 1,
                        other => other.len(),
                    },
                    Err(err) => {
                        let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                        let (line, column) = byte_offset_to_line_col(input, pos);
                        return Err(PomError::XmlSyntax {
                            line: Some(line),
                            column: Some(column),
                            message: err.to_string(),
                        });
                    },
                };
                current_data_len = current_data_len.saturating_add(decoded_len);
                if current_data_len > limits.max_data_length {
                    let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                    let (line, column) = byte_offset_to_line_col(input, pos);
                    return Err(PomError::XmlSyntax {
                        line: Some(line),
                        column: Some(column),
                        message: format!(
                            "XML text data length exceeds maximum of {} bytes",
                            limits.max_data_length
                        ),
                    });
                }
            },
            Ok(Event::Eof) => {
                if depth > 0 {
                    let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                    let (line, column) = byte_offset_to_line_col(input, pos);
                    return Err(PomError::XmlSyntax {
                        line: Some(line),
                        column: Some(column),
                        message: String::from("unexpected EOF: unclosed XML element"),
                    });
                }
                break;
            },
            Ok(_) => {},
            Err(err) => {
                let pos = usize::try_from(reader.error_position()).unwrap_or(input.len());
                let (line, column) = byte_offset_to_line_col(input, pos);
                return Err(PomError::XmlSyntax {
                    line: Some(line),
                    column: Some(column),
                    message: err.to_string(),
                });
            },
        }
    }

    Ok(())
}

fn trim_in_place(value: &mut String) {
    let trimmed = value.trim();
    if trimmed.len() != value.len() {
        *value = trimmed.to_owned();
    }
}

fn trim_opt(value: &mut Option<String>) {
    if let Some(s) = value.as_mut() {
        trim_in_place(s);
    }
}

fn normalize_dependencies(deps: &mut crate::Dependencies) {
    for dep in &mut deps.dependencies {
        trim_in_place(&mut dep.group_id);
        trim_in_place(&mut dep.artifact_id);
        trim_opt(&mut dep.version);
        trim_opt(&mut dep.dtype);
        trim_opt(&mut dep.scope);
        trim_opt(&mut dep.classifier);
        trim_opt(&mut dep.system_path);
        if let Some(exclusions) = dep.exclusions.as_mut() {
            for excl in &mut exclusions.exclusions {
                trim_in_place(&mut excl.group_id);
                trim_in_place(&mut excl.artifact_id);
            }
        }
    }
}

fn normalize_plugins(plugins: &mut crate::Plugins) {
    for plugin in &mut plugins.plugins {
        trim_in_place(&mut plugin.group_id);
        trim_in_place(&mut plugin.artifact_id);
        trim_opt(&mut plugin.version);
        if let Some(deps) = plugin.dependencies.as_mut() {
            normalize_dependencies(deps);
        }
        if let Some(executions) = plugin.executions.as_mut() {
            for exec in &mut executions.executions {
                trim_opt(&mut exec.id);
                trim_opt(&mut exec.phase);
                if let Some(goals) = exec.goals.as_mut() {
                    for goal in &mut goals.goals {
                        trim_in_place(goal);
                    }
                }
            }
        }
    }
}

fn normalize_build(build: &mut crate::Build) {
    trim_opt(&mut build.default_goal);
    trim_opt(&mut build.directory);
    trim_opt(&mut build.final_name);
    if let Some(extensions) = build.extensions.as_mut() {
        for ext in &mut extensions.extensions {
            trim_in_place(&mut ext.group_id);
            trim_in_place(&mut ext.artifact_id);
            trim_opt(&mut ext.version);
        }
    }
    if let Some(pm) = build.plugin_management.as_mut() {
        if let Some(plugins) = pm.plugins.as_mut() {
            normalize_plugins(plugins);
        }
    }
    if let Some(plugins) = build.plugins.as_mut() {
        normalize_plugins(plugins);
    }
}

fn normalize_modules(modules: &mut crate::Modules) {
    for module in &mut modules.modules {
        trim_in_place(module);
    }
}

fn normalize_properties(properties: &mut std::collections::HashMap<String, String>) {
    for value in properties.values_mut() {
        trim_in_place(value);
    }
}

fn normalize_project(project: &mut Project) {
    trim_in_place(&mut project.model_version);
    trim_opt(&mut project.group_id);
    trim_in_place(&mut project.artifact_id);
    trim_opt(&mut project.version);
    trim_opt(&mut project.packaging);
    trim_opt(&mut project.inception_year);
    normalize_properties(&mut project.properties);

    if let Some(developers) = project.developers.as_mut() {
        for dev in &mut developers.developers {
            normalize_properties(&mut dev.properties);
        }
    }

    if let Some(contributors) = project.contributors.as_mut() {
        for contributor in &mut contributors.contributors {
            normalize_properties(&mut contributor.properties);
        }
    }

    if let Some(parent) = project.parent.as_mut() {
        trim_in_place(&mut parent.group_id);
        trim_in_place(&mut parent.artifact_id);
        trim_opt(&mut parent.version);
        trim_opt(&mut parent.relative_path);
    }

    if let Some(deps) = project.dependencies.as_mut() {
        normalize_dependencies(deps);
    }

    if let Some(dm) = project.dependency_management.as_mut() {
        if let Some(deps) = dm.dependencies.as_mut() {
            normalize_dependencies(deps);
        }
    }

    if let Some(build) = project.build.as_mut() {
        normalize_build(build);
    }

    if let Some(modules) = project.modules.as_mut() {
        normalize_modules(modules);
    }

    if let Some(profiles) = project.profiles.as_mut() {
        for profile in &mut profiles.profiles {
            trim_opt(&mut profile.id);
            normalize_properties(&mut profile.properties);
            if let Some(deps) = profile.dependencies.as_mut() {
                normalize_dependencies(deps);
            }
            if let Some(dm) = profile.dependency_management.as_mut() {
                if let Some(deps) = dm.dependencies.as_mut() {
                    normalize_dependencies(deps);
                }
            }
            if let Some(build) = profile.build.as_mut() {
                normalize_build(build);
            }
            if let Some(modules) = profile.modules.as_mut() {
                normalize_modules(modules);
            }
        }
    }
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

    #[test]
    fn parse_str_trims_multiline_coordinates_and_fields() {
        let xml = r#"<project>
  <modelVersion>
    4.0.0
  </modelVersion>
  <groupId>
    com.example
  </groupId>
  <artifactId>
    my-lib
  </artifactId>
  <version>
    1.2.3
  </version>
  <dependencies>
    <dependency>
      <groupId>
        org.dep
      </groupId>
      <artifactId>
        dep-lib
      </artifactId>
      <version>
        2.0.0
      </version>
      <scope>
        test
      </scope>
    </dependency>
  </dependencies>
</project>"#;

        let project = parse_str(xml).expect("multiline POM should parse");
        assert_eq!(project.model_version, "4.0.0");
        assert_eq!(project.group_id.as_deref(), Some("com.example"));
        assert_eq!(project.artifact_id, "my-lib");
        assert_eq!(project.version.as_deref(), Some("1.2.3"));
        let dep = &project.dependencies.expect("dependencies should be Some").dependencies[0];
        assert_eq!(dep.group_id, "org.dep");
        assert_eq!(dep.artifact_id, "dep-lib");
        assert_eq!(dep.version.as_deref(), Some("2.0.0"));
        assert_eq!(dep.scope.as_deref(), Some("test"));
    }

    #[test]
    fn parse_str_coalesces_inline_comment_inside_version() {
        let xml = r#"<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>commented</artifactId>
  <version>1.0<!-- patch -->.0</version>
</project>"#;

        let project = parse_str(xml).expect("POM with inline comment inside version should parse");
        assert_eq!(project.version.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn parse_str_with_limits_rejects_excessive_attributes_and_data() {
        let many_attrs =
            r#"<project a="1" b="2" c="3"><modelVersion>4.0.0</modelVersion><artifactId>x</artifactId></project>"#;
        let limits = ParseLimits {
            max_attributes: 2,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(many_attrs, &limits).expect_err("excessive attributes should fail");
        assert!(
            matches!(err, PomError::XmlSyntax { .. }),
            "expected XmlSyntax, got {:?}",
            err
        );

        let long_attr =
            r#"<project a="1234567890"><modelVersion>4.0.0</modelVersion><artifactId>x</artifactId></project>"#;
        let limits = ParseLimits {
            max_attribute_length: 5,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(long_attr, &limits).expect_err("oversized attribute should fail");
        assert!(
            matches!(err, PomError::XmlSyntax { .. }),
            "expected XmlSyntax, got {:?}",
            err
        );

        let long_data =
            r#"<project><modelVersion>4.0.0</modelVersion><artifactId>12345<!-- c -->67890</artifactId></project>"#;
        let limits = ParseLimits {
            max_data_length: 8,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(long_data, &limits).expect_err("oversized split text data should fail");
        assert!(
            matches!(err, PomError::XmlSyntax { .. }),
            "expected XmlSyntax, got {:?}",
            err
        );
    }

    #[test]
    fn parse_str_trims_project_and_profile_property_values() {
        let xml = r#"<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>prop-trim</artifactId>
  <properties>
    <dep.group>
      org.example
    </dep.group>
  </properties>
  <profiles>
    <profile>
      <id>default-prof</id>
      <activation>
        <activeByDefault>true</activeByDefault>
      </activation>
      <properties>
        <prof.group> org.profile </prof.group>
      </properties>
    </profile>
  </profiles>
</project>"#;

        let project = parse_str(xml).expect("POM with padded property values should parse");
        assert_eq!(
            project.properties.get("dep.group").map(String::as_str),
            Some("org.example")
        );
        let profile = &project.profiles.as_ref().expect("profiles should be Some").profiles[0];
        assert_eq!(
            profile.properties.get("prof.group").map(String::as_str),
            Some("org.profile")
        );

        let ctx = crate::PropertyContext::from_project(&project);
        let limits = crate::InterpolationLimits::default();
        assert_eq!(
            ctx.resolve("${dep.group}", &limits)
                .expect("project property should resolve")
                .as_ref(),
            "org.example"
        );
        assert_eq!(
            ctx.resolve("${prof.group}", &limits)
                .expect("profile property should resolve")
                .as_ref(),
            "org.profile"
        );
    }

    #[test]
    fn parse_str_with_limits_counts_general_ref_toward_max_data_length() {
        // 10 repeated `&#120;` character references decode to 10 ASCII bytes ("xxxxxxxxxx").
        let xml = r#"<project>
  <modelVersion>4.0.0</modelVersion>
  <artifactId>&#120;&#120;&#120;&#120;&#120;&#120;&#120;&#120;&#120;&#120;</artifactId>
</project>"#;
        let limits = ParseLimits {
            max_data_length: 8,
            ..ParseLimits::default()
        };
        let err = parse_str_with_limits(xml, &limits)
            .expect_err("repeated character references exceeding max_data_length must fail");
        assert!(
            matches!(err, PomError::XmlSyntax { .. }),
            "expected XmlSyntax, got {:?}",
            err
        );
    }
}
