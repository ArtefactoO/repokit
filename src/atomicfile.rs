use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub fn write(path: &Path, contents: &[u8], expected: Option<&[u8]>) -> io::Result<()> {
    replace_with(path, expected, |file| file.write_all(contents))
}

fn replace_with(
    path: &Path,
    expected: Option<&[u8]>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => path.to_owned(),
        Err(e) => return Err(e),
    };
    replace_entry(&path, expected, false, write)
}

/// Replace the named report entry without following a final symlink.
pub fn write_report(path: &Path, contents: &[u8]) -> io::Result<()> {
    replace_entry(path, None, true, |file| file.write_all(contents))
}

fn report_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "report destination must be a regular file",
        ));
    }
    Ok(metadata)
}

fn replace_entry(
    path: &Path,
    expected: Option<&[u8]>,
    report: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let permissions = match if report {
        report_metadata(path)
    } else {
        fs::metadata(path)
    } {
        Ok(info) => Some(info.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let (temporary, mut file) = loop {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temporary = path.with_file_name(format!(".repokit-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        if let Some(expected) = expected {
            if fs::read(path)? != expected {
                return Err(io::Error::other("target changed before replacement"));
            }
        }
        if report {
            match report_metadata(path) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        // rename replaces the directory entry, even if it changes to a symlink.
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_preserves_target_and_removes_only_temporary_file() {
        let root = std::env::temp_dir().join(format!("repokit-atomic-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let target = root.join("CODEMAP.md");
        fs::write(&target, b"original").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let permissions = fs::metadata(&target).unwrap().permissions();
        let result = replace_with(&target, None, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated write failure"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        write(&target, b"replacement", None).unwrap();
        assert_eq!(fs::metadata(&target).unwrap().permissions(), permissions);
        fs::remove_dir_all(root).unwrap();
    }
}
