#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fmt::Write;
use std::fs::{self, File};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use clap::Parser;

use pommes::{InterpolationLimits, ParseLimits, Project, PropertyContext};

const MAX_POM_BYTES: u64 = 10 * 1024 * 1024;
const MAX_MODULES: usize = 4_096;
const MAX_QUEUE_LEN: usize = 16_384;

type Coordinate = (String, String);
type DependencySet = BTreeSet<Coordinate>;
type ProvidedSet = HashSet<Coordinate>;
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

fn read_pom_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let pre_meta = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !pre_meta.is_file() {
        return Err(format!("POM path '{}' is not a regular file.", path.display()));
    }

    let file = File::open(path).map_err(|error| error.to_string())?;
    let post_meta = file.metadata().map_err(|error| error.to_string())?;
    if !post_meta.is_file() {
        return Err(format!("POM path '{}' is not a regular file.", path.display()));
    }

    #[cfg(unix)]
    if (pre_meta.dev(), pre_meta.ino()) != (post_meta.dev(), post_meta.ino()) {
        return Err(format!(
            "POM file '{}' changed between metadata check and open (possible TOCTOU race).",
            path.display()
        ));
    }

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

    Ok(buf)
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
        mod_error.push((module.to_string(), format!("Invalid {field}: {value:?}")));
        false
    }
}

fn resolve_and_validate_coordinate(
    prop_ctx: &PropertyContext<'_>,
    limits: &InterpolationLimits,
    module: &str,
    field: &str,
    raw: &str,
    mod_error: &mut ModuleErrors,
) -> Option<String> {
    let resolved = match prop_ctx.resolve(raw, limits) {
        Ok(value) => value,
        Err(error) => {
            mod_error.push((module.to_owned(), format!("Failed to interpolate {field}: {error}")));
            return None;
        },
    };

    if validate_coordinate(module, field, &resolved, mod_error) {
        Some(resolved.into_owned())
    } else {
        None
    }
}

struct ResolverState {
    queue: VecDeque<(PathBuf, PathBuf)>,
    enqueued: HashSet<(PathBuf, PathBuf)>,
    visited: HashSet<PathBuf>,
    provided: ProvidedSet,
    dependencies: DependencySet,
    mod_error: ModuleErrors,
    max_modules: usize,
    max_queue_len: usize,
}

impl ResolverState {
    fn new(max_modules: usize, max_queue_len: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            enqueued: HashSet::new(),
            visited: HashSet::new(),
            provided: ProvidedSet::new(),
            dependencies: DependencySet::new(),
            mod_error: ModuleErrors::new(),
            max_modules,
            max_queue_len,
        }
    }

    fn enqueue_module(&mut self, root_dir: &Path, target_dir: PathBuf, module_label: &str) -> bool {
        let key = (root_dir.to_path_buf(), target_dir);
        if self.enqueued.contains(&key) {
            return true;
        }
        if self.enqueued.len() >= self.max_queue_len {
            self.mod_error.push((
                module_label.to_owned(),
                format!(
                    "Module queue limit exceeded (maximum {} queued modules).",
                    self.max_queue_len
                ),
            ));
            return false;
        }
        self.enqueued.insert(key.clone());
        self.queue.push_back(key);
        true
    }

    fn process_module(&mut self, root_dir: &Path, current_dir: &Path, with_tests: bool) {
        let module_label = current_dir.display().to_string();

        let canonical_dir = match fs::canonicalize(current_dir) {
            Ok(dir) => dir,
            Err(error) => {
                self.mod_error.push((module_label, error.to_string()));
                return;
            },
        };

        if !canonical_dir.starts_with(root_dir) {
            self.mod_error.push((
                module_label,
                format!(
                    "Module path '{}' escapes root directory '{}'.",
                    canonical_dir.display(),
                    root_dir.display()
                ),
            ));
            return;
        }

        let pom_path = canonical_dir.join("pom.xml");
        let canonical_pom = match fs::canonicalize(&pom_path) {
            Ok(pom) => pom,
            Err(error) => {
                self.mod_error.push((module_label, error.to_string()));
                return;
            },
        };

        if !canonical_pom.starts_with(root_dir) {
            self.mod_error.push((
                module_label,
                format!(
                    "POM path '{}' escapes root directory '{}'.",
                    canonical_pom.display(),
                    root_dir.display()
                ),
            ));
            return;
        }

        if self.visited.contains(&canonical_pom) {
            return;
        }

        if self.visited.len() >= self.max_modules {
            self.mod_error.push((
                module_label,
                format!("Module limit exceeded (maximum {} modules).", self.max_modules),
            ));
            return;
        }

        self.visited.insert(canonical_pom.clone());

        let bytes = match read_pom_bounded(&canonical_pom, MAX_POM_BYTES) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.mod_error.push((module_label, error));
                return;
            },
        };

        let limits = ParseLimits {
            max_bytes: MAX_POM_BYTES,
            ..ParseLimits::default()
        };
        let project: Project = match pommes::parse_reader(bytes.as_slice(), &limits) {
            Ok(project) => project,
            Err(error) => {
                self.mod_error.push((module_label, error.to_string()));
                return;
            },
        };

        self.collect_project(&project, &module_label, root_dir, &canonical_dir, with_tests);
    }

    fn record_interpolated_dependency(
        &mut self,
        prop_ctx: &PropertyContext<'_>,
        limits: &InterpolationLimits,
        module_label: &str,
        kind: &str,
        raw_group_id: &str,
        raw_artifact_id: &str,
    ) {
        let group_field = format!("{kind} groupId");
        let artifact_field = format!("{kind} artifactId");
        let group_id = resolve_and_validate_coordinate(
            prop_ctx,
            limits,
            module_label,
            &group_field,
            raw_group_id,
            &mut self.mod_error,
        );
        let artifact_id = resolve_and_validate_coordinate(
            prop_ctx,
            limits,
            module_label,
            &artifact_field,
            raw_artifact_id,
            &mut self.mod_error,
        );
        if let (Some(group_id), Some(artifact_id)) = (group_id, artifact_id) {
            self.dependencies.insert((group_id, artifact_id));
        }
    }

    fn collect_project(
        &mut self,
        project: &Project,
        module_label: &str,
        root_dir: &Path,
        canonical_dir: &Path,
        with_tests: bool,
    ) {
        let project_group_id = match (project.group_id.as_deref(), project.parent.as_ref()) {
            (Some(group_id), _) => group_id,
            (None, Some(parent)) => parent.group_id.as_str(),
            (None, None) => {
                self.mod_error
                    .push((module_label.to_owned(), String::from("Unable to determine groupId.")));
                return;
            },
        };

        let project_group_ok =
            validate_coordinate(module_label, "project groupId", project_group_id, &mut self.mod_error);
        let project_artifact_ok = validate_coordinate(
            module_label,
            "project artifactId",
            &project.artifact_id,
            &mut self.mod_error,
        );
        if project_group_ok && project_artifact_ok {
            self.provided
                .insert((project_group_id.to_owned(), project.artifact_id.clone()));
        }

        let prop_ctx = PropertyContext::from_project(project);
        let interp_limits = InterpolationLimits::default();

        if let Some(parent) = &project.parent {
            let group_ok = validate_coordinate(module_label, "parent groupId", &parent.group_id, &mut self.mod_error);
            let artifact_ok = validate_coordinate(
                module_label,
                "parent artifactId",
                &parent.artifact_id,
                &mut self.mod_error,
            );
            if group_ok && artifact_ok {
                self.dependencies
                    .insert((parent.group_id.clone(), parent.artifact_id.clone()));
            }
        }

        if let Some(deps) = &project.dependencies {
            for dep in &deps.dependencies {
                if let Some(scope) = dep.scope.as_deref() {
                    if (scope == "test" && !with_tests) || scope == "provided" {
                        continue;
                    }
                }

                self.record_interpolated_dependency(
                    &prop_ctx,
                    &interp_limits,
                    module_label,
                    "dependency",
                    &dep.group_id,
                    &dep.artifact_id,
                );
            }
        }

        if let Some(build) = &project.build {
            if let Some(plugins) = &build.plugins {
                for plugin in &plugins.plugins {
                    self.record_interpolated_dependency(
                        &prop_ctx,
                        &interp_limits,
                        module_label,
                        "plugin",
                        &plugin.group_id,
                        &plugin.artifact_id,
                    );
                }
            }
        }

        if let Some(mods) = &project.modules {
            for module in &mods.modules {
                if !self.enqueue_module(root_dir, canonical_dir.join(module), module_label) {
                    break;
                }
            }
        }

        if let Some(profiles) = &project.profiles {
            for profile in &profiles.profiles {
                if profile
                    .activation
                    .as_ref()
                    .and_then(|activation| activation.active_by_default)
                    .unwrap_or(false)
                {
                    if let Some(modules) = &profile.modules {
                        for module in &modules.modules {
                            if !self.enqueue_module(root_dir, canonical_dir.join(module), module_label) {
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn resolve_build_requires(roots: Vec<PathBuf>, with_tests: bool) -> Result<(DependencySet, ProvidedSet), ModuleErrors> {
    resolve_build_requires_with_limits(roots, with_tests, MAX_MODULES, MAX_QUEUE_LEN)
}

fn resolve_build_requires_with_limits(
    roots: Vec<PathBuf>,
    with_tests: bool,
    max_modules: usize,
    max_queue_len: usize,
) -> Result<(DependencySet, ProvidedSet), ModuleErrors> {
    let mut state = ResolverState::new(max_modules, max_queue_len);

    for root in roots {
        match fs::canonicalize(&root) {
            Ok(canonical_root) => {
                let label = root.display().to_string();
                if !state.enqueue_module(&canonical_root, canonical_root.clone(), &label) {
                    break;
                }
            },
            Err(error) => state.mod_error.push((root.display().to_string(), error.to_string())),
        }
    }

    while let Some((root_dir, current_dir)) = state.queue.pop_front() {
        state.process_module(&root_dir, &current_dir, with_tests);
    }

    if !state.mod_error.is_empty() {
        return Err(state.mod_error);
    }

    Ok((state.dependencies, state.provided))
}

fn format_build_requires(dependencies: &DependencySet, provided: &ProvidedSet) -> String {
    let mut output = String::with_capacity(dependencies.len().saturating_mul(32));

    for dep in dependencies {
        if !provided.contains(dep) {
            let _ = writeln!(output, "mvn({}:{})", dep.0, dep.1);
        }
    }

    output
}

fn main() -> Result<(), String> {
    let args: CliOptions = CliOptions::parse();
    let roots: Vec<PathBuf> = args.modules.into_iter().map(PathBuf::from).collect();

    let (dependencies, provided) = match resolve_build_requires(roots, args.with_tests) {
        Ok(resolved) => resolved,
        Err(mod_error) => {
            for (module, error) in mod_error {
                eprintln!("Failed to process module {module}: {error}");
            }

            return Err(String::from("Failed to parse some POM files."));
        },
    };

    let output = format_build_requires(&dependencies, &provided);

    print!("{output}");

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
                            <groupId>${missing.group}</groupId>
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

    #[test]
    fn format_build_requires_filters_provided_and_sorts_lexicographically() {
        let mut dependencies = BTreeSet::new();
        dependencies.insert((String::from("org.zeta"), String::from("z-lib")));
        dependencies.insert((String::from("com.example"), String::from("internal-mod")));
        dependencies.insert((String::from("com.alpha"), String::from("b-lib")));
        dependencies.insert((String::from("com.alpha"), String::from("a-lib")));

        let mut provided = HashSet::new();
        provided.insert((String::from("com.example"), String::from("internal-mod")));

        let output = format_build_requires(&dependencies, &provided);
        assert_eq!(
            output,
            "mvn(com.alpha:a-lib)\nmvn(com.alpha:b-lib)\nmvn(org.zeta:z-lib)\n"
        );
    }

    #[test]
    fn parent_inherited_group_id_populates_provided_and_dependencies() {
        let tmp = TempDir::new("parent-group-inherit");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example.parent</groupId>
                    <artifactId>parent-pom</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>child-mod</artifactId>
            </project>"#,
        );

        let (dependencies, provided) =
            resolve_build_requires(vec![root], false).expect("child POM inheriting parent groupId should resolve");

        assert!(
            provided.contains(&(String::from("com.example.parent"), String::from("child-mod"))),
            "expected inherited groupId in provided: {:?}",
            provided
        );
        assert_eq!(provided.len(), 1);
        assert!(
            dependencies.contains(&(String::from("com.example.parent"), String::from("parent-pom"))),
            "expected parent coordinate in dependencies: {:?}",
            dependencies
        );
        assert_eq!(dependencies.len(), 1);
        assert_eq!(
            format_build_requires(&dependencies, &provided),
            "mvn(com.example.parent:parent-pom)\n"
        );
    }

    #[test]
    fn duplicate_dependencies_across_sibling_modules_appear_once_sorted() {
        let tmp = TempDir::new("dup-sibling-deps");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>mod-a</module>
                    <module>mod-b</module>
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
                <dependencies>
                    <dependency>
                        <groupId>org.z</groupId>
                        <artifactId>shared</artifactId>
                    </dependency>
                    <dependency>
                        <groupId>org.a</groupId>
                        <artifactId>only-a</artifactId>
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
                <dependencies>
                    <dependency>
                        <groupId>org.z</groupId>
                        <artifactId>shared</artifactId>
                    </dependency>
                    <dependency>
                        <groupId>org.m</groupId>
                        <artifactId>only-b</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let (dependencies, provided) =
            resolve_build_requires(vec![root], false).expect("sibling modules with duplicate deps should resolve");

        assert_eq!(
            format_build_requires(&dependencies, &provided),
            "mvn(org.a:only-a)\nmvn(org.m:only-b)\nmvn(org.z:shared)\n"
        );
    }

    #[test]
    fn read_pom_bounded_rejects_directory_path() {
        let tmp = TempDir::new("dir-pom");
        let dir_path = tmp.path().join("pom.xml");
        fs::create_dir_all(&dir_path).expect("failed to create directory at pom.xml path");

        let err = read_pom_bounded(&dir_path, MAX_POM_BYTES)
            .expect_err("directory path must be rejected as non-regular file");
        assert!(
            err.contains("regular file"),
            "expected non-regular file error, got: {}",
            err
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_pom_bounded_rejects_fifo_without_hanging() {
        use std::process::Command;

        let tmp = TempDir::new("fifo-pom");
        let fifo_path = tmp.path().join("pom.xml");

        let status = Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("failed to invoke mkfifo");
        assert!(status.success(), "mkfifo should exit successfully");

        let err =
            read_pom_bounded(&fifo_path, MAX_POM_BYTES).expect_err("FIFO must be rejected immediately without hanging");
        assert!(
            err.contains("regular file"),
            "expected non-regular file error for FIFO, got: {}",
            err
        );
    }

    #[test]
    fn duplicate_module_entries_are_deduplicated_before_enqueuing() {
        let tmp = TempDir::new("dup-modules");
        let root = tmp.path().join("root");

        let mut modules_xml = String::new();
        for _ in 0..500 {
            modules_xml.push_str("<module>sub</module>\n");
        }
        let root_pom = format!(
            "<project>\n\
                <modelVersion>4.0.0</modelVersion>\n\
                <groupId>com.example</groupId>\n\
                <artifactId>root-proj</artifactId>\n\
                <version>1.0.0</version>\n\
                <modules>\n\
                    {modules_xml}\
                </modules>\n\
            </project>"
        );
        write_test_file(&root.join("pom.xml"), &root_pom);
        write_test_file(
            &root.join("sub/pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <parent>
                    <groupId>com.example</groupId>
                    <artifactId>root-proj</artifactId>
                    <version>1.0.0</version>
                </parent>
                <artifactId>sub</artifactId>
                <dependencies>
                    <dependency>
                        <groupId>org.dep</groupId>
                        <artifactId>sub-dep</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let canonical_root = fs::canonicalize(&root).expect("failed to canonicalize root");
        let project: Project = pommes::parse_str(&root_pom).expect("failed to parse root POM");
        let mut state = ResolverState::new(MAX_MODULES, MAX_QUEUE_LEN);
        state.collect_project(&project, "root", &canonical_root, &canonical_root, false);

        assert_eq!(
            state.queue.len(),
            1,
            "500 duplicate <module>sub</module> entries must enqueue sub only once, got queue len {}",
            state.queue.len()
        );
        assert_eq!(
            state.enqueued.len(),
            1,
            "500 duplicate <module>sub</module> entries must record sub only once, got enqueued len {}",
            state.enqueued.len()
        );

        let (deps, provided) = resolve_build_requires_with_limits(vec![root], false, 2, 2)
            .expect("deduplicated modules should succeed within tight limits");
        assert!(deps.contains(&(String::from("org.dep"), String::from("sub-dep"))));
        assert!(provided.contains(&(String::from("com.example"), String::from("sub"))));
    }

    #[test]
    fn exceeding_max_modules_returns_error() {
        let tmp = TempDir::new("max-modules");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>mod-a</module>
                    <module>mod-b</module>
                </modules>
            </project>"#,
        );
        for name in &["mod-a", "mod-b"] {
            write_test_file(
                &root.join(name).join("pom.xml"),
                &format!(
                    r#"<project>
                        <modelVersion>4.0.0</modelVersion>
                        <parent>
                            <groupId>com.example</groupId>
                            <artifactId>root-proj</artifactId>
                            <version>1.0.0</version>
                        </parent>
                        <artifactId>{name}</artifactId>
                    </project>"#
                ),
            );
        }

        let errors = resolve_build_requires_with_limits(vec![root], false, 2, 16)
            .expect_err("exceeding max_modules must return Err");
        assert!(
            errors.iter().any(|(_, msg)| msg.contains("Module limit")),
            "expected module limit error, got: {:?}",
            errors
        );
    }

    #[test]
    fn exceeding_max_queue_len_returns_error() {
        let tmp = TempDir::new("max-queue");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <modules>
                    <module>mod-1</module>
                    <module>mod-2</module>
                    <module>mod-3</module>
                    <module>mod-4</module>
                </modules>
            </project>"#,
        );
        for idx in 1..=4 {
            write_test_file(
                &root.join(format!("mod-{idx}")).join("pom.xml"),
                &format!(
                    r#"<project>
                        <modelVersion>4.0.0</modelVersion>
                        <parent>
                            <groupId>com.example</groupId>
                            <artifactId>root-proj</artifactId>
                            <version>1.0.0</version>
                        </parent>
                        <artifactId>mod-{idx}</artifactId>
                    </project>"#
                ),
            );
        }

        let errors = resolve_build_requires_with_limits(vec![root], false, 16, 3)
            .expect_err("exceeding max_queue_len must return Err");
        assert!(
            errors.iter().any(|(_, msg)| msg.contains("queue limit")),
            "expected queue limit error, got: {:?}",
            errors
        );
    }

    #[test]
    fn interpolated_dependency_and_plugin_coordinates_resolve_cleanly() {
        let tmp = TempDir::new("interp-valid");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <properties>
                    <custom.plugin.group>org.custom.plugins</custom.plugin.group>
                    <custom.artifact>helper-lib</custom.artifact>
                </properties>
                <dependencies>
                    <dependency>
                        <groupId>${project.groupId}</groupId>
                        <artifactId>${custom.artifact}</artifactId>
                    </dependency>
                </dependencies>
                <build>
                    <plugins>
                        <plugin>
                            <groupId>${custom.plugin.group}</groupId>
                            <artifactId>demo-maven-plugin</artifactId>
                        </plugin>
                    </plugins>
                </build>
            </project>"#,
        );

        let (deps, _provided) =
            resolve_build_requires(vec![root], false).expect("interpolated coordinates should resolve cleanly");

        assert!(
            deps.contains(&(String::from("com.example"), String::from("helper-lib"))),
            "expected interpolated dependency in {:?}",
            deps
        );
        assert!(
            deps.contains(&(String::from("org.custom.plugins"), String::from("demo-maven-plugin"))),
            "expected interpolated plugin in {:?}",
            deps
        );
    }

    #[test]
    fn unresolved_property_in_group_id_fails_coordinate_validation() {
        let tmp = TempDir::new("interp-unresolved");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <dependencies>
                    <dependency>
                        <groupId>${missing.group}</groupId>
                        <artifactId>dep-a</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let errors = resolve_build_requires(vec![root], false)
            .expect_err("unresolved property in dependency groupId must fail validation");

        assert!(
            errors.iter().any(|(_, msg)| msg.contains("Invalid")),
            "expected Invalid coordinate error, got: {:?}",
            errors
        );
    }

    #[test]
    fn cyclic_property_in_group_id_records_interpolation_error() {
        let tmp = TempDir::new("interp-cycle");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
                <properties>
                    <loop.a>${loop.b}</loop.a>
                    <loop.b>${loop.a}</loop.b>
                </properties>
                <dependencies>
                    <dependency>
                        <groupId>${loop.a}</groupId>
                        <artifactId>dep-a</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let errors = resolve_build_requires(vec![root], false)
            .expect_err("cyclic property in dependency groupId must record an interpolation error");

        assert!(
            errors.iter().any(|(_, msg)| msg.contains("cyclic")),
            "expected cyclic interpolation error in mod_error, got: {:?}",
            errors
        );
    }

    #[test]
    fn padded_property_values_in_project_and_profile_resolve_cleanly() {
        let tmp = TempDir::new("padded-props");
        let root = tmp.path().join("root");

        write_test_file(
            &root.join("pom.xml"),
            r#"<project>
                <modelVersion>4.0.0</modelVersion>
                <groupId>com.example</groupId>
                <artifactId>root-proj</artifactId>
                <version>1.0.0</version>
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
                            <prof.artifact> padded-lib </prof.artifact>
                        </properties>
                    </profile>
                </profiles>
                <dependencies>
                    <dependency>
                        <groupId>${dep.group}</groupId>
                        <artifactId>${prof.artifact}</artifactId>
                    </dependency>
                </dependencies>
            </project>"#,
        );

        let (deps, _provided) =
            resolve_build_requires(vec![root], false).expect("padded property values should trim and resolve cleanly");
        assert!(
            deps.contains(&(String::from("org.example"), String::from("padded-lib"))),
            "expected trimmed interpolated dependency in {:?}",
            deps
        );
    }
}
