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
