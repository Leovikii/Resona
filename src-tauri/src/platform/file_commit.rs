// SPDX-License-Identifier: GPL-3.0-only

use std::{io, path::Path};

pub fn commit_new_file(temporary: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            core::PCWSTR,
            Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS},
        };

        let wide_path = |path: &Path| -> io::Result<Vec<u16>> {
            let mut value: Vec<u16> = path.as_os_str().encode_wide().collect();
            if value.contains(&0) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
            }
            value.push(0);
            Ok(value)
        };
        let temporary = wide_path(temporary)?;
        let destination = wide_path(destination)?;
        // std::fs::rename replaces existing files on Windows too; omit REPLACE_EXISTING.
        if unsafe {
            MoveFileExW(
                PCWSTR(temporary.as_ptr()),
                PCWSTR(destination.as_ptr()),
                MOVE_FILE_FLAGS(0),
            )
        }
        .as_bool()
        {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        #[cfg(target_os = "linux")]
        {
            use std::ffi::{c_char, c_int, c_uint, CString};
            use std::os::unix::ffi::OsStrExt;
            unsafe extern "C" {
                fn renameat2(
                    old_dir: c_int,
                    old: *const c_char,
                    new_dir: c_int,
                    new: *const c_char,
                    flags: c_uint,
                ) -> c_int;
            }
            const AT_FDCWD: c_int = -100;
            const RENAME_NOREPLACE: c_uint = 1;
            let old = CString::new(temporary.as_os_str().as_bytes())?;
            let new = CString::new(destination.as_os_str().as_bytes())?;
            // SAFETY: both C strings remain live and the call does not retain them.
            if unsafe {
                renameat2(
                    AT_FDCWD,
                    old.as_ptr(),
                    AT_FDCWD,
                    new.as_ptr(),
                    RENAME_NOREPLACE,
                )
            } == 0
            {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            // EINVAL, ENOSYS or EOPNOTSUPP: filesystem or kernel lacks this flag.
            if !matches!(error.raw_os_error(), Some(22 | 38 | 95)) {
                return Err(error);
            }
        }
        // The destination is committed once the hard link succeeds.
        std::fs::hard_link(temporary, destination)?;
        if let Err(error) = std::fs::remove_file(temporary) {
            log::warn!("Committed output but could not remove temporary file: {error}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn commit_never_replaces_an_output_created_after_validation() {
        let root = std::env::temp_dir().join(format!("resona-commit-{}", fastrand::u64(..)));
        fs::create_dir_all(&root).unwrap();
        let temporary = root.join("临时 音频.flac");
        let destination = root.join("输出 音频.flac");
        fs::write(&temporary, b"new").unwrap();
        fs::write(&destination, b"existing").unwrap();
        assert!(commit_new_file(&temporary, &destination).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"existing");
        assert_eq!(fs::read(&temporary).unwrap(), b"new");
        fs::remove_file(&destination).unwrap();
        commit_new_file(&temporary, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new");
        assert!(!temporary.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_paths_cannot_publish_a_truncated_filename() {
        let root = std::env::temp_dir().join(format!("resona-commit-{}", fastrand::u64(..)));
        fs::create_dir_all(&root).unwrap();
        let temporary = root.join("temporary");
        let destination = root.join("output");
        fs::write(&temporary, b"new").unwrap();
        for (source, target) in [
            (temporary.clone(), root.join("output\0ignored")),
            (root.join("temporary\0ignored"), destination.clone()),
        ] {
            assert!(commit_new_file(&source, &target).is_err());
            assert_eq!(fs::read(&temporary).unwrap(), b"new");
            assert!(!destination.exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
