// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fs::{self, File},
    io,
    path::Path,
    time::SystemTime,
};

#[derive(PartialEq, Eq, Debug)]
pub struct SourceVersion {
    device: u64,
    id: u64,
    size: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

fn changed() -> io::Error {
    io::Error::other("WAV identity or contents changed")
}

impl SourceVersion {
    pub fn capture(path: &Path) -> io::Result<Self> {
        Self::from_file(&File::open(path)?)
    }

    pub fn from_file(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() || crate::filesystem::is_link_like(&meta) {
            return Err(changed());
        }
        #[cfg(windows)]
        let (device, id) = {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::{
                Foundation::HANDLE,
                Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the handle is borrowed from file and info is a writable record.
            unsafe {
                GetFileInformationByHandle(HANDLE(file.as_raw_handle() as isize), &mut info)
                    .ok()?;
            }
            (
                u64::from(info.dwVolumeSerialNumber),
                u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
            )
        };
        #[cfg(unix)]
        let (device, id) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        if id == 0 {
            return Err(changed());
        }
        Ok(Self {
            device,
            id,
            size: meta.len(),
            modified: meta.modified()?,
            created: meta.created().ok(),
        })
    }

    pub fn check(&self, file: &File) -> io::Result<()> {
        if self == &Self::from_file(file)? {
            Ok(())
        } else {
            Err(changed())
        }
    }

    #[cfg(windows)]
    pub fn delete(&self, path: &Path) -> io::Result<()> {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows::Win32::{
            Foundation::{BOOLEAN, HANDLE},
            Storage::FileSystem::{
                FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO,
                FILE_FLAG_OPEN_REPARSE_POINT,
            },
        };
        // No write/delete sharing between the final identity check and disposition.
        let file = fs::OpenOptions::new()
            .access_mode(0x80000000 | DELETE.0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        self.check(&file)?;
        let disposition = FILE_DISPOSITION_INFO {
            DeleteFile: BOOLEAN(1),
        };
        // SAFETY: the checked handle and disposition remain live throughout this call.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle() as isize),
                FileDispositionInfo,
                std::ptr::from_ref(&disposition).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )
            .ok()?;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn delete(&self, path: &Path) -> io::Result<()> {
        // POSIX unlink has no compare-by-inode operation. Claim the directory entry
        // atomically before verifying it again in a private directory.
        self.check(&File::open(path)?)?;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .prefix(".resona-delete-")
            .tempdir_in(path.parent().ok_or_else(changed)?)?
            .keep();
        let claimed = dir.join("source.wav");
        let result = fs::rename(path, &claimed).and_then(|()| {
            let checked = fs::symlink_metadata(&claimed).and_then(|meta| {
                if !meta.is_file() {
                    return Err(changed());
                }
                self.check(&File::open(&claimed)?)
            });
            checked
                .and_then(|()| fs::remove_file(&claimed))
                .map_err(
                    |err| match super::file_commit::commit_new_file(&claimed, path) {
                        Ok(()) => err,
                        Err(restore) => io::Error::other(format!(
                            "{err}. Retained {}: {restore}",
                            claimed.display()
                        )),
                    },
                )
        });
        if let Err(err) = fs::remove_dir(&dir) {
            log::warn!("Retained {}: {err}", dir.display())
        }
        result
    }
}

pub fn open_for_encoding(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    options.read(true).open(path)
}
