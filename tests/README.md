# doing real-world tests

Place `pom.xml.fixture` files somewhere in this directory (e.g. exploded tarballs or git
checkouts of projects using Maven, with `pom.xml` renamed to `pom.xml.fixture` so automated
dependency scanners do not treat test fixtures as live manifests), and run `cargo test`, which
will find all `pom.xml.fixture` files and try to parse them. If this doesn't work, you've found
a bug!
