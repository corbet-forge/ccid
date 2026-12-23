//! Copy a file whose copy may be written to later.
//!
//! `std::fs::copy` (and `std::io::copy` between two files) asks the kernel to copy, and a copy-on-write file system
//! then shares the source's blocks with the copy. ZFS can fail with an input/output error, or worse, when such a copy
//! is truncated and written again shortly afterwards (openzfs/zfs pull 20236). So a copy that is written to later, or
//! that replaces a file, is made here: the bytes go through this process, into a new file beside the destination, which
//! is then renamed over it. A file that is only ever read may still be copied with `std::fs::copy`.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// The drop-in for `std::fs::copy`: the content and permission bits of `source` (a symbolic link is followed) become
/// `destination`; a destination that is a symbolic link stays one and what it names is replaced. The old destination
/// file is never written into: it stays whole until the new one takes its name. Returns the number of bytes.
pub fn copy_file(source: &Path, destination: &Path) -> io::Result<u64> {
    let metadata = fs::metadata(source)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the source path is neither a regular file nor a symlink to a regular file",
        ));
    }
    let mut input = fs::File::open(source)?;
    let mut buffer = vec![0; metadata.len().clamp(8 << 10, 1 << 20) as usize];
    replace(&named(destination)?, metadata.permissions(), |output| {
        let mut copied = 0;
        loop {
            // Never `io::copy`: between two files it is the kernel's copy again.
            match input.read(&mut buffer) {
                Ok(0) => return Ok(copied),
                Ok(read) => {
                    output.write_all(&buffer[..read])?;
                    copied += read as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    })
}

/// The path a write to `destination` would reach: the end of its chain of symbolic links.
fn named(destination: &Path) -> io::Result<PathBuf> {
    let mut path = destination.to_owned();
    // Linux follows at most 40 links.
    for _ in 0..40 {
        let Ok(target) = fs::read_link(&path) else {
            return Ok(path);
        };
        path = path
            .parent()
            .map_or(target.clone(), |parent| parent.join(&target));
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

/// Make the file `fill` writes, beside `destination`, then give it that name. When anything fails, the new file is
/// removed and `destination` is as it was.
fn replace(
    destination: &Path,
    permissions: fs::Permissions,
    fill: impl FnOnce(&mut fs::File) -> io::Result<u64>,
) -> io::Result<u64> {
    if fs::symlink_metadata(destination).is_ok_and(|found| !found.is_file() && !found.is_dir()) {
        // A device or a pipe is not replaced by a file.
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the destination path is not a regular file",
        ));
    }
    let directory = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut part = tempfile::Builder::new()
        .prefix(".ccid-copy-")
        .tempfile_in(directory)?;
    let copied = fill(part.as_file_mut())?;
    #[cfg(unix)]
    part.as_file().set_permissions(permissions)?;
    part.persist(destination).map_err(|error| error.error)?;
    // Elsewhere the rename resets the file's attributes, so the read-only one is set afterwards.
    #[cfg(not(unix))]
    fs::set_permissions(destination, permissions)?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_copy_is_a_file_of_its_own() {
        let directory = tempfile::tempdir().unwrap();
        let (source, copy) = (
            directory.path().join("source"),
            directory.path().join("copy"),
        );
        // Longer than one buffer.
        let content: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        fs::write(&source, &content).unwrap();
        assert_eq!(copy_file(&source, &copy).unwrap(), content.len() as u64);
        // The source is written, not the copy: no test here writes into a file the kernel may have cloned.
        fs::write(&source, "changed").unwrap();
        assert!(fs::read(&copy).unwrap() == content);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_ne!(
                fs::metadata(&source).unwrap().ino(),
                fs::metadata(&copy).unwrap().ino()
            );
        }
        assert_eq!(names(directory.path()), ["copy", "source"]);
    }

    #[test]
    fn an_existing_file_is_replaced_and_never_written_into() {
        let directory = tempfile::tempdir().unwrap();
        let [source, destination, old] =
            ["source", "destination", "old"].map(|name| directory.path().join(name));
        fs::write(&source, "new").unwrap();
        fs::write(&destination, "the old content").unwrap();
        // A second name of the old file shows what happens to that file.
        fs::hard_link(&destination, &old).unwrap();
        copy_file(&source, &destination).unwrap();
        assert_eq!(fs::read_to_string(&destination).unwrap(), "new");
        assert_eq!(fs::read_to_string(&old).unwrap(), "the old content");
    }

    #[test]
    fn an_interrupted_replacement_leaves_the_old_file_whole() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("destination");
        fs::write(&destination, "the old content").unwrap();
        let permissions = fs::metadata(&destination).unwrap().permissions();
        let error = replace(&destination, permissions, |output| {
            output.write_all(b"half of the")?;
            Err(io::Error::other("cut off"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "cut off");
        assert_eq!(fs::read_to_string(&destination).unwrap(), "the old content");
        assert_eq!(names(directory.path()), ["destination"]);
    }

    #[test]
    fn a_source_that_is_no_file_is_refused_and_nothing_changes() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("destination");
        fs::write(&destination, "kept").unwrap();
        let error = copy_file(directory.path(), &destination).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let missing = copy_file(&directory.path().join("missing"), &destination).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_to_string(&destination).unwrap(), "kept");
        assert_eq!(names(directory.path()), ["destination"]);
    }

    #[cfg(unix)]
    #[test]
    fn mode_bits_are_those_of_the_source() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let (source, copy) = (
            directory.path().join("source"),
            directory.path().join("copy"),
        );
        fs::write(&source, "x").unwrap();
        for mode in [0o755, 0o640, 0o444] {
            fs::set_permissions(&source, fs::Permissions::from_mode(mode)).unwrap();
            // The second and third time the copy exists, with the mode of the time before.
            copy_file(&source, &copy).unwrap();
            assert_eq!(
                fs::metadata(&copy).unwrap().permissions().mode() & 0o7777,
                mode
            );
            fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_as_std_copy_follows_them() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        fs::write(path("source"), "content").unwrap();
        symlink("source", path("to-source")).unwrap();
        fs::create_dir(path("below")).unwrap();
        fs::write(path("below/target"), "old").unwrap();
        symlink("below/target", path("to-target")).unwrap();
        symlink("below/absent", path("dangling")).unwrap();
        for (destination, target) in [("to-target", "below/target"), ("dangling", "below/absent")] {
            copy_file(&path("to-source"), &path(destination)).unwrap();
            assert!(fs::symlink_metadata(path(destination))
                .unwrap()
                .file_type()
                .is_symlink());
            assert!(fs::symlink_metadata(path(target))
                .unwrap()
                .file_type()
                .is_file());
            assert_eq!(fs::read_to_string(path(target)).unwrap(), "content");
        }
        symlink("loop", path("loop")).unwrap();
        assert!(copy_file(&path("source"), &path("loop")).is_err());
    }
}
