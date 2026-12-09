//! Private, atomic, symlink-refusing file helpers and the operation lock.

use crate::error::{MacrandomError, Result};
use rand::Rng;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

// O_NOFOLLOW from libc: its value is architecture-specific (0o400000 on
// x86-64, 0o100000 on aarch64), so it must not be hard-coded.
const O_NOFOLLOW: i32 = libc::O_NOFOLLOW;

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> MacrandomError + '_ {
    move |source| MacrandomError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Create `dir` (and parents) and force mode 0700 on it. Refuses a symlink.
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(MacrandomError::State(format!(
                "{} is a symlink; refusing to use it",
                dir.display()
            )))
        }
        Ok(m) if !m.is_dir() => {
            return Err(MacrandomError::State(format!(
                "{} is not a directory",
                dir.display()
            )))
        }
        Ok(_) => {}
        Err(_) => fs::create_dir_all(dir).map_err(io_err(dir))?,
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io_err(dir))
}

/// Read a regular file; `Ok(None)` if missing. Symlinks and other non-regular
/// files are refused.
pub fn read_regular(path: &Path) -> Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(path)(e)),
    };
    if !meta.file_type().is_file() {
        return Err(MacrandomError::State(format!(
            "{} is not a regular file; refusing to read it",
            path.display()
        )));
    }
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(io_err(path))?;
    let mut s = String::new();
    std::io::Read::read_to_string(&mut f, &mut s).map_err(io_err(path))?;
    Ok(Some(s))
}

/// Atomically replace `path` with `data` (mode 0600): random `O_EXCL` temp
/// file in the same directory, fsync, rename, fsync the directory.
pub fn write_atomic_private(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| MacrandomError::State(format!("{} has no parent", path.display())))?;
    ensure_private_dir(dir)?;
    if let Ok(m) = fs::symlink_metadata(path) {
        if !m.file_type().is_file() {
            return Err(MacrandomError::State(format!(
                "{} is not a regular file; refusing to replace it",
                path.display()
            )));
        }
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp: PathBuf = dir.join(format!(
        ".{name}.{:016x}.tmp",
        rand::thread_rng().gen::<u64>()
    ));
    let result = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .open(&tmp)
            .map_err(io_err(&tmp))?;
        f.write_all(data).map_err(io_err(&tmp))?;
        f.sync_all().map_err(io_err(&tmp))?;
        fs::rename(&tmp, path).map_err(io_err(path))?;
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(io_err(dir))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Exclusive operation lock. Released when dropped or when the process dies.
#[derive(Debug)]
pub struct OpLock {
    _file: File,
    pub path: PathBuf,
}

/// Take the exclusive lock at `path` without blocking.
/// Returns [`MacrandomError::LockConflict`] if another process holds it.
pub fn try_lock(path: &Path) -> Result<OpLock> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(io_err(path))?;
    match file.try_lock() {
        Ok(()) => Ok(OpLock {
            _file: file,
            path: path.to_path_buf(),
        }),
        Err(TryLockError::WouldBlock) => Err(MacrandomError::LockConflict(path.to_path_buf())),
        Err(TryLockError::Error(e)) => Err(io_err(path)(e)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn o_nofollow_refuses_a_symlink_on_this_architecture() {
        use std::os::unix::fs::OpenOptionsExt;
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("target");
        std::fs::write(&target, b"x").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(&link)
            .expect_err("O_NOFOLLOW must refuse to open through a symlink");
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
    }

    use super::*;

    #[test]
    fn atomic_write_is_private_and_leaves_no_temp() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s/state.json");
        write_atomic_private(&p, b"one").unwrap();
        write_atomic_private(&p, b"two").unwrap();
        assert_eq!(read_regular(&p).unwrap().unwrap(), "two");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(p.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let names: Vec<_> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["state.json".to_string()]);
    }

    #[test]
    fn refuses_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("target");
        fs::write(&target, "x").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_regular(&link).is_err());
        assert!(write_atomic_private(&link, b"y").is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "x");
    }

    #[test]
    fn lock_conflict_then_release() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("op.lock");
        let held = try_lock(&p).unwrap();
        assert!(matches!(
            try_lock(&p).unwrap_err(),
            MacrandomError::LockConflict(_)
        ));
        drop(held);
        assert!(try_lock(&p).is_ok());
    }
}
