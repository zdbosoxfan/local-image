//! Everything the window does outside itself: run a command, open a link, read free disk space.
//! Behind one trait so the tests drive the window without starting anything.
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long Cancel waits after asking a command to stop before killing it.
const KILL_AFTER: Duration = Duration::from_secs(10);

/// One command line, run in `dir`. With `capture` its standard output is returned instead of
/// logged (the preview JSON); standard error always goes to the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub capture: bool,
}

impl Cmd {
    pub fn new(program: &str, args: &[&str], dir: &Path) -> Self {
        Self { program: program.to_owned(), args: args.iter().map(|a| (*a).to_owned()).collect(), dir: dir.to_owned(), capture: false }
    }
}

impl std::fmt::Display for Cmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.program)?;
        for arg in &self.args {
            write!(f, " {arg}")?;
        }
        Ok(())
    }
}

/// How a command ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Finished {
    /// The exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    /// Standard output when the command asked for `capture`.
    pub stdout: String,
    pub cancelled: bool,
}

pub trait System: Send + Sync {
    /// Runs `cmd` to its end, sending its output lines to `log`. Once `cancel` is set the
    /// command and everything it started are stopped.
    fn run(&self, cmd: &Cmd, log: &(dyn Fn(String) + Sync), cancel: &AtomicBool) -> io::Result<Finished>;
    /// Opens a web link in the browser.
    fn open(&self, url: &str) -> io::Result<()>;
    /// Free bytes on the disk holding `path` (or its nearest existing parent).
    fn free_bytes(&self, path: &Path) -> Option<u64>;
}

/// The real machine.
pub struct Host;

impl System for Host {
    fn run(&self, cmd: &Cmd, log: &(dyn Fn(String) + Sync), cancel: &AtomicBool) -> io::Result<Finished> {
        let mut command = Command::new(&cmd.program);
        command.args(&cmd.args).current_dir(&cmd.dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // Its own process group, so Cancel reaches cargo, rustc and git under it too.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().map_err(|e| io::Error::new(e.kind(), format!("could not start {}: {e}", cmd.program)))?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else { unreachable!("both streams are piped") };
        std::thread::scope(|scope| {
            scope.spawn(|| BufReader::new(stderr).lines().map_while(Result::ok).for_each(log));
            let out = scope.spawn(|| -> io::Result<String> {
                let mut text = String::new();
                if cmd.capture {
                    BufReader::new(stdout).read_to_string(&mut text)?;
                } else {
                    BufReader::new(stdout).lines().map_while(Result::ok).for_each(log);
                }
                Ok(text)
            });
            let mut stopped: Option<Instant> = None;
            let mut killed = false;
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                match stopped {
                    None if cancel.load(Ordering::Relaxed) => {
                        stopped = Some(Instant::now());
                        signal(&mut child, "TERM")?;
                    }
                    Some(at) if !killed && at.elapsed() > KILL_AFTER => {
                        killed = true;
                        signal(&mut child, "KILL")?;
                    }
                    _ => {}
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            let cancelled = stopped.is_some();
            let stdout = out.join().expect("the output reader does not panic")?;
            Ok(Finished { code: status.code(), stdout, cancelled })
        })
    }

    fn open(&self, url: &str) -> io::Result<()> {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let status = Command::new(opener).arg(url).status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("{opener} {url} ended with {status}"))) }
    }

    fn free_bytes(&self, path: &Path) -> Option<u64> {
        let existing = path.ancestors().find(|p| p.exists())?;
        let out = Command::new("df").arg("-Pk").arg(existing).output().ok()?;
        parse_df(&String::from_utf8_lossy(&out.stdout))
    }
}

/// Sends `name` (TERM, KILL) to the child's process group. A group that has already ended is
/// no error.
#[cfg(unix)]
fn signal(child: &mut std::process::Child, name: &str) -> io::Result<()> {
    let status = Command::new("kill").args([&format!("-{name}"), "--", &format!("-{}", child.id())]).status()?;
    if status.success() || child.try_wait()?.is_some() {
        Ok(())
    } else {
        Err(io::Error::other(format!("kill -{name} of process group {} ended with {status}", child.id())))
    }
}

#[cfg(not(unix))]
fn signal(child: &mut std::process::Child, _name: &str) -> io::Result<()> {
    child.kill()
}

/// Available bytes from `df -Pk` output (the fourth column of its second line, in KiB).
fn parse_df(out: &str) -> Option<u64> {
    out.lines().nth(1)?.split_whitespace().nth(3)?.parse::<u64>().ok().map(|kib| kib * 1024)
}

/// A machine for tests: every command exits 0 with `stdout`, or with `hold` waits for Cancel.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    pub struct Fake {
        pub ran: Mutex<Vec<String>>,
        pub stdout: String,
        pub free: Option<u64>,
        pub hold: bool,
    }

    impl Fake {
        pub fn new(stdout: &str, free: Option<u64>) -> Self {
            Self { ran: Mutex::default(), stdout: stdout.to_owned(), free, hold: false }
        }
    }

    impl System for Fake {
        fn run(&self, cmd: &Cmd, _: &(dyn Fn(String) + Sync), cancel: &AtomicBool) -> io::Result<Finished> {
            self.ran.lock().unwrap().push(cmd.to_string());
            while self.hold && !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(Finished { code: Some(0), stdout: if cmd.capture { self.stdout.clone() } else { String::new() }, cancelled: self.hold })
        }
        fn open(&self, url: &str) -> io::Result<()> {
            self.ran.lock().unwrap().push(format!("open {url}"));
            Ok(())
        }
        fn free_bytes(&self, _: &Path) -> Option<u64> {
            self.free
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn df_output_gives_available_bytes() {
        let out = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s1 970000000 273000000 670000000 30% /System/Volumes/Data\n";
        assert_eq!(parse_df(out), Some(670_000_000 * 1024));
        assert_eq!(parse_df("Filesystem\n"), None);
    }
}
