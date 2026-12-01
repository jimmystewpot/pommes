use pommes::{
    parse_reader, parse_str, parse_str_with_limits, InterpolationLimits, ParseLimits, PomError, PropertyContext,
};

#[test]
fn rejects_dtd_or_entity_expansion() {
    // Classic "billion laughs" internal entity expansion attempt.
    let billion_laughs = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE project [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
  <!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">
  <!ENTITY lol4 "&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;">
]>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>entity-test</artifactId>
  <description>&lol4;</description>
</project>
"#;

    match parse_str(billion_laughs) {
        Err(PomError::XmlSyntax { .. }) => {},
        Err(other) => panic!("expected XmlSyntax error for DTD entity expansion, got {:?}", other),
        Ok(project) => {
            let desc = project.description.as_deref().unwrap_or("");
            assert!(
                !desc.contains("lollollol"),
                "DTD entity must never expand; got description: {:?}",
                desc
            );
        },
    }

    // External entity (XXE) file-read attempt.
    let xxe = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE project [
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
]>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>xxe-test</artifactId>
  <description>&xxe;</description>
</project>
"#;

    match parse_reader(xxe.as_bytes(), &ParseLimits::default()) {
        Err(PomError::XmlSyntax { .. }) => {},
        Err(other) => panic!("expected XmlSyntax error for XXE attempt, got {:?}", other),
        Ok(project) => {
            let desc = project.description.as_deref().unwrap_or("");
            assert!(
                !desc.contains("root:"),
                "XXE external entity must never access local files; got description: {:?}",
                desc
            );
        },
    }
}

#[test]
fn rejects_excessive_xml_nesting_depth() {
    let depth = 20_000;
    let mut xml = String::with_capacity(depth * 7 + 512);
    xml.push_str(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>deep-nesting</artifactId>
  <build>
    <plugins>
      <plugin>
        <groupId>org.example</groupId>
        <artifactId>deep-plugin</artifactId>
        <configuration>"#,
    );
    for _ in 0..depth {
        xml.push_str("<a>");
    }
    for _ in 0..depth {
        xml.push_str("</a>");
    }
    xml.push_str(
        r#"</configuration>
      </plugin>
    </plugins>
  </build>
</project>"#,
    );

    let limits = ParseLimits::default();
    let err =
        parse_str_with_limits(&xml, &limits).expect_err("20,000 nested tags inside <configuration> must be rejected");
    match err {
        PomError::DepthLimitExceeded { limit } => assert_eq!(limit, limits.max_depth),
        other => panic!("expected DepthLimitExceeded, got {:?}", other),
    }
}

#[test]
fn rejects_truncated_and_unclosed_xml() {
    let cases = [
        "<project><modelVersion>4.0.0</modelVersion><artifactId>trunc",
        "<project><modelVersion>4.0.0</modelVersion><artifactId>unclosed</artifactId>",
        "<project><modelVersion>4.0.0</modelVersion><groupId>com.example</artifactId></project>",
        "<?xml version=\"1.0\"?><project",
    ];

    for (idx, input) in cases.iter().enumerate() {
        let err = parse_str(input).expect_err("truncated or unclosed XML must fail");
        assert!(
            matches!(err, PomError::XmlSyntax { .. }),
            "case {} expected XmlSyntax, got {:?}",
            idx,
            err
        );
    }
}

#[test]
fn parses_cdata_and_inline_comments_in_version() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>cdata-and-comments</artifactId>
  <version>1.0<!-- comment -->.0</version>
  <description><![CDATA[hello <world> & friends]]></description>
</project>
"#;

    let project = parse_str(xml).expect("POM with inline comment and CDATA should parse");
    assert_eq!(project.version.as_deref(), Some("1.0.0"));
    assert_eq!(project.description.as_deref(), Some("hello <world> & friends"));
}

#[test]
fn parses_prefixed_maven_namespace() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<m:project xmlns:m="http://maven.apache.org/POM/4.0.0">
  <m:modelVersion>4.0.0</m:modelVersion>
  <m:groupId>com.example</m:groupId>
  <m:artifactId>prefixed-demo</m:artifactId>
  <m:version>1.2.3</m:version>
</m:project>
"#;

    let project = parse_str(xml).expect("POM with prefixed Maven namespace should parse");
    assert_eq!(project.model_version, "4.0.0");
    assert_eq!(project.group_id.as_deref(), Some("com.example"));
    assert_eq!(project.artifact_id, "prefixed-demo");
    assert_eq!(project.version.as_deref(), Some("1.2.3"));
}

#[test]
fn preserves_maven_comparable_versions_and_ranges() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>version-ranges</artifactId>
  <version>1.2.3-SNAPSHOT</version>
  <properties>
    <guava.version>31.1-jre</guava.version>
  </properties>
  <dependencies>
    <dependency>
      <groupId>org.example</groupId>
      <artifactId>range-half-open</artifactId>
      <version>[1.0,2.0)</version>
    </dependency>
    <dependency>
      <groupId>org.example</groupId>
      <artifactId>range-upper-bound</artifactId>
      <version>(,1.0]</version>
    </dependency>
    <dependency>
      <groupId>org.example</groupId>
      <artifactId>range-exact</artifactId>
      <version>[1.0]</version>
    </dependency>
    <dependency>
      <groupId>org.example</groupId>
      <artifactId>snapshot-dep</artifactId>
      <version>1.2.3-SNAPSHOT</version>
    </dependency>
    <dependency>
      <groupId>org.example</groupId>
      <artifactId>final-dep</artifactId>
      <version>3.0.0.Final</version>
    </dependency>
    <dependency>
      <groupId>com.google.guava</groupId>
      <artifactId>guava</artifactId>
      <version>${guava.version}</version>
    </dependency>
  </dependencies>
</project>
"#;

    let project = parse_str(xml).expect("POM with Maven ComparableVersion and ranges should parse");
    assert_eq!(project.version.as_deref(), Some("1.2.3-SNAPSHOT"));

    let ctx = PropertyContext::from_project(&project);
    let interp_limits = InterpolationLimits::default();
    let deps = &project
        .dependencies
        .as_ref()
        .expect("dependencies should be present")
        .dependencies;

    let versions: Vec<String> = deps
        .iter()
        .map(|dep| {
            let raw = dep.version.as_deref().expect("dependency version should be present");
            ctx.resolve(raw, &interp_limits)
                .expect("dependency version should resolve")
                .into_owned()
        })
        .collect();

    assert_eq!(
        versions,
        vec![
            "[1.0,2.0)",
            "(,1.0]",
            "[1.0]",
            "1.2.3-SNAPSHOT",
            "3.0.0.Final",
            "31.1-jre",
        ]
    );
}
