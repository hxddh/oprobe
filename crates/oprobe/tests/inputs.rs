//! No user input yields `internal` (design v4 §8): a sweep of bad inputs through the CLI
//! (`-o json`). Every error must be classified (`usage.*`, `config.*`, `auth.*`, `safety.*` or
//! `run.*`) and exit 2 for usage and config errors.

use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

fn cmd(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_oprobe"));
    c.env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
        .stdin(Stdio::null());
    c
}

/// Run the CLI with `-o json`; returns `(exit code, error code, error)`.
fn cli_error(dir: &Path, args: &[&str]) -> (i32, String, Value) {
    let o = cmd(dir).args(args).args(["-o", "json"]).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| {
        panic!(
            "{args:?}: no JSON on stdout ({e}): {out}\nstderr: {}",
            String::from_utf8_lossy(&o.stderr)
        )
    });
    assert_eq!(v["type"], "error", "{args:?} did not fail: {v}");
    let code = v["error"]["code"].as_str().unwrap().to_owned();
    (o.status.code().unwrap_or(-1), code, v["error"].clone())
}

#[test]
fn bad_inputs_are_classified_usage_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("bad.toml"),
        "url = \"memory://\"\nlayers = 3\n",
    )
    .unwrap();
    let bad_file = dir.path().join("bad.toml");
    let bad_file = bad_file.to_str().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (&["run", "ftp://x"], "usage."),
        (&["run", "s3://"], "usage."),
        (&["run", "memory://", "--preset", "nope"], "usage."),
        (&["run", "memory://", "-d", "5x"], "usage."),
        (&["run", "memory://", "-c", "0"], "usage."),
        (&["run", "memory://", "--rate", "-3"], "usage."),
        (&["run", "memory://", "--object-size", "lots"], "usage."),
        (&["run", "memory://", "--max-bytes", "lots"], "usage."),
        (&["run", "memory://", "--set", "novalue"], "usage."),
        (
            &["run", "memory://", "--set", "layers.retry.max_times=lots"],
            "usage.",
        ),
        (&["run", "memory://", "--set", "read.chunk=1"], "usage."),
        (&["run", "memory://", "--set", "http.version=h3"], "usage."),
        (
            &[
                "run",
                "memory://",
                "--set",
                "layers.tail_cut.percentile=100",
            ],
            "usage.",
        ),
        (&["run", "memory://", "--set", "concurrency=0"], "usage."),
        (&["run", "memory://", "--set", "mix=["], "usage."),
        (
            &["run", "memory://", "--set", "options.no_such_option=1"],
            "config.",
        ),
        (
            &["run", "s3://bkt", "--set", "options.endpoint=ftp://x"],
            "usage.",
        ),
        (&["run", "no-such-operator"], "usage."),
        (&["run", "missing.toml"], "usage."),
        (&["run", bad_file], "config."),
        (&["show", "no-such-run"], "usage."),
        (&["prove", "no-such-run"], "usage."),
        (&["prove", "last", "--objective", "cost"], "usage."),
        (&["lab", "nope"], "usage."),
    ];
    for (args, family) in cases {
        let (exit, code, err) = cli_error(dir.path(), args);
        assert!(code.starts_with(family), "{args:?}: {code} ({err})");
        assert_eq!(exit, 2, "{args:?}: {code} ({err})");
        assert!(
            err["message"].as_str().is_some_and(|m| !m.is_empty()),
            "{args:?}: no message ({err})"
        );
    }
}

#[test]
fn near_misses_get_a_did_you_mean_hint() {
    let dir = tempfile::tempdir().unwrap();
    for (args, want) in [
        (
            &["run", "memory://", "--preset", "smal-files"][..],
            "small-files",
        ),
        (
            &["run", "memory://", "--set", "layers.retry.max_tims=2"][..],
            "layers.retry.max_times",
        ),
        (
            &["run", "memory://", "--set", "concurency=2"][..],
            "concurrency",
        ),
        (&["lab", "stragglrs"][..], "stragglers"),
    ] {
        let (_, _, err) = cli_error(dir.path(), args);
        let hint = err["hint"].as_str().unwrap_or_default();
        assert!(hint.contains(want), "{args:?}: {hint}");
    }
}

/// Missing credentials are `auth.no_credentials`, not `internal` (from the preflight).
#[test]
fn missing_gcs_credentials_are_auth_no_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let (exit, code, err) = cli_error(
        dir.path(),
        &[
            "run",
            "gcs://oprobe-no-such-bucket/x",
            "-d",
            "1s",
            "--set",
            "options.disable_vm_metadata=true",
            "--set",
            "options.disable_config_load=true",
        ],
    );
    assert_eq!(code, "auth.no_credentials", "{err}");
    assert_eq!(exit, 1);
}

/// Formats other than text and JSON are refused before anything runs.
#[test]
fn only_text_and_json_outputs_exist() {
    let dir = tempfile::tempdir().unwrap();
    for f in ["ndjson", "md", "html"] {
        let o = cmd(dir.path())
            .args(["show", "--list", "-o", f])
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2), "-o {f}");
    }
}

/// A pasted web address that is not a storage URL is refused without echoing its signature
/// (a pre-signed URL, a SAS token) or credentials, on stdout or stderr.
#[cfg(not(feature = "all-services"))]
#[test]
fn a_refused_web_address_never_echoes_its_secrets() {
    let dir = tempfile::tempdir().unwrap();
    for url in [
        "https://user:hunter2@minio.local:9000/b/x?X-Amz-Signature=deadbeef1234&X-Amz-Credential=AKIAEXAMPLE",
        "https://example.com/c/blob?sv=2024-01-01&sig=sastoken1234",
        "https://b.s3-website-us-east-1.amazonaws.com/k?X-Amz-Signature=deadbeef1234",
    ] {
        let o = cmd(dir.path())
            .args(["run", url, "-o", "json"])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        let err = String::from_utf8_lossy(&o.stderr);
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{url}: {e}: {out}"));
        assert_eq!(v["error"]["code"], "usage.invalid_argument", "{v}");
        assert_eq!(o.status.code(), Some(2));
        for secret in ["hunter2", "deadbeef1234", "AKIAEXAMPLE", "sastoken1234"] {
            assert!(!out.contains(secret), "{secret} on stdout: {out}");
            assert!(!err.contains(secret), "{secret} on stderr: {err}");
        }
    }
    // An S3 website address is not an API endpoint: no region is made of it.
    let (_, _, e) = cli_error(
        dir.path(),
        &["run", "https://b.s3-website-us-east-1.amazonaws.com/k"],
    );
    assert!(!e.to_string().contains("region=website"), "{e}");
    assert!(
        e["hint"]
            .as_str()
            .is_some_and(|h| h.contains("s3://bucket/prefix")),
        "{e}"
    );
}

/// 12.0: a TOML error never prints the value of a secret, wherever the value stands: on the
/// line after its key, in an array, or in a table of the wrong type.
#[test]
fn a_toml_error_never_prints_a_secrets_value() {
    let dir = tempfile::tempdir().unwrap();
    let op = dir.path().join("op.toml");
    for body in [
        "options = {\n password =\n 123456\n}",
        "options = {\n password = [\n \"a=b\",\n 123456\n ]\n}",
        "options = \"password=123456\"",
        "[options]\npassword = 123456",
        "[layers]\nretry = 123456",
    ] {
        std::fs::write(&op, format!("url = \"memory://\"\n{body}\n")).unwrap();
        let args = ["run", op.to_str().unwrap(), "--dry-run"];
        let o = cmd(dir.path()).args(args).output().unwrap();
        let text = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(2), "{body}: {text}");
        assert!(!text.contains("123456"), "{body}: {text}");
        assert!(text.contains("line "), "{body}: {text}");
        let (_, _, e) = cli_error(dir.path(), &args);
        assert!(!e.to_string().contains("123456"), "{body}: {e}");
    }
}

/// An S3 endpoint that answers by bucket name, as AWS does to the usual mistakes. Every other
/// call succeeds with an empty body.
fn s3_mistakes() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = std::sync::Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let (mut c, count) = (c.unwrap(), count.clone());
            std::thread::spawn(move || {
                let (mut head, mut b) = (Vec::new(), [0u8; 1]);
                while !head.ends_with(b"\r\n\r\n") {
                    if c.read(&mut b).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(b[0]);
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let length = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")?
                            .trim()
                            .parse()
                            .ok()
                    })
                    .unwrap_or(0usize);
                let mut body = vec![0u8; length];
                c.read_exact(&mut body).unwrap();
                let mut words = head.split_whitespace();
                let (method, path) = (words.next().unwrap(), words.next().unwrap());
                let list = path.contains("list-type");
                if list || method != "HEAD" {
                    count.fetch_add(1, Ordering::Relaxed);
                }
                let error = |status, code: &str, message: &str| {
                    let xml = format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code><Message>{message}</Message></Error>"
                    );
                    (status, xml)
                };
                let bucket = path.trim_start_matches('/').split(['/', '?']).next();
                let (status, body) = match bucket.unwrap() {
                    "nobucket" => error(404, "NoSuchBucket", "The specified bucket does not exist"),
                    "redirect" => error(301, "PermanentRedirect", "The bucket you are attempting to access must be addressed using the specified endpoint."),
                    "badregion" => error(400, "AuthorizationHeaderMalformed", "the region 'us-east-1' is wrong; expecting 'eu-west-1'"),
                    "nolist" if list => error(403, "AccessDenied", "Access Denied"),
                    "nowrite" if method == "PUT" => error(403, "AccessDenied", "Access Denied"),
                    "nodelete" if method == "DELETE" => error(403, "AccessDenied", "Access Denied"),
                    _ if list => (200, "<?xml version=\"1.0\"?><ListBucketResult><IsTruncated>false</IsTruncated><KeyCount>0</KeyCount></ListBucketResult>".into()),
                    _ => (200, String::new()),
                };
                let _ = c.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(),
                        if method == "HEAD" { "" } else { &body }
                    )
                    .as_bytes(),
                );
            });
        }
    });
    (url, seen)
}

/// The usual S3 mistakes say what to change (18.2: "check the credentials and permissions of
/// the operator" for all of them, and a wrong region was `internal`).
#[test]
fn s3_mistakes_name_the_refused_call_and_what_to_change() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = s3_mistakes();
    let endpoint = format!("options.endpoint={url}");
    let common = [
        "--set",
        &endpoint,
        "--set",
        "options.region=us-east-1",
        "--set",
        "options.access_key_id=k",
        "--set",
        "options.secret_access_key=s",
        "-d",
        "1s",
    ];
    // Bucket, code, exit code, what the message says, what the hint says.
    let cases = [
        (
            "nobucket",
            "storage.not_found",
            1,
            "bucket not found",
            "bucket name",
        ),
        (
            "redirect",
            "config.invalid",
            2,
            "wrong region",
            "options.region=",
        ),
        (
            "badregion",
            "config.invalid",
            2,
            "expecting 'eu-west-1'",
            "options.region=",
        ),
        (
            "nolist",
            "auth.denied",
            1,
            "may not list the target",
            "s3:ListBucket",
        ),
        (
            "nowrite",
            "auth.denied",
            1,
            "may not write a test object",
            "--existing PREFIX",
        ),
        (
            "nodelete",
            "auth.denied",
            1,
            "may not delete a test object",
            "allow deletes",
        ),
    ];
    for (bucket, code, exit, message, hint) in cases {
        let target = format!("s3://{bucket}/x");
        let mut args = vec!["run", target.as_str()];
        args.extend(common);
        let (got_exit, got, e) = cli_error(dir.path(), &args);
        assert_eq!((got.as_str(), got_exit), (code, exit), "{bucket}: {e}");
        assert!(e["message"].as_str().unwrap().contains(message), "{e}");
        assert!(e["hint"].as_str().unwrap().contains(hint), "{bucket}: {e}");
    }
    // The dry run marks the call that was refused, not the ones before it.
    let mut args = vec!["run", "s3://nowrite/x", "--dry-run"];
    args.extend(common);
    let o = cmd(dir.path()).args(&args).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("list ✓ · write + delete ✗"), "{text}");
}

/// A data directory that cannot be written stops a run before anything is sent (18.2 found
/// out after it had uploaded the dataset, and hinted at the storage's credentials).
#[test]
fn an_unwritable_data_directory_is_found_before_anything_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    // A file where the directory should be: refused for every user, root included.
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    // In the way of it, or in its place.
    for data in [file.join("data"), file.clone()] {
        let (url, seen) = s3_mistakes();
        let o = cmd(dir.path())
            .env("OPROBE_DATA_DIR", &data)
            .args(["run", "s3://b/x", "-d", "1s", "-o", "json", "--set"])
            .arg(format!("options.endpoint={url}"))
            .args(["--set", "options.region=us-east-1"])
            .args(["--set", "options.access_key_id=k"])
            .args(["--set", "options.secret_access_key=s"])
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let e = &v["error"];
        assert_eq!(e["code"], "config.invalid", "{v}");
        assert_eq!(o.status.code(), Some(2), "{v}");
        let message = e["message"].as_str().unwrap();
        assert!(message.contains(data.to_str().unwrap()), "{e}");
        assert!(
            e["hint"].as_str().unwrap().contains("OPROBE_DATA_DIR"),
            "{e}"
        );
        assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 0, "{e}");
    }
}

/// A directory that cannot be made says so (18.2: a permission error on one asked for AWS keys).
#[test]
fn a_directory_that_cannot_be_made_is_not_a_credentials_problem() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    let url = format!("fs://{}/sub", file.display());
    let (exit, code, e) = cli_error(dir.path(), &["run", &url, "-d", "1s"]);
    assert_eq!((exit, code.as_str()), (2, "config.invalid"), "{e}");
    let hint = e["hint"].as_str().unwrap();
    assert!(hint.contains("directory") && !hint.contains("AWS"), "{e}");
}
