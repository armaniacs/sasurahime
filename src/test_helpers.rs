use crate::command::CommandRunner;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

// ── Mock CommandRunner ──

enum MockBehavior {
    Output {
        program: String,
        output: std::process::Output,
    },
    Failure {
        program: String,
    },
}

/// A configurable mock for [`CommandRunner`].
///
/// # Examples
///
/// ```ignore
/// // Tool not found
/// let runner = MockRunner::new().with_not_found();
///
/// // Tool succeeds with empty output
/// let runner = MockRunner::new().with_success("brew");
/// ```
#[derive(Default)]
pub struct MockRunner {
    behaviors: Vec<MockBehavior>,
    not_found: bool,
}

impl MockRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// All tools report as not found (exists() returns false for everything).
    pub fn with_not_found(mut self) -> Self {
        self.not_found = true;
        self
    }

    /// A specific tool exists and succeeds with empty output.
    pub fn with_success(mut self, program: &str) -> Self {
        self.behaviors.push(MockBehavior::Output {
            program: program.to_string(),
            output: std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: vec![],
                stderr: vec![],
            },
        });
        self
    }

    /// A specific tool exists, exits 0, and prints `stdout`.
    pub fn with_stdout(mut self, program: &str, stdout: &str) -> Self {
        self.behaviors.push(MockBehavior::Output {
            program: program.to_string(),
            output: std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: vec![],
            },
        });
        self
    }

    /// A specific tool exists but exits non-zero. `code` is the raw
    /// wait status (`1 << 8` for exit 1, `2 << 8` for exit 2); a bare
    /// small integer is a signal death, not an exit code.
    pub fn with_exit_code(mut self, program: &str, code: i32) -> Self {
        self.behaviors.push(MockBehavior::Output {
            program: program.to_string(),
            output: std::process::Output {
                status: std::process::ExitStatus::from_raw(code),
                stdout: vec![],
                stderr: vec![],
            },
        });
        self
    }

    /// A specific tool exists (`exists()` returns true) but its command fails
    /// (spawn error). Models a tool whose detect command times out or crashes.
    pub fn with_failure(mut self, program: &str) -> Self {
        self.behaviors.push(MockBehavior::Failure {
            program: program.to_string(),
        });
        self
    }
}

impl CommandRunner for MockRunner {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
        for b in &self.behaviors {
            match b {
                MockBehavior::Output { program: p, output } if p == program => {
                    return Ok(output.clone());
                }
                MockBehavior::Failure { program: p } if p == program => {
                    anyhow::bail!("failed to spawn `{program}`: command failed")
                }
                _ => {}
            }
        }
        if self.not_found {
            anyhow::bail!("failed to spawn `{program}`: No such file or directory")
        }
        anyhow::bail!("mock runner: unexpected program `{program}` with args {args:?}")
    }

    fn exists(&self, program: &str) -> bool {
        for b in &self.behaviors {
            match b {
                MockBehavior::Output { program: p, .. } if p == program => return true,
                MockBehavior::Failure { program: p } if p == program => return true,
                _ => {}
            }
        }
        if self.not_found {
            return false;
        }
        false
    }
}

// ── Fixture utilities ──

/// Set the modification time of a file or directory to `mtime`.
///
/// std::fs::set_times requires an open fd, and write-open is impossible
/// for directories, so dirs open read-only (futimens accepts that).
pub fn set_mtime(path: &Path, mtime: SystemTime) {
    let f = if path.is_dir() {
        std::fs::File::open(path)
    } else {
        std::fs::File::options().write(true).open(path)
    }
    .unwrap_or_else(|e| panic!("test fixture {path:?} must open for set_times: {e}"));
    f.set_times(std::fs::FileTimes::new().set_modified(mtime))
        .unwrap_or_else(|e| panic!("set_times failed on test fixture {path:?}: {e}"));
}

/// Write a file and set its modification time to `days_old` days ago.
pub fn write_aged_file(path: &Path, days_old: u64, content: &[u8]) {
    std::fs::write(path, content).unwrap();
    let mtime = SystemTime::now() - Duration::from_secs(days_old * 86_400);
    set_mtime(path, mtime);
}

// ── EnvGuard ──

pub struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    /// Set `key` to `val`, saving the previous value. Restores on drop.
    pub fn set(key: &'static str, val: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, val);
        Self { key, previous }
    }

    /// Remove `key`, saving the previous value. Restores on drop.
    pub fn unset(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

// ── Verbose flag guard ──

/// Sets verbose mode for the duration of a test, restoring on drop.
///
/// Uses the global [`crate::context::TEST_LOCK`] to synchronize access
/// to the verbose flag across parallel tests.
pub struct VerboseGuard {
    previous: bool,
    _lock: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Default for VerboseGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl VerboseGuard {
    pub fn new() -> Self {
        let lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let previous = crate::context::is_verbose();
        crate::context::set_verbose(true);
        Self {
            previous,
            _lock: Some(lock),
        }
    }

    pub fn with_value(verbose: bool) -> Self {
        let lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let previous = crate::context::is_verbose();
        crate::context::set_verbose(verbose);
        Self {
            previous,
            _lock: Some(lock),
        }
    }
}

impl Drop for VerboseGuard {
    fn drop(&mut self) {
        crate::context::set_verbose(self.previous);
    }
}
