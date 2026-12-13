// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::media_source::{expand_same_name_cue, MediaSource};
use crate::playback::PlaybackFailure;

use encoding_rs::{GBK, UTF_16BE, UTF_16LE};
use std::borrow::Cow;

pub(crate) fn decode_text(bytes: &[u8]) -> Result<Cow<'_, str>, String> {
    if let Some(bytes) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(bytes)
            .map(Cow::Borrowed)
            .map_err(|error| error.to_string());
    }
    if let Some(bytes) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, errors) = UTF_16LE.decode_without_bom_handling(bytes);
        return (!errors)
            .then_some(text)
            .ok_or_else(|| "invalid UTF-16LE sidecar".to_owned());
    }
    if let Some(bytes) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, errors) = UTF_16BE.decode_without_bom_handling(bytes);
        return (!errors)
            .then_some(text)
            .ok_or_else(|| "invalid UTF-16BE sidecar".to_owned());
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(Cow::Borrowed(text));
    }
    let (text, errors) = GBK.decode_without_bom_handling(bytes);
    (!errors)
        .then_some(text)
        .ok_or_else(|| "unsupported sidecar encoding".to_owned())
}

pub fn read_sidecar(path: &Path) -> std::io::Result<Vec<u8>> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("sidecar is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(std::io::Error::other("sidecar exceeds 8 MiB"));
    }
    Ok(bytes)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedPath {
    pub path: String,
    pub reason: RejectedPathReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectedPathReason {
    Missing,
    Unsupported,
    Unreadable,
    LinkedPath,
    EmptyFolder,
    Duplicate,
    InvalidLocation,
    UnsupportedLocation,
    NetworkLocationUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryWarning {
    EmptyDirectory,
    DirectoryUnreadable,
    TargetMissing,
}

pub struct AudioFileContext {
    pub warning: Option<DirectoryWarning>,
    pub sources: Vec<MediaSource>,
    pub selected_index: usize,
}

pub struct ResolvedAudioPaths {
    pub items: Vec<ResolvedAudioItem>,
    pub rejected: Vec<RejectedPath>,
}

pub struct ResolvedAudioItem {
    pub source: MediaSource,
    pub folder_root: Option<PathBuf>,
}

pub fn audio_file_context(path: &Path) -> Result<AudioFileContext, PlaybackFailure> {
    if !path.is_file() || !is_supported_audio(path) {
        return Err(PlaybackFailure::task_failed(format!(
            "Unsupported or missing audio file: {}",
            path.display()
        )));
    }
    let parent = path.parent().ok_or_else(|| {
        PlaybackFailure::task_failed(format!("Audio file has no parent: {}", path.display()))
    })?;
    context_from_directory(path, audio_files_in_directory(parent))
}

fn context_from_directory(
    path: &Path,
    scanned: Result<Vec<PathBuf>, PlaybackFailure>,
) -> Result<AudioFileContext, PlaybackFailure> {
    let mut cues = Vec::new();
    let scanned = scanned.map(|paths| {
        let (audio, other) = paths.into_iter().partition(|path| is_supported_audio(path));
        cues = other;
        audio
    });
    let (mut paths, warning) = match scanned {
        Ok(paths) if paths.is_empty() => (paths, Some(DirectoryWarning::EmptyDirectory)),
        Ok(paths) if !paths.iter().any(|candidate| candidate == path) => {
            (paths, Some(DirectoryWarning::TargetMissing))
        }
        Ok(paths) => (paths, None),
        Err(_) => (Vec::new(), Some(DirectoryWarning::DirectoryUnreadable)),
    };
    if let Some(warning) = warning {
        log::warn!("Selected audio directory degraded: {warning:?}");
    }
    if !paths.iter().any(|candidate| candidate == path) {
        paths.push(path.to_owned());
        paths.sort_by(|left, right| compare_paths(left, right));
    }
    let sources = paths
        .iter()
        .flat_map(|path| expand_same_name_cue(path, &cues))
        .collect::<Vec<_>>();
    let selected_index = sources
        .iter()
        .position(|candidate| candidate.path == path)
        .ok_or_else(|| {
            PlaybackFailure::task_failed(format!(
                "Selected audio file is not visible in its folder: {}",
                path.display()
            ))
        })?;
    Ok(AudioFileContext {
        warning,
        sources,
        selected_index,
    })
}

pub fn resolve_audio_paths(paths: Vec<PathBuf>) -> ResolvedAudioPaths {
    let mut resolved = Vec::new();
    let mut rejected = Vec::new();
    let mut seen = HashSet::new();
    let mut cues: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();

    for path in paths {
        let path = match crate::platform::file_access::resolve_path(path.clone()) {
            Ok(path) => path,
            Err(error) => {
                use crate::playback::PlaybackErrorCode;
                let reason = match error.code {
                    PlaybackErrorCode::InvalidLocation => RejectedPathReason::InvalidLocation,
                    PlaybackErrorCode::UnsupportedLocation => {
                        RejectedPathReason::UnsupportedLocation
                    }
                    PlaybackErrorCode::NetworkLocationUnavailable => {
                        RejectedPathReason::NetworkLocationUnavailable
                    }
                    _ => RejectedPathReason::Unreadable,
                };
                rejected.push(rejected_path(path, reason));
                continue;
            }
        };
        match fs::symlink_metadata(&path) {
            Ok(metadata) if is_link_like(&metadata) => {
                rejected.push(rejected_path(path, RejectedPathReason::LinkedPath));
            }
            Ok(metadata) if metadata.is_file() => {
                if is_supported_audio(&path) {
                    let path = normalize_audio_path(path);
                    let parent = path.parent().unwrap_or(Path::new(""));
                    let siblings = cues.entry(parent.to_owned()).or_insert_with(|| {
                        crate::platform::file_access::read_directory(parent)
                            .map(|entries| {
                                entries
                                    .filter_map(Result::ok)
                                    .filter(|path| is_cue(path))
                                    .collect()
                            })
                            .unwrap_or_default()
                    });
                    for source in expand_same_name_cue(&path, siblings) {
                        push_unique(
                            ResolvedAudioItem {
                                source,
                                folder_root: None,
                            },
                            &mut resolved,
                            &mut rejected,
                            &mut seen,
                        );
                    }
                } else {
                    rejected.push(rejected_path(path, RejectedPathReason::Unsupported));
                }
            }
            Ok(metadata) if metadata.is_dir() => {
                let root = normalize_audio_path(path.clone());
                let rejected_before = rejected.len();
                let audio = audio_files_in_tree(&root, &mut rejected, &mut cues);
                if audio.is_empty() && rejected.len() == rejected_before {
                    rejected.push(rejected_path(path, RejectedPathReason::EmptyFolder));
                } else {
                    for path in audio {
                        let siblings = path
                            .parent()
                            .and_then(|parent| cues.get(parent))
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        for source in expand_same_name_cue(&path, siblings) {
                            push_unique(
                                ResolvedAudioItem {
                                    source,
                                    folder_root: Some(root.clone()),
                                },
                                &mut resolved,
                                &mut rejected,
                                &mut seen,
                            );
                        }
                    }
                }
            }
            Ok(_) => rejected.push(rejected_path(path, RejectedPathReason::Unsupported)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                rejected.push(rejected_path(path, RejectedPathReason::Missing));
            }
            Err(_) => rejected.push(rejected_path(path, RejectedPathReason::Unreadable)),
        }
    }

    ResolvedAudioPaths {
        items: resolved,
        rejected,
    }
}

fn push_unique(
    item: ResolvedAudioItem,
    resolved: &mut Vec<ResolvedAudioItem>,
    rejected: &mut Vec<RejectedPath>,
    seen: &mut HashSet<MediaSource>,
) {
    if seen.insert(item.source.clone()) {
        resolved.push(item);
    } else {
        rejected.push(rejected_path(
            item.source.path,
            RejectedPathReason::Duplicate,
        ));
    }
}

fn audio_files_in_tree(
    root: &Path,
    rejected: &mut Vec<RejectedPath>,
    cues: &mut HashMap<PathBuf, Vec<PathBuf>>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut pending = vec![root.to_path_buf()];

    while let Some(path) = pending.pop() {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => {
                rejected.push(rejected_path(path, RejectedPathReason::Unreadable));
                continue;
            }
        };
        if is_link_like(&metadata) {
            rejected.push(rejected_path(path, RejectedPathReason::LinkedPath));
            continue;
        }
        if metadata.is_file() {
            if is_supported_audio(&path) {
                paths.push(normalize_audio_path(path));
            }
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }

        let entries = match crate::platform::file_access::read_directory(&path) {
            Ok(entries) => entries,
            Err(_) => {
                rejected.push(rejected_path(path, RejectedPathReason::Unreadable));
                continue;
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => children.push(entry),
                Err(_) => {
                    rejected.push(rejected_path(path.clone(), RejectedPathReason::Unreadable))
                }
            }
        }
        cues.insert(
            path.clone(),
            children
                .iter()
                .filter(|path| is_cue(path))
                .cloned()
                .collect(),
        );
        children.sort_by(|left, right| compare_paths(left, right));
        pending.extend(children.into_iter().rev());
    }

    paths
}

fn audio_files_in_directory(path: &Path) -> Result<Vec<PathBuf>, PlaybackFailure> {
    let mut paths = Vec::new();
    for entry in crate::platform::file_access::read_directory(path)
        .map_err(|error| PlaybackFailure::task_failed(format!("Cannot read folder: {error}")))?
    {
        let entry = entry
            .map_err(|error| PlaybackFailure::task_failed(format!("Cannot read entry: {error}")))?;
        let file_type = fs::symlink_metadata(&entry).map_err(|error| {
            PlaybackFailure::task_failed(format!("Cannot inspect entry: {error}"))
        })?;
        let path = entry;
        if file_type.is_file() && (is_supported_audio(&path) || is_cue(&path)) {
            paths.push(path);
        }
    }
    paths.sort_by(|left, right| compare_paths(left, right));
    Ok(paths)
}

fn is_cue(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"))
}

fn rejected_path(path: PathBuf, reason: RejectedPathReason) -> RejectedPath {
    RejectedPath {
        path: path.to_string_lossy().into_owned(),
        reason,
    }
}

fn compare_paths(left: &Path, right: &Path) -> std::cmp::Ordering {
    let left_name = left
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let right_name = right
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    left_name
        .cmp(&right_name)
        .then_with(|| left.as_os_str().cmp(right.as_os_str()))
}

fn normalize_audio_path(path: PathBuf) -> PathBuf {
    path
}

pub(crate) fn path_identity_key(path: &Path) -> String {
    let normalized = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let value = normalized.to_string_lossy().into_owned();
    #[cfg(target_os = "windows")]
    {
        value.to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        value
    }
}

pub(crate) fn is_link_like(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

pub(crate) fn is_supported_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp3" | "wav" | "flac"
            )
        })
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[test]
    fn sidecar_reads_are_bounded_and_preserve_small_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("lyrics.lrc");
        fs::write(&path, b"[00:01.00]text").unwrap();
        assert_eq!(read_sidecar(&path).unwrap(), b"[00:01.00]text");
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(8 * 1024 * 1024).unwrap();
        assert_eq!(read_sidecar(&path).unwrap().len(), 8 * 1024 * 1024);
        file.set_len(8 * 1024 * 1024 + 1).unwrap();
        assert_eq!(
            read_sidecar(&path).unwrap_err().to_string(),
            "sidecar exceeds 8 MiB"
        );
    }

    #[test]
    fn file_uri_import_preserves_literal_percent_hash_and_unicode() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("中文 # %20.flac");
        fs::write(&path, []).unwrap();
        let uri = tauri::Url::from_file_path(&path).unwrap();
        let result = resolve_audio_paths(vec![PathBuf::from(uri.as_str()), path.clone()]);
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].source.path, path);
        assert_eq!(result.rejected[0].reason, RejectedPathReason::Duplicate);
        let result = resolve_audio_paths(vec![PathBuf::from("https://example.com/a.flac")]);
        assert_eq!(
            result.rejected[0].reason,
            RejectedPathReason::UnsupportedLocation
        );
    }

    #[test]
    fn selected_file_survives_empty_unreadable_and_partial_directory_results() {
        let root = tempfile::tempdir().unwrap();
        let selected = root.path().join("2 中文.flac");
        let other = root.path().join("1.wav");
        fs::write(&selected, []).unwrap();
        fs::write(&other, []).unwrap();
        for (scan, expected) in [
            (Ok(vec![]), DirectoryWarning::EmptyDirectory),
            (
                Err(PlaybackFailure::task_failed("denied".into())),
                DirectoryWarning::DirectoryUnreadable,
            ),
            (Ok(vec![other.clone()]), DirectoryWarning::TargetMissing),
        ] {
            let context = context_from_directory(&selected, scan).unwrap();
            assert_eq!(context.warning, Some(expected));
            assert_eq!(context.sources[context.selected_index].path, selected);
            assert_eq!(
                context
                    .sources
                    .iter()
                    .filter(|s| s.path == selected)
                    .count(),
                1
            );
        }
        let context =
            context_from_directory(&selected, Ok(vec![selected.clone(), other.clone()])).unwrap();
        assert_eq!(context.warning, None);
        assert!(audio_file_context(&root.path().join("missing.flac")).is_err());
    }

    #[test]
    fn builds_a_sorted_context_with_the_selected_file_index() {
        let root = test_directory();
        let selected = root.join("B-track.flac");
        File::create(root.join("a-track.wav")).expect("create first audio file");
        File::create(&selected).expect("create selected audio file");
        File::create(root.join("c-track.mp3")).expect("create last audio file");

        let context = audio_file_context(&selected).expect("create audio context");
        assert_eq!(context.sources.len(), 3);
        assert_eq!(context.selected_index, 1);
        assert_eq!(context.sources[context.selected_index].path, selected);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn context_and_recursive_import_keep_same_name_cue_tracks() {
        let root = tempfile::tempdir().unwrap();
        let album = root.path().join("nested");
        fs::create_dir(&album).unwrap();
        let audio = album.join("album.flac");
        fs::write(&audio, []).unwrap();
        fs::write(
            album.join("ALBUM.CUE"),
            "FILE \"album.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 00:10:00\n",
        )
        .unwrap();
        let context = audio_file_context(&audio).unwrap();
        assert_eq!(context.warning, None);
        assert_eq!(context.selected_index, 0);
        assert_eq!(context.sources.len(), 2);
        assert_eq!(context.sources[1].cue.as_ref().unwrap().start_ms, 10000);
        for input in [audio.clone(), root.path().to_owned()] {
            let resolved = resolve_audio_paths(vec![input.clone()]);
            assert!(resolved.rejected.is_empty());
            assert_eq!(
                resolved
                    .items
                    .iter()
                    .map(|item| &item.source)
                    .collect::<Vec<_>>(),
                context.sources.iter().collect::<Vec<_>>()
            );
            assert!(resolved.items.iter().all(|item| {
                item.folder_root.as_deref() == (input != audio).then_some(root.path())
            }));
        }
    }

    #[test]
    fn recursively_expands_audio_and_reports_rejected_inputs() {
        let root = test_directory();
        File::create(root.join("one.wav")).expect("create audio file");
        File::create(root.join("notes.txt")).expect("create unsupported file");
        let nested = root.join("nested");
        fs::create_dir(&nested).expect("create nested directory");
        File::create(nested.join("two.flac")).expect("create nested audio file");
        let missing = root.join("missing.flac");

        let resolved = resolve_audio_paths(vec![root.clone(), missing]);
        assert_eq!(
            resolved
                .items
                .iter()
                .map(|item| item.source.path.clone())
                .collect::<Vec<_>>(),
            [nested.join("two.flac"), root.join("one.wav")]
        );
        assert!(resolved
            .items
            .iter()
            .all(|item| { item.folder_root.as_deref() == Some(root.as_path()) }));
        assert_eq!(resolved.rejected.len(), 1);
        assert_eq!(resolved.rejected[0].reason, RejectedPathReason::Missing);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn deduplicates_overlapping_files_and_folders() {
        let root = test_directory();
        let audio = root.join("one.wav");
        File::create(&audio).expect("create audio file");

        let resolved = resolve_audio_paths(vec![audio.clone(), root.clone(), audio.clone()]);
        assert_eq!(
            resolved
                .items
                .iter()
                .map(|item| item.source.path.clone())
                .collect::<Vec<_>>(),
            [audio]
        );
        assert_eq!(resolved.rejected.len(), 2);
        assert!(resolved
            .rejected
            .iter()
            .all(|rejected| rejected.reason == RejectedPathReason::Duplicate));

        let _ = fs::remove_dir_all(root);
    }

    fn test_directory() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("resona-folder-test-{nonce}"));
        fs::create_dir_all(&path).expect("create test directory");
        path
    }
}
