use super::*;
use upstream::test_support::{git, temp_dir};

#[test]
fn a_misspelt_or_incomplete_task_fails() {
    for args in [&["deps-natve"][..], &["sign"], &["--dry-run"]] {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let err = dispatch(&args).expect_err(&format!("{args:?} must fail"));
        assert!(err.to_string().contains("usage: cargo xtask"), "{err}");
    }
    dispatch(&[]).unwrap();
    dispatch(&["--help".to_owned()]).unwrap();
}

#[test]
fn the_installer_icons_pass_ice50() {
    check_icons(&root().join("packaging").join("windows").join("local-image.wxs")).unwrap();
}

#[test]
fn ports_table_parses_by_header() {
    let md = "# Ports\n\n| Our file | Upstream | Upstream path | Upstream commit | Licence |\n|---|---|---|---|---|\n| `crates/lc-pipeline/src/negative.rs` | darktable | `src/iop/negadoctor.c` | 0123456789abcdef | GPL-3.0-or-later |\n| x | darktable | y | (pending) | z |\n";
    let p = parse_ports(md);
    assert_eq!(
        p,
        vec![Port {
            ours: "crates/lc-pipeline/src/negative.rs".into(),
            project: "darktable".into(),
            path: "src/iop/negadoctor.c".into(),
            commit: "0123456789abcdef".into()
        }]
    );
    assert!(upstream_repo("darktable").is_some() && upstream_repo("nope").is_none());
}

#[test]
fn linked_ports_resolve_to_their_upstream_repositories() {
    let md = "| Our file | Upstream project | Upstream path | Upstream commit |\n|---|---|---|---|\n\
| `a.rs` | [DaRkTaBlE](https://github.com/darktable-org/darktable) | `src/a.c` | `0123456789abcdef` |\n\
| `b.rs` | [LensFun](https://github.com/lensfun/lensfun) (via the [`lensfun`](https://crates.io/crates/lensfun) crate) | `libs/b.cpp` | `0123456789abcdef` |\n\
| `c.rs` | [PhotoCraft](https://github.com/storytold/photocraft) | `crates/c.rs` | `0123456789abcdef` |\n\
| `d.rs` | [darktable](https://github.com/darktable-org/darktable) | `src/d.c` | (pending) |\n";
    let ports = parse_ports(md);
    assert_eq!(ports.len(), 3);
    for (port, url) in
        ports.iter().zip(["https://github.com/darktable-org/darktable", "https://github.com/lensfun/lensfun", "https://github.com/storytold/photocraft"])
    {
        assert_eq!(upstream_repo(&port.project), Some(url), "{}", port.project);
    }
}

#[test]
fn ports_keep_a_commit_followed_by_a_note() {
    let md = "| Our file | Upstream | Upstream path | Commit |\n|---|---|---|---|\n\
| a.rs | libraw | a.c | `0123456789abcdef` (0.22.2) |\n\
| b.rs | rawtherapee | b.c | `fedcba9876543210`; camera model PDF |\n\
| c.rs | rawler | c.toml | v0.8.0; immutable tree `0123456789abcdef` |\n\
| d.rs | potrace | d.c | `potrace-1.16.tar.gz; sha256 0123456789abcdef` |\n";
    let commits: Vec<(String, String)> = parse_ports(md).into_iter().map(|p| (p.ours, p.commit)).collect();
    assert_eq!(commits, [("a.rs".to_owned(), "0123456789abcdef".to_owned()), ("b.rs".to_owned(), "fedcba9876543210".to_owned())]);
}

#[test]
fn ports_take_each_upstream_path_before_a_note() {
    let md = "| Our file | Upstream | Upstream path | Commit |\n|---|---|---|---|\n\
| a.rs | darktable | `src/a.c` (local deviation: `blend` differs, see `b.c`) | `0123456789abcdef` |\n\
| b.rs | darktable | `src/b.c`, `src/c.c` (adapted) | `0123456789abcdef` |\n\
| c.rs | darktable | src/d.c | `0123456789abcdef` |\n";
    let paths: Vec<(String, String)> = parse_ports(md).into_iter().map(|p| (p.ours, p.path)).collect();
    let expected = [("a.rs", "src/a.c"), ("b.rs", "src/b.c"), ("b.rs", "src/c.c"), ("c.rs", "src/d.c")];
    assert_eq!(paths, expected.map(|(ours, path)| (ours.to_owned(), path.to_owned())));
}

#[test]
fn upstream_check_reports_unchecked_rows() {
    let dir = temp_dir("upstream-unchecked");
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(
        dir.join("docs/PORTS.md"),
        "| Our file | Upstream | Upstream path | Commit |\n|---|---|---|---|\n\
| a.rs | unknown | a.c | 0123456789abcdef |\n\
| b.rs | darktable | b.c | 0123456789abcdef |\n\
| c.rs | darktable | c.c | (pending) |\n",
    )
    .unwrap();
    let result = upstream_check(&dir, true);
    std::fs::remove_dir_all(dir).unwrap();
    let error = result.expect_err("unknown projects and missing offline caches must fail").to_string();
    assert!(error.contains("0 checked, 2 unchecked"), "{error}");
}

/// Jobs run every crate's build scripts after checkout, so no workflow may fall back to the
/// repository's default token scope or leave the token in .git/config.
#[test]
fn workflows_scope_the_token_and_drop_checkout_credentials() -> Result<()> {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut failures = Vec::new();
    for entry in std::fs::read_dir(root().join(".github/workflows"))? {
        let path = entry?.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = text.lines().collect();
        if !lines.iter().any(|line| line.starts_with("permissions:")) {
            failures.push(format!("{name}: no top-level permissions"));
        }
        for (i, line) in lines.iter().enumerate() {
            if !line.trim_start().starts_with("- uses: actions/checkout@") {
                continue;
            }
            let mut step = lines[i + 1..].iter().take_while(|next| next.trim().is_empty() || indent(next) > indent(line));
            if !step.any(|next| next.trim() == "persist-credentials: false") {
                failures.push(format!("{name}:{}: checkout keeps credentials", i + 1));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

#[test]
fn recorded_upstream_projects_are_supported() -> Result<()> {
    let ports = parse_ports(&std::fs::read_to_string(root().join("docs/PORTS.md"))?);
    assert!(!ports.is_empty());
    for port in ports {
        assert!(upstream_repo(&port.project).is_some(), "{}", port.project);
    }
    Ok(())
}

#[test]
fn upstream_check_counts_history_and_rejects_failed_fetches() -> Result<()> {
    let dir = temp_dir("upstream-history");
    let cache = dir.join("target/upstream/darktable");
    std::fs::create_dir_all(dir.join("docs"))?;
    std::fs::create_dir_all(&cache)?;
    git(&cache, &["init", "--quiet"]);
    std::fs::write(cache.join("changed.c"), "initial")?;
    std::fs::write(cache.join("stable.c"), "stable")?;
    git(&cache, &["add", "."]);
    git(&cache, &["commit", "--quiet", "-m", "Initial source"]);
    let commit = git(&cache, &["rev-parse", "HEAD"]);
    std::fs::write(cache.join("changed.c"), "updated")?;
    git(&cache, &["commit", "--quiet", "-am", "Update source"]);
    git(&cache, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
    git(&cache, &["remote", "add", "origin", dir.join("missing-origin").to_str().unwrap()]);
    let complete = format!(
        "| Our file | Upstream | Upstream path | Commit |\n|---|---|---|---|\n\
| a.rs | [DaRkTaBlE](https://github.com/darktable-org/darktable) | changed.c | {commit} |\n\
| b.rs | darktable | stable.c | {commit} |\n"
    );
    let mixed = format!(
        "{complete}\
| c.rs | unknown | source.c | {commit} |\n\
| d.rs | vkdt | source.c | {commit} |\n\
| e.rs | darktable | changed.c | 0000000000000000000000000000000000000000 |\n\
| f.rs | darktable | missing.c | {commit} |\n\
| g.rs | darktable | changed.c | (pending) |\n"
    );
    std::fs::write(dir.join("docs/PORTS.md"), mixed)?;
    let mixed_result = upstream_check(&dir, true);
    std::fs::write(dir.join("docs/PORTS.md"), complete)?;
    let complete_result = upstream_check(&dir, true);
    let fetch_result = upstream_check(&dir, false);
    std::fs::remove_dir_all(dir)?;
    let error = mixed_result.expect_err("incomplete history must fail").to_string();
    assert!(error.contains("2 checked, 4 unchecked, 1 with upstream changes"), "{error}");
    complete_result?;
    let error = fetch_result.expect_err("a failed fetch must reject every row, even with cached history").to_string();
    assert!(error.contains("0 checked, 2 unchecked"), "{error}");
    Ok(())
}

#[test]
fn upstream_check_counts_commit_rows() -> Result<()> {
    let dir = temp_dir("upstream-commit-rows");
    let cache = dir.join("target/upstream/photocraft");
    std::fs::create_dir_all(dir.join("docs"))?;
    std::fs::create_dir_all(&cache)?;
    git(&cache, &["init", "--quiet"]);
    std::fs::write(cache.join("a.rs"), "a")?;
    git(&cache, &["add", "."]);
    git(&cache, &["commit", "--quiet", "-m", "First"]);
    let present = git(&cache, &["rev-parse", "HEAD"]);
    git(&cache, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
    let missing = "0123456789abcdef0123456789abcdef01234567";
    let url = "https://github.com/storytold/photocraft/commit";
    std::fs::write(
        dir.join("docs/PORTS.md"),
        format!(
            "| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n\
| [`{}`]({url}/{present}) | Present | `a.rs` | MIT OR Apache-2.0 |\n\
| [`{}`]({url}/{missing}) | Missing | `b.rs` | MIT OR Apache-2.0 |\n",
            &present[..12],
            &missing[..12]
        ),
    )?;
    let result = upstream_check(&dir, true);
    std::fs::write(cache.join("a.rs"), "b")?;
    git(&cache, &["commit", "--quiet", "-am", "Second"]);
    git(&cache, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
    let since =
        upstream::commits_since_markers(&format!("| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{present}` |\n"), &dir.join("target/upstream"));
    std::fs::remove_dir_all(&dir)?;
    let error = result.expect_err("a commit row whose commit is not in the clone must fail").to_string();
    assert!(error.contains("2 port(s): 1 checked, 1 unchecked"), "{error}");
    assert_eq!(since?, vec![format!("PhotoCraft: 1 commit(s) since reviewed-up-to {}", &present[..12])]);
    Ok(())
}

#[test]
fn linux_package_includes_every_referenced_attribution_text() {
    let stage = temp_dir("package-notices");
    copy_distribution_attributions(&stage).unwrap();
    let a: attributions::Attributions = serde_json::from_slice(&std::fs::read(stage.join(attributions::OUTPUT)).unwrap()).unwrap();
    for rel in attributions::referenced_files(&a) {
        assert_eq!(std::fs::read(stage.join(&rel)).unwrap(), std::fs::read(root().join(&rel)).unwrap(), "{rel}");
    }
    for family in ["biz-ud-pgothic", "biz-ud-mincho", "shippori-mincho", "noto-sans-cjk-sc", "noto-sans-arabic", "noto-sans-thai"] {
        assert!(stage.join(format!("licenses/OFL-{family}.txt")).is_file(), "{family}");
    }
    assert!(stage.join("assets/fonts/OFL-Inter.txt").is_file());
    assert!(stage.join("assets/fonts/OFL-JetBrainsMono.txt").is_file());
    std::fs::remove_dir_all(stage).unwrap();
}

#[test]
fn windows_packages_include_every_referenced_attribution_text() {
    let dir = temp_dir("windows-notices");
    let notices = dir.join("notices");
    stage_notices(&notices).unwrap();
    let exe = dir.join("local-image.exe");
    std::fs::write(&exe, b"executable").unwrap();
    let zip_path = dir.join("portable.zip");
    write_portable_zip(&zip_path, "portable", &[exe], &notices).unwrap();
    let zip = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
    let names: std::collections::BTreeSet<String> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
    let a: attributions::Attributions = serde_json::from_slice(&std::fs::read(root().join(attributions::OUTPUT)).unwrap()).unwrap();
    let mut expected = attributions::referenced_files(&a);
    expected.extend(["README.md", "LICENSE", "portable.txt", "local-image.exe", attributions::OUTPUT].map(String::from));
    for rel in expected {
        assert!(names.contains(&format!("portable/{rel}")), "portable zip lacks {rel}");
    }
    std::fs::remove_dir_all(dir).unwrap();
    // The MSI installs the same staged notices beside the executables.
    let wxs = std::fs::read_to_string(root().join("packaging/windows/local-image.wxs")).unwrap();
    assert!(wxs.contains(r#"<Files Include="$(var.NoticeDir)\**" />"#), "the MSI does not install the notices");
}

#[cfg(unix)]
#[test]
fn linux_package_ships_the_cli_as_a_link_to_the_one_executable() {
    let dir = temp_dir("package-cli-link");
    let stage = dir.join("stage");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join("local-image"), b"executable").unwrap();
    link_cli(&stage).unwrap();
    link_cli(&stage).unwrap();
    assert_eq!(std::fs::read_link(stage.join(CLI)).unwrap(), Path::new("local-image"));

    let out = dir.join("package.tar.gz");
    write_tarball(&stage, "pkg", &out).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(std::fs::File::open(&out).unwrap()));
    let mut seen = Vec::new();
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        let path = entry.path().unwrap().into_owned();
        if path == Path::new("pkg/local-image-cli") {
            assert!(entry.header().entry_type().is_symlink());
            assert_eq!(entry.link_name().unwrap().unwrap(), Path::new("local-image"));
        }
        seen.push(path);
    }
    assert!(seen.contains(&PathBuf::from("pkg/local-image")) && seen.contains(&PathBuf::from("pkg/local-image-cli")), "{seen:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A hung job holds its runner (and any shared concurrency group) for GitHub's six-hour default.
#[test]
fn every_workflow_job_sets_a_timeout() {
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(root().join(".github/workflows")).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let jobs = text.split_once("\njobs:\n").expect("workflow has jobs").1;
        let mut job: Option<&str> = None;
        let mut timed = false;
        for line in jobs.lines().chain(["end:"]) {
            let header = line.strip_prefix("  ").filter(|l| !l.starts_with([' ', '#'])).and_then(|l| l.strip_suffix(':'));
            if header.is_some() || !line.starts_with(' ') && !line.is_empty() {
                if let Some(name) = job.filter(|_| !timed) {
                    missing.push(format!("{}: {name}", path.display()));
                }
                job = header;
                timed = false;
            } else if line.starts_with("    timeout-minutes:") {
                timed = true;
            }
        }
    }
    assert!(missing.is_empty(), "jobs without timeout-minutes: {missing:?}");
}

#[test]
fn version_reads_the_workspace() {
    assert_eq!(version().unwrap(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn contact_sheet_command_selects_only_library_packages() {
    let root = root();
    let command = tool_icon_command(&root);
    let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(args.iter().any(|a| a == "--lib"));
    assert!(args.iter().any(|a| a == "write_tool_icon_contact_sheet"));
    for pair in args.windows(2).filter(|p| p[0] == "-p") {
        let dir = match pair[1].as_str() {
            "photocraft-ui-egui" => "pc-ui-egui",
            "lightcraft-ui-egui" => "lc-ui-egui",
            other => panic!("non-library package selected: {other}"),
        };
        assert!(root.join("crates").join(dir).join("src/lib.rs").is_file());
    }
}

/// The corpora are copied in by hand (licenses/photocraft-ATTRIBUTION.md, Test data): this
/// xtask has no `corpus` or `test-corpus` task for a missing-corpus message to point at.
#[test]
fn no_source_names_a_corpus_task() {
    let out = Command::new("git").args(["grep", "-nE", "xtask (test-)?corpus", "--", "crates", "apps"]).current_dir(root()).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
