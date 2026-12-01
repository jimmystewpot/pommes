use std::borrow::Cow;
use std::collections::HashMap;

use crate::Project;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterpolationLimits {
    pub max_depth: usize,
    pub max_output_len: usize,
    pub max_expansions: usize,
}

impl Default for InterpolationLimits {
    fn default() -> Self {
        Self {
            max_depth: 16,
            max_output_len: 64 * 1024,
            max_expansions: 1_024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InterpolationError {
    #[error("cyclic Maven property reference detected involving '{property}'")]
    CyclicProperty { property: String },
    #[error("Maven property interpolation exceeded maximum depth of {limit}")]
    MaxDepthExceeded { limit: usize },
    #[error("Maven property interpolation exceeded maximum output length of {limit} bytes")]
    MaxOutputLengthExceeded { limit: usize },
    #[error("Maven property interpolation exceeded maximum expansion count of {limit}")]
    MaxExpansionsExceeded { limit: usize },
}

#[derive(Debug)]
pub struct PropertyContext<'a> {
    properties: HashMap<&'a str, &'a str>,
}

fn push_checked(output: &mut String, chunk: &str, max_output_len: usize) -> Result<(), InterpolationError> {
    if output.len().saturating_add(chunk.len()) > max_output_len {
        return Err(InterpolationError::MaxOutputLengthExceeded { limit: max_output_len });
    }
    output.push_str(chunk);
    Ok(())
}

impl<'a> PropertyContext<'a> {
    #[must_use]
    pub fn from_project(project: &'a Project) -> Self {
        let mut properties = HashMap::with_capacity(project.properties.len().saturating_add(9));

        for (key, value) in &project.properties {
            properties.insert(key.as_str(), value.as_str());
        }

        if let Some(profiles) = &project.profiles {
            for profile in &profiles.profiles {
                if profile
                    .activation
                    .as_ref()
                    .and_then(|activation| activation.active_by_default)
                    .unwrap_or(false)
                {
                    for (key, value) in &profile.properties {
                        properties.insert(key.as_str(), value.as_str());
                    }
                }
            }
        }

        if let Some(group_id) = project
            .group_id
            .as_deref()
            .or_else(|| project.parent.as_ref().map(|parent| parent.group_id.as_str()))
        {
            properties.insert("project.groupId", group_id);
            properties.insert("pom.groupId", group_id);
        }

        properties.insert("project.artifactId", project.artifact_id.as_str());
        properties.insert("pom.artifactId", project.artifact_id.as_str());

        if let Some(version) = project
            .version
            .as_deref()
            .or_else(|| project.parent.as_ref().and_then(|parent| parent.version.as_deref()))
        {
            properties.insert("project.version", version);
            properties.insert("pom.version", version);
        }

        if let Some(parent) = &project.parent {
            properties.insert("project.parent.groupId", parent.group_id.as_str());
            properties.insert("project.parent.artifactId", parent.artifact_id.as_str());
            if let Some(version) = parent.version.as_deref() {
                properties.insert("project.parent.version", version);
            }
        }

        Self { properties }
    }

    /// Resolves `${...}` Maven property placeholders in `input` within `limits`.
    ///
    /// # Errors
    ///
    /// Returns [`InterpolationError::CyclicProperty`] if a cyclic property reference is
    /// encountered, [`InterpolationError::MaxDepthExceeded`] if nested expansion exceeds
    /// `limits.max_depth`, [`InterpolationError::MaxExpansionsExceeded`] if total property
    /// expansions exceed `limits.max_expansions`, or
    /// [`InterpolationError::MaxOutputLengthExceeded`] if the output exceeds
    /// `limits.max_output_len` bytes.
    pub fn resolve<'b>(
        &self,
        input: &'b str,
        limits: &InterpolationLimits,
    ) -> Result<Cow<'b, str>, InterpolationError> {
        if !input.contains("${") {
            if input.len() > limits.max_output_len {
                return Err(InterpolationError::MaxOutputLengthExceeded {
                    limit: limits.max_output_len,
                });
            }
            return Ok(Cow::Borrowed(input));
        }

        let mut output = String::with_capacity(input.len().min(limits.max_output_len));
        let mut active = Vec::new();
        let mut expansions = 0;
        self.resolve_into(input, 0, &mut expansions, &mut active, &mut output, limits)?;
        Ok(Cow::Owned(output))
    }

    fn resolve_into<'k>(
        &'k self,
        input: &'k str,
        depth: usize,
        expansions: &mut usize,
        active: &mut Vec<&'k str>,
        output: &mut String,
        limits: &InterpolationLimits,
    ) -> Result<(), InterpolationError> {
        let mut rest = input;

        while let Some(start) = rest.find("${") {
            push_checked(output, &rest[..start], limits.max_output_len)?;

            let after_open = &rest[start + 2..];
            let Some(end) = after_open.find('}') else {
                push_checked(output, &rest[start..], limits.max_output_len)?;
                return Ok(());
            };

            let key = &after_open[..end];
            if key.is_empty() {
                push_checked(output, "${}", limits.max_output_len)?;
            } else if let Some(&value) = self.properties.get(key) {
                if active.contains(&key) {
                    return Err(InterpolationError::CyclicProperty {
                        property: key.to_owned(),
                    });
                }
                if depth.saturating_add(1) > limits.max_depth {
                    return Err(InterpolationError::MaxDepthExceeded {
                        limit: limits.max_depth,
                    });
                }
                if *expansions >= limits.max_expansions {
                    return Err(InterpolationError::MaxExpansionsExceeded {
                        limit: limits.max_expansions,
                    });
                }
                *expansions += 1;

                active.push(key);
                let result = self.resolve_into(value, depth + 1, expansions, active, output, limits);
                active.pop();
                result?;
            } else {
                push_checked(output, &rest[start..=(start + 2 + end)], limits.max_output_len)?;
            }

            rest = &after_open[end + 1..];
        }

        push_checked(output, rest, limits.max_output_len)
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::HashMap;

    use super::*;
    use crate::{Activation, Parent, Profile, Profiles};

    fn sample_project() -> Project {
        let mut properties = HashMap::new();
        properties.insert(String::from("custom.group"), String::from("org.custom"));
        properties.insert(String::from("revision"), String::from("2.5.0-SNAPSHOT"));
        properties.insert(String::from("sha1"), String::from("-abc1234"));
        properties.insert(String::from("changelist"), String::from("-rc1"));

        Project {
            model_version: String::from("4.0.0"),
            group_id: Some(String::from("com.example")),
            artifact_id: String::from("demo-app"),
            version: Some(String::from("1.2.3")),
            parent: Some(Parent {
                group_id: String::from("com.example.parent"),
                artifact_id: String::from("parent-pom"),
                version: Some(String::from("9.0.0")),
                relative_path: None,
            }),
            properties,
            ..Project::default()
        }
    }

    #[test]
    fn plain_string_returns_borrowed_without_allocation() {
        let project = sample_project();
        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        let resolved = ctx
            .resolve("org.apache.commons", &limits)
            .expect("plain string should resolve");
        assert!(
            matches!(resolved, Cow::Borrowed("org.apache.commons")),
            "expected Cow::Borrowed, got {:?}",
            resolved
        );
    }

    #[test]
    fn builtin_project_and_parent_properties_resolve() {
        let project = sample_project();
        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        assert_eq!(
            ctx.resolve("${project.groupId}", &limits).expect("resolve groupId"),
            "com.example"
        );
        assert_eq!(
            ctx.resolve("${project.artifactId}", &limits)
                .expect("resolve artifactId"),
            "demo-app"
        );
        assert_eq!(
            ctx.resolve("${project.version}", &limits).expect("resolve version"),
            "1.2.3"
        );
        assert_eq!(
            ctx.resolve("${project.parent.groupId}", &limits)
                .expect("resolve parent.groupId"),
            "com.example.parent"
        );
        assert_eq!(
            ctx.resolve("${project.parent.artifactId}", &limits)
                .expect("resolve parent.artifactId"),
            "parent-pom"
        );
        assert_eq!(
            ctx.resolve("${project.parent.version}", &limits)
                .expect("resolve parent.version"),
            "9.0.0"
        );
    }

    #[test]
    fn project_group_id_and_version_inherit_from_parent() {
        let project = Project {
            model_version: String::from("4.0.0"),
            group_id: None,
            artifact_id: String::from("child-mod"),
            version: None,
            parent: Some(Parent {
                group_id: String::from("com.example.parent"),
                artifact_id: String::from("parent-pom"),
                version: Some(String::from("4.5.6")),
                relative_path: None,
            }),
            ..Project::default()
        };
        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        assert_eq!(
            ctx.resolve("${project.groupId}", &limits)
                .expect("inherited groupId should resolve"),
            "com.example.parent"
        );
        assert_eq!(
            ctx.resolve("${project.version}", &limits)
                .expect("inherited version should resolve"),
            "4.5.6"
        );
    }

    #[test]
    fn legacy_pom_aliases_resolve() {
        let project = sample_project();
        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        assert_eq!(
            ctx.resolve("${pom.groupId}", &limits).expect("resolve pom.groupId"),
            "com.example"
        );
        assert_eq!(
            ctx.resolve("${pom.artifactId}", &limits)
                .expect("resolve pom.artifactId"),
            "demo-app"
        );
        assert_eq!(
            ctx.resolve("${pom.version}", &limits).expect("resolve pom.version"),
            "1.2.3"
        );
    }

    #[test]
    fn custom_ci_friendly_and_active_profile_properties_resolve() {
        let mut project = sample_project();
        let mut active_props = HashMap::new();
        active_props.insert(String::from("profile.prop"), String::from("from-active-profile"));
        let mut inactive_props = HashMap::new();
        inactive_props.insert(String::from("inactive.prop"), String::from("should-not-resolve"));

        project.profiles = Some(Profiles {
            profiles: vec![
                Profile {
                    id: Some(String::from("active")),
                    activation: Some(Activation {
                        active_by_default: Some(true),
                    }),
                    properties: active_props,
                    ..Profile::default()
                },
                Profile {
                    id: Some(String::from("inactive")),
                    activation: Some(Activation {
                        active_by_default: Some(false),
                    }),
                    properties: inactive_props,
                    ..Profile::default()
                },
            ],
        });

        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        assert_eq!(
            ctx.resolve("${custom.group}", &limits).expect("resolve custom.group"),
            "org.custom"
        );
        assert_eq!(
            ctx.resolve("${revision}${sha1}${changelist}", &limits)
                .expect("resolve CI-friendly properties"),
            "2.5.0-SNAPSHOT-abc1234-rc1"
        );
        assert_eq!(
            ctx.resolve("${profile.prop}", &limits)
                .expect("resolve active profile property"),
            "from-active-profile"
        );
        assert_eq!(
            ctx.resolve("${inactive.prop}", &limits)
                .expect("inactive profile property stays verbatim"),
            "${inactive.prop}"
        );
    }

    #[test]
    fn nested_property_chains_resolve() {
        let mut project = Project::default();
        project
            .properties
            .insert(String::from("a"), String::from("prefix-${b}-suffix"));
        project.properties.insert(String::from("b"), String::from("${c}"));
        project.properties.insert(String::from("c"), String::from("leaf"));

        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        assert_eq!(
            ctx.resolve("${a}", &limits).expect("nested chain should resolve"),
            "prefix-leaf-suffix"
        );
    }

    #[test]
    fn direct_and_indirect_cycles_return_cyclic_property_error() {
        let mut direct_proj = Project::default();
        direct_proj.properties.insert(String::from("a"), String::from("${a}"));
        let direct_ctx = PropertyContext::from_project(&direct_proj);
        let limits = InterpolationLimits::default();

        let err = direct_ctx.resolve("${a}", &limits).expect_err("direct cycle must fail");
        assert_eq!(
            err,
            InterpolationError::CyclicProperty {
                property: String::from("a"),
            }
        );

        let mut indirect_proj = Project::default();
        indirect_proj.properties.insert(String::from("a"), String::from("${b}"));
        indirect_proj.properties.insert(String::from("b"), String::from("${a}"));
        let indirect_ctx = PropertyContext::from_project(&indirect_proj);

        let err = indirect_ctx
            .resolve("${a}", &limits)
            .expect_err("indirect cycle must fail");
        assert_eq!(
            err,
            InterpolationError::CyclicProperty {
                property: String::from("a"),
            }
        );
    }

    #[test]
    fn deep_chain_exceeding_max_depth_returns_error() {
        let mut project = Project::default();
        project.properties.insert(String::from("p0"), String::from("${p1}"));
        project.properties.insert(String::from("p1"), String::from("${p2}"));
        project.properties.insert(String::from("p2"), String::from("${p3}"));
        project.properties.insert(String::from("p3"), String::from("done"));

        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits {
            max_depth: 3,
            max_output_len: 1024,
            ..InterpolationLimits::default()
        };

        let err = ctx
            .resolve("${p0}", &limits)
            .expect_err("chain deeper than max_depth must fail");
        assert_eq!(err, InterpolationError::MaxDepthExceeded { limit: 3 });

        let deeper_limits = InterpolationLimits {
            max_depth: 4,
            max_output_len: 1024,
            ..InterpolationLimits::default()
        };
        assert_eq!(
            ctx.resolve("${p0}", &deeper_limits)
                .expect("chain within max_depth should succeed"),
            "done"
        );
    }

    #[test]
    fn exponential_blowup_exceeding_max_output_len_returns_error() {
        let mut project = Project::default();
        project
            .properties
            .insert(String::from("p0"), String::from("${p1}${p1}"));
        project
            .properties
            .insert(String::from("p1"), String::from("${p2}${p2}"));
        project
            .properties
            .insert(String::from("p2"), String::from("${p3}${p3}"));
        project
            .properties
            .insert(String::from("p3"), String::from("${p4}${p4}"));
        project
            .properties
            .insert(String::from("p4"), String::from("0123456789abcdef"));

        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits {
            max_depth: 16,
            max_output_len: 128,
            ..InterpolationLimits::default()
        };

        let err = ctx
            .resolve("${p0}", &limits)
            .expect_err("exponential blowup must fail with MaxOutputLengthExceeded");
        assert_eq!(err, InterpolationError::MaxOutputLengthExceeded { limit: 128 });
    }

    #[test]
    fn unclosed_empty_and_unresolved_placeholders_remain_verbatim() {
        let project = sample_project();
        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        assert_eq!(
            ctx.resolve("before-${unclosed", &limits)
                .expect("unclosed placeholder should not fail"),
            "before-${unclosed"
        );
        assert_eq!(
            ctx.resolve("empty-${}-here", &limits)
                .expect("empty placeholder should not fail"),
            "empty-${}-here"
        );
        assert_eq!(
            ctx.resolve("${missing}", &limits)
                .expect("unresolved placeholder should remain verbatim"),
            "${missing}"
        );
    }

    #[test]
    fn plain_string_exceeding_max_output_len_returns_error() {
        let project = sample_project();
        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits {
            max_output_len: 1,
            ..InterpolationLimits::default()
        };

        let err = ctx
            .resolve("abcd", &limits)
            .expect_err("plain string exceeding max_output_len must fail");
        assert_eq!(err, InterpolationError::MaxOutputLengthExceeded { limit: 1 });
    }

    #[test]
    fn empty_string_expansion_dag_exceeding_max_expansions_returns_error() {
        let mut project = Project::default();
        for idx in 0..8 {
            let next_ref = format!("${{p{}}}", idx + 1);
            project.properties.insert(format!("p{}", idx), next_ref.repeat(10));
        }
        project.properties.insert(String::from("p8"), String::new());

        let ctx = PropertyContext::from_project(&project);
        let limits = InterpolationLimits::default();

        let err = ctx
            .resolve("${p0}", &limits)
            .expect_err("empty-string exponential DAG must fail with MaxExpansionsExceeded");
        assert_eq!(
            err,
            InterpolationError::MaxExpansionsExceeded {
                limit: limits.max_expansions,
            }
        );
    }
}
