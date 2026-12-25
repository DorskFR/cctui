//! Thin wrapper around the Apple `container` CLI so spawn mechanics are
//! mockable off-macOS (the binary does not exist on Linux/CI).
//!
//! The real impl shells out; tests substitute a mock that records the argv and
//! returns canned output.

use std::ffi::OsStr;

#[derive(Debug, Clone)]
pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    #[must_use]
    pub const fn ok(&self) -> bool {
        matches!(self.code, Some(0))
    }
}

pub trait ContainerCli: Send + Sync {
    /// Run `container <args>` and capture its output. A non-zero exit is not an
    /// error at this layer — the caller inspects [`CliOutput::code`]/stderr to
    /// distinguish "already exists" from a real failure.
    fn exec(
        &self,
        args: Vec<String>,
    ) -> impl std::future::Future<Output = anyhow::Result<CliOutput>> + Send;
}

/// A call that has not finished by now hangs. Long enough to pull an image.
const CALL_LIMIT: std::time::Duration = std::time::Duration::from_mins(10);

/// Shells out to the configured `container` binary (default `container`).
pub struct RealCli {
    bin: String,
    limit: std::time::Duration,
}

impl RealCli {
    #[must_use]
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into(), limit: CALL_LIMIT }
    }
}

impl ContainerCli for RealCli {
    async fn exec(&self, args: Vec<String>) -> anyhow::Result<CliOutput> {
        let call = tokio::process::Command::new(&self.bin)
            .args(args.iter().map(OsStr::new))
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(self.limit, call)
            .await
            .map_err(|_| {
                let verb = args.first().map_or("", String::as_str);
                anyhow::anyhow!("`{} {verb}` did not finish in {:?}", self.bin, self.limit)
            })?
            .map_err(|e| anyhow::anyhow!("spawning `{}`: {e}", self.bin))?;
        Ok(CliOutput {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_that_hangs_is_given_up() {
        let cli = RealCli { bin: "sleep".into(), limit: std::time::Duration::from_millis(100) };
        let err = cli.exec(vec!["30".into()]).await.unwrap_err();
        assert!(err.to_string().contains("did not finish"), "{err}");
    }
}
