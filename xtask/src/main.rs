//! Build tasks for Local Image, in Rust (`cargo xtask <task>`):
//!
//! ```text
//! cargo xtask test-fast
//!     the portable core test suites and the release-update UI tests, offline; not a substitute
//!     for the full test run.
//! cargo xtask package macos [--skip-build]
//!     dist/release/local-image-<version>-macos-arm64.pkg (+ .sha256) and its .dSYM.zip, built
//!     natively on an Apple Silicon Mac. The app is ad-hoc signed unless MACOS_SIGN_IDENTITY is
//!     set; MACOS_INSTALLER_SIGN_IDENTITY signs the installer.
//! cargo xtask package linux [--skip-build]
//!     dist/release/local-image-<version>-linux-<arch>.tar.gz (+ .sha256): the app and CLI symlink,
//!     README, LICENSE and licenses/. From the unpacked folder, run `./local-image --install`:
//!     it copies the app to `~/.local/bin`, links `local-image-cli` to it and adds the menu entry.
//!     Use `sudo ./local-image --install --system` for `/usr/local`, `local-image --uninstall` to
//!     remove a user install, or `sudo /usr/local/bin/local-image --uninstall --system` to remove
//!     a system install. Builds one executable with HEIF support. `--skip-build` needs a previous
//!     package build's line tables; the caller must ensure its features and build identity are
//!     correct. The packaged copy is stripped and its debug info written to dist/release/<name>.debug.
//! cargo xtask package windows [--arch x64|x86|arm64] [--skip-build]
//!     an MSI (WiX v5: `dotnet tool install -g wix`) and a portable zip, both signed when signing
//!     secrets are set (see `sign`).
//! cargo xtask check-icons [path/to/local-image.wxs]
//!     the MSI's advertised-shortcut icon references (ICE50), without building.
//! cargo xtask deps-native   (alias: deps-pure)
//!     fails if a crate that builds native code is in the dependency graph (`cargo tree`, all
//!     platforms) without an entry in docs/native-deps.toml, or if an entry lacks reason, licence,
//!     platforms, shipping or fallback. Native means a native crate itself (ring, openssl-sys,
//!     openssl-src, aws-lc-sys, aws-lc-rs) or a crate that build-depends on cc, cmake or bindgen;
//!     an entry's `only-under` limits which dependents may pull it in, and its `build-tools`
//!     (default `["cc"]`) which of cc, cmake and bindgen it may use.
//! cargo xtask upstream-check [--offline]
//!     for every algorithm ported from another project (docs/PORTS.md), the upstream commits that
//!     touched its source file since the commit it was ported from — what to review and re-port.
//!     Clones go to target/upstream/ (blob-less); --offline skips cloning and fetching.
//!     A row is a port when its commit cell starts with a commit hash; rows pinned to a release
//!     tree, a file checksum or a date have no upstream history to check and are not ports here.
//!     Reports checked and unchecked rows; any unchecked row makes the command fail. Rows of the
//!     commit tables count as checked when their commit is in the clone; then, for each review
//!     cutoff in PORTS.md, the number of upstream commits since it.
//! cargo xtask upstream-reviewed <repo> <sha> [--upstream-dir DIR]
//!     moves a storytold upstream's review cutoff in docs/PORTS.md forward to <sha>: every commit up
//!     to it has been triaged. DIR holds the clones as DIR/<repo> (default target/upstream).
//! cargo xtask port <repo> <sha> [--upstream-dir DIR] [--dry-run | --allow-delete | --record [--files A,B]]
//!     applies one storytold upstream commit to the current branch at our paths
//!     (docs/upstream-paths.toml) with a three-way merge, staged but not committed, and appends its
//!     row to docs/PORTS.md as an unstaged edit. Prints each file's change and whether ours has
//!     local changes. Exit 0 applied, 1 error, 2 refused (dirty tree; unknown, merge, unmerged or
//!     already recorded commit; a path the map cannot place; a deletion of a file of ours without
//!     --allow-delete or with local changes; nothing written), 3 conflicts left in the tree (no
//!     row). --dry-run prints the mapping, the row and `git apply --check`. --record only appends
//!     the row, after a port finished by hand and committed; --files names our files when the map
//!     cannot place the commit's paths. Unknown arguments are an error.
//! cargo xtask upstream-drift [--upstream-dir DIR] [--repo R] [--rev REV]
//!     a markdown table of how each mapped directory of our committed tree differs from the
//!     upstream at REV (default: its review cutoff): identical, changed and one-sided files, and
//!     a line count of each side's lines the other lacks. Writes nothing.
//! cargo xtask upstream-report [--upstream-dir DIR] [--rows N]
//!     markdown: each storytold upstream's commits past its review cutoff, as `port` would take
//!     them (mapped, unmapped, skipped paths only, already ported); --rows lists only the oldest N
//!     to port. Run weekly by .github/workflows/upstream-check.yml. Writes nothing.
//! cargo xtask assets
//!     audit asset attribution rows and referenced licence files.
//! cargo xtask tool-icons
//!     render the tool icon contact sheets with resvg at 16/20/40 px on dark/light backgrounds.
//! cargo xtask icons
//!     verify assets/icons/tools against assets/icons/source-manifest.json: pinned hashes, licence
//!     files, Lucide line style, colour families and registries (nothing is generated).
//! cargo xtask attributions [--fetch]
//!     regenerate assets/attributions.json (Settings › Attributions) from
//!     assets/attributions-curated.json, docs/PORTS.md, the AI model tables and Cargo.lock.
//!     Offline; --fetch first runs `cargo fetch` so every crate's licence can be read.
//! cargo xtask slop-check <base> [head]
//!     the de-slop ratchet: mechanical slop patterns on the lines a branch adds between the merge
//!     base of <base> and <head> (default HEAD). Git reads only; exit 1 on a blocking hit. Run on
//!     every pull request by .github/workflows/deslop.yml (see docs/DEVELOPMENT.md).
//! cargo xtask sign <files…>
//!     Authenticode signing with signtool, from WINDOWS_CERTIFICATE (+ _PASSWORD) or Azure Trusted
//!     Signing (AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET, AZURE_SIGNING_ENDPOINT,
//!     AZURE_SIGNING_ACCOUNT, AZURE_CERT_PROFILE); with neither, files stay unsigned.
//! ```
//!
//! The version comes from `[workspace.package] version` in the root `Cargo.toml`
//! (`LOCAL_IMAGE_VERSION` overrides it).
#![expect(clippy::let_underscore_must_use, reason = "baseline 2026-10-25: unreviewed")]

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

mod assets;
mod attributions;
mod icons;
mod macos;
mod slop_check;
mod test_lane;
mod upstream;
mod upstream_report;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask sits in the workspace").to_path_buf()
}

fn version() -> Result<String> {
    if let Ok(v) = std::env::var("LOCAL_IMAGE_VERSION")
        && !v.is_empty()
    {
        return Ok(v);
    }
    let manifest: toml::Table = toml::from_str(&std::fs::read_to_string(root().join("Cargo.toml"))?).context("Cargo.toml")?;
    manifest
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .context("could not read [workspace.package] version from Cargo.toml")
}

/// `version` without its pre-release tag (`0.8.0-alpha` is `0.8.0`), for installer fields that
/// take numbers only.
fn numeric_version(version: &str) -> &str {
    version.split('-').next().unwrap_or(version)
}

/// The cargo that started xtask (`$CARGO`), so nested builds use the same toolchain.
fn cargo() -> Command {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
}

fn run(what: &str, cmd: &mut Command) -> Result<()> {
    println!("==> {what}");
    let status = cmd.status().with_context(|| format!("{what}: could not start {:?}", cmd.get_program()))?;
    if !status.success() {
        bail!("{what} failed ({status})");
    }
    Ok(())
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("target"))
}

fn dist() -> Result<PathBuf> {
    let d = std::env::var_os("DIST").map(PathBuf::from).unwrap_or_else(|| root().join("dist").join("release"));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let dest = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &dest)?;
        } else {
            std::fs::copy(e.path(), dest)?;
        }
    }
    Ok(())
}

/// The command-line name. Packages ship one executable, `local-image`, which runs the CLI when
/// started under this name (`apps/local-image/src/main.rs`).
const CLI: &str = "local-image-cli";

/// `dir/local-image-cli` as a relative symlink to `local-image` beside it.
#[cfg(unix)]
fn link_cli(dir: &Path) -> Result<()> {
    let link = dir.join(CLI);
    if link.symlink_metadata().is_ok() {
        std::fs::remove_file(&link)?;
    }
    std::os::unix::fs::symlink("local-image", &link).with_context(|| link.display().to_string())
}

#[cfg(not(unix))]
fn link_cli(_dir: &Path) -> Result<()> {
    bail!("macOS and Linux packages must be built on a Unix host")
}

fn sha256_hex(path: &Path) -> Result<String> {
    use sha2::Digest as _;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

fn build_env(cmd: &mut Command) {
    let sha = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(root()).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    if let Some(sha) = sha.filter(|s| !s.is_empty()) {
        cmd.env("PHOTOCRAFT_BUILD_SHA", sha);
    }
    // UTC date without a date crate: days since the epoch to y-m-d (civil-from-days).
    let days = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    cmd.env("PHOTOCRAFT_BUILD_DATE", format!("{y:04}-{m:02}-{d:02}"));
}

/// README, licence and every notice an unpacked release must carry, at their repository paths.
fn stage_notices(dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for f in ["README.md", "LICENSE"] {
        std::fs::copy(root().join(f), dest.join(f))?;
    }
    copy_dir(&root().join("licenses"), &dest.join("licenses"))?;
    copy_distribution_attributions(dest)
}

/// Files displayed by Settings > Attributions must also travel with an unpacked release.
/// Keep their repository-relative paths so references in notices continue to resolve.
fn copy_distribution_attributions(stage: &Path) -> Result<()> {
    let root = root();
    let canonical_root = root.canonicalize()?;
    let attribution_file = root.join(attributions::OUTPUT);
    let attributions: attributions::Attributions = serde_json::from_slice(&std::fs::read(&attribution_file)?)?;
    attributions::check_licence_files(&root, &attributions)?;
    let mut files = attributions::referenced_files(&attributions);
    files.insert(attributions::OUTPUT.into());
    for relative in files {
        let relative = Path::new(&relative);
        if relative.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            bail!("invalid distribution notice path {}", relative.display());
        }
        let source = root.join(relative).canonicalize()?;
        if !source.starts_with(&canonical_root) || !source.is_file() {
            bail!("distribution notice is outside source tree: {}", relative.display());
        }
        let dest = stage.join(relative);
        std::fs::create_dir_all(dest.parent().context("notice destination has no parent")?)?;
        std::fs::copy(source, dest)?;
    }
    Ok(())
}

// Linux

fn package_linux(skip_build: bool) -> Result<()> {
    let v = version()?;
    let arch = std::env::consts::ARCH;
    println!("Local Image {v} for Linux {arch}");
    if !skip_build {
        let mut c = cargo();
        c.args(["build", "--offline", "--release", "--locked", "-p", "local-image", "--features", "local-image/heif"])
            .current_dir(root())
            // Keep the line tables in the executable for `split_debug_info` to move into a GNU debug
            // file. The profile's packed split DWARF is no use here: the .dwp needs the skeleton units
            // that stripping removes from the executable.
            .env("CARGO_PROFILE_RELEASE_STRIP", "none")
            .env("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO", "off");
        build_env(&mut c);
        run("cargo build", &mut c)?;
    }
    let name = format!("local-image-{v}-linux-{arch}");
    let stage = target_dir().join("linux-package").join(&name);
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    let from = target_dir().join("release").join("local-image");
    std::fs::copy(&from, stage.join("local-image")).with_context(|| format!("{} (build first, or drop --skip-build)", from.display()))?;
    let debug_name = format!("{name}.debug");
    let debug = dist()?.join(&debug_name);
    split_debug_info(&stage.join("local-image"), &debug)?;
    link_cli(&stage)?;
    stage_notices(&stage)?;
    run("local-image-cli --version", Command::new(stage.join(CLI)).arg("--version"))?;
    std::fs::write(debug.with_extension("debug.sha256"), format!("{}  {debug_name}\n", sha256_hex(&debug)?))?;
    let out = dist()?.join(format!("{name}.tar.gz"));
    write_tarball(&stage, &name, &out)?;
    std::fs::write(out.with_extension("gz.sha256"), format!("{}  {name}.tar.gz\n", sha256_hex(&out)?))?;
    println!("{} ({} MB)", out.display(), std::fs::metadata(&out)?.len() / 1_000_000);
    Ok(())
}

/// Move `exe`'s debug info into `debug` (shipped beside the package, not in it) and strip `exe`,
/// leaving a GNU debuglink so gdb and addr2line find the file. Needs binutils (`readelf`, `objcopy`).
fn split_debug_info(exe: &Path, debug: &Path) -> Result<()> {
    let headers =
        Command::new("readelf").args(["--section-headers", "--wide"]).arg(exe).output().context("readelf (binutils) is needed to split the debug info")?;
    if !headers.status.success() || !String::from_utf8_lossy(&headers.stdout).contains(".debug_line") {
        bail!("{} has no line tables to keep: build it without --skip-build (xtask keeps them)", exe.display());
    }
    run("extract debug info", Command::new("objcopy").arg("--only-keep-debug").arg(exe).arg(debug))?;
    run("strip executable", Command::new("objcopy").arg("--strip-all").arg(format!("--add-gnu-debuglink={}", debug.display())).arg(exe))
}

/// `stage` as `out` (gzipped tar, entries under `name/`). Symlinks stay symlinks, so the CLI is not
/// a second copy of the executable.
fn write_tarball(stage: &Path, name: &str, out: &Path) -> Result<()> {
    let gz = flate2::write::GzEncoder::new(std::fs::File::create(out)?, flate2::Compression::best());
    let mut tar = tar::Builder::new(gz);
    tar.mode(tar::HeaderMode::Deterministic);
    tar.follow_symlinks(false);
    tar.append_dir_all(name, stage)?;
    tar.into_inner()?.finish()?;
    Ok(())
}

// Windows

/// `(PE machine, subsystem)` of an executable.
fn pe_header(path: &Path) -> Result<(u16, u16)> {
    let b = std::fs::read(path)?;
    let at = |o: usize, n: usize| b.get(o..o + n).context("not a PE file");
    let pe = u32::from_le_bytes(at(0x3C, 4)?.try_into()?) as usize;
    let machine = u16::from_le_bytes(at(pe + 4, 2)?.try_into()?);
    let subsystem = u16::from_le_bytes(at(pe + 0x5C, 2)?.try_into()?);
    Ok((machine, subsystem))
}

fn package_windows(arch: &str, skip_build: bool) -> Result<()> {
    let v = version()?;
    // MSI ProductVersion is numeric (major.minor.build).
    let msi_version = numeric_version(&v);
    let (target, machine) = match arch {
        "x64" => ("x86_64-pc-windows-msvc", 0x8664),
        "x86" => ("i686-pc-windows-msvc", 0x14C),
        "arm64" => ("aarch64-pc-windows-msvc", 0xAA64),
        a => bail!("unknown --arch {a} (x64, x86, arm64)"),
    };
    println!("Local Image {v} for Windows {arch} ({target})");
    if !skip_build {
        let mut c = cargo();
        c.args([
            "build",
            "--offline",
            "--release",
            "--locked",
            "-p",
            "local-image",
            "-p",
            "local-image-cli",
            "--features",
            "local-image/heif",
            "--target",
            target,
        ])
        .current_dir(root());
        // Static CRT: no VC++ redistributable needed; scoped to the target so build scripts and
        // proc-macros are unaffected.
        c.env(format!("CARGO_TARGET_{}_RUSTFLAGS", target.to_uppercase().replace('-', "_")), "-C target-feature=+crt-static");
        // Fail the build (rather than warn) if the icon and VERSIONINFO can't be embedded.
        c.env("LOCAL_IMAGE_REQUIRE_WINRES", "1");
        build_env(&mut c);
        run("cargo build", &mut c)?;
    }
    let bin = target_dir().join(target).join("release");
    // The app must be a GUI program (no console window); the CLI a console one. That is why
    // Windows ships two executables where macOS and Linux link the CLI name to the app.
    for (exe, subsystem) in [("local-image.exe", 2u16), ("local-image-cli.exe", 3)] {
        let (m, s) = pe_header(&bin.join(exe))?;
        if m != machine {
            bail!("{exe} is for machine {m:#x}, expected {machine:#x} ({arch})");
        }
        if s != subsystem {
            bail!("{exe} has PE subsystem {s}, expected {subsystem}");
        }
        println!("ok {exe}: {arch}, PE subsystem {s}");
    }
    let stage = target_dir().join("windows-package").join(arch);
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    let exes: Vec<PathBuf> = ["local-image.exe", "local-image-cli.exe"].iter().map(|e| stage.join(e)).collect();
    for e in &exes {
        std::fs::copy(bin.join(e.file_name().expect("file name")), e)?;
    }
    sign(&exes)?;
    let notices = stage.join("notices");
    stage_notices(&notices)?;

    // MSI.
    let wxs = root().join("packaging").join("windows").join("local-image.wxs");
    check_icons(&wxs)?;
    let msi = dist()?.join(format!("local-image-{v}-windows-{arch}.msi"));
    run(
        "wix build",
        Command::new("wix")
            .arg("build")
            .arg(&wxs)
            .args(["-arch", arch, "-d", &format!("Version={msi_version}"), "-d"])
            .arg(format!("BinDir={}", stage.display()))
            .arg("-d")
            .arg(format!("NoticeDir={}", notices.display()))
            .arg("-d")
            .arg(format!("IconPath={}", root().join("assets").join("app-icon").join("local-image.ico").display()))
            .arg("-o")
            .arg(&msi),
    )?;
    run(
        "MSI shortcut icon validation (ICE50)",
        Command::new("wix").args(["msi", "validate"]).arg(&msi).args(["-ice", "ICE50", "-intermediateFolder"]).arg(stage.join("msi-validation")),
    )?;
    let _ = std::fs::remove_file(msi.with_extension("wixpdb"));
    sign(std::slice::from_ref(&msi))?;

    let name = format!("local-image-{v}-windows-{arch}-portable");
    let zip_path = dist()?.join(format!("{name}.zip"));
    write_portable_zip(&zip_path, &name, &exes, &notices)?;

    let host_arm = std::env::consts::ARCH == "aarch64";
    if arch != "arm64" || host_arm {
        run("local-image-cli --version", Command::new(&exes[1]).arg("--version"))?;
    } else {
        println!("skipping local-image-cli --version: an {arch} build doesn't run on this machine");
    }
    println!("{}\n{}", msi.display(), zip_path.display());
    Ok(())
}

/// Portable zip: the executables, portable.txt (settings beside the exe) and every file under
/// `notices`, all inside `name/`.
fn write_portable_zip(out: &Path, name: &str, exes: &[PathBuf], notices: &Path) -> Result<()> {
    let mut z = zip::ZipWriter::new(std::fs::File::create(out)?);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut add = |rel: &str, path: &Path| -> Result<()> {
        z.start_file(format!("{name}/{rel}"), opts)?;
        std::io::copy(&mut std::fs::File::open(path)?, &mut z)?;
        Ok(())
    };
    for e in exes {
        add(&e.file_name().expect("file name").to_string_lossy(), e)?;
    }
    add("portable.txt", &root().join("packaging").join("windows").join("portable.txt"))?;
    let mut dirs = vec![notices.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir)? {
            let path = e?.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let rel = path.strip_prefix(notices)?.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                add(&rel, &path)?;
            }
        }
    }
    z.finish()?;
    Ok(())
}

// check-icons

/// ICE50: advertised shortcut icon ids must exist and carry the target file's extension
/// (Windows Installer caches the icon under that id; a wrong extension shows a generic icon).
fn check_icons(wxs: &Path) -> Result<()> {
    use quick_xml::events::Event;
    let xml = std::fs::read_to_string(wxs).with_context(|| wxs.display().to_string())?;
    let mut reader = quick_xml::Reader::from_str(&xml);
    let attr = |e: &quick_xml::events::BytesStart, k: &str| -> Option<String> {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == k.as_bytes())
            .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
            .map(|v| v.into_owned())
    };
    let (mut icons, mut shortcuts, mut arp) = (Vec::new(), Vec::new(), None);
    let mut file_stack: Vec<Option<String>> = Vec::new();
    loop {
        match reader.read_event()? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"Icon" => icons.extend(attr(&e, "Id")),
            Event::Start(e) if e.name().as_ref() == b"File" => file_stack.push(attr(&e, "Name").or_else(|| attr(&e, "Source"))),
            Event::End(e) if e.name().as_ref() == b"File" => {
                file_stack.pop();
            }
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"Shortcut" && attr(&e, "Advertise").as_deref() == Some("yes") => {
                let file = file_stack.last().cloned().flatten().unwrap_or_default();
                shortcuts.push((attr(&e, "Id").unwrap_or_default(), attr(&e, "Icon").unwrap_or_default(), file));
            }
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"Property" && attr(&e, "Id").as_deref() == Some("ARPPRODUCTICON") => {
                arp = attr(&e, "Value")
            }
            _ => {}
        }
    }
    let ext = |s: &str| s.rsplit_once('.').map(|(_, e)| format!(".{}", e.to_ascii_lowercase())).unwrap_or_default();
    for (id, icon, file) in &shortcuts {
        if !icons.contains(icon) {
            bail!("Advertised shortcut '{id}' references missing icon '{icon}'.");
        }
        if !matches!(ext(icon).as_str(), ".exe" | ".ico") {
            bail!("Advertised shortcut '{id}' icon '{icon}' must have an .exe or .ico extension (ICE50).");
        }
        // Source paths use Windows separators even when this runs on Linux.
        let name = file.rsplit(['\\', '/']).next().unwrap_or(file);
        if ext(icon) != ext(name) {
            bail!("Advertised shortcut '{id}' icon '{icon}' must match target '{name}' extension (ICE50).");
        }
    }
    if let Some(a) = arp
        && !icons.contains(&a)
    {
        bail!("ARPPRODUCTICON references missing icon '{a}'.");
    }
    println!("Windows shortcut icon references ok");
    Ok(())
}

// sign

fn warn(msg: &str) {
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        println!("::warning::{msg}");
    } else {
        eprintln!("warning: {msg}");
    }
}

fn find_signtool() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("SIGNTOOL") {
        return Ok(p.into());
    }
    if Command::new("signtool.exe").arg("/?").output().is_ok() {
        return Ok("signtool.exe".into());
    }
    let kits = PathBuf::from(std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into())).join(r"Windows Kits\10\bin");
    let mut found = Vec::new();
    for e in std::fs::read_dir(&kits).into_iter().flatten().flatten() {
        let p = e.path().join("x64").join("signtool.exe");
        if p.exists() {
            found.push(p);
        }
    }
    found.sort();
    found.pop().context("signtool.exe not found (install the Windows SDK)")
}

fn sign(files: &[PathBuf]) -> Result<()> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let azure = ["AZURE_TENANT_ID", "AZURE_CLIENT_ID", "AZURE_CLIENT_SECRET", "AZURE_SIGNING_ENDPOINT", "AZURE_SIGNING_ACCOUNT", "AZURE_CERT_PROFILE"];
    let have_cert = var("WINDOWS_CERTIFICATE").is_some();
    let have_azure = azure.iter().all(|k| var(k).is_some());
    let names: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    if !have_cert && !have_azure {
        warn(&format!("Windows signing secrets not set (WINDOWS_CERTIFICATE or AZURE_*): leaving unsigned: {}", names.join(", ")));
        return Ok(());
    }
    let tool = find_signtool()?;
    let tmp = std::env::temp_dir().join(format!("local-image-sign-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let result = (|| -> Result<()> {
        let common = ["sign", "/v", "/fd", "SHA256", "/td", "SHA256", "/d", "Local Image", "/du", "https://github.com/zdbosoxfan/local-image"];
        let mut c = Command::new(&tool);
        c.args(common);
        if have_cert {
            use base64::Engine as _;
            println!("Signing with WINDOWS_CERTIFICATE: {}", names.join(", "));
            let pfx = tmp.join("cert.pfx");
            std::fs::write(&pfx, base64::engine::general_purpose::STANDARD.decode(var("WINDOWS_CERTIFICATE").unwrap_or_default().trim())?)?;
            c.args(["/tr", &var("WINDOWS_TIMESTAMP_URL").unwrap_or_else(|| "http://timestamp.digicert.com".into()), "/f"]).arg(&pfx);
            if let Some(p) = var("WINDOWS_CERTIFICATE_PASSWORD") {
                c.args(["/p", &p]);
            }
        } else {
            println!("Signing with Azure Trusted Signing: {}", names.join(", "));
            // The dlib authenticates with DefaultAzureCredential (AZURE_TENANT_ID, AZURE_CLIENT_ID,
            // AZURE_CLIENT_SECRET from the environment).
            let mut body = Vec::new();
            xtask_agent().get("https://www.nuget.org/api/v2/package/Microsoft.Trusted.Signing.Client").call()?.body_mut().as_reader().read_to_end(&mut body)?;
            extract_plain_files(&mut zip::ZipArchive::new(std::io::Cursor::new(body))?, &tmp.join("client"))?;
            let dlib = find_file(&tmp.join("client"), "Azure.CodeSigning.Dlib.dll", "x64")
                .context("Azure.CodeSigning.Dlib.dll not found in Microsoft.Trusted.Signing.Client")?;
            let metadata = tmp.join("metadata.json");
            std::fs::write(
                &metadata,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "Endpoint": var("AZURE_SIGNING_ENDPOINT"),
                    "CodeSigningAccountName": var("AZURE_SIGNING_ACCOUNT"),
                    "CertificateProfileName": var("AZURE_CERT_PROFILE"),
                }))?,
            )?;
            c.args(["/tr", &var("WINDOWS_TIMESTAMP_URL").unwrap_or_else(|| "http://timestamp.acs.microsoft.com".into()), "/dlib"])
                .arg(dlib)
                .arg("/dmdf")
                .arg(&metadata);
        }
        run("signtool sign", c.args(files))?;
        run("signtool verify", Command::new(&tool).args(["verify", "/pa", "/v"]).args(files))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

use std::io::Read as _;

/// Writes the archive's regular files under `dest`. Unlike `ZipArchive::extract`, entries whose
/// names escape `dest`, symlinks and Unix permission bits are never applied.
fn extract_plain_files<R: std::io::Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>, dest: &Path) -> Result<()> {
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else { continue };
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let out = dest.join(rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut std::fs::File::create(&out)?)?;
    }
    Ok(())
}

fn find_file(dir: &Path, name: &str, under: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name, under) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == name) && p.components().any(|c| c.as_os_str() == under) {
            return Some(p);
        }
    }
    None
}

// main

const USAGE: &str = "usage: cargo xtask <task>
  test-fast
  package macos [--skip-build]
  package linux [--skip-build]
  package windows [--arch x64|x86|arm64] [--skip-build]
  check-icons [file.wxs]
  deps-native (alias: deps-pure)
  upstream-check [--offline]
  upstream-reviewed <repo> <sha> [--upstream-dir DIR]
  port <repo> <sha> [--upstream-dir DIR] [--dry-run | --allow-delete | --record [--files A,B]]
  upstream-drift [--upstream-dir DIR] [--repo R] [--rev REV]
  upstream-report [--upstream-dir DIR] [--rows N]
  assets
  icons
  tool-icons
  attributions [--fetch]
  slop-check <base> [head]
  sign <files…>";

fn main() -> Result<()> {
    dispatch(&std::env::args().skip(1).collect::<Vec<_>>())
}

fn dispatch(args: &[String]) -> Result<()> {
    let flag = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let positional = |i: usize| args.get(i).filter(|a| !a.starts_with("--"));
    let upstream_dir = || value("--upstream-dir").map_or_else(|| root().join("target").join("upstream"), PathBuf::from);
    match args.first().map(String::as_str) {
        Some("package") => match args.get(1).map(String::as_str) {
            Some("macos") => macos::package(flag("--skip-build")),
            Some("linux") => package_linux(flag("--skip-build")),
            Some("windows") => package_windows(&value("--arch").unwrap_or_else(|| "x64".into()), flag("--skip-build")),
            _ => bail!("{USAGE}"),
        },
        Some("check-icons") => check_icons(&args.get(1).map(PathBuf::from).unwrap_or_else(|| root().join("packaging").join("windows").join("local-image.wxs"))),
        Some("deps-native" | "deps-pure") => deps_native(),
        Some("upstream-check") => upstream_check(&root(), flag("--offline")),
        Some("upstream-reviewed") => match (positional(1), positional(2)) {
            (Some(repo), Some(sha)) => upstream::upstream_reviewed(&root(), repo, sha, &upstream_dir()),
            _ => bail!("{USAGE}"),
        },
        Some("upstream-drift") => {
            print!("{}", upstream::upstream_drift(&root(), &upstream_dir(), value("--repo").as_deref(), value("--rev").as_deref())?);
            Ok(())
        }
        Some("upstream-report") => upstream_report::run(&root(), &upstream_dir(), value("--rows").as_deref()),
        Some("port") => match upstream::PortArgs::parse(&args[1..]) {
            Ok(a) => {
                let code = match upstream::port(&root(), &a.repo, &a.sha, &upstream_dir(), a.mode, &a.options) {
                    Ok(verdict) => {
                        print_port(&a.repo, &verdict);
                        verdict.status().code()
                    }
                    Err(e) => {
                        eprintln!("error: {e:#}");
                        1
                    }
                };
                std::process::exit(code)
            }
            Err(e) => bail!("{e}\n{USAGE}"),
        },
        Some("auto-port") => upstream::autoport::run(&root(), &args[1..]),
        Some(task @ ("adopt-move" | "adopt-split")) => upstream::adopt::run(task, &root(), &args[1..]),
        Some("upstream-status") => upstream::ledger::run(&root(), &args[1..]),
        Some("upstream-guards") => upstream::guards::run(&root(), &args[1..]),
        Some("pins-check") => upstream::pins::run(&root(), &args[1..]),
        Some("craft-libs-sync") => upstream::craftlibs::run(&root(), &args[1..]),
        Some("test-fast") => test_lane::fast(),
        Some("assets") => assets::run(&root()),
        Some("icons") => icons::run(&root()),
        Some("tool-icons") => run("render tool icon contact sheet", &mut tool_icon_command(&root())),
        Some("attributions") => attributions::run(&root(), flag("--fetch")),
        Some("slop-check") => slop_check::run(&root(), &args[1..]),
        Some("sign") if args.len() > 1 => sign(&args[1..].iter().map(PathBuf::from).collect::<Vec<_>>()),
        None | Some("--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}

/// Prints what `port` did in the order it found it: followed renames, dropped paths, each placed
/// file, then the outcome. git's own messages and the refusal go to stderr.
fn print_port(key: &str, verdict: &upstream::Verdict) {
    for line in verdict.found() {
        println!("{line}");
    }
    match &verdict.outcome {
        upstream::Outcome::Refused(why) => eprintln!("refused: {why}"),
        upstream::Outcome::Recorded { row } => println!("recorded in docs/PORTS.md:\n{row}"),
        upstream::Outcome::Checked { row, failed: None } => println!("{row}\ngit apply --check: applies cleanly"),
        upstream::Outcome::Checked { row, failed: Some(said) } => {
            println!("{row}\ngit apply --check: does not apply cleanly (a real run merges three-way):\n{said}")
        }
        upstream::Outcome::Applied { row, said } => {
            if !said.is_empty() {
                eprintln!("{said}");
            }
            println!("{row}\nthe change is staged and the docs/PORTS.md row is not; add the regression test, then `cargo xtask attributions`");
        }
        upstream::Outcome::Conflicts { sha, said, unmerged } => {
            eprintln!("{said}");
            println!(
                "conflicts left in the tree:\n{unmerged}\nresolve them, add the regression test, commit, then run `cargo xtask port {key} {sha} --record`"
            );
        }
    }
}

// deps-native

/// Crates that are native code themselves (C/assembly crypto, OpenSSL).
const NATIVE_CRATES: &[&str] = &["ring", "openssl-sys", "openssl-src", "aws-lc-sys", "aws-lc-rs"];
/// Build tools that compile or generate native code for the crate that build-depends on them.
const NATIVE_BUILD_TOOLS: &[&str] = &["cc", "cmake", "bindgen"];
/// The approved list; see docs/DEVELOPMENT.md#native-dependencies.
const NATIVE_DEPS_FILE: &str = "docs/native-deps.toml";

/// One `[[native]]` entry of [`NATIVE_DEPS_FILE`].
#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct NativeDep {
    #[serde(rename = "crate")]
    name: String,
    #[serde(default)]
    only_under: Vec<String>,
    /// The build tools the crate may build-depend on; tools not listed fail the check.
    #[serde(default = "default_build_tools")]
    build_tools: Vec<String>,
    reason: Option<String>,
    licence: Option<String>,
    platforms: Option<String>,
    shipping: Option<String>,
    fallback: Option<String>,
}

fn default_build_tools() -> Vec<String> {
    vec!["cc".to_owned()]
}

fn parse_native_deps(text: &str) -> Result<Vec<NativeDep>> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        #[serde(default)]
        native: Vec<NativeDep>,
    }
    let file: File = toml::from_str(text).with_context(|| format!("parse {NATIVE_DEPS_FILE}"))?;
    let mut incomplete = Vec::new();
    for d in &file.native {
        let fields = [("reason", &d.reason), ("licence", &d.licence), ("platforms", &d.platforms), ("shipping", &d.shipping), ("fallback", &d.fallback)];
        let missing: Vec<&str> = fields.iter().filter(|(_, v)| v.as_deref().is_none_or(|v| v.trim().is_empty())).map(|(k, _)| *k).collect();
        if !missing.is_empty() {
            incomplete.push(format!("{} lacks {}", d.name, missing.join(", ")));
        }
    }
    if !incomplete.is_empty() {
        bail!("{NATIVE_DEPS_FILE}: {}. Every entry needs reason, licence, platforms, shipping and fallback.", incomplete.join("; "));
    }
    Ok(file.native)
}

/// Native code in the `cargo tree` edges (`parent child` per line, normal and build dependencies
/// of every platform) that `approved` does not cover. Cargo.lock itself is no use here: it also
/// lists optional dependencies no enabled feature ever activates.
fn unapproved_native(edges: &str, approved: &[NativeDep]) -> Vec<String> {
    let entry = |name: &str| approved.iter().find(|d| d.name == name);
    let mut found = Vec::new();
    for line in edges.lines() {
        let mut it = line.split_whitespace();
        let (Some(parent), Some(child)) = (it.next(), it.next()) else { continue };
        match entry(child) {
            None if NATIVE_CRATES.contains(&child) => found.push(format!("{child} (needed by {parent})")),
            Some(d) if !d.only_under.is_empty() && !d.only_under.iter().any(|p| p == parent) => {
                found.push(format!("{child} (needed by {parent}; approved only under {})", d.only_under.join(", ")));
            }
            _ => {}
        }
        if NATIVE_BUILD_TOOLS.contains(&child) {
            match entry(parent) {
                None => found.push(format!("{parent} (builds native code with {child})")),
                Some(d) if !d.build_tools.iter().any(|t| t == child) => {
                    found.push(format!("{parent} (builds native code with {child}; approved build-tools: {})", d.build_tools.join(", ")));
                }
                Some(_) => {}
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// One `parent child` line per dependency edge of the whole workspace, from `cargo tree`.
fn dependency_tree_command() -> Command {
    let mut command = cargo();
    command
        .args(["tree", "--offline", "--color", "never", "--workspace", "--target", "all", "-e", "normal,build", "--prefix", "depth", "--format", "{p}"])
        .current_dir(root());
    command
}
fn dependency_edges() -> Result<String> {
    let out = dependency_tree_command().output()?;
    if !out.status.success() {
        bail!("cargo tree failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    // `--prefix depth` gives "<depth><name> v<version> ..."; rebuild parent/child pairs.
    let text = String::from_utf8_lossy(&out.stdout);
    let mut stack: Vec<String> = Vec::new();
    let mut edges = String::new();
    for line in text.lines() {
        let digits = line.chars().take_while(char::is_ascii_digit).count();
        let Ok(depth) = line[..digits].parse::<usize>() else { continue };
        let name = line[digits..].split_whitespace().next().unwrap_or_default().to_owned();
        stack.truncate(depth);
        if let Some(parent) = stack.last() {
            edges.push_str(&format!("{parent} {name}\n"));
        }
        stack.push(name);
    }
    Ok(edges)
}

fn approved_native_deps() -> Result<Vec<NativeDep>> {
    let path = root().join(NATIVE_DEPS_FILE);
    parse_native_deps(&std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?)
}

fn deps_native() -> Result<()> {
    let approved = approved_native_deps()?;
    let found = unapproved_native(&dependency_edges()?, &approved);
    if !found.is_empty() {
        bail!(
            "Unapproved native dependencies: {}. Rust is the default; to add one, give it a [[native]] entry in {NATIVE_DEPS_FILE} \
             with reason, licence, platforms, shipping and fallback (docs/DEVELOPMENT.md#native-dependencies).",
            found.join(", ")
        );
    }
    println!("deps-native: every native dependency is approved in {NATIVE_DEPS_FILE} ({} entries)", approved.len());
    Ok(())
}

#[cfg(test)]
mod deps_native_tests {
    use super::*;

    const APPROVED: &str = r#"
[[native]]
crate = "ring"
only-under = ["rustls", "rustls-webpki"]
reason = "r"
licence = "l"
platforms = "p"
shipping = "s"
fallback = "f"

[[native]]
crate = "blake3"
only-under = ["li-core"]
reason = "r"
licence = "l"
platforms = "p"
shipping = "s"
fallback = "f"
"#;

    /// The workspace dependency edges, read once from `cargo tree` and shared by the graph tests.
    fn workspace_edges() -> &'static str {
        static EDGES: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        EDGES.get_or_init(|| dependency_edges().unwrap())
    }

    #[test]
    fn the_workspace_graph_has_only_approved_native_dependencies() {
        assert_eq!(unapproved_native(workspace_edges(), &approved_native_deps().unwrap()), Vec::<String>::new());
    }

    #[test]
    fn dependency_tree_command_disables_colour() {
        let command = dependency_tree_command();
        let args: Vec<_> = command.get_args().collect();
        assert!(args.windows(2).any(|a| a == ["--color", "never"]));
    }

    /// SAM 3 stays out of every default build: neither the app nor the engine
    /// pulls in lightcraft-segment or the candle runtime unless `--features sam` asks for it.
    #[test]
    fn the_default_build_has_no_sam_3() {
        for package in ["local-image", "lightcraft-engine"] {
            let out = cargo()
                .args(["tree", "--offline", "--color", "never", "--target", "all", "-e", "normal"])
                .args(["-p", package, "--prefix", "none", "--format", "{p}"])
                .current_dir(root())
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let tree = String::from_utf8_lossy(&out.stdout);
            let sam: Vec<&str> = tree.lines().filter(|l| l.starts_with("lightcraft-segment ") || l.starts_with("candle")).collect();
            assert!(sam.is_empty(), "{package} builds SAM 3 by default: {sam:?}");
        }
    }

    /// Every download goes through li-ai (host allow-list, mandatory size and SHA-256): no other
    /// crate of the app reaches an HTTP, TLS or WebSocket client directly. xtask's own release
    /// tooling is not part of the app.
    #[test]
    fn network_clients_are_reached_only_through_li_ai() {
        const NETWORK: &[&str] =
            &["ureq", "reqwest", "hyper", "rustls", "native-tls", "openssl", "curl", "isahc", "attohttpc", "minreq", "ehttp", "webpki-roots", "tungstenite"];
        let direct: Vec<String> = workspace_edges()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(parent, child)| NETWORK.contains(child) && !NETWORK.contains(parent) && !matches!(*parent, "li-ai" | "xtask"))
            .map(|(parent, child)| format!("{parent} -> {child}"))
            .collect();
        assert_eq!(direct, Vec::<String>::new());
    }

    #[test]
    fn listed_native_dependencies_pass() {
        let approved = parse_native_deps(APPROVED).unwrap();
        assert!(unapproved_native("li-ai ureq\nrustls ring\nrustls-webpki ring\nring cc\nblake3 cc\n", &approved).is_empty());
    }

    #[test]
    fn unlisted_native_dependencies_fail() {
        let approved = parse_native_deps(APPROVED).unwrap();
        assert_eq!(
            unapproved_native("x ring\nx cc\ny openssl-sys\nz cmake\n", &approved),
            [
                "openssl-sys (needed by y)",
                "ring (needed by x; approved only under rustls, rustls-webpki)",
                "x (builds native code with cc)",
                "z (builds native code with cmake)",
            ]
        );
    }

    #[test]
    fn only_under_limits_every_entry() {
        let approved = parse_native_deps(APPROVED).unwrap();
        assert_eq!(unapproved_native("li-core blake3\nx blake3\n", &approved), ["blake3 (needed by x; approved only under li-core)"]);
    }

    #[test]
    fn only_the_listed_build_tools_are_exempt() {
        let text = APPROVED.to_owned()
            + r#"
[[native]]
crate = "z"
build-tools = ["cmake"]
reason = "r"
licence = "l"
platforms = "p"
shipping = "s"
fallback = "f"
"#;
        let approved = parse_native_deps(&text).unwrap();
        assert_eq!(
            unapproved_native("blake3 cc\nblake3 cmake\nring bindgen\nz cmake\nz cc\n", &approved),
            [
                "blake3 (builds native code with cmake; approved build-tools: cc)",
                "ring (builds native code with bindgen; approved build-tools: cc)",
                "z (builds native code with cc; approved build-tools: cmake)",
            ]
        );
    }

    #[test]
    fn an_entry_missing_a_field_fails() {
        let err =
            parse_native_deps("[[native]]\ncrate = \"x\"\nreason = \"r\"\nlicence = \" \"\nplatforms = \"p\"\nshipping = \"s\"\n").err().expect("refused");
        assert!(err.to_string().contains("x lacks licence, fallback"), "{err}");
    }
}

// upstream-check

/// A row of docs/PORTS.md: one ported algorithm.
#[derive(Debug, PartialEq)]
struct Port {
    ours: String,
    project: String,
    path: String,
    commit: String,
}

/// Where each upstream project's git history lives.
fn upstream_repo(project: &str) -> Option<&'static str> {
    let project = project.to_ascii_lowercase();
    if let Some(u) = upstream::by_key(&project) {
        return Some(u.url);
    }
    match project.as_str() {
        "darktable" => Some("https://github.com/darktable-org/darktable"),
        "rawtherapee" => Some("https://github.com/RawTherapee/RawTherapee"),
        "art" => Some("https://github.com/artpixls/ART"),
        "vkdt" => Some("https://github.com/hanatos/vkdt"),
        "ansel" => Some("https://github.com/aurelienpierreeng/ansel"),
        "lightzone" => Some("https://github.com/ktgw0316/LightZone"),
        "libraw" => Some("https://github.com/LibRaw/LibRaw"),
        "exiftool" => Some("https://github.com/exiftool/exiftool"),
        "make_arq" => Some("https://github.com/agriggio/make_arq"),
        "darktable-ai" => Some("https://github.com/darktable-org/darktable-ai"),
        "opencv" => Some("https://github.com/opencv/opencv"),
        "lensfun" => Some("https://github.com/lensfun/lensfun"),
        "designcraft" => Some("https://github.com/storytold/designcraft"),
        "visioncortex" => Some("https://github.com/visioncortex/visioncortex"),
        "vtracer" => Some("https://github.com/visioncortex/vtracer"),
        "ddcolor" => Some("https://github.com/piddnad/DDColor"),
        "microsoft old-photo restoration" => Some("https://github.com/microsoft/Bringing-Old-Photos-Back-to-Life"),
        "hayro" => Some("https://github.com/LaurenzV/hayro"),
        "rawler" => Some("https://github.com/dnglab/dnglab"),
        "rawspeed" => Some("https://github.com/darktable-org/rawspeed"),
        "greycard" => Some("https://github.com/jessolmstead/greycard"),
        "local image / lightcraft" | "local image / photocraft import" => Some("https://github.com/zdbosoxfan/local-image"),
        _ => None,
    }
}

/// The table rows of PORTS.md: columns are found by their header (`Our file`, `Upstream`/
/// `Project`, `Upstream path`, `Commit`), so the table can gain columns.
fn parse_ports(md: &str) -> Vec<Port> {
    let mut out = Vec::new();
    let mut cols: Option<(usize, usize, usize, usize)> = None;
    for line in md.lines().map(str::trim).filter(|l| l.starts_with('|')) {
        let cells: Vec<String> = line.trim_matches('|').split('|').map(|c| c.trim().trim_matches('`').to_string()).collect();
        if cells.iter().all(|c| c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))) {
            continue;
        }
        let find = |pred: &dyn Fn(&str) -> bool| cells.iter().position(|c| pred(&c.to_ascii_lowercase()));
        if cols.is_none() {
            let ours = find(&|c| c.contains("our") || c.contains("local image") || c == "file");
            let project = find(&|c| c == "upstream" || c.contains("project"));
            let path = find(&|c| c.contains("path"));
            let commit = find(&|c| c.contains("commit"));
            if let (Some(a), Some(b), Some(c), Some(d)) = (ours, project, path, commit) {
                cols = Some((a, b, c, d));
            }
            continue;
        }
        let Some((a, b, c, d)) = cols else { continue };
        let get = |i: usize| cells.get(i).cloned().unwrap_or_default();
        let cell = get(d);
        // The hash leads the cell; a note after it ("(0.22.2)", "; Adobe PDF") is not part of it.
        let commit = cell.split_whitespace().next().unwrap_or_default().trim_matches(|ch: char| !ch.is_ascii_alphanumeric());
        if commit.len() >= 7 && commit.chars().all(|ch| ch.is_ascii_hexdigit()) {
            let project = get(b);
            let project = attributions::first_link(&project).map_or(project, |(name, _)| name);
            out.push(Port { ours: get(a), project, path: get(c), commit: commit.to_owned() });
        }
    }
    out
}

fn upstream_check(root: &Path, offline: bool) -> Result<()> {
    let md = std::fs::read_to_string(root.join("docs").join("PORTS.md")).context("docs/PORTS.md")?;
    let ports = parse_ports(&md);
    let commit_ports = attributions::parse_commit_ports(&md)?;
    if ports.is_empty() && commit_ports.is_empty() {
        println!("docs/PORTS.md lists no ports with an upstream commit.");
        return Ok(());
    }
    let cache = root.join("target").join("upstream");
    std::fs::create_dir_all(&cache)?;
    let mut fetched = std::collections::HashMap::new();
    // Clones or fetches each upstream once; offline, whatever is cached counts.
    let mut fetch = |url: &str, dir: &Path| -> Result<bool> {
        if offline {
            return Ok(true);
        }
        if let Some(&ok) = fetched.get(dir) {
            return Ok(ok);
        }
        let ok = if dir.join(".git").is_dir() {
            Command::new("git").args(["-C"]).arg(dir).args(["fetch", "--quiet", "--filter=blob:none", "origin"]).status()?.success()
        } else {
            Command::new("git").args(["clone", "--quiet", "--filter=blob:none", "--no-checkout", url]).arg(dir).status()?.success()
        };
        fetched.insert(dir.to_path_buf(), ok);
        Ok(ok)
    };
    let mut checked = 0;
    let mut behind = 0;
    for p in &ports {
        let Some(url) = upstream_repo(&p.project) else {
            println!("? {} — unknown upstream project `{}`", p.ours, p.project);
            continue;
        };
        let name = url.rsplit('/').next().expect("fixed upstream URLs have a repository name");
        let dir = cache.join(name.to_ascii_lowercase());
        if !fetch(url, &dir)? {
            println!("! {}: could not fetch {url}", p.project);
            continue;
        }
        // Git log succeeds with no matches even when a path does not exist at the pinned commit.
        let source = Command::new("git").arg("-C").arg(&dir).args(["--literal-pathspecs", "ls-tree", "--name-only", &p.commit, "--", &p.path]).output()?;
        if !source.status.success() || source.stdout.is_empty() {
            println!("! {} — cannot inspect {}:{} at {}: {}", p.ours, p.project, p.path, p.commit, String::from_utf8_lossy(&source.stderr).trim());
            continue;
        }
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["--literal-pathspecs", "log", "--format=%h %ad %s", "--date=short"])
            .arg(format!("{}..origin/HEAD", p.commit))
            .args(["--", &p.path])
            .output()?;
        if !out.status.success() {
            println!("! {} — {}:{} at {}: {}", p.ours, p.project, p.path, p.commit, String::from_utf8_lossy(&out.stderr).trim());
            continue;
        }
        checked += 1;
        let log = String::from_utf8_lossy(&out.stdout);
        let n = log.lines().count();
        if n == 0 {
            println!("✓ {} — {}:{} unchanged since {}", p.ours, p.project, p.path, &p.commit[..7.min(p.commit.len())]);
        } else {
            behind += 1;
            println!("• {} — {}:{} has {n} newer commit(s) since {}:", p.ours, p.project, p.path, &p.commit[..7.min(p.commit.len())]);
            for l in log.lines() {
                println!("    {l}");
            }
        }
    }
    // A commit row is a whole upstream commit, so there is no file history to list: newer upstream
    // commits are covered by the review cutoffs.
    for c in &commit_ports {
        let dir = cache.join(c.upstream.key);
        if !fetch(c.upstream.url, &dir)? {
            println!("! {}: could not fetch {}", c.upstream.name, c.upstream.url);
            continue;
        }
        let short = &c.commit[..12];
        let found = Command::new("git").arg("-C").arg(&dir).args(["cat-file", "-e", &format!("{}^{{commit}}", c.commit)]).output()?.status.success();
        if found {
            checked += 1;
            println!("✓ {} — {} {short} {}", c.ours, c.upstream.name, c.subject);
        } else {
            println!("! {} — {} commit {short} is not in {}", c.ours, c.upstream.name, dir.display());
        }
    }
    for line in upstream::commits_since_markers(&md, &cache)? {
        println!("{line}");
    }
    let total = ports.len() + commit_ports.len();
    let unchecked = total - checked;
    let summary = format!("{total} port(s): {checked} checked, {unchecked} unchecked, {behind} with upstream changes to review.");
    println!("{summary}");
    if unchecked != 0 {
        bail!("Incomplete upstream check: {summary}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
}

/// HTTPS agent using ring under the [2026-10-25 TLS security decision](https://github.com/zdbosoxfan/local-image/blob/main/docs/DEVELOPMENT.md#crypto-provider-exception)
/// for C/assembly crypto.
fn xtask_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::config_builder().tls_config(tls).build().into()
}

fn tool_icon_command(root: &Path) -> Command {
    let mut command = Command::new("cargo");
    command.current_dir(root).env("CARGO_BUILD_JOBS", "3").args([
        "+1.98.1",
        "test",
        "--offline",
        "--lib",
        "-p",
        "photocraft-ui-egui",
        "write_tool_icon_contact_sheet",
        "--",
        "--ignored",
        "--nocapture",
    ]);
    command
}
