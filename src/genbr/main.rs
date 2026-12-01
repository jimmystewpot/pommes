use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Parser;

use pommes::Project;

const MAX_POM_BYTES: u64 = 10 * 1024 * 1024;

type ArtifactList = Vec<(String, String)>;
type ModuleErrors = Vec<(String, String)>;

#[derive(Debug, Parser)]
struct CliOptions {
    /// Module root paths to consider for dependency resolution
    modules: Vec<String>,
    /// Include dependencies with "test" scope
    #[arg(long, short = 't')]
    with_tests: bool,
    /// Additionally write dependencies to '.mvn-genbr' file
    #[arg(long, short = 'w')]
    write_to_file: bool,
}

fn write_output_file(path: &Path, output: &str) -> Result<(), String> {
    fs::write(path, output).map_err(|error| format!("Failed to write results to file '{}': {}", path.display(), error))
}

fn read_pom_bounded(path: &Path, max_bytes: u64) -> Result<String, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|error| error.to_string())?;

    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "POM file '{}' exceeds maximum size limit of {} bytes.",
            path.display(),
            max_bytes
        ));
    }

    String::from_utf8(buf).map_err(|error| format!("POM file '{}' is not valid UTF-8: {}", path.display(), error))
}

fn is_valid_maven_coordinate(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_coordinate(module: &str, field: &str, value: &str, mod_error: &mut ModuleErrors) -> bool {
    if is_valid_maven_coordinate(value) {
        true
    } else {
        mod_error.push((module.to_string(), format!("Invalid {}: {:?}", field, value)));
        false
    }
}

fn resolve_build_requires(roots: Vec<PathBuf>, with_tests: bool) -> Result<(ArtifactList, ArtifactList), ModuleErrors> {
    let mut queue: VecDeque<(PathBuf, PathBuf)> = VecDeque::new();
    let mut visited: HashSet<PathBuf> = HashSet::new();

    let mut provided: ArtifactList = Vec::new();
    let mut dependencies: ArtifactList = Vec::new();
    let mut mod_error: ModuleErrors = Vec::new();

    for root in roots {
        match fs::canonicalize(&root) {
            Ok(canonical_root) => queue.push_back((canonical_root.clone(), canonical_root)),
            Err(error) => mod_error.push((root.display().to_string(), error.to_string())),
        }
    }

    while let Some((root_dir, current_dir)) = queue.pop_front() {
        let module_label = current_dir.display().to_string();

        let canonical_dir = match fs::canonicalize(&current_dir) {
            Ok(dir) => dir,
            Err(error) => {
                mod_error.push((module_label, error.to_string()));
                continue;
            },
        };

        if !canonical_dir.starts_with(&root_dir) {
            mod_error.push((
                module_label,
                format!(
                    "Module path '{}' escapes root directory '{}'.",
                    canonical_dir.display(),
                    root_dir.display()
                ),
            ));
            continue;
        }

        let pom_path = canonical_dir.join("pom.xml");
        let canonical_pom = match fs::canonicalize(&pom_path) {
            Ok(pom) => pom,
            Err(error) => {
                mod_error.push((module_label, error.to_string()));
                continue;
            },
        };

        if !canonical_pom.starts_with(&root_dir) {
            mod_error.push((
                module_label,
                format!(
                    "POM path '{}' escapes root directory '{}'.",
                    canonical_pom.display(),
                    root_dir.display()
                ),
            ));
            continue;
        }

        if !visited.insert(canonical_pom.clone()) {
            continue;
        }

        let contents = match read_pom_bounded(&canonical_pom, MAX_POM_BYTES) {
            Ok(contents) => contents,
            Err(error) => {
                mod_error.push((module_label, error));
                continue;
            },
        };

        let project: Project = match serde_xml_rs::from_str(&contents) {
            Ok(project) => project,
            Err(error) => {
                mod_error.push((module_label, error.to_string()));
                continue;
            },
        };

        let project_group_id = match (&project.group_id, &project.parent) {
            (Some(group_id), _) => group_id.as_str(),
            (None, Some(parent)) => parent.group_id.as_str(),
            (None, None) => {
                mod_error.push((module_label, String::from("Unable to determine groupId.")));
                continue;
            },
        };

        let project_group_ok = validate_coordinate(&module_label, "project groupId", project_group_id, &mut mod_error);
        let project_artifact_ok = validate_coordinate(
            &module_label,
            "project artifactId",
            &project.artifact_id,
            &mut mod_error,
        );
        if project_group_ok && project_artifact_ok {
            provided.push((project_group_id.to_string(), project.artifact_id.to_string()));
        }

        let mut profile_modules: Vec<String> = Vec::new();

        if let Some(profiles) = &project.profiles {
            for profile in &profiles.profiles {
                if let Some(activation) = &profile.activation {
                    if let Some(true) = activation.active_by_default {
                        if let Some(modules) = &profile.modules {
                            profile_modules.extend(modules.modules.clone());
                        }
                    }
                }
            }
        }

        if let Some(parent) = &project.parent {
            let group_ok = validate_coordinate(&module_label, "parent groupId", &parent.group_id, &mut mod_error);
            let artifact_ok =
                validate_coordinate(&module_label, "parent artifactId", &parent.artifact_id, &mut mod_error);
            if group_ok && artifact_ok {
                dependencies.push((parent.group_id.to_string(), parent.artifact_id.to_string()));
            }
        }

        if let Some(deps) = &project.dependencies {
            for dep in &deps.dependencies {
                if let Some(scope) = &dep.scope {
                    if scope == "test" && !with_tests {
                        continue;
                    }

                    if scope == "provided" {
                        continue;
                    }
                }

                let group_ok = validate_coordinate(&module_label, "dependency groupId", &dep.group_id, &mut mod_error);
                let artifact_ok =
                    validate_coordinate(&module_label, "dependency artifactId", &dep.artifact_id, &mut mod_error);
                if group_ok && artifact_ok {
                    dependencies.push((dep.group_id.to_string(), dep.artifact_id.to_string()));
                }
            }
        }

        if let Some(build) = &project.build {
            if let Some(plugins) = &build.plugins {
                for plugin in &plugins.plugins {
                    let group_ok =
                        validate_coordinate(&module_label, "plugin groupId", &plugin.group_id, &mut mod_error);
                    let artifact_ok =
                        validate_coordinate(&module_label, "plugin artifactId", &plugin.artifact_id, &mut mod_error);
                    if group_ok && artifact_ok {
                        dependencies.push((plugin.group_id.to_string(), plugin.artifact_id.to_string()));
                    }
                }
            }
        }

        if let Some(mods) = &project.modules {
            for module in &mods.modules {
                queue.push_back((root_dir.clone(), canonical_dir.join(module)));
            }
        }

        for module in profile_modules {
            queue.push_back((root_dir.clone(), canonical_dir.join(module)));
        }
    }

    if !mod_error.is_empty() {
        return Err(mod_error);
    }

    Ok((dependencies, provided))
}

fn main() -> Result<(), String> {
    let args: CliOptions = CliOptions::parse();
    let roots: Vec<PathBuf> = args.modules.iter().map(PathBuf::from).collect();

    let (mut dependencies, provided) = match resolve_build_requires(roots, args.with_tests) {
        Ok(resolved) => resolved,
        Err(mod_error) => {
            for (module, error) in mod_error {
                eprintln!("Failed to process module {}: {}", module, error);
            }

            return Err(String::from("Failed to parse some POM files."));
        },
    };

    dependencies.sort();
    dependencies.dedup_by(|a, b| a == b);

    let mut output = String::new();

    for dep in dependencies {
        if !provided.contains(&dep) {
            output.push_str(&format!("mvn({}:{})\n", dep.0, dep.1));
        }
    }

    print!("{}", output);

    if args.write_to_file {
        write_output_file(Path::new(".mvn-genbr"), &output)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("pommes-genbr-test-{}-{}-{}", label, std::process::id(), id));
            fs::create_dir_all(&path).expect("failed to create temporary test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_test_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("failed to create parent directories for test file");
        }
        fs::write(path, content).expect("failed to write test file");
    }

    #[test]
    fn cli_options_parses_flags_and_modules() {
        let opts = CliOptions::try_parse_from(["mvn-genbr", "-t", "-w", "mod-a", "mod-b"])
            .expect("CLI options should parse successfully");

        assert!(opts.with_tests);
        assert!(opts.write_to_file);
        assert_eq!(opts.modules, vec!["mod-a", "mod-b"]);
    }

    #[test]
    fn write_output_file_propagates_io_error() {
        let path = Path::new("/nonexistent_dir_pommes/out");
        let err = write_output_file(path, "data").expect_err("writing to a nonexistent directory must return Err");

        assert!(
            err.contains("/nonexistent_dir_pommes/out"),
            "error message should include target path, got: {}",
            err
        );
        assert!(
            err.contains("No such file")
                || err.contains("not found")
                || err.len() > "/nonexistent_dir_pommes/out".len(),
            "error message should include underlying OS error, got: {}",
            err
        );
    }

    #[test]
    fn valid_nested_multi_module_tree_resolves_parent_and_child_dependencies() {
        let tmp = TempDir::new("nested");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>sub-a</module>
                </modules>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>root-dep</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        write_test_file(
            &root.join("sub-a/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>root-proj</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>sub-a</artifactId>
                <modules>
                    <module>sub-b</module>
                </modules>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>child-dep</artifactId>
                    </dependency>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>test-only-dep</artifactId>
                        <scope>test</scope>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        write_test_file(
            &root.join("sub-a/sub-b/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>sub-a</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>sub-b</artifactId>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>grandchild-dep</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let (deps, provided) =
            resolve_build_requires(vec![root], false).expect("valid multi-module tree should resolve");

        assert!(
            deps.contains(&(String::from("org.dep"), String::from("root-dep"))),
            "expected root-dep in {:?}",
            deps
        );
        assert!(
            deps.contains(&(String::from("org.dep"), String::from("child-dep"))),
            "expected child-dep in {:?}",
            deps
        );
        assert!(
            deps.contains(&(String::from("org.dep"), String::from("grandchild-dep"))),
            "expected grandchild-dep in {:?}",
            deps
        );
        assert!(
            !deps.contains(&(String::from("org.dep"), String::from("test-only-dep"))),
            "test-scoped dependency should be excluded when with_tests is false"
        );
        assert!(provided.contains(&(String::from("com.example"), String::from("root-proj"))));
        assert!(provided.contains(&(String::from("com.example"), String::from("sub-a"))));
        assert!(provided.contains(&(String::from("com.example"), String::from("sub-b"))));
    }

    #[test]
    fn active_by_default_profile_modules_resolve_relative_to_declaring_module() {
        let tmp = TempDir::new("profile-mods");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>nested</module>
                </modules>
            </project>"#,
        );

        write_test_file(
            &root.join("nested/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>root-proj</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>nested</artifactId>
                <profiles>
                    <profile>
                        <id>default-prof</id>
                        <activation>
                            <activeByDefault>true</activeByDefault>
                        </activation>
                        <modules>
                            <module>profile-child</module>
                        </modules>
                    </profile>
                </profiles>
            </project>"#,
        );

        write_test_file(
            &root.join("nested/profile-child/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>nested</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>profile-child</artifactId>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>from-profile-child</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let (deps, provided) = resolve_build_requires(vec![root], false)
            .expect("profile modules should resolve relative to declaring dir");

        assert!(
            deps.contains(&(String::from("org.dep"), String::from("from-profile-child"))),
            "expected from-profile-child in {:?}",
            deps
        );
        assert!(provided.contains(&(String::from("com.example"), String::from("profile-child"))));
    }

    #[test]
    fn relative_parent_traversal_module_is_rejected_with_containment_error() {
        let tmp = TempDir::new("traversal");
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");

        write_test_file(
            &outside.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.evil</groupId>
                <artifactId>outside</artifactId>
                <version>1.0.0</version>
            </project>"#,
        );

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>../outside</module>
                </modules>
            </project>"#,
        );

        let errors =
            resolve_build_requires(vec![root], false).expect_err("relative traversal outside root must be rejected");

        assert!(
            errors
                .iter()
                .any(|(_, msg)| msg.contains("escapes") || msg.contains("outside")),
            "expected containment error message, got: {:?}",
            errors
        );
    }

    #[test]
    fn absolute_path_outside_root_module_is_rejected_with_containment_error() {
        let tmp = TempDir::new("abs-outside");
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");

        write_test_file(
            &outside.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.evil</groupId>
                <artifactId>outside</artifactId>
                <version>1.0.0</version>
            </project>"#,
        );

        let root_pom = format!(
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>{}</module>
                </modules>
            </project>"#,
            outside.display()
        );
        write_test_file(&root.join("pom.xml"), &root_pom);

        let errors =
            resolve_build_requires(vec![root], false).expect_err("absolute path outside root must be rejected");

        assert!(
            errors
                .iter()
                .any(|(_, msg)| msg.contains("escapes") || msg.contains("outside")),
            "expected containment error message, got: {:?}",
            errors
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_submodule_dir_outside_root_is_rejected() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("symlink-dir");
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");

        write_test_file(
            &outside.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.evil</groupId>
                <artifactId>outside</artifactId>
                <version>1.0.0</version>
            </project>"#,
        );

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>linked-mod</module>
                </modules>
            </project>"#,
        );

        symlink(&outside, root.join("linked-mod")).expect("failed to create symlinked module directory");

        let errors = resolve_build_requires(vec![root], false)
            .expect_err("symlinked submodule directory outside root must be rejected");

        assert!(
            errors
                .iter()
                .any(|(_, msg)| msg.contains("escapes") || msg.contains("outside")),
            "expected containment error message, got: {:?}",
            errors
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_pom_file_outside_root_is_rejected() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("symlink-pom");
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");

        let outside_pom = outside.join("evil.xml");
        write_test_file(
            &outside_pom,
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.evil</groupId>
                <artifactId>outside</artifactId>
                <version>1.0.0</version>
            </project>"#,
        );

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>child</module>
                </modules>
            </project>"#,
        );

        let child_dir = root.join("child");
        fs::create_dir_all(&child_dir).expect("failed to create child directory");
        symlink(&outside_pom, child_dir.join("pom.xml")).expect("failed to create symlinked pom.xml");

        let errors =
            resolve_build_requires(vec![root], false).expect_err("symlinked pom.xml outside root must be rejected");

        assert!(
            errors
                .iter()
                .any(|(_, msg)| msg.contains("escapes") || msg.contains("outside")),
            "expected containment error message, got: {:?}",
            errors
        );
    }

    #[test]
    fn cyclic_modules_terminate_cleanly() {
        let tmp = TempDir::new("cycles");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>.</module>
                    <module>mod-a</module>
                </modules>
            </project>"#,
        );

        write_test_file(
            &root.join("mod-a/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>root-proj</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>mod-a</artifactId>
                <modules>
                    <module>../mod-b</module>
                </modules>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>dep-a</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        write_test_file(
            &root.join("mod-b/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>root-proj</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>mod-b</artifactId>
                <modules>
                    <module>../mod-a</module>
                </modules>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>dep-b</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let (deps, provided) =
            resolve_build_requires(vec![root], false).expect("cyclic module references should terminate cleanly");

        assert!(deps.contains(&(String::from("org.dep"), String::from("dep-a"))));
        assert!(deps.contains(&(String::from("org.dep"), String::from("dep-b"))));
        assert!(provided.contains(&(String::from("com.example"), String::from("root-proj"))));
        assert!(provided.contains(&(String::from("com.example"), String::from("mod-a"))));
        assert!(provided.contains(&(String::from("com.example"), String::from("mod-b"))));
    }

    #[test]
    fn read_pom_bounded_rejects_oversized_file() {
        let tmp = TempDir::new("bounded-read");
        let file_path = tmp.path().join("pom.xml");
        let limit: u64 = 64;
        let oversized = "a".repeat((limit + 1) as usize);
        write_test_file(&file_path, &oversized);

        let err = read_pom_bounded(&file_path, limit)
            .expect_err("file exceeding max_bytes must return an error, not silently truncate");
        assert!(
            err.contains("limit") || err.contains("exceeds"),
            "error should mention size limit, got: {}",
            err
        );

        let exact = read_pom_bounded(&file_path, limit + 1).expect("file exactly at max_bytes limit should succeed");
        assert_eq!(exact.len(), (limit + 1) as usize);
    }

    #[test]
    fn maven_coordinate_validation_accepts_valid_and_rejects_invalid_values() {
        for valid in &["org.apache.maven", "junit-jupiter_5.10", "a1"] {
            assert!(
                is_valid_maven_coordinate(valid),
                "expected valid Maven coordinate: {:?}",
                valid
            );
        }

        for invalid in &[
            "",
            ".",
            "..",
            "foo\nbar",
            "foo\rbar",
            "foo) bar",
            "foo:bar",
            "${project.groupId}",
            "foo/bar",
            "foo\x1b[31m",
            "café",
        ] {
            assert!(
                !is_valid_maven_coordinate(invalid),
                "expected invalid Maven coordinate to be rejected: {:?}",
                invalid
            );
        }
    }

    #[test]
    fn resolve_build_requires_rejects_injected_newline_in_artifact_id() {
        let tmp = TempDir::new("coord-newline");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            "<project>\n\
                <modelVersion>4.0.0</modelVersion>\n\
                <groupId>com.example</groupId>\n\
                <artifactId>good-proj</artifactId>\n\
                <version>1.0.0</version>\n\
                <dependencies>\n\
                    <dependency>\n\
                        <groupId>org.dep</groupId>\n\
                        <artifactId>bad\nBuildRequires: evil</artifactId>\n\
                    </dependency>\n\
                </dependencies>\n\
            </project>",
        );

        let errors = resolve_build_requires(vec![root], false)
            .expect_err("injected newline in dependency artifactId must return Err");

        assert!(
            !errors.is_empty(),
            "expected at least one validation error, got empty list"
        );
        for (_, msg) in &errors {
            assert!(
                !msg.contains('\n'),
                "error message must escape newlines via Debug formatting, got: {:?}",
                msg
            );
        }
        assert!(
            errors.iter().any(|(_, msg)| msg.contains("\\n")),
            "expected escaped newline in error message, got: {:?}",
            errors
        );
    }

    #[test]
    fn resolve_build_requires_rejects_invalid_group_ids_across_all_pom_sections() {
        let cases = [
            (
                "project",
                r#"<project>
                    <modelVersion>4.0.0</modelVersion>
                    <groupId>com.example:bad</groupId>
                    <artifactId>my-app</artifactId>
                    <version>1.0.0</version>
                </project>"#,
            ),
            (
                "parent",
                r#"<project>
                    <modelVersion>4.0.0</modelVersion>
                    <parent>
                        <groupId>com.evil/parent</groupId>
                        <artifactId>parent-pom</artifactId>
                        <version>1.0.0</version>
                    </parent>
                    <groupId>com.example</groupId>
                    <artifactId>child-app</artifactId>
                </project>"#,
            ),
            (
                "dependency",
                r#"<project>
                    <modelVersion>4.0.0</modelVersion>
                    <groupId>com.example</groupId>
                    <artifactId>my-app</artifactId>
                    <version>1.0.0</version>
                    <dependencies>
                        <dependency>
                            <groupId>${project.groupId}</groupId>
                            <artifactId>dep-a</artifactId>
                        </dependency>
                    </dependencies>
                </project>"#,
            ),
            (
                "plugin",
                r#"<project>
                    <modelVersion>4.0.0</modelVersion>
                    <groupId>com.example</groupId>
                    <artifactId>my-app</artifactId>
                    <version>1.0.0</version>
                    <build>
                        <plugins>
                            <plugin>
                                <groupId>org.bad) plugin</groupId>
                                <artifactId>my-plugin</artifactId>
                            </plugin>
                        </plugins>
                    </build>
                </project>"#,
            ),
        ];

        for (label, pom) in &cases {
            let tmp = TempDir::new(label);
            let root = tmp.path().join("root");
            write_test_file(&root.join("pom.xml"), pom);

            let errors = resolve_build_requires(vec![root], false)
                .expect_err("invalid groupId must cause resolve_build_requires to return Err");

            assert!(
                errors.iter().any(|(_, msg)| msg.contains("Invalid")),
                "case '{}' expected Invalid coordinate error, got: {:?}",
                label,
                errors
            );
            for (_, msg) in &errors {
                assert!(
                    !msg.contains('\n'),
                    "case '{}' error message must not contain raw newlines, got: {:?}",
                    label,
                    msg
                );
            }
        }
    }
}
