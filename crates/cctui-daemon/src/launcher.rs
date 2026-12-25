//! `cctui-launcher.app`, the program launchd starts on macOS.
//!
//! macOS checks access to protected folders against the process launchd
//! started and remembers it by its code hash, which changes with every daemon
//! build. The launcher starts the daemon as a child and its bytes never
//! change, so one Full Disk Access grant outlives every daemon update.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const BUNDLE_NAME: &str = "cctui-launcher.app";
const EXECUTABLE: &str = "Contents/MacOS/cctui-launcher";

struct Part {
    path: &'static str,
    bytes: &'static [u8],
    executable: bool,
}

const PARTS: [Part; 3] = [
    Part {
        path: "Contents/Info.plist",
        bytes: include_bytes!("../../../packaging/macos/cctui-launcher.app/Contents/Info.plist"),
        executable: false,
    },
    Part {
        path: "Contents/_CodeSignature/CodeResources",
        bytes: include_bytes!(
            "../../../packaging/macos/cctui-launcher.app/Contents/_CodeSignature/CodeResources"
        ),
        executable: false,
    },
    Part {
        path: EXECUTABLE,
        bytes: include_bytes!(
            "../../../packaging/macos/cctui-launcher.app/Contents/MacOS/cctui-launcher"
        ),
        executable: true,
    },
];

/// `~/Applications/cctui-launcher.app`; `None` where the launcher cannot run.
#[must_use]
pub fn bundle_path() -> Option<PathBuf> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return None;
    }
    dirs::home_dir().map(|home| home.join("Applications").join(BUNDLE_NAME))
}

#[must_use]
pub fn executable(bundle: &Path) -> PathBuf {
    bundle.join(EXECUTABLE)
}

/// Whether `bundle` holds exactly the launcher this daemon ships.
#[must_use]
pub fn is_current(bundle: &Path) -> bool {
    PARTS.iter().all(|part| std::fs::read(bundle.join(part.path)).is_ok_and(|b| b == part.bytes))
}

/// Write the bundle unless it is already there, byte for byte.
///
/// # Errors
/// When a file cannot be written, or does not read back as written.
pub fn install(bundle: &Path) -> Result<()> {
    if is_current(bundle) {
        return Ok(());
    }
    let staged = bundle.with_extension("app.new");
    if staged.exists() {
        std::fs::remove_dir_all(&staged).with_context(|| format!("remove {}", staged.display()))?;
    }
    for part in &PARTS {
        write(&staged.join(part.path), part)?;
    }
    anyhow::ensure!(is_current(&staged), "{} does not read back as written", staged.display());
    uninstall(bundle)?;
    std::fs::rename(&staged, bundle).with_context(|| format!("create {}", bundle.display()))
}

fn write(path: &Path, part: &Part) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    std::fs::write(path, part.bytes).with_context(|| format!("write {}", path.display()))?;
    if part.executable {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("make {} executable", path.display()))?;
    }
    Ok(())
}

/// What brings the launcher to a service from before it existed. Neither an
/// update nor a restart rewrites the service.
pub const INSTALL_ONCE_MORE: &str = "this Mac's service was installed before the launcher \
     existed, so every daemon update drops its folder access: run `cctui-daemon service install` \
     once more";

/// Whether launchd started this daemon itself, though this Mac could use the
/// launcher.
#[must_use]
pub fn is_missing() -> bool {
    started_without(bundle_path().is_some(), std::os::unix::process::parent_id())
}

/// launchd is process 1; a daemon started by hand has a shell above it.
const fn started_without(launcher_runs_here: bool, parent: u32) -> bool {
    launcher_runs_here && parent == 1
}

/// The one step only a person at the Mac can take.
#[must_use]
pub fn full_disk_access_fix(bundle: &Path) -> String {
    format!(
        "once, for access to protected folders:\n  \
         1. System Settings → Privacy & Security → Full Disk Access → +\n  \
         2. in the file window press Cmd+Shift+G and paste {}\n  \
         3. Open, then `cctui-daemon service restart`",
        bundle.display()
    )
}

/// Remove the bundle; one that is not there is fine.
///
/// # Errors
/// When it exists and cannot be removed.
pub fn uninstall(bundle: &Path) -> Result<()> {
    if bundle.exists() {
        std::fs::remove_dir_all(bundle).with_context(|| format!("remove {}", bundle.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sha2::{Digest as _, Sha256};

    use super::*;

    #[test]
    fn the_launcher_bytes_never_change() {
        let pinned = [
            "6625231376b78b854527fbbac08fad8a36993a95b4765fdd3f5751f4c5228b7d",
            "6686de10a28a2fe11b36cbb86dcbacc827cfc4ea116b4dabf1845e5aee629e9b",
            "3ea6ef6505ed954892fd8f7aee150a9aad8cf73d0478d3a4c88e44a523b52fef",
        ];
        for (part, pin) in PARTS.iter().zip(pinned) {
            assert_eq!(
                hex::encode(Sha256::digest(part.bytes)),
                pin,
                "{} changed: every Mac loses its Full Disk Access grant, see \
                 packaging/macos/build.sh",
                part.path
            );
        }
    }

    #[test]
    fn only_a_mac_service_that_launchd_starts_directly_lacks_the_launcher() {
        assert!(started_without(true, 1));
        assert!(!started_without(true, 4711), "under the launcher, or started by hand");
        assert!(!started_without(false, 1), "Linux, or an Intel Mac");
    }

    #[test]
    fn install_writes_replaces_and_removes_the_bundle() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let bundle = home.path().join("Applications").join(BUNDLE_NAME);
        install(&bundle).unwrap();
        assert!(is_current(&bundle));
        let mode = std::fs::metadata(executable(&bundle)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);

        std::fs::write(bundle.join("Contents/stray"), b"x").unwrap();
        install(&bundle).unwrap();
        assert!(bundle.join("Contents/stray").exists(), "a current bundle is left alone");

        std::fs::write(executable(&bundle), b"older").unwrap();
        assert!(!is_current(&bundle));
        install(&bundle).unwrap();
        assert!(is_current(&bundle));
        assert!(!bundle.join("Contents/stray").exists());
        assert!(!bundle.with_extension("app.new").exists());

        uninstall(&bundle).unwrap();
        assert!(!bundle.exists());
        uninstall(&bundle).unwrap();
    }
}
