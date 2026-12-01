use std::fs::read_to_string;
use std::path::PathBuf;

use glob::glob;

use pommes::Project;

#[test]
fn all() {
    let mut count = 0usize;
    for found in glob("./tests/**/pom.xml.fixture").unwrap() {
        let path: PathBuf = found.unwrap();
        println!("path: {}", path.display());

        let contents = read_to_string(path).unwrap();
        let _parsed: Project = serde_xml_rs::from_str(&contents).unwrap();
        count += 1;
    }

    assert!(count >= 4, "expected at least 4 POM fixtures, found {}", count);
}

#[test]
fn mojo_parent_dependency_management_is_populated() {
    let contents = read_to_string("./tests/data/mojo-parent-50/pom.xml.fixture")
        .expect("mojo-parent-50 fixture should be readable");
    let project: Project = serde_xml_rs::from_str(&contents).expect("mojo-parent-50 fixture should parse");

    let managed_deps = project
        .dependency_management
        .expect("mojo-parent-50 should have dependencyManagement")
        .dependencies
        .expect("mojo-parent-50 dependencyManagement should have dependencies")
        .dependencies;

    assert!(
        !managed_deps.is_empty(),
        "mojo-parent-50 dependencyManagement should not be empty"
    );
    assert!(
        managed_deps
            .iter()
            .any(|d| d.group_id == "org.apache.maven" && d.artifact_id == "maven-plugin-api"),
        "expected org.apache.maven:maven-plugin-api in dependencyManagement, got {:?}",
        managed_deps
    );
    assert!(
        managed_deps
            .iter()
            .any(|d| d.group_id == "junit" && d.artifact_id == "junit"),
        "expected junit:junit in dependencyManagement, got {:?}",
        managed_deps
    );
}
