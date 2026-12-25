#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub enum WriteMode<'a> {
    Unconditional,
    IfAbsent,
    IfMatches(&'a [u8]),
}

pub fn write_project(
    root: &Path,
    path: &Path,
    contents: &[u8],
    write_mode: WriteMode<'_>,
) -> io::Result<()> {
    let path = project_path(root, path)?;
    replace_entry(&path, write_mode, |file| file.write_all(contents))?;
    crate::gitignore::GitIgnore::invalidate(root);
    Ok(())
}

pub fn write_executable_project(
    root: &Path,
    path: &Path,
    contents: &[u8],
    write_mode: WriteMode<'_>,
) -> io::Result<()> {
    let path = project_path(root, path)?;
    replace_entry(&path, write_mode, |file| {
        file.write_all(contents)?;
        #[cfg(unix)]
        rustix::fs::fchmod(file, rustix::fs::Mode::from_raw_mode(0o755))?;
        Ok(())
    })?;
    crate::gitignore::GitIgnore::invalidate(root);
    Ok(())
}

pub fn read_project(root: &Path, path: &Path) -> io::Result<Vec<u8>> {
    let path = project_path(root, path)?;
    #[cfg(unix)]
    {
        use rustix::fs::{openat, Mode, OFlags};
        use std::io::Read;

        let (parent, name) = open_parent(&path, false)?;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let mut file = File::from(openat(&parent, name, flags, Mode::empty())?);
        if !file.metadata()?.is_file() {
            return Err(invalid("destination must be a regular file"));
        }
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)?;
        Ok(contents)
    }
    #[cfg(not(unix))]
    fs::read(&path)
}

pub fn project_path(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let real_root = root.canonicalize()?;
    let relative = if path.is_absolute() {
        path.strip_prefix(root)
            .or_else(|_| path.strip_prefix(&real_root))
            .map_err(|_| invalid("destination must be inside the project"))?
    } else {
        path
    };
    if !relative
        .components()
        .any(|component| matches!(component, Component::Normal(_)))
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid(
            "destination must be inside the project and may not contain parent traversal",
        ));
    }
    let path = real_root.join(relative);
    validate_path(&path, false)?;
    Ok(path)
}

pub fn write_report(path: &Path, contents: &[u8]) -> io::Result<()> {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.canonicalize()?.join(path)
    };
    validate_path(&path, false)?;
    replace_entry(&path, WriteMode::Unconditional, |file| {
        file.write_all(contents)
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn validate_path(path: &Path, create: bool) -> io::Result<Option<fs::Metadata>> {
    let mut parts = path.components().peekable();
    let mut prefix = PathBuf::new();
    let mut metadata = None;
    while let Some(component) = parts.next() {
        prefix.push(component);
        if matches!(component, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        let directory = parts.peek().is_some();
        metadata = match fs::symlink_metadata(&prefix) {
            Ok(info) if (directory && info.is_dir()) || (!directory && info.is_file()) => Some(info),
            Ok(_) => return Err(invalid("destination requires ordinary directories and a regular file; symlinks are forbidden")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if directory && create {
                    match fs::create_dir(&prefix) {
                        Ok(()) => {}
                        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&prefix)?.is_dir() => {}
                        Err(err) => return Err(err),
                    }
                }
                None
            }
            Err(err) => return Err(err),
        };
    }
    Ok(metadata)
}

#[cfg(unix)]
fn open_parent(path: &Path, create: bool) -> io::Result<(rustix::fd::OwnedFd, &std::ffi::OsStr)> {
    use rustix::fs::{mkdirat, open, openat, Mode, OFlags};
    use rustix::io::Errno;

    let name = path
        .file_name()
        .ok_or_else(|| invalid("destination needs a file name"))?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("destination needs a parent"))?;
    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = open("/", directory, Mode::empty())?;
    for component in parent.components().skip(1) {
        let part = component.as_os_str();
        fd = match openat(&fd, part, directory, Mode::empty()) {
            Ok(child) => child,
            Err(Errno::NOENT) if create => {
                match mkdirat(&fd, part, Mode::from_raw_mode(0o777)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(err) => return Err(err.into()),
                }
                openat(&fd, part, directory, Mode::empty())?
            }
            Err(err) => return Err(err.into()),
        };
    }

    Ok((fd, name))
}

#[cfg(unix)]
fn replace_entry(
    path: &Path,
    write_mode: WriteMode<'_>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    use rustix::fs::{
        fchmod, linkat, openat, renameat, statat, unlinkat, AtFlags, FileType, Mode, OFlags,
    };
    use rustix::io::Errno;

    let (fd, name) = open_parent(path, true)?;

    let mode = || match statat(&fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(info) if FileType::from_raw_mode(info.st_mode) == FileType::RegularFile => {
            Ok(Some(Mode::from_raw_mode(info.st_mode)))
        }
        Ok(_) => Err(invalid(
            "destination must be a regular file; symlinks are forbidden",
        )),
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(err.into()),
    };
    let permissions = mode()?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let (temporary, mut file) = loop {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = format!(".repokit-{}-{id}.tmp", std::process::id());
        match openat(&fd, temp.as_str(), flags, Mode::from_raw_mode(0o666)) {
            Ok(file) => break (temp, File::from(file)),
            Err(Errno::EXIST) => continue,
            Err(err) => return Err(err.into()),
        };
    };

    let result = (|| {
        if let Some(permissions) = permissions {
            fchmod(&file, permissions)?;
        }
        write(&mut file)?;
        file.sync_all()?;
        if matches!(write_mode, WriteMode::IfAbsent) {
            linkat(&fd, temporary.as_str(), &fd, name, AtFlags::empty())?;
            unlinkat(&fd, temporary.as_str(), AtFlags::empty())?;
            return Ok(());
        }
        mode()?;
        let opened;
        if let WriteMode::IfMatches(expected) = write_mode {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            opened = File::from(openat(&fd, name, flags, Mode::empty())?);
            verify_snapshot(&fd, name, &opened, expected)?;
        }
        renameat(&fd, temporary.as_str(), &fd, name)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(&fd, temporary.as_str(), AtFlags::empty());
    }
    result
}

#[cfg(unix)]
fn verify_snapshot(
    fd: &impl std::os::fd::AsFd,
    name: &std::ffi::OsStr,
    file: &File,
    expected: &[u8],
) -> io::Result<()> {
    use rustix::fs::{fstat, statat, AtFlags, FileType};
    use rustix::io::Errno;
    use std::io::Read;

    let changed = || io::Error::other("target changed before replacement");
    let opened = fstat(file)?;
    if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile {
        return Err(invalid("destination must be a regular file"));
    }
    let mut current = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut current)?;
    if current != expected {
        return Err(changed());
    }

    // POSIX renameat has no inode CAS. Recheck after reading to detect changes
    // during the read without a lock, though rename still follows a separate syscall.
    let latest = match statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(latest) => latest,
        Err(Errno::NOENT) => return Err(changed()),
        Err(err) => return Err(err.into()),
    };
    if FileType::from_raw_mode(latest.st_mode) != FileType::RegularFile
        || latest.st_dev != opened.st_dev
        || latest.st_ino != opened.st_ino
        || latest.st_size != opened.st_size
        || latest.st_mtime != opened.st_mtime
        || latest.st_mtime_nsec != opened.st_mtime_nsec
    {
        return Err(changed());
    }
    Ok(())
}

#[cfg(not(unix))]
fn replace_entry(
    path: &Path,
    write_mode: WriteMode<'_>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    validate_path(path, false)?;
    let permissions = validate_path(path, true)?.map(|info| info.permissions());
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
        validate_path(path, false)?;
        if matches!(write_mode, WriteMode::IfAbsent) {
            fs::hard_link(&temporary, path)?;
            fs::remove_file(&temporary)?;
            return Ok(());
        }
        if let WriteMode::IfMatches(expected) = write_mode {
            if fs::read(path)? != expected {
                return Err(io::Error::other("target changed before replacement"));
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
    fn if_absent_preserves_a_target_created_during_the_write() {
        let root =
            std::env::temp_dir().join(format!("repokit-atomic-absent-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let target = root.canonicalize().unwrap().join("CODEMAP.md");
        let manual = b"# A handwritten map\r\n";

        let result = replace_entry(&target, WriteMode::IfAbsent, |file| {
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
            fs::write(&target, manual)?;
            file.write_all(b"generated")
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), manual);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);

        let result = write_project(&root, &target, b"generated", WriteMode::IfAbsent);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), manual);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn if_matches_rejects_replaced_target_with_old_descriptor_open() {
        let root =
            std::env::temp_dir().join(format!("repokit-atomic-match-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let target = root.join("CODEMAP.md");
        let replacement = root.join("handwritten.md");
        fs::write(&target, b"original").unwrap();
        let opened = File::open(&target).unwrap();
        let dir = File::open(&root).unwrap();

        fs::write(&replacement, b"replaced").unwrap();
        File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(opened.metadata().unwrap().modified().unwrap())
            .unwrap();
        fs::rename(&replacement, &target).unwrap();

        let error =
            verify_snapshot(&dir, target.file_name().unwrap(), &opened, b"original").unwrap_err();
        assert_eq!(error.to_string(), "target changed before replacement");
        assert_eq!(fs::read(&target).unwrap(), b"replaced");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_write_preserves_target_and_removes_only_temporary_file() {
        let root = std::env::temp_dir().join(format!("repokit-atomic-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let target = root.canonicalize().unwrap().join("CODEMAP.md");
        fs::write(&target, b"original").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let permissions = fs::metadata(&target).unwrap().permissions();
        let result = replace_entry(&target, WriteMode::Unconditional, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated write failure"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        write_project(&root, &target, b"replacement", WriteMode::Unconditional).unwrap();
        assert_eq!(fs::metadata(&target).unwrap().permissions(), permissions);
        fs::remove_dir_all(root).unwrap();
    }
}
