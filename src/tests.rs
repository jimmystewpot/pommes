use crate::parser::*;

#[test]
fn de_project() {
    let string = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <groupId>io.pagure.java</groupId>
            <artifactId>maven.rs</artifactId>
            <version>0.0.0</version>
            <parent>
                <groupId>io.pagure</groupId>
                <artifactId>java</artifactId>
            </parent>
            <packaging>jar</packaging>
            <dependencies>
                <dependency>
                    <groupId>junit</groupId>
                    <artifactId>junit</artifactId>
                    <version>4.12</version>
                    <type>jar</type>
                    <scope>test</scope>
                    <optional>true</optional>
                </dependency>
            </dependencies>
            <modules>
                <module>test</module>
            </modules>
        </project>
        "#;

    let expected = Project {
        model_version: String::from("4.0.0"),
        group_id: Some(String::from("io.pagure.java")),
        artifact_id: String::from("maven.rs"),
        version: Some(String::from("0.0.0")),
        packaging: Some(String::from("jar")),
        parent: Some(Parent {
            group_id: String::from("io.pagure"),
            artifact_id: String::from("java"),
            version: None,
            ..Default::default()
        }),
        dependencies: Some(Dependencies {
            dependencies: vec![Dependency {
                group_id: String::from("junit"),
                artifact_id: String::from("junit"),
                version: Some(String::from("4.12")),
                dtype: Some(String::from("jar")),
                scope: Some(String::from("test")),
                optional: Some(true),
                ..Default::default()
            }],
        }),
        modules: Some(Modules {
            modules: vec![String::from("test")],
        }),
        ..Default::default()
    };

    let parsed: Project = crate::parse_str(string).expect("sample project should parse");

    assert_eq!(parsed, expected);

    let serialised = quick_xml::se::to_string(&parsed).expect("sample project should serialise");
    let round_tripped = crate::parse_str(&serialised).expect("serialised sample project should re-parse");
    assert_eq!(round_tripped, expected);
}

#[test]
fn de_dependency_management_with_bom_import() {
    let xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <groupId>com.example</groupId>
            <artifactId>app</artifactId>
            <dependencyManagement>
                <dependencies>
                    <dependency>
                        <groupId>org.springframework.boot</groupId>
                        <artifactId>spring-boot-dependencies</artifactId>
                        <version>3.2.0</version>
                        <type>pom</type>
                        <scope>import</scope>
                    </dependency>
                    <dependency>
                        <groupId>junit</groupId>
                        <artifactId>junit</artifactId>
                        <version>4.13.2</version>
                        <scope>test</scope>
                    </dependency>
                </dependencies>
            </dependencyManagement>
        </project>
    "#;

    let parsed: Project = crate::parse_str(xml).expect("POM with dependencyManagement should parse");
    let dm = parsed
        .dependency_management
        .expect("dependency_management should be Some");
    let deps = dm
        .dependencies
        .expect("dependency_management.dependencies should be Some");
    assert_eq!(deps.dependencies.len(), 2);

    let bom = &deps.dependencies[0];
    assert_eq!(bom.group_id, "org.springframework.boot");
    assert_eq!(bom.artifact_id, "spring-boot-dependencies");
    assert_eq!(bom.version.as_deref(), Some("3.2.0"));
    assert_eq!(bom.effective_type(), "pom");
    assert_eq!(bom.effective_scope(), "import");
    assert!(!bom.is_optional());

    let junit = &deps.dependencies[1];
    assert_eq!(junit.group_id, "junit");
    assert_eq!(junit.artifact_id, "junit");
    assert_eq!(junit.effective_type(), "jar");
    assert_eq!(junit.effective_scope(), "test");
}

#[test]
fn de_dependency_classifier_exclusions_system_path_and_helpers() {
    let xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <groupId>com.example</groupId>
            <artifactId>app</artifactId>
            <dependencies>
                <dependency>
                    <groupId>com.example</groupId>
                    <artifactId>native-lib</artifactId>
                    <version>1.0.0</version>
                    <classifier>linux-x86_64</classifier>
                    <scope>system</scope>
                    <systemPath>${project.basedir}/lib/native.jar</systemPath>
                    <optional>true</optional>
                    <exclusions>
                        <exclusion>
                            <groupId>commons-logging</groupId>
                            <artifactId>commons-logging</artifactId>
                        </exclusion>
                        <exclusion>
                            <groupId>*</groupId>
                            <artifactId>*</artifactId>
                        </exclusion>
                    </exclusions>
                </dependency>
                <dependency>
                    <groupId>com.example</groupId>
                    <artifactId>defaults-lib</artifactId>
                </dependency>
            </dependencies>
        </project>
    "#;

    let parsed: Project = crate::parse_str(xml).expect("POM with full dependency fields should parse");
    let deps = parsed.dependencies.expect("dependencies should be Some").dependencies;
    assert_eq!(deps.len(), 2);

    let full = &deps[0];
    assert_eq!(full.classifier.as_deref(), Some("linux-x86_64"));
    assert_eq!(full.system_path.as_deref(), Some("${project.basedir}/lib/native.jar"));
    assert_eq!(full.effective_type(), "jar");
    assert_eq!(full.effective_scope(), "system");
    assert!(full.is_optional());

    let exclusions = full.exclusions.as_ref().expect("exclusions should be Some");
    assert_eq!(
        exclusions.exclusions,
        vec![
            Exclusion {
                group_id: String::from("commons-logging"),
                artifact_id: String::from("commons-logging"),
            },
            Exclusion {
                group_id: String::from("*"),
                artifact_id: String::from("*"),
            },
        ]
    );

    let defaults = &deps[1];
    assert_eq!(defaults.classifier, None);
    assert_eq!(defaults.system_path, None);
    assert_eq!(defaults.exclusions, None);
    assert_eq!(defaults.effective_type(), "jar");
    assert_eq!(defaults.effective_scope(), "compile");
    assert!(!defaults.is_optional());
}

#[test]
fn de_parent_relative_path_variants() {
    let omitted_xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <artifactId>child</artifactId>
            <parent>
                <groupId>com.example</groupId>
                <artifactId>parent</artifactId>
                <version>1.0.0</version>
            </parent>
        </project>
    "#;
    let omitted: Project = crate::parse_str(omitted_xml).expect("omitted relativePath should parse");
    assert_eq!(omitted.parent.expect("parent should be Some").relative_path, None);

    let empty_xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <artifactId>child</artifactId>
            <parent>
                <groupId>com.example</groupId>
                <artifactId>parent</artifactId>
                <version>1.0.0</version>
                <relativePath/>
            </parent>
        </project>
    "#;
    let empty: Project = crate::parse_str(empty_xml).expect("empty relativePath should parse");
    assert_eq!(
        empty.parent.expect("parent should be Some").relative_path.as_deref(),
        Some("")
    );

    let custom_xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <artifactId>child</artifactId>
            <parent>
                <groupId>com.example</groupId>
                <artifactId>parent</artifactId>
                <version>1.0.0</version>
                <relativePath>../parent/pom.xml</relativePath>
            </parent>
        </project>
    "#;
    let custom: Project = crate::parse_str(custom_xml).expect("custom relativePath should parse");
    assert_eq!(
        custom.parent.expect("parent should be Some").relative_path.as_deref(),
        Some("../parent/pom.xml")
    );
}

#[test]
fn de_empty_management_and_xsd_optional_elements() {
    let xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <groupId>com.example</groupId>
            <artifactId>minimal</artifactId>
            <dependencyManagement/>
            <licenses>
                <license>
                    <url>https://example.org/license</url>
                </license>
            </licenses>
            <repositories>
                <repository/>
            </repositories>
            <build>
                <pluginManagement/>
                <resources>
                    <resource>
                        <filtering>true</filtering>
                    </resource>
                </resources>
            </build>
        </project>
    "#;

    let parsed: Project = crate::parse_str(xml).expect("POM with empty management and optional elements should parse");
    assert_eq!(
        parsed.dependency_management,
        Some(DependencyManagement { dependencies: None })
    );
    let build = parsed.build.expect("build should be Some");
    assert_eq!(build.plugin_management, Some(PluginManagement { plugins: None }));

    let licenses = parsed.licenses.expect("licenses should be Some").licenses;
    assert_eq!(licenses.len(), 1);
    assert_eq!(licenses[0].name, None);
    assert_eq!(licenses[0].url.as_deref(), Some("https://example.org/license"));

    let repos = parsed.repositories.expect("repositories should be Some").repositories;
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].id, None);
    assert_eq!(repos[0].url, None);

    let resources = build.resources.expect("resources should be Some").resources;
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].directory, None);
    assert_eq!(resources[0].filtering, Some(true));
}

#[test]
fn de_profile_with_properties_dependencies_and_build() {
    let xml = r#"
        <project xmlns="http://maven.apache.org/POM/4.0.0">
            <modelVersion>4.0.0</modelVersion>
            <groupId>com.example</groupId>
            <artifactId>profiled</artifactId>
            <profiles>
                <profile>
                    <id>jdk17</id>
                    <properties>
                        <maven.compiler.release>17</maven.compiler.release>
                    </properties>
                    <dependencies>
                        <dependency>
                            <groupId>org.example</groupId>
                            <artifactId>profile-dep</artifactId>
                            <version>2.0.0</version>
                        </dependency>
                    </dependencies>
                    <build>
                        <defaultGoal>verify</defaultGoal>
                    </build>
                </profile>
            </profiles>
        </project>
    "#;

    let parsed: Project = crate::parse_str(xml).expect("POM with rich profile should parse");
    let profiles = parsed.profiles.expect("profiles should be Some").profiles;
    assert_eq!(profiles.len(), 1);

    let profile = &profiles[0];
    assert_eq!(profile.id.as_deref(), Some("jdk17"));
    assert_eq!(
        profile.properties.get("maven.compiler.release").map(String::as_str),
        Some("17")
    );
    let deps = profile
        .dependencies
        .as_ref()
        .expect("profile.dependencies should be Some");
    assert_eq!(deps.dependencies.len(), 1);
    assert_eq!(deps.dependencies[0].group_id, "org.example");
    assert_eq!(deps.dependencies[0].artifact_id, "profile-dep");

    let build = profile.build.as_ref().expect("profile.build should be Some");
    assert_eq!(build.default_goal.as_deref(), Some("verify"));
}
