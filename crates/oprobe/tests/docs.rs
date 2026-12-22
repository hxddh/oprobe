//! The documentation stays in sync with the code.
//!
//! - `llms-full.txt` is the docs in one file. Refresh it with `OPROBE_BLESS=1 cargo test --test
//!   docs` after changing a page.
//! - `docs/cli.md` names every command and every flag that `--help` shows.
//! - Relative links between the docs resolve.

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).to_path_buf()
}

/// Pages concatenated into `llms-full.txt` (llmstxt.org), in reading order.
const LLMS_FULL: &[&str] = &[
    "README.md",
    "docs/getting-started.md",
    "docs/concepts.md",
    "docs/operator.md",
    "docs/cli.md",
    "docs/reading-the-profile.md",
    "docs/accuracy.md",
    "docs/embedding.md",
    "docs/app.md",
    "docs/install.md",
    "docs/troubleshooting.md",
    "docs/privacy.md",
];

fn llms_full() -> String {
    let mut out = String::from(
        "# oprobe — full documentation\n\n> Every page of the oprobe documentation in one file \
         (generated from README.md and docs/; see llms.txt for the index).\n",
    );
    for p in LLMS_FULL {
        let text = std::fs::read_to_string(root().join(p))
            .unwrap_or_else(|e| panic!("{p} is listed in LLMS_FULL but cannot be read: {e}"));
        out.push_str(&format!("\n\n<!-- source: {p} -->\n\n"));
        out.push_str(text.trim_end());
        out.push('\n');
    }
    out
}

#[test]
fn llms_full_matches_the_docs() {
    let path = root().join("llms-full.txt");
    let want = llms_full();
    if std::env::var_os("OPROBE_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "llms-full.txt is out of date with the docs; regenerate it with \
         `OPROBE_BLESS=1 cargo test --test docs`"
    );
}

/// Files other parts of the project own (links to them may land before the file does).
const LINKED_ELSEWHERE: &[&str] = &["../AGENTS.md", "AGENTS.md"];

/// Relative links between the docs point at files that exist.
#[test]
fn relative_doc_links_resolve() {
    let root = root();
    let mut files = vec![root.join("README.md"), root.join("README.zh-CN.md")];
    for e in std::fs::read_dir(root.join("docs")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "md") {
            files.push(p);
        }
    }
    let mut broken = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let dir = f.parent().unwrap();
        for (i, _) in text.match_indices("](") {
            let rest = &text[i + 2..];
            let Some(end) = rest.find(')') else { continue };
            let link = rest[..end].split('#').next().unwrap_or("").trim();
            if link.is_empty()
                || link.contains("://")
                || link.starts_with("mailto:")
                || link.contains(' ')
            {
                continue;
            }
            if !dir.join(link).exists() && !LINKED_ELSEWHERE.contains(&link) {
                broken.push(format!("{}: {link}", f.display()));
            }
        }
    }
    assert!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));
}

/// `oprobe [COMMAND] --help`, as the user sees it.
fn help(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .args(args)
        .arg("--help")
        .env("NO_COLOR", "1")
        .env("COLUMNS", "200")
        .output()
        .unwrap();
    assert!(out.status.success(), "oprobe {args:?} --help failed");
    String::from_utf8(out.stdout).unwrap()
}

/// The long flags of a help text (`--max-requests`), from its option lines.
fn long_flags(help: &str) -> Vec<String> {
    let mut flags = Vec::new();
    for line in help.lines() {
        let l = line.trim_start();
        if !l.starts_with('-') {
            continue;
        }
        for word in l.split([' ', ',', '=', '<', '[']) {
            if let Some(name) = word.strip_prefix("--")
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                && !flags.contains(&format!("--{name}"))
            {
                flags.push(format!("--{name}"));
            }
        }
    }
    flags
}

/// `doc` names `flag` as a whole word (`--max` is not `--max-bytes`).
fn mentions(doc: &str, flag: &str) -> bool {
    doc.match_indices(flag).any(|(i, _)| {
        doc[i + flag.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-'))
    })
}

/// The subcommands `oprobe --help` lists.
fn commands(help: &str) -> Vec<String> {
    let Some((_, rest)) = help.split_once("Commands:") else {
        return Vec::new();
    };
    rest.lines()
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .filter(|c| *c != "help")
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_cli_reference_names_every_command_and_flag() {
    let doc = std::fs::read_to_string(root().join("docs/cli.md")).unwrap();
    let top = help(&[]);
    let cmds = commands(&top);
    assert!(
        cmds.iter().any(|c| c == "run") && cmds.iter().any(|c| c == "prove"),
        "unexpected `oprobe --help`: {top}"
    );
    let mut missing = Vec::new();
    for c in &cmds {
        if !doc.contains(&format!("## `oprobe {c}")) {
            missing.push(format!("a `## `oprobe {c}` section"));
        }
    }
    for args in std::iter::once(Vec::new()).chain(cmds.iter().map(|c| vec![c.as_str()])) {
        for f in long_flags(&help(&args)) {
            if !mentions(&doc, &f) {
                missing.push(format!("{f} (oprobe {})", args.join(" ")));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "docs/cli.md does not mention:\n{}",
        missing.join("\n")
    );
}

/// The README promises only the checks the installers always run (design v6 §8, U7): the
/// minisign signature is checked only when a release embeds a key, so the README does not
/// mention it (docs/install.md explains when it applies).
#[test]
fn the_readme_does_not_promise_a_signature_check() {
    for f in ["README.md", "README.zh-CN.md"] {
        let text = std::fs::read_to_string(root().join(f)).unwrap();
        assert!(
            !text.to_lowercase().contains("minisign"),
            "{f} mentions minisign; see docs/install.md#verifying-a-download"
        );
    }
}

/// Double-clicking a `.oprobe` file opens it (A6): the Linux `.desktop` entry passes the files
/// and claims the MIME type its shared-mime-info file defines, and the MSI registers the
/// extension with the binary.
#[test]
fn the_packages_register_run_files() {
    let read = |f: &str| std::fs::read_to_string(root().join(f)).unwrap();
    let desktop = read("packaging/desktop/io.github.hxddh.oprobe.desktop");
    let lines: Vec<&str> = desktop.lines().collect();
    assert!(lines.contains(&"Exec=oprobe %F"), "{desktop}");
    assert!(
        lines.contains(&"MimeType=application/x-oprobe-run;"),
        "{desktop}"
    );
    let mime = read("packaging/desktop/io.github.hxddh.oprobe.xml");
    assert!(
        mime.contains("<mime-type type=\"application/x-oprobe-run\">")
            && mime.contains("<glob pattern=\"*.oprobe\"/>"),
        "{mime}"
    );
    let wxs = read("packaging/windows/oprobe.wxs");
    assert!(
        wxs.contains("<Extension Id=\"oprobe\" ContentType=\"application/x-oprobe-run\">")
            && wxs.contains(
                "<Verb Id=\"open\" TargetFile=\"oprobe.exe\" Argument=\"&quot;%1&quot;\" />"
            ),
        "{wxs}"
    );
}

/// The GitHub release is the binary's one channel: the release notes advertise no package
/// manager and no crates.io install, and the workflow publishes one crate, `oprobe-trace`.
#[test]
fn release_notes_name_only_the_release_assets() {
    let yml = std::fs::read_to_string(root().join(".github/workflows/release.yml")).unwrap();
    let notes = yml
        .split("- name: Release notes from CHANGELOG")
        .nth(1)
        .and_then(|s| s.split("- uses:").next())
        .unwrap();
    assert!(notes.contains("install.sh") && notes.contains("install.ps1"));
    for channel in ["brew ", "scoop ", "winget ", "cargo install"] {
        assert!(
            !notes.contains(channel),
            "the release notes name `{channel}`"
        );
    }
    let published: Vec<&str> = yml
        .lines()
        .filter(|l| l.contains("cargo publish "))
        .collect();
    assert_eq!(published.len(), 1, "{published:?}");
    assert!(
        published[0].trim().ends_with("-p oprobe-trace"),
        "{published:?}"
    );
}

/// The release workflow tags a version only after its tests and builds passed: `plan` (which
/// runs first) never creates or pushes a tag, and the job that does needs every build. 9.3.1
/// was tagged by `plan` before its tests failed, and the version could not be released again.
/// The release smoke test looks for the report a 10.x binary writes, in `show last` (`run -o json`
/// is the brief, which names no format): a check of `run`'s output for `oprobe.report/7` failed
/// every packaged binary of 10.0.0 after its tests had passed.
#[test]
fn the_release_smoke_test_looks_for_the_current_report_format() {
    let src =
        std::fs::read_to_string(root().join("crates/oprobe-core/src/model/report.rs")).unwrap();
    let schema = src
        .lines()
        .find_map(|l| l.strip_prefix("pub const REPORT_SCHEMA: &str = \""))
        .and_then(|rest| rest.split('"').next())
        .expect("REPORT_SCHEMA in report.rs");
    let yml = std::fs::read_to_string(root().join(".github/workflows/release.yml")).unwrap();
    let looked_for: Vec<&str> = yml
        .match_indices("\"oprobe.report/")
        .map(|(i, _)| yml[i + 1..].split('"').next().unwrap())
        .collect();
    assert!(
        !looked_for.is_empty(),
        "the release smoke test looks for no report"
    );
    for found in looked_for {
        assert_eq!(
            found, schema,
            "release.yml looks for {found}; the binary writes {schema}"
        );
    }
}

/// 10.1.0 published while CI failed on its commit: the release ran its own Linux tests and
/// nothing else. It now waits for CI's run on the same commit, and the crates.io job fails,
/// rather than shows green, when nothing was published.
#[test]
fn the_release_waits_for_ci_and_fails_without_a_crates_token() {
    // A Windows checkout ends its lines with CRLF.
    let yml = std::fs::read_to_string(root().join(".github/workflows/release.yml"))
        .unwrap()
        .replace("\r\n", "\n");
    let meta = yml
        .split("\n  meta:\n")
        .nth(1)
        .and_then(|s| s.split("\n  build:\n").next())
        .expect("the meta job");
    assert!(meta.contains(".github/scripts/ci-gate.sh"), "{meta}");
    assert!(meta.contains("actions: read"), "{meta}");
    assert!(root().join(".github/scripts/ci-gate.sh").is_file());
    let no_token = yml
        .split("- name: crates.io token not configured")
        .nth(1)
        .and_then(|s| s.split("- uses:").next())
        .expect("the no-token step");
    assert!(no_token.contains("exit 1"), "{no_token}");
}

#[test]
fn the_release_is_tagged_only_after_it_was_built() {
    // A Windows checkout ends its lines with CRLF; the checks below read LF.
    let yml = std::fs::read_to_string(root().join(".github/workflows/release.yml"))
        .unwrap()
        .replace("\r\n", "\n");
    // A job runs from its `  name:` line to the next line indented by exactly two spaces.
    let job = |name: &str| -> String {
        let head = format!("  {name}:");
        let mut lines = yml.lines().skip_while(|l| *l != head);
        let first = lines.next().unwrap_or_else(|| panic!("no job {name}"));
        let body = lines
            .take_while(|l| !(l.starts_with("  ") && !l.starts_with("   ") && l.ends_with(':')));
        std::iter::once(first)
            .chain(body)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let tags = |text: &str| text.contains("git tag") || text.contains("git push");
    for early in ["plan", "meta", "build", "macos-universal", "linux-desktop"] {
        assert!(
            !tags(&job(early)),
            "the `{early}` job creates or pushes a tag"
        );
    }
    let publish = job("publish");
    assert!(tags(&publish), "the `publish` job tags the release");
    let needs = publish.lines().find(|l| l.contains("needs:")).unwrap();
    for build in ["meta", "build", "macos-universal", "linux-desktop"] {
        assert!(
            needs.contains(build),
            "publish does not need `{build}`: {needs}"
        );
    }
    // The tag comes before the GitHub release that names it, after every asset step.
    // The status of `if x=$(a | b)` is `b`'s: a test of a pipeline's output must read it first
    // (v9.3.3's first run took a missing tag for one on "" and stopped the release).
    for line in yml.lines().filter(|l| l.trim_start().starts_with("if ")) {
        let tested = line.split_once("$(").map(|(_, rest)| rest);
        assert!(
            !(line.contains("=$(") && tested.is_some_and(|r| r.contains('|'))),
            "a pipeline's status tested in `{}`",
            line.trim()
        );
    }
    let tag_at = publish.find("git tag").unwrap();
    assert!(tag_at < publish.find("softprops/action-gh-release").unwrap());
    assert!(tag_at > publish.find("attest-build-provenance").unwrap());
    // Without its token the crates.io publish is skipped as a step, never a green no-op.
    let crates = job("crates-io");
    let (before, publish_step) = crates.split_once("- name: cargo publish").unwrap();
    assert!(
        publish_step.contains("if: env.HAS_TOKEN == 'true'"),
        "{publish_step}"
    );
    // The registry token is the publish step's alone, and only `publish` may write (11.1:
    // `contents: write` for every job, whose build scripts saw the persisted token).
    assert!(
        publish_step.contains("CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}")
            && !before.contains("CARGO_REGISTRY_TOKEN: ${{"),
        "{crates}"
    );
    let top = yml.split("\njobs:").next().unwrap();
    assert!(top.contains("permissions:\n  contents: read"), "{top}");
    for job_name in [
        "plan",
        "meta",
        "ci-gate",
        "build",
        "macos-universal",
        "linux-desktop",
    ] {
        assert!(
            !job(job_name).contains("contents: write"),
            "the `{job_name}` job may write"
        );
    }
    for job_name in ["meta", "build", "macos-universal", "linux-desktop"] {
        assert!(
            job(job_name).contains("persist-credentials: false"),
            "the `{job_name}` job keeps the checkout's token"
        );
    }
}

/// The `Cargo.toml` line that adds `oprobe-trace` works when pasted: it is not on crates.io,
/// so the first uncommented one is the git dependency on this version's tag.
#[test]
fn the_oprobe_trace_dependency_line_resolves_when_pasted() {
    let version = env!("CARGO_PKG_VERSION");
    for page in ["README.md", "README.zh-CN.md", "docs/embedding.md"] {
        let text = std::fs::read_to_string(root().join(page)).unwrap();
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with("oprobe-trace ="))
            .unwrap_or_else(|| panic!("{page} has no oprobe-trace dependency line"));
        assert!(
            line.contains(r#"git = "https://github.com/hxddh/oprobe""#)
                && line.contains(&format!(r#"tag = "v{version}""#)),
            "{page}: `{line}` does not resolve today (want the git dependency on v{version})"
        );
    }
}

/// Every flag an error, a hint or a message names is one oprobe takes (U4: 9.3.3 told the user
/// to "use --http auto", a flag that does not exist; the check covered `hints.rs` only). Every
/// string literal of the sources outside their tests is scanned.
#[test]
fn messages_name_only_flags_that_exist() {
    let top = help(&[]);
    let mut known: Vec<String> = long_flags(&top);
    for c in commands(&top) {
        known.extend(long_flags(&help(&[c.as_str()])));
    }
    known.extend(["--help", "--version"].map(str::to_owned));
    // Hidden flags are flags too (`--config`, `oprobe lab --max-store-size`).
    let args = std::fs::read_to_string(root().join("crates/oprobe/src/cli/args.rs")).unwrap();
    let mut long = false;
    for line in args.lines().map(str::trim) {
        if line.starts_with("#[arg(") {
            long = line.contains("long");
        } else if line == "long," || line.starts_with("long ") {
            long = true;
        }
        if let Some((field, _)) = line.strip_prefix("pub ").and_then(|l| l.split_once(':')) {
            if long {
                known.push(format!("--{}", field.trim().replace('_', "-")));
            }
            long = false;
        }
    }
    // Other programs' flags (`cargo install --locked --git …`, the clipboard tools).
    let foreign = [
        "--features",
        "--no-default-features",
        "--locked",
        "--git",
        "--release",
        "--clipboard",
        "--input",
        "--output",
        "--no-newline",
    ];
    let mut bad = Vec::new();
    let mut files = Vec::new();
    for dir in [
        "crates/oprobe-core/src",
        "crates/oprobe/src",
        "crates/oprobe-trace/src",
    ] {
        collect_rs(&root().join(dir), &mut files);
    }
    for f in files {
        // CRLF on a Windows checkout: the test module's marker below is matched on `\n`.
        let src = std::fs::read_to_string(&f).unwrap().replace("\r\n", "\n");
        // Up to the test module (test-only items above it are scanned too).
        let src = src.split("#[cfg(test)]\nmod ").next().unwrap_or("");
        for line in src.lines() {
            let code = line.trim_start();
            if code.starts_with("//") || code.starts_with("#[") {
                continue;
            }
            // The string literals of the line.
            for (k, lit) in code.split('"').enumerate() {
                if k % 2 == 0 {
                    continue;
                }
                for (i, _) in lit.match_indices("--") {
                    if i > 0 && !lit[..i].ends_with([' ', '`', '(', '\'']) {
                        continue;
                    }
                    let name: String = lit[i + 2..]
                        .chars()
                        .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                        .collect();
                    let flag = format!("--{name}");
                    if !name.starts_with(|c: char| c.is_ascii_lowercase())
                        || known.contains(&flag)
                        || foreign.contains(&flag.as_str())
                    {
                        continue;
                    }
                    bad.push(format!("{}: {flag} in {line:?}", f.display()));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "messages name flags oprobe does not take:\n{}",
        bad.join("\n")
    );
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_rs(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Both READMEs list every finding of the catalog in their table, and both mention `run --prove`
/// (design v11 §7: README.zh-CN's table lagged a release behind, and 10.0's headline was in
/// neither).
#[test]
fn both_readmes_list_every_finding_and_run_prove() {
    let catalog =
        std::fs::read_to_string(root().join("crates/oprobe-core/src/analysis/catalog.rs")).unwrap();
    let codes: Vec<&str> = catalog
        .lines()
        .filter_map(|l| l.trim().strip_prefix("code: \""))
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert!(codes.len() >= 14, "{codes:?}");
    for readme in ["README.md", "README.zh-CN.md"] {
        let text = std::fs::read_to_string(root().join(readme)).unwrap();
        let missing: Vec<&&str> = codes
            .iter()
            .filter(|c| !text.contains(&format!("| `{c}` |")))
            .collect();
        assert!(missing.is_empty(), "{readme} has no row for {missing:?}");
        assert!(
            text.contains("--prove"),
            "{readme} does not mention `run --prove`"
        );
    }
}

/// 12.0: a push to main cancelled the nightly run (the schedule runs on `refs/heads/main` too,
/// so both had one concurrency group): the nightly has a group of its own.
#[test]
fn a_push_to_main_does_not_cancel_the_nightly() {
    let yml = std::fs::read_to_string(root().join(".github/workflows/ci.yml"))
        .unwrap()
        .replace("\r\n", "\n");
    let (_, block) = yml.split_once("\nconcurrency:\n").unwrap();
    let group = block
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("group: "))
        .unwrap();
    assert!(
        group.contains("github.event_name == 'schedule' && 'nightly' ||"),
        "{group}"
    );
}
