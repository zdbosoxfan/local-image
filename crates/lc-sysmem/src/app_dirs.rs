//! Where the desktop app keeps its per-user data: preferences, brush presets, crash-recovery
//! autosaves and the GPU startup marker all live under the one directory [`config_dir`] returns.
//!
//! In order:
//! 1. `LOCAL_IMAGE_CONFIG_DIR`, when set (tests, agents, custom setups).
//! 2. **Portable mode** (#228): a marker file ([`PORTABLE_MARKERS`]) beside the executable puts
//!    everything in `<exe dir>/LocalImageData`, so a portable copy on a USB stick leaves nothing in
//!    `%APPDATA%`. The Windows portable zip ships with `portable.txt`; the MSI doesn't. If that
//!    folder can't be written (read-only medium, Program Files), the app warns and falls back to
//!    the platform convention (step 4).
//! 3. `LOCAL_IMAGE_DATA_DIR`, when set and no portable marker was found.
//! 4. The platform convention: macOS `~/Library/Application Support/Local Image`, Windows
//!    `%APPDATA%\Local Image`, Linux `$XDG_CONFIG_HOME/local-image` or `~/.config/local-image`. A
//!    variable that doesn't hold an absolute path is ignored ([`user_folder`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Files beside the executable that switch on portable mode (either one; contents are ignored).
pub const PORTABLE_MARKERS: [&str; 2] = ["portable.txt", "LocalImage.portable"];
/// The data folder created beside the executable in portable mode.
pub const PORTABLE_DATA_DIR: &str = "LocalImageData";

/// How [`DataDir::dir`] was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `LOCAL_IMAGE_CONFIG_DIR`, or `LOCAL_IMAGE_DATA_DIR` when there is no portable marker.
    Override,
    /// `<exe dir>/LocalImageData`.
    Portable,
    /// The platform's per-user config directory.
    Platform,
}

/// The resolved data directory.
#[derive(Clone, Debug)]
pub struct DataDir {
    /// `None` only when no platform directory is known either (no usable `HOME`/`APPDATA`).
    pub dir: Option<PathBuf>,
    pub mode: Mode,
    /// Set when a portable marker was found but its data folder isn't writable.
    pub warning: Option<String>,
}

/// The data directory for this process, resolved once (the portable check probes the disk).
pub fn current() -> &'static DataDir {
    static DIR: OnceLock<DataDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        let d = resolve(|k| std::env::var_os(k), exe.as_deref().and_then(Path::parent));
        if let Some(w) = &d.warning {
            log::warn!("{w}");
            eprintln!("local-image: {w}");
        }
        log::info!("settings directory ({:?}): {:?}", d.mode, d.dir);
        d
    })
}

/// The per-user settings directory (see the module docs).
pub fn config_dir() -> Option<PathBuf> {
    current().dir.clone()
}

/// Resolve the data directory from the environment (`env`) and the executable's folder.
pub fn resolve(env: impl Fn(&str) -> Option<OsString>, exe_dir: Option<&Path>) -> DataDir {
    if let Some(d) = env("LOCAL_IMAGE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return DataDir { dir: Some(PathBuf::from(d)), mode: Mode::Override, warning: None };
    }
    let platform = platform_dir(&env);
    let Some((exe_dir, marker)) = exe_dir.and_then(|d| portable_marker(d).map(|m| (d, m))) else {
        if let Some(directory) = env("LOCAL_IMAGE_DATA_DIR").filter(|value| !value.is_empty()) {
            return DataDir { dir: Some(PathBuf::from(directory)), mode: Mode::Override, warning: None };
        }
        return DataDir { dir: platform, mode: Mode::Platform, warning: None };
    };
    let data = exe_dir.join(PORTABLE_DATA_DIR);
    match ensure_writable(&data) {
        Ok(()) => DataDir { dir: Some(data), mode: Mode::Portable, warning: None },
        Err(e) => {
            let fallback = platform.as_ref().map_or_else(|| "nowhere (no user folder found)".to_string(), |p| p.display().to_string());
            let warning = format!(
                "portable mode ({} found) but {} isn't writable ({e}); settings are kept in {fallback} instead",
                marker.display(),
                data.display()
            );
            DataDir { dir: platform, mode: Mode::Platform, warning: Some(warning) }
        }
    }
}

/// The platform convention, from `env` (so tests can fake `HOME`/`APPDATA`/`XDG_CONFIG_HOME`).
pub fn platform_dir(env: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let home = user_folder(env, "HOME");
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library/Application Support/Local Image"));
    }
    if cfg!(windows) {
        return user_folder(env, "APPDATA").map(|a| a.join("Local Image"));
    }
    user_folder(env, "XDG_CONFIG_HOME").or_else(|| home.map(|h| h.join(".config"))).map(|c| c.join("local-image"))
}

/// The folder the environment variable `name` holds, if it is absolute. An empty or relative one, or on Windows one
/// without its drive (`\data`, `C:data`), would put the app's files wherever it was launched from, where another
/// user could have planted them.
pub fn user_folder(env: &impl Fn(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    env(name).map(PathBuf::from).filter(|folder| folder.is_absolute())
}

/// The first portable marker file in `exe_dir`, if any.
pub fn portable_marker(exe_dir: &Path) -> Option<PathBuf> {
    PORTABLE_MARKERS.iter().map(|m| exe_dir.join(m)).find(|p| p.is_file())
}

/// Create `dir` and prove a file can be written in it (a folder can exist yet be read-only).
fn ensure_writable(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".write-test-{}", std::process::id()));
    std::fs::write(&probe, b"")?;
    // A leftover probe is harmless; don't fail portable mode over it.
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// One effective model root for AI, editor segmentation and Develop. The settings adapter
/// publishes an explicit directory after load/save; no filesystem reads occur in frame callers.
static MODELS_ROOT: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);
pub fn set_models_root(directory: PathBuf) {
    *MODELS_ROOT.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(directory);
}
pub fn models_root() -> PathBuf {
    if let Some(directory) = MODELS_ROOT.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
        return directory;
    }
    default_models_root()
}
pub fn default_models_root() -> PathBuf {
    ["LOCAL_IMAGE_MODELS_DIR", "LOCAL_IMAGE_SEG_MODELS"]
        .into_iter()
        .find_map(|key| std::env::var_os(key).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| config_dir().unwrap_or_else(|| PathBuf::from(".")).join("models"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("local-image-app-dirs-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn env_of(pairs: &[(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let m: HashMap<String, OsString> = pairs.iter().map(|(k, v)| (k.to_string(), v.as_os_str().to_owned())).collect();
        move |k| m.get(k).cloned()
    }

    /// A fake user folder that every platform's convention resolves under.
    fn fake_home(root: &Path) -> impl Fn(&str) -> Option<OsString> + use<> {
        let home = root.join("home");
        let appdata = root.join("appdata");
        env_of(&[("HOME", &home), ("APPDATA", &appdata)])
    }

    #[test]
    fn no_marker_uses_the_platform_dir() {
        let root = temp("platform");
        let exe = root.join("bin");
        std::fs::create_dir_all(&exe).unwrap();
        let env = fake_home(&root);
        let d = resolve(&env, Some(&exe));
        assert_eq!(d.mode, Mode::Platform);
        assert!(d.warning.is_none());
        let dir = d.dir.unwrap();
        assert_eq!(Some(dir.clone()), platform_dir(&env));
        assert!(!dir.starts_with(&exe));
        assert!(!exe.join(PORTABLE_DATA_DIR).exists(), "no portable folder without a marker");
        // The convention per platform.
        if cfg!(target_os = "macos") {
            assert_eq!(dir, root.join("home/Library/Application Support/Local Image"));
        } else if cfg!(windows) {
            assert_eq!(dir, root.join("appdata").join("Local Image"));
        } else {
            assert_eq!(dir, root.join("home/.config/local-image"));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn either_marker_keeps_everything_beside_the_exe() {
        for marker in PORTABLE_MARKERS {
            let root = temp("portable");
            let exe = root.join("Local Image");
            std::fs::create_dir_all(&exe).unwrap();
            std::fs::write(exe.join(marker), b"").unwrap();
            let d = resolve(fake_home(&root), Some(&exe));
            assert_eq!(d.mode, Mode::Portable, "{marker}");
            assert!(d.warning.is_none());
            let dir = d.dir.unwrap();
            assert_eq!(dir, exe.join(PORTABLE_DATA_DIR));
            assert!(dir.is_dir(), "the data folder is created");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the write probe is removed");
            // Every derived path sits under the exe dir.
            for sub in ["preferences.json", "Presets", "Recovery", "gpu-starting.json"] {
                assert!(dir.join(sub).starts_with(&exe));
            }
            assert!(!root.join("home").exists() && !root.join("appdata").exists(), "nothing written to the user folder");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_marker_folder_is_not_a_marker() {
        let root = temp("dir-marker");
        let exe = root.join("bin");
        std::fs::create_dir_all(exe.join("portable.txt")).unwrap();
        assert_eq!(resolve(fake_home(&root), Some(&exe)).mode, Mode::Platform);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unwritable_portable_folder_falls_back_with_a_warning() {
        let root = temp("unwritable");
        let exe = root.join("bin");
        std::fs::create_dir_all(&exe).unwrap();
        std::fs::write(exe.join("portable.txt"), b"").unwrap();
        // A file where the data folder should go: it can't be created, on every platform.
        std::fs::write(exe.join(PORTABLE_DATA_DIR), b"in the way").unwrap();
        let env = fake_home(&root);
        let d = resolve(&env, Some(&exe));
        assert_eq!(d.mode, Mode::Platform);
        assert_eq!(d.dir, platform_dir(&env));
        let w = d.warning.unwrap();
        assert!(w.contains("portable") && w.contains("isn't writable"), "{w}");
        // No user folder at all: still no panic, just no directory.
        let d = resolve(|_| None, Some(&exe));
        assert!(d.dir.is_none() && d.warning.is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn override_wins_over_portable() {
        let root = temp("override");
        let exe = root.join("bin");
        std::fs::create_dir_all(&exe).unwrap();
        std::fs::write(exe.join("portable.txt"), b"").unwrap();
        let custom = root.join("custom");
        let d = resolve(env_of(&[("LOCAL_IMAGE_CONFIG_DIR", &custom)]), Some(&exe));
        assert_eq!((d.mode, d.dir), (Mode::Override, Some(custom)));
        assert!(!exe.join(PORTABLE_DATA_DIR).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn override_accepts_a_relative_path() {
        let custom = Path::new("custom/config");
        let env = env_of(&[("LOCAL_IMAGE_CONFIG_DIR", custom), ("XDG_CONFIG_HOME", Path::new("/config")), ("HOME", Path::new("/home/test"))]);
        let d = resolve(env, None);
        assert_eq!((d.mode, d.dir), (Mode::Override, Some(custom.to_path_buf())));
        assert!(d.warning.is_none());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn relative_xdg_config_home_is_ignored() {
        for xdg in ["relative/config", ".", "~/config"] {
            for (home, expected) in [(Some("/home/test"), Some("/home/test/.config/local-image")), (None, None), (Some(""), None)] {
                let env = |key: &str| {
                    match key {
                        "HOME" => home,
                        "XDG_CONFIG_HOME" => Some(xdg),
                        _ => None,
                    }
                    .map(OsString::from)
                };
                assert_eq!(platform_dir(&env), expected.map(PathBuf::from), "HOME={home:?}, XDG_CONFIG_HOME={xdg:?}");
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn absolute_and_default_xdg_config_home_still_work() {
        for (xdg, home, expected) in [
            (Some("/config"), Some("/home/test"), Some("/config/local-image")),
            (Some("/config"), None, Some("/config/local-image")),
            (None, Some("/home/test"), Some("/home/test/.config/local-image")),
            (Some(""), Some("/home/test"), Some("/home/test/.config/local-image")),
            (None, None, None),
            (Some(""), None, None),
        ] {
            let env = |key: &str| {
                match key {
                    "HOME" => home,
                    "XDG_CONFIG_HOME" => xdg,
                    _ => None,
                }
                .map(OsString::from)
            };
            assert_eq!(platform_dir(&env), expected.map(PathBuf::from), "HOME={home:?}, XDG_CONFIG_HOME={xdg:?}");
        }
    }

    #[test]
    fn missing_exe_dir_or_env_never_panics() {
        let d = resolve(|_| None, None);
        assert_eq!((d.mode, d.dir), (Mode::Platform, None));
        let empty = PathBuf::new();
        let d = resolve(env_of(&[("LOCAL_IMAGE_CONFIG_DIR", &empty), ("HOME", &empty), ("APPDATA", &empty)]), None);
        assert_eq!(d.dir, None, "empty variables are ignored");
    }

    #[test]
    fn empty_or_relative_user_folders_are_ignored() {
        for bad in ["", "relative", "./here", "../up"].map(Path::new) {
            assert_eq!(platform_dir(&env_of(&[("HOME", bad), ("APPDATA", bad), ("XDG_CONFIG_HOME", bad)])), None, "{bad:?}");
            if cfg!(all(unix, not(target_os = "macos"))) {
                let home = env_of(&[("HOME", Path::new("/user")), ("XDG_CONFIG_HOME", bad)]);
                assert_eq!(platform_dir(&home), Some(PathBuf::from("/user/.config/local-image")), "{bad:?} falls back to HOME");
                let xdg = env_of(&[("HOME", bad), ("XDG_CONFIG_HOME", Path::new("/xdg"))]);
                assert_eq!(platform_dir(&xdg), Some(PathBuf::from("/xdg/local-image")), "a usable XDG_CONFIG_HOME doesn't need HOME");
            }
        }
    }

    /// `\data` and `/data` follow the current drive, and `C:data` that drive's current folder.
    #[cfg(windows)]
    #[test]
    fn windows_appdata_must_be_fully_qualified() {
        for good in [r"C:\Users\me\AppData\Roaming", "D:/Data", r"\\server\share\Roaming", r"\\?\C:\Users\me\AppData\Roaming"].map(Path::new) {
            assert_eq!(platform_dir(&env_of(&[("APPDATA", good)])), Some(good.join("Local Image")), "{good:?}");
        }
        for bad in [r"\data", "/data", "C:data", "C:", "c", r"\\"].map(Path::new) {
            assert_eq!(platform_dir(&env_of(&[("APPDATA", bad)])), None, "{bad:?}");
        }
    }

    /// The explicit override is the user's own choice of folder.
    #[test]
    fn override_may_be_relative() {
        let d = resolve(env_of(&[("LOCAL_IMAGE_CONFIG_DIR", Path::new("isolated")), ("HOME", Path::new(""))]), None);
        assert_eq!((d.mode, d.dir), (Mode::Override, Some(PathBuf::from("isolated"))));
    }
}
