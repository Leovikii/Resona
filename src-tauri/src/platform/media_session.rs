// SPDX-License-Identifier: GPL-3.0-only
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::MediaSessionAdapter;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::MediaSessionAdapter;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

const MAX_RETAINED_ARTWORK_FILES: usize = 16;

#[derive(Default)]
struct ArtworkFileCache {
    paths: VecDeque<PathBuf>,
}

fn remove_cached(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Artwork cleanup failed for {}: {error}", path.display());
        }
    }
}

impl ArtworkFileCache {
    fn materialize(
        &mut self,
        directory: &Path,
        artwork: &crate::metadata::Artwork,
    ) -> Result<PathBuf, String> {
        let path = directory.join(format!("{}.png", artwork.fingerprint_hex()));
        if !self.paths.contains(&path) || !path.is_file() {
            crate::stored_state::write(&path, artwork.encoded.as_ref())
                .map_err(|error| error.to_string())?;
        }
        self.paths.retain(|current| current != &path);
        self.paths.push_back(path.clone());
        if self.paths.len() > MAX_RETAINED_ARTWORK_FILES {
            if let Some(expired) = self.paths.pop_front() {
                remove_cached(&expired);
            }
        }
        Ok(path)
    }
}
