//! What oprobe says of programs that were not written for it: recordings of sccache, rustic and
//! iceberg-rust (each a real run of theirs, with oprobe-trace 1.6.2 on their operator, against
//! oprobe's own lab with one fault or none). Each conclusion here was read against what the lab
//! did; 18.4 got the ones named in the comments wrong.
//!
//! `tests/fixtures/recorded/*.json.zst`: keys are hashed, hosts and request ids left out.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The recordings unpacked in a directory of their own, and the CLI beside them.
struct Recorded(tempfile::TempDir);

impl Recorded {
    fn new(names: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for n in names {
            let file = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/recorded/{n}.json.zst"));
            let bytes = zstd::decode_all(std::fs::File::open(file).unwrap()).unwrap();
            std::fs::write(dir.path().join(format!("{n}.oprobe")), bytes).unwrap();
        }
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(format!("{name}.oprobe"))
    }

    fn show(&self, names: &[&str]) -> Value {
        let o = Command::new(env!("CARGO_BIN_EXE_oprobe"))
            .env("OPROBE_DATA_DIR", self.0.path().join("data"))
            .env("OPROBE_CONFIG", self.0.path().join("config.toml"))
            .arg("show")
            .args(names.iter().map(|n| self.path(n)))
            .args(["-o", "json"])
            .output()
            .unwrap();
        serde_json::from_slice(&o.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stderr)))
    }

    fn report(&self, name: &str) -> Value {
        self.show(&[name])["report"].take()
    }
}

/// `(code, remedy path)` of each finding, the first first.
fn findings(r: &Value) -> Vec<(&str, &str)> {
    r["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let path = f["remedy"]["path"].as_str().unwrap_or("");
            (f["code"].as_str().unwrap(), path)
        })
        .collect()
}

/// A compiler cache asks for what is not there: that is its miss, and no failure (18.4: "33.4 %
/// of operations failed", on a service without a fault).
#[test]
fn a_compiler_cache_on_a_healthy_service_has_no_finding() {
    let r = Recorded::new(&["sccache-clean"]).report("sccache-clean");
    assert_eq!(findings(&r), [], "{:#}", r["findings"]);
    assert_eq!(r["summary"]["failed_ops_count"], 0);
    assert!(r["resilience"]["absent_ops_count"].as_u64().unwrap() > 100);
}

/// … and where it does fail, that is what is said: 18.4 named neither, "run invalid".
#[test]
fn its_failures_are_named_with_the_layer_it_lacks() {
    let r = Recorded::new(&["sccache-flaky"]).report("sccache-flaky");
    let f = findings(&r);
    assert_eq!(f[0], ("errors", "layers.retry"), "{f:?}");
    let failed = r["summary"]["failed_ops_count"].as_u64().unwrap();
    assert_eq!(failed, 55, "the misses are not among them");
    let headline = r["verdict"]["headline"].as_str().unwrap();
    assert!(headline.contains("no RetryLayer"), "{headline}");
}

/// Two backups of one repository read its index once each: nothing is read twice (18.4 offered a
/// cache for it).
#[test]
fn a_backup_reads_nothing_twice() {
    let r = Recorded::new(&["rustic-backup"]).report("rustic-backup");
    assert_eq!(findings(&r), [], "{:#}", r["findings"]);
}

/// A query engine that spawns tasks loses the label in them: the units of work lack those
/// operations, and it is said.
#[test]
fn operations_outside_every_label_are_said() {
    let r = Recorded::new(&["iceberg-clean"]).report("iceberg-clean");
    let said = |w: &Value| w.as_str().unwrap().contains("ran outside any label");
    let warnings = r["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(said), "{warnings:#?}");
}

/// Before and after: by the unit of work the application labels, and only when the recordings
/// can tell. 18.4 compared the operations, which a limit makes slower while the queries get
/// faster, and called it worse.
#[test]
fn before_and_after_are_compared_by_the_work() {
    let of = |before: &str| {
        let after = format!("{before}-after");
        let v = Recorded::new(&[before, &after]).show(&[before, &after]);
        v["comparison"]["change"].clone()
    };
    let limited = of("iceberg-limited");
    assert_eq!(limited["verdict"], "not_comparable", "{limited:#}");
    assert_eq!(limited["of"], "units", "{limited:#}");
    let cut = of("iceberg-stragglers");
    assert_eq!(cut["verdict"], "improved", "{cut:#}");
    assert_eq!(cut["of"], "units", "{cut:#}");
}
