//! Bounded subprocess execution.
//!
//! Every external program (`ip`, `nmcli`, `ethtool`, `systemctl`) is started
//! with an argv array (never a shell), a closed stdin, a timeout and an output
//! size cap. On timeout the child is killed and reaped so nothing is left
//! running behind macrandom's back.

use crate::error::{MacrandomError, Result};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum bytes captured per stream; the remainder is drained and dropped.
pub const OUTPUT_CAP: usize = 1 << 20;

/// Captured result of a finished process.
#[derive(Debug, Clone)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Locate `program` on `PATH` (no shell involved).
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Render an argv for logs and previews.
pub fn display_argv(argv: &[String]) -> String {
    argv.join(" ")
}

fn drain(mut r: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if buf.len() < OUTPUT_CAP {
                let take = n.min(OUTPUT_CAP - buf.len());
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        buf
    })
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `argv` with a hard deadline.
///
/// A missing program is reported as [`MacrandomError::DependencyMissing`];
/// a timeout as [`MacrandomError::Timeout`]. A non-zero exit is *not* an
/// error here; callers decide what a failure means.
pub fn run(argv: &[String], timeout: Duration) -> Result<Output> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| MacrandomError::Other("empty command line".into()))?;
    let cmdline = display_argv(argv);
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => MacrandomError::DependencyMissing(program.clone()),
            std::io::ErrorKind::PermissionDenied => MacrandomError::CommandFailed {
                cmd: cmdline.clone(),
                source: e,
            },
            _ => MacrandomError::CommandFailed {
                cmd: cmdline.clone(),
                source: e,
            },
        })?;
    let out = drain(child.stdout.take().expect("piped stdout"));
    let err = drain(child.stderr.take().expect("piped stderr"));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(&mut child);
                return Err(MacrandomError::Timeout {
                    cmd: cmdline,
                    secs: timeout.as_secs(),
                });
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                kill_and_reap(&mut child);
                return Err(MacrandomError::CommandFailed {
                    cmd: cmdline,
                    source: e,
                });
            }
        }
    };
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned(),
        stderr: String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned(),
    })
}

/// Convenience: build an owned argv from string slices.
pub fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_program_is_dependency_error() {
        let e = run(
            &argv(&["macrandom-definitely-not-a-program"]),
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(matches!(e, MacrandomError::DependencyMissing(_)));
    }

    #[test]
    fn timeout_kills_child() {
        if which("sleep").is_none() {
            return;
        }
        let started = Instant::now();
        let e = run(&argv(&["sleep", "5"]), Duration::from_millis(200)).unwrap_err();
        assert!(matches!(e, MacrandomError::Timeout { .. }));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn captures_output_and_status() {
        if which("sh").is_none() {
            return;
        }
        let o = run(
            &argv(&["sh", "-c", "echo out; echo err >&2; exit 3"]),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(o.code, Some(3));
        assert_eq!(o.stdout.trim(), "out");
        assert_eq!(o.stderr.trim(), "err");
    }
}
