// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use lofty::file::{AudioFile, FileType, TaggedFileExt};
use serde::{Deserialize, Serialize};

use crate::filesystem::is_link_like;
use crate::platform::compression_source::{open_for_encoding, SourceVersion};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionPreset {
    Fast,
    Balanced,
    Smallest,
}

impl CompressionPreset {
    fn level(self) -> &'static str {
        match self {
            Self::Fast => "0",
            Self::Balanced => "5",
            Self::Smallest => "12",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionItem {
    pub source: String,
    pub output: String,
    pub status: String,
    pub message: Option<String>,
    pub source_deleted: bool,
    pub progress: f32,
    pub source_bytes: u64,
    pub output_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionSnapshot {
    pub task_id: u64,
    pub status: String,
    pub completed: usize,
    pub total: usize,
    pub items: Vec<CompressionItem>,
}

impl CompressionSnapshot {
    fn idle() -> Self {
        Self {
            task_id: 0,
            status: "idle".to_owned(),
            completed: 0,
            total: 0,
            items: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionScanNode {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub ready: bool,
    pub issue_code: Option<String>,
    pub source_bytes: u64,
    pub children: Vec<CompressionScanNode>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionScanWarning {
    pub path: String,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionScanSnapshot {
    pub scan_id: u64,
    #[serde(skip)]
    cancel: Arc<AtomicBool>,
    pub status: String,
    pub input_roots: Vec<String>,
    pub scanned_entries: usize,
    pub candidate_files: usize,
    pub validated_files: usize,
    pub ready_files: usize,
    pub roots: Vec<CompressionScanNode>,
    pub warnings: Vec<CompressionScanWarning>,
}

impl CompressionScanSnapshot {
    fn idle() -> Self {
        Self {
            scan_id: 0,
            cancel: Arc::default(),
            status: "idle".to_owned(),
            input_roots: Vec::new(),
            scanned_entries: 0,
            candidate_files: 0,
            validated_files: 0,
            ready_files: 0,
            roots: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CompressionFailure {
    pub code: String,
    pub message: String,
}

impl CompressionFailure {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

pub struct FileImportGuard<'a> {
    _gate: MutexGuard<'a, ()>,
    active: &'a AtomicBool,
}

impl Drop for FileImportGuard<'_> {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileImportSnapshot {
    pub busy: bool,
    pub scanning: bool,
}

pub struct CompressionService {
    file_task_gate: Mutex<()>,
    import_active: AtomicBool,
    ffmpeg: PathBuf,
    next_task_id: AtomicU64,
    next_scan_id: AtomicU64,
    cancel: Arc<AtomicBool>,
    discard_task_when_finished: AtomicBool,
    snapshot: Arc<Mutex<CompressionSnapshot>>,
    scan_snapshot: Arc<Mutex<CompressionScanSnapshot>>,
    scan_workspace: Arc<Mutex<ScanWorkspace>>,
}

#[derive(Clone, Debug, Default)]
struct ScanWorkspace {
    roots: Vec<PathBuf>,
    exclusions: Vec<PathBuf>,
}

impl Default for CompressionService {
    fn default() -> Self {
        let ffmpeg = resolve_ffmpeg_binary();
        Self {
            file_task_gate: Mutex::new(()),
            import_active: AtomicBool::new(false),
            ffmpeg,
            next_task_id: AtomicU64::new(1),
            next_scan_id: AtomicU64::new(1),
            cancel: Arc::new(AtomicBool::new(false)),
            discard_task_when_finished: AtomicBool::new(false),
            snapshot: Arc::new(Mutex::new(CompressionSnapshot::idle())),
            scan_snapshot: Arc::new(Mutex::new(CompressionScanSnapshot::idle())),
            scan_workspace: Arc::new(Mutex::new(ScanWorkspace::default())),
        }
    }
}

impl CompressionService {
    pub fn file_import_guard(&self) -> Result<FileImportGuard<'_>, CompressionFailure> {
        let gate = self.system_install_guard().map_err(|_| {
            CompressionFailure::new(
                "file_import_busy",
                "Wait for the current file task to finish",
            )
        })?;
        self.import_active.store(true, Ordering::Release);
        Ok(FileImportGuard {
            _gate: gate,
            active: &self.import_active,
        })
    }

    pub fn file_import_snapshot(&self) -> FileImportSnapshot {
        let scanning = self.import_active.load(Ordering::Acquire)
            || matches!(
                self.scan_snapshot().status.as_str(),
                "scanning" | "cancelling"
            );
        FileImportSnapshot {
            busy: scanning || self.has_active_work() || self.file_task_gate.try_lock().is_err(),
            scanning,
        }
    }

    pub fn system_install_guard(&self) -> Result<MutexGuard<'_, ()>, CompressionFailure> {
        let guard = self.file_task_gate.try_lock().map_err(|_| {
            CompressionFailure::new("compression_busy", "A file task or installation is running")
        })?;
        if self.has_active_work() {
            return Err(CompressionFailure::new(
                "compression_busy",
                "Finish or cancel file tasks before installing",
            ));
        }
        Ok(guard)
    }
    pub fn with_ffmpeg(ffmpeg: PathBuf) -> Self {
        Self {
            ffmpeg,
            ..Self::default()
        }
    }

    pub fn shutdown(&self) {
        self.cancel();
        self.cancel_scan();
        for _ in 0..50 {
            let task_active = matches!(self.snapshot().status.as_str(), "running" | "cancelling");
            let scan_active = matches!(
                self.scan_snapshot().status.as_str(),
                "scanning" | "cancelling"
            );
            if !task_active && !scan_active {
                return;
            }
            thread::sleep(Duration::from_millis(40));
        }
        eprintln!("compression shutdown timed out; process exit will release remaining resources");
    }

    pub fn has_active_work(&self) -> bool {
        matches!(self.snapshot().status.as_str(), "running" | "cancelling")
            || matches!(
                self.scan_snapshot().status.as_str(),
                "scanning" | "cancelling"
            )
    }

    pub fn window_opened(&self) {
        let _state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.discard_task_when_finished
            .store(false, Ordering::Release);
    }

    pub fn window_closed(&self) {
        let mut state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(state.status.as_str(), "running" | "cancelling") {
            self.discard_task_when_finished
                .store(true, Ordering::Release);
            return;
        }
        self.discard_task_when_finished
            .store(false, Ordering::Release);
        *state = CompressionSnapshot::idle();
        drop(state);
        self.discard_scan_inputs();
    }

    pub fn scan_snapshot(&self) -> CompressionScanSnapshot {
        self.scan_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn add_scan_inputs(
        self: &Arc<Self>,
        paths: Vec<PathBuf>,
    ) -> Result<CompressionScanSnapshot, CompressionFailure> {
        let _install_guard = self.file_task_gate.try_lock().map_err(|_| {
            CompressionFailure::new("compression_busy", "A system installation is running")
        })?;
        if paths.is_empty() {
            return Err(CompressionFailure::new(
                "empty_compression_scan",
                "no files or folders were selected",
            ));
        }
        if self.has_active_work() {
            return Err(CompressionFailure::new(
                "compression_busy",
                "A file task is running",
            ));
        }
        self.import_active.store(true, Ordering::Release);
        let _import_guard = FileImportGuard {
            _gate: _install_guard,
            active: &self.import_active,
        };
        let paths = paths
            .into_iter()
            .map(|path| {
                crate::platform::file_access::resolve_path(path).map_err(|error| {
                    use crate::playback::PlaybackErrorCode;
                    let code = match error.code {
                        PlaybackErrorCode::InvalidLocation => "invalid_location",
                        PlaybackErrorCode::UnsupportedLocation => "unsupported_location",
                        PlaybackErrorCode::NetworkLocationUnavailable => {
                            "network_location_unavailable"
                        }
                        _ => "compression_input_unavailable",
                    };
                    CompressionFailure::new(code, error.message)
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let paths = paths
            .into_iter()
            .map(normalize_scan_path)
            .collect::<Vec<_>>();
        let mut task = self.prepare_input_change()?;
        {
            let mut workspace = self
                .scan_workspace
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for path in paths {
                workspace
                    .exclusions
                    .retain(|excluded| !paths_overlap(excluded, &path));
                workspace.roots.push(path);
            }
            normalize_scan_roots(&mut workspace.roots);
        }
        let scan = self.start_scan()?;
        *task = CompressionSnapshot::idle();
        Ok(scan)
    }

    pub fn remove_scan_inputs(
        self: &Arc<Self>,
        paths: Vec<PathBuf>,
    ) -> Result<CompressionScanSnapshot, CompressionFailure> {
        let _install_guard = self.file_task_gate.try_lock().map_err(|_| {
            CompressionFailure::new("compression_busy", "A system installation is running")
        })?;
        if paths.is_empty() {
            return Err(CompressionFailure::new(
                "empty_compression_scan",
                "no files or folders were selected",
            ));
        }
        let paths = paths
            .into_iter()
            .map(normalize_scan_path)
            .collect::<Vec<_>>();
        let mut task = self.prepare_input_change()?;
        {
            let mut workspace = self
                .scan_workspace
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for path in paths {
                let root_count = workspace.roots.len();
                workspace.roots.retain(|root| root != &path);
                if workspace.roots.len() == root_count
                    && !workspace.exclusions.iter().any(|value| value == &path)
                {
                    workspace.exclusions.push(path);
                }
            }
            if workspace.roots.is_empty() {
                workspace.exclusions.clear();
            }
        }
        let scan = self.start_scan()?;
        *task = CompressionSnapshot::idle();
        Ok(scan)
    }

    pub fn clear_scan_inputs(&self) -> Result<CompressionScanSnapshot, CompressionFailure> {
        let _install_guard = self.file_task_gate.try_lock().map_err(|_| {
            CompressionFailure::new("compression_busy", "A file task or installation is running")
        })?;
        let mut task = self.prepare_input_change()?;
        let scan = self.discard_scan_inputs();
        *task = CompressionSnapshot::idle();
        Ok(scan)
    }

    pub fn discard_scan_inputs(&self) -> CompressionScanSnapshot {
        let mut workspace = self
            .scan_workspace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *workspace = ScanWorkspace::default();
        let mut snapshot = self
            .scan_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snapshot.cancel.store(true, Ordering::Release);
        *snapshot = CompressionScanSnapshot::idle();
        snapshot.clone()
    }

    pub fn cancel_scan(&self) -> CompressionScanSnapshot {
        let mut snapshot = self
            .scan_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if snapshot.status == "scanning" {
            snapshot.cancel.store(true, Ordering::Release);
            snapshot.status = "cancelling".to_owned();
        }
        snapshot.clone()
    }

    fn prepare_input_change(
        &self,
    ) -> Result<MutexGuard<'_, CompressionSnapshot>, CompressionFailure> {
        let task = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(task.status.as_str(), "running" | "cancelling") {
            return Err(CompressionFailure::new(
                "compression_busy",
                "a compression batch is already running",
            ));
        }
        self.ensure_scan_idle()?;
        Ok(task)
    }

    fn ensure_scan_idle(&self) -> Result<(), CompressionFailure> {
        let status = self
            .scan_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status
            .clone();
        if status == "scanning" || status == "cancelling" {
            Err(CompressionFailure::new(
                "compression_scan_busy",
                "compression inputs are still being scanned",
            ))
        } else {
            Ok(())
        }
    }

    fn start_scan(self: &Arc<Self>) -> Result<CompressionScanSnapshot, CompressionFailure> {
        let workspace = self
            .scan_workspace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if workspace.roots.is_empty() {
            let mut snapshot = self
                .scan_snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *snapshot = CompressionScanSnapshot::idle();
            return Ok(snapshot.clone());
        }
        let scan_id = self.next_scan_id.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        let initial = CompressionScanSnapshot {
            scan_id,
            cancel: Arc::clone(&cancel),
            status: "scanning".to_owned(),
            input_roots: workspace
                .roots
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            ..CompressionScanSnapshot::idle()
        };
        *self
            .scan_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = initial.clone();
        let service = Arc::clone(self);
        if let Err(error) = thread::Builder::new()
            .name("resona-compression-scan".to_owned())
            .spawn(move || service.run_scan(scan_id, workspace, cancel))
        {
            let mut snapshot = self
                .scan_snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if snapshot.scan_id != scan_id {
                return Err(CompressionFailure::new(
                    "scan_task_failed",
                    error.to_string(),
                ));
            }
            snapshot.status = "failed".to_owned();
            snapshot.warnings.push(CompressionScanWarning {
                path: String::new(),
                code: "scan_task_failed".to_owned(),
                message: error.to_string(),
            });
            return Err(CompressionFailure::new(
                "scan_task_failed",
                error.to_string(),
            ));
        }
        Ok(initial)
    }

    fn run_scan(&self, scan_id: u64, workspace: ScanWorkspace, cancel: Arc<AtomicBool>) {
        let result = scan_workspace(&workspace, &cancel, &self.scan_snapshot);
        let mut snapshot = self
            .scan_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if snapshot.scan_id != scan_id {
            return;
        }
        if cancel.load(Ordering::Acquire) {
            snapshot.status = "cancelled".to_owned();
            return;
        }
        match result {
            Ok(result) => {
                snapshot.status = "ready".to_owned();
                snapshot.scanned_entries = result.scanned_entries;
                snapshot.candidate_files = result.candidate_files;
                snapshot.validated_files = result.validated_files;
                snapshot.ready_files = result.ready_files;
                snapshot.roots = result.roots;
                snapshot.warnings = result.warnings;
            }
            Err(ScanInterrupted) => snapshot.status = "cancelled".to_owned(),
        }
    }

    pub fn snapshot(&self) -> CompressionSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn cancel(&self) -> CompressionSnapshot {
        let mut state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.status == "running" {
            self.cancel.store(true, Ordering::Release);
            state.status = "cancelling".to_owned();
        }
        state.clone()
    }

    pub fn start(
        self: &Arc<Self>,
        paths: Vec<PathBuf>,
        preset: CompressionPreset,
        delete_source: bool,
        deletion_confirmed: bool,
    ) -> Result<CompressionSnapshot, CompressionFailure> {
        let _install_guard = self.file_task_gate.try_lock().map_err(|_| {
            CompressionFailure::new("compression_busy", "A system installation is running")
        })?;
        if delete_source && !deletion_confirmed {
            return Err(CompressionFailure::new(
                "source_deletion_confirmation_required",
                "source deletion must be explicitly confirmed for this batch",
            ));
        }
        if paths.is_empty() {
            return Err(CompressionFailure::new(
                "empty_compression_batch",
                "no WAV files selected",
            ));
        }
        if !self.ffmpeg.is_file() {
            return Err(CompressionFailure::new(
                "compression_binary_missing",
                "bundled FFmpeg is unavailable",
            ));
        }
        let state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.status == "running" || state.status == "cancelling" {
            return Err(CompressionFailure::new(
                "compression_busy",
                "a compression batch is already running",
            ));
        }
        if state.status != "idle" {
            return Err(CompressionFailure::new("compression_batch_finished", "this batch has ended; add or remove inputs, or clear the workspace before starting another batch"));
        }
        self.ensure_scan_idle()?;
        drop(state);
        let paths = validated_batch_paths(paths)?;
        let versions = delete_source
            .then(|| {
                paths
                    .iter()
                    .map(|p| SourceVersion::capture(p))
                    .collect::<std::io::Result<Vec<_>>>()
            })
            .transpose()
            .map_err(|error| {
                CompressionFailure::new("compression_input_unavailable", error.to_string())
            })?;
        let task_id = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        let items = paths
            .iter()
            .map(|source| CompressionItem {
                source: source.to_string_lossy().into_owned(),
                output: source.with_extension("flac").to_string_lossy().into_owned(),
                status: "pending".to_owned(),
                message: None,
                source_deleted: false,
                progress: 0.0,
                source_bytes: fs::metadata(source).map_or(0, |value| value.len()),
                output_bytes: 0,
            })
            .collect::<Vec<_>>();
        let mut state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = CompressionSnapshot {
            task_id,
            status: "running".to_owned(),
            completed: 0,
            total: items.len(),
            items,
        };
        let initial = state.clone();
        self.cancel.store(false, Ordering::Release);
        drop(state);
        let service = Arc::clone(self);
        if let Err(error) = thread::Builder::new()
            .name("resona-compression".to_owned())
            .spawn(move || {
                service.run_batch_with(
                    task_id,
                    paths,
                    preset,
                    versions,
                    |task_id, index, source, preset, expected| {
                        service.convert_one(task_id, index, source, preset, expected)
                    },
                )
            })
        {
            let mut state = self
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.status = "completed_with_errors".to_owned();
            let discard = self.discard_terminal_task_if_window_closed(&mut state);
            drop(state);
            if discard {
                self.discard_scan_inputs();
            }
            return Err(CompressionFailure::new(
                "compression_task_failed",
                error.to_string(),
            ));
        }
        Ok(initial)
    }

    fn run_batch_with<F>(
        &self,
        task_id: u64,
        paths: Vec<PathBuf>,
        preset: CompressionPreset,
        versions: Option<Vec<SourceVersion>>,
        convert: F,
    ) where
        F: Fn(u64, usize, &Path, CompressionPreset, Option<&SourceVersion>) -> Result<u64, String>
            + Sync,
    {
        let next = AtomicUsize::new(0);
        let workers = compression_worker_count(paths.len());
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(source) = paths.get(index) else {
                        return;
                    };
                    if self.cancel.load(Ordering::Acquire) {
                        self.update_item(index, "cancelled", None, false, None);
                        continue;
                    }
                    self.update_item(index, "running", None, false, None);
                    let expected = versions.as_ref().map(|v| &v[index]);
                    match convert(task_id, index, source, preset, expected) {
                        Ok(output_bytes) => {
                            let mut message = None;
                            let mut deleted = false;
                            if let Some(version) = expected {
                                match version.delete(source) {
                                    Ok(()) => deleted = true,
                                    Err(error) => {
                                        message = Some(format!(
                                            "FLAC created, but source deletion failed: {error}"
                                        ))
                                    }
                                }
                            }
                            self.update_item(
                                index,
                                "completed",
                                message,
                                deleted,
                                Some(output_bytes),
                            );
                        }
                        Err(_) if self.cancel.load(Ordering::Acquire) => {
                            self.update_item(index, "cancelled", None, false, None);
                        }
                        Err(message) => {
                            self.update_item(index, "failed", Some(message), false, None)
                        }
                    }
                });
            }
        });
        self.finalize_batch();
    }

    fn finalize_batch(&self) {
        let mut state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.cancel.load(Ordering::Acquire) {
            state.status = "cancelled".to_owned();
            for item in &mut state.items {
                if item.status == "pending" {
                    item.status = "cancelled".to_owned();
                }
            }
            state.completed = state
                .items
                .iter()
                .filter(|item| item.status != "pending")
                .count();
        } else {
            state.status = if state
                .items
                .iter()
                .any(|item| item.status == "failed" || item.message.is_some())
            {
                "completed_with_errors"
            } else {
                "completed"
            }
            .to_owned();
        }
        let discard = self.discard_terminal_task_if_window_closed(&mut state);
        drop(state);
        if discard {
            self.discard_scan_inputs();
        }
    }

    fn discard_terminal_task_if_window_closed(&self, state: &mut CompressionSnapshot) -> bool {
        if self
            .discard_task_when_finished
            .swap(false, Ordering::AcqRel)
        {
            *state = CompressionSnapshot::idle();
            true
        } else {
            false
        }
    }

    fn convert_one(
        &self,
        _task_id: u64,
        index: usize,
        source: &Path,
        preset: CompressionPreset,
        expected: Option<&SourceVersion>,
    ) -> Result<u64, String> {
        if source
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
            != Some("wav")
        {
            return Err("only PCM WAV input is supported".to_owned());
        }
        let output = source.with_extension("flac");
        if output.exists() {
            return Err("output FLAC already exists".to_owned());
        }
        let guard = open_for_encoding(source).map_err(|e| e.to_string())?;
        if let Some(version) = expected {
            version.check(&guard).map_err(|e| e.to_string())?;
        }
        #[cfg(unix)]
        let input_path = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!(
                "/proc/{}/fd/{}",
                std::process::id(),
                guard.as_raw_fd()
            ))
        };
        #[cfg(windows)]
        let input_path = source.to_owned();
        let input = inspect_wav(&input_path)?;
        let temp = tempfile::Builder::new()
            .prefix(".resona-")
            .suffix(".tmp.flac")
            .tempfile_in(source.parent().ok_or("WAV input has no parent directory")?)
            .map_err(|error| format!("failed to reserve temporary FLAC: {error}"))?
            .into_temp_path();
        let target_bits = if input.bits_per_sample <= 16 { 16 } else { 24 };
        let mut command = crate::platform::compression_tools::background_command(&self.ffmpeg);
        command
            .args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-i"])
            .arg(&input_path)
            .args([
                "-map",
                "0:a:0",
                "-map_metadata",
                "0",
                "-c:a",
                "flac",
                "-compression_level",
                preset.level(),
            ]);
        if target_bits == 16 {
            command.args(["-sample_fmt", "s16"]);
        } else {
            command.args(["-sample_fmt", "s32", "-bits_per_raw_sample", "24"]);
        }
        command
            .args(["-progress", "pipe:1", "-nostats"])
            .arg(&temp)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("failed to start FFmpeg: {error}"))?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("FFmpeg output streams unavailable".to_owned());
        };
        let error_reader = thread::spawn(move || read_diagnostics(stderr));
        let progress_state = Arc::clone(&self.snapshot);
        let duration_us = input.duration_seconds * 1_000_000.0;
        let progress_reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(value) = line
                    .strip_prefix("out_time_us=")
                    .and_then(|value| value.parse::<f32>().ok())
                {
                    if duration_us > 0.0 {
                        let mut state = progress_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(item) = state.items.get_mut(index) {
                            item.progress =
                                item.progress.max((value / duration_us).clamp(0.0, 1.0));
                        }
                    }
                }
            }
        });
        loop {
            if self.cancel.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = progress_reader.join();
                let _ = error_reader.join();
                return Err("cancelled".to_owned());
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    let _ = progress_reader.join();
                    let stderr = error_reader
                        .join()
                        .map_err(|_| "FFmpeg diagnostic reader failed".to_owned())?
                        .map_err(|error| format!("FFmpeg diagnostics unavailable: {error}"))?;
                    if !status.success() {
                        return Err(if stderr.is_empty() {
                            "FFmpeg conversion failed".to_owned()
                        } else {
                            stderr
                        });
                    }
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(80)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = progress_reader.join();
                    let _ = error_reader.join();
                    return Err(format!("FFmpeg process failed: {error}"));
                }
            }
        }
        if let Some(version) = expected {
            version.check(&guard).map_err(|e| e.to_string())?;
        }
        let verified = inspect_flac(&temp)?;
        verify_frames(input.frames, verified.frames)?;
        if verified.sample_rate != input.sample_rate
            || verified.channels != input.channels
            || verified.bits_per_sample != target_bits
        {
            return Err(
                "FLAC validation did not preserve the required audio properties".to_owned(),
            );
        }
        if self.cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        crate::platform::file_commit::commit_new_file(&temp, &output)
            .map_err(|error| format!("failed to commit FLAC output: {error}"))?;
        let output_bytes = fs::metadata(&output)
            .map_err(|error| format!("failed to read FLAC output size: {error}"))?
            .len();
        self.update_progress(index, 1.0);
        Ok(output_bytes)
    }

    fn update_item(
        &self,
        index: usize,
        status: &str,
        message: Option<String>,
        source_deleted: bool,
        output_bytes: Option<u64>,
    ) {
        let mut state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(item) = state.items.get_mut(index) {
            item.status = status.to_owned();
            item.message = message;
            item.source_deleted = source_deleted;
            if let Some(output_bytes) = output_bytes {
                item.output_bytes = output_bytes;
                item.progress = 1.0;
            }
        }
        state.completed = state
            .items
            .iter()
            .filter(|item| matches!(item.status.as_str(), "completed" | "failed" | "cancelled"))
            .count();
    }

    fn update_progress(&self, index: usize, progress: f32) {
        let mut state = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(item) = state.items.get_mut(index) {
            item.progress = item.progress.max(progress.clamp(0.0, 1.0));
        }
    }
}

fn read_diagnostics(mut stream: impl Read) -> std::io::Result<String> {
    const LIMIT: usize = 64 * 1024;
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count.min(LIMIT - bytes.len())]);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn compression_worker_count(item_count: usize) -> usize {
    let available = thread::available_parallelism().map_or(1, usize::from);
    available
        .saturating_sub(1)
        .clamp(1, 4)
        .min(item_count.max(1))
}

#[derive(Debug)]
struct AudioProperties {
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    duration_seconds: f32,
    frames: u64,
}

fn inspect_wav(path: &Path) -> Result<AudioProperties, String> {
    let reader =
        hound::WavReader::open(path).map_err(|error| format!("invalid WAV header: {error}"))?;
    let spec = reader.spec();
    validate_wav_spec(spec)?;
    Ok(AudioProperties {
        sample_rate: spec.sample_rate,
        channels: spec.channels as u8,
        bits_per_sample: spec.bits_per_sample as u8,
        frames: u64::from(reader.duration()),
        duration_seconds: reader.duration() as f32 / spec.sample_rate as f32,
    })
}

fn verify_frames(input: u64, output: u64) -> Result<(), String> {
    if input == 0 || input != output {
        return Err(format!(
            "FLAC frame count mismatch: expected {input}, got {output}"
        ));
    }
    Ok(())
}

fn inspect_flac(path: &Path) -> Result<AudioProperties, String> {
    let tagged =
        lofty::read_from_path(path).map_err(|error| format!("invalid FLAC output: {error}"))?;
    if tagged.file_type() != FileType::Flac {
        return Err("output is not a FLAC file".to_owned());
    }
    // STREAMINFO stores the exact per-channel sample count in its low 36 bits.
    let mut header = [0u8; 26];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|e| e.to_string())?;
    if &header[..4] != b"fLaC" || header[4] & 0x7f != 0 || header[5..8] != [0, 0, 34] {
        return Err("Missing FLAC STREAMINFO".into());
    }
    let frames = u64::from_be_bytes(header[18..26].try_into().unwrap()) & ((1 << 36) - 1);
    let properties = tagged.properties();
    Ok(AudioProperties {
        sample_rate: properties
            .sample_rate()
            .ok_or("FLAC sample rate is unavailable")?,
        channels: properties
            .channels()
            .ok_or("FLAC channel count is unavailable")?,
        bits_per_sample: properties
            .bit_depth()
            .ok_or("FLAC bit depth is unavailable")?,
        frames,
        duration_seconds: properties.duration().as_secs_f32(),
    })
}

#[derive(Debug)]
struct ScanInterrupted;

struct ScanResult {
    scanned_entries: usize,
    candidate_files: usize,
    validated_files: usize,
    ready_files: usize,
    roots: Vec<CompressionScanNode>,
    warnings: Vec<CompressionScanWarning>,
}

#[derive(Clone)]
struct ScanCandidate {
    path: PathBuf,
    root: PathBuf,
}

#[derive(Clone)]
struct ValidatedCandidate {
    candidate: ScanCandidate,
    ready: bool,
    issue_code: Option<String>,
}

fn validated_batch_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, CompressionFailure> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for path in paths {
        let invalid =
            |message: String| CompressionFailure::new("compression_input_unavailable", message);
        if !has_wav_extension(&path) {
            return Err(invalid("Only WAV inputs are supported".into()));
        }
        for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            let metadata =
                fs::symlink_metadata(component).map_err(|error| invalid(error.to_string()))?;
            if is_link_like(&metadata) || (component == path && !metadata.is_file()) {
                return Err(invalid(format!(
                    "Not a regular unlinked WAV: {}",
                    path.display()
                )));
            }
        }
        let normalized = fs::canonicalize(path).map_err(|error| invalid(error.to_string()))?;
        if seen.insert(path_sort_key(&normalized)) {
            unique.push(normalized);
        }
    }
    Ok(unique)
}

fn scan_progress<'a>(
    progress: &'a Mutex<CompressionScanSnapshot>,
    cancel: &AtomicBool,
) -> Result<MutexGuard<'a, CompressionScanSnapshot>, ScanInterrupted> {
    let snapshot = progress
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !std::ptr::eq(snapshot.cancel.as_ref(), cancel) || cancel.load(Ordering::Acquire) {
        return Err(ScanInterrupted);
    }
    Ok(snapshot)
}

fn scan_workspace(
    workspace: &ScanWorkspace,
    cancel: &AtomicBool,
    progress: &Arc<Mutex<CompressionScanSnapshot>>,
) -> Result<ScanResult, ScanInterrupted> {
    let mut warnings = Vec::new();
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut scanned_entries = 0usize;
    for root in &workspace.roots {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanInterrupted);
        }
        match has_link_component(root) {
            Ok(true) => {
                warnings.push(CompressionScanWarning {
                    path: root.to_string_lossy().into_owned(),
                    code: "linked_path_skipped".into(),
                    message: "linked or reparse-point paths are not followed".into(),
                });
                continue;
            }
            Err(error) => {
                warnings.push(scan_warning(root, "path_unavailable", error));
                continue;
            }
            Ok(false) => {}
        }
        discover_scan_candidates(
            root,
            root,
            &workspace.exclusions,
            cancel,
            &mut candidates,
            &mut seen,
            &mut warnings,
            &mut scanned_entries,
            progress,
        )?;
    }
    candidates.sort_by_key(|candidate| path_sort_key(&candidate.path));
    {
        let mut snapshot = scan_progress(progress, cancel)?;
        snapshot.scanned_entries = scanned_entries;
        snapshot.candidate_files = candidates.len();
    }

    let candidate_files = candidates.len();
    let results = validate_scan_candidates(&candidates, cancel, progress)?;
    let mut validated = Vec::new();
    for (candidate, result) in candidates.into_iter().zip(results) {
        match result {
            Ok(()) => {
                let output_exists = candidate.path.with_extension("flac").exists();
                validated.push(ValidatedCandidate {
                    candidate,
                    ready: !output_exists,
                    issue_code: output_exists.then(|| "output_exists".to_owned()),
                });
            }
            Err(message) => warnings.push(CompressionScanWarning {
                path: candidate.path.to_string_lossy().into_owned(),
                code: "invalid_wav".to_owned(),
                message,
            }),
        }
    }
    let ready_files = validated.iter().filter(|file| file.ready).count();
    let roots = build_scan_tree(&workspace.roots, validated);
    Ok(ScanResult {
        scanned_entries,
        candidate_files,
        validated_files: candidate_files,
        ready_files,
        roots,
        warnings,
    })
}

#[allow(clippy::too_many_arguments)]
fn discover_scan_candidates(
    root: &Path,
    path: &Path,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    candidates: &mut Vec<ScanCandidate>,
    seen: &mut HashSet<PathBuf>,
    warnings: &mut Vec<CompressionScanWarning>,
    scanned_entries: &mut usize,
    progress: &Arc<Mutex<CompressionScanSnapshot>>,
) -> Result<(), ScanInterrupted> {
    let mut stack = vec![path.to_path_buf()];
    while let Some(entry_path) = stack.pop() {
        let path = entry_path.as_path();
        if cancel.load(Ordering::Acquire) {
            return Err(ScanInterrupted);
        }
        if exclusions
            .iter()
            .any(|excluded| path == excluded || path.starts_with(excluded))
        {
            continue;
        }
        *scanned_entries += 1;
        if (*scanned_entries).is_multiple_of(32) {
            let mut snapshot = scan_progress(progress, cancel)?;
            snapshot.scanned_entries = *scanned_entries;
            snapshot.candidate_files = candidates.len();
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                warnings.push(scan_warning(path, "path_unavailable", error));
                continue;
            }
        };
        if is_link_like(&metadata) {
            warnings.push(CompressionScanWarning {
                path: path.to_string_lossy().into_owned(),
                code: "linked_path_skipped".to_owned(),
                message: "linked or reparse-point paths are not followed".to_owned(),
            });
            continue;
        }
        if metadata.is_file() {
            if has_wav_extension(path) {
                let normalized = path.to_path_buf();
                if seen.insert(normalized.clone()) {
                    candidates.push(ScanCandidate {
                        path: normalized,
                        root: root.to_path_buf(),
                    });
                }
            } else if path == root {
                warnings.push(CompressionScanWarning {
                    path: path.to_string_lossy().into_owned(),
                    code: "unsupported_input".to_owned(),
                    message: "only PCM WAV input is supported".to_owned(),
                });
            }
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        let entries = match crate::platform::file_access::read_directory(path) {
            Ok(entries) => entries,
            Err(error) => {
                warnings.push(scan_warning(path, "directory_unreadable", error));
                continue;
            }
        };
        let mut collected = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => collected.push(entry),
                Err(error) => {
                    warnings.push(scan_warning(path, "directory_entry_unreadable", error))
                }
            }
        }
        let mut entries = collected;
        entries.sort_by_key(|entry| path_sort_key(entry));
        stack.extend(entries.into_iter().rev());
    }
    Ok(())
}

fn validate_scan_candidates(
    candidates: &[ScanCandidate],
    cancel: &AtomicBool,
    progress: &Arc<Mutex<CompressionScanSnapshot>>,
) -> Result<Vec<Result<(), String>>, ScanInterrupted> {
    let mut results = Vec::with_capacity(candidates.len());
    for (index, candidate) in candidates.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanInterrupted);
        }
        results.push(validate_wav_header(&candidate.path));
        scan_progress(progress, cancel)?.validated_files = index + 1;
    }
    Ok(results)
}

fn validate_wav_header(path: &Path) -> Result<(), String> {
    let reader =
        hound::WavReader::open(path).map_err(|error| format!("invalid WAV header: {error}"))?;
    validate_wav_spec(reader.spec())
}

fn validate_wav_spec(spec: hound::WavSpec) -> Result<(), String> {
    if spec.channels == 0 || spec.sample_rate == 0 {
        return Err("WAV channel count or sample rate is invalid".to_owned());
    }
    let supported_bits = match spec.sample_format {
        hound::SampleFormat::Int => matches!(spec.bits_per_sample, 8 | 16 | 24 | 32),
        hound::SampleFormat::Float => spec.bits_per_sample == 32,
    };
    if !supported_bits {
        return Err(format!(
            "unsupported WAV sample format: {:?} {}-bit",
            spec.sample_format, spec.bits_per_sample
        ));
    }
    Ok(())
}

fn build_scan_tree(
    roots: &[PathBuf],
    validated: Vec<ValidatedCandidate>,
) -> Vec<CompressionScanNode> {
    let mut grouped = BTreeMap::<String, Vec<ValidatedCandidate>>::new();
    for candidate in validated {
        grouped
            .entry(path_sort_key(&candidate.candidate.root))
            .or_default()
            .push(candidate);
    }
    roots
        .iter()
        .filter_map(|root| {
            let root_name = display_file_name(root);
            if root.is_file() {
                let candidate = grouped
                    .remove(&path_sort_key(root))
                    .and_then(|mut files| files.pop());
                return candidate.map(|candidate| {
                    file_scan_node(root, root_name, candidate.ready, candidate.issue_code)
                });
            }
            let mut builder = ScanTreeBuilder::directory(root.to_path_buf(), root_name);
            for candidate in grouped.remove(&path_sort_key(root)).unwrap_or_default() {
                if let Ok(relative) = candidate.candidate.path.strip_prefix(root) {
                    builder.insert_file(
                        relative,
                        &candidate.candidate.path,
                        candidate.ready,
                        candidate.issue_code,
                    );
                }
            }
            Some(builder.finish("root"))
        })
        .collect()
}

struct ScanTreeBuilder {
    path: PathBuf,
    name: String,
    children: BTreeMap<String, ScanTreeBuilder>,
    file: Option<(bool, Option<String>)>,
}

impl ScanTreeBuilder {
    fn directory(path: PathBuf, name: String) -> Self {
        Self {
            path,
            name,
            children: BTreeMap::new(),
            file: None,
        }
    }

    fn insert_file(
        &mut self,
        relative: &Path,
        full_path: &Path,
        ready: bool,
        issue_code: Option<String>,
    ) {
        let parts = relative.components().collect::<Vec<_>>();
        self.insert_parts(&parts, full_path, ready, issue_code);
    }

    fn insert_parts(
        &mut self,
        parts: &[std::path::Component<'_>],
        full_path: &Path,
        ready: bool,
        issue_code: Option<String>,
    ) {
        let Some((head, tail)) = parts.split_first() else {
            return;
        };
        let name = head.as_os_str().to_string_lossy().into_owned();
        let key = name_sort_key(&name);
        if tail.is_empty() {
            self.children.insert(
                key,
                Self {
                    path: full_path.to_path_buf(),
                    name,
                    children: BTreeMap::new(),
                    file: Some((ready, issue_code)),
                },
            );
            return;
        }
        let directory_path = self.path.join(head.as_os_str());
        self.children
            .entry(key)
            .or_insert_with(|| Self::directory(directory_path, name))
            .insert_parts(tail, full_path, ready, issue_code);
    }

    fn finish(self, directory_kind: &str) -> CompressionScanNode {
        let is_file = self.file.is_some();
        let (ready, issue_code) = self.file.unwrap_or((false, None));
        let source_bytes = if is_file {
            fs::metadata(&self.path).map_or(0, |value| value.len())
        } else {
            0
        };
        CompressionScanNode {
            path: self.path.to_string_lossy().into_owned(),
            name: self.name,
            kind: if is_file { "file" } else { directory_kind }.to_owned(),
            ready,
            issue_code,
            source_bytes,
            children: self
                .children
                .into_values()
                .map(|child| child.finish("directory"))
                .collect(),
        }
    }
}

fn file_scan_node(
    path: &Path,
    name: String,
    ready: bool,
    issue_code: Option<String>,
) -> CompressionScanNode {
    CompressionScanNode {
        path: path.to_string_lossy().into_owned(),
        name,
        kind: "file".to_owned(),
        ready,
        issue_code,
        source_bytes: fs::metadata(path).map_or(0, |value| value.len()),
        children: Vec::new(),
    }
}

fn has_link_component(path: &Path) -> std::io::Result<bool> {
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        if matches!(part, std::path::Component::Normal(_))
            && is_link_like(&fs::symlink_metadata(&prefix)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn normalize_scan_path(path: PathBuf) -> PathBuf {
    if matches!(has_link_component(&path), Ok(false)) {
        fs::canonicalize(&path).unwrap_or(path)
    } else {
        path
    }
}

fn normalize_scan_roots(roots: &mut Vec<PathBuf>) {
    // An existing path that is a strict ancestor of another input is a directory.
    roots.sort_by_cached_key(|path| path_sort_key(path));
    roots.dedup_by(|a, b| paths_equal(a, b));
    let keys = roots
        .iter()
        .map(|p| path_sort_key(p))
        .collect::<HashSet<_>>();
    roots.retain(|candidate| {
        !candidate
            .ancestors()
            .skip(1)
            .any(|ancestor| keys.contains(&path_sort_key(ancestor)))
    });
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    path_sort_key(left) == path_sort_key(right)
}

fn path_sort_key(path: &Path) -> String {
    let value = path.to_string_lossy().into_owned();
    #[cfg(target_os = "windows")]
    {
        value.to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        value
    }
}

fn name_sort_key(name: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        name.to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        name.to_owned()
    }
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn has_wav_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"))
}

fn scan_warning(path: &Path, code: &str, error: impl std::fmt::Display) -> CompressionScanWarning {
    CompressionScanWarning {
        path: path.to_string_lossy().into_owned(),
        code: code.to_owned(),
        message: error.to_string(),
    }
}

fn resolve_ffmpeg_binary() -> PathBuf {
    if let Ok(ffmpeg) = std::env::var("RESONA_FFMPEG_PATH") {
        return ffmpeg.into();
    }
    crate::platform::compression_tools::default_ffmpeg_binary()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires private RESONA_TEST_NFS_TREE manifest and RESONA_TEST_BINARY in a KDE session"]
    fn nfs_compression_scan_preserves_tree_and_shared_import_exclusion() {
        let fixture: serde_json::Value =
            serde_json::from_str(&std::env::var("RESONA_TEST_NFS_TREE").unwrap()).unwrap();
        let location = fixture["location"].as_str().unwrap();
        let expected = fixture["relativeWav"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let root = crate::platform::file_access::resolve_location(location).unwrap();
        let service = Arc::new(CompressionService::default());
        let start = std::time::Instant::now();
        service
            .add_scan_inputs(vec![PathBuf::from(location)])
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let snapshot = loop {
            let snapshot = service.scan_snapshot();
            if !matches!(snapshot.status.as_str(), "scanning" | "cancelling") {
                break snapshot;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        };
        assert!(
            snapshot.warnings.is_empty(),
            "network traversal must not hide unreadable subdirectories"
        );
        assert_eq!(snapshot.status, "ready");
        assert_eq!(
            snapshot.input_roots,
            vec![root.to_string_lossy().to_string()]
        );
        let mut actual = snapshot
            .roots
            .iter()
            .flat_map(file_nodes)
            .map(|node| {
                Path::new(&node.path)
                    .strip_prefix(&root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        actual.sort();
        assert!(
            actual == expected,
            "compression must discover every WAV path"
        );
        assert_eq!(snapshot.candidate_files, expected.len());
        assert!(!service.file_import_snapshot().busy);
        assert!(service.file_import_guard().is_ok());
        eprintln!("NFS compression scan: {} entries, {} WAV candidates, {} validated; {:.2} ms; shared lock released", snapshot.scanned_entries, snapshot.candidate_files, snapshot.validated_files, start.elapsed().as_secs_f64() * 1000.0);
    }

    #[test]
    fn presets_map_to_lossless_compression_levels() {
        assert_eq!(CompressionPreset::Fast.level(), "0");
        assert_eq!(CompressionPreset::Balanced.level(), "5");
        assert_eq!(CompressionPreset::Smallest.level(), "12");
    }
    #[test]
    fn requires_explicit_confirmation_before_source_deletion() {
        let service = Arc::new(CompressionService::default());
        let result = service.start(
            vec![PathBuf::from("example.wav")],
            CompressionPreset::Balanced,
            true,
            false,
        );
        assert!(
            matches!(result, Err(CompressionFailure { code, .. }) if code == "source_deletion_confirmation_required")
        );
    }

    #[test]
    fn terminal_batches_reject_restart_without_overwriting_results() {
        let service = Arc::new(CompressionService::with_ffmpeg(
            std::env::current_exe().unwrap(),
        ));
        for status in ["completed", "completed_with_errors", "cancelled"] {
            prime_batch_snapshot(&service, 91, Path::new("finished.wav"));
            service.snapshot.lock().unwrap().status = status.to_owned();
            let before = serde_json::to_value(service.snapshot()).unwrap();
            let error = service
                .start(
                    vec![PathBuf::from("finished.wav")],
                    CompressionPreset::Fast,
                    false,
                    false,
                )
                .unwrap_err();
            assert_eq!(error.code, "compression_batch_finished");
            assert_eq!(serde_json::to_value(service.snapshot()).unwrap(), before);
            assert_eq!(
                service.add_scan_inputs(vec![]).unwrap_err().code,
                "empty_compression_scan"
            );
            assert_eq!(
                service.remove_scan_inputs(vec![]).unwrap_err().code,
                "empty_compression_scan"
            );
            assert_eq!(serde_json::to_value(service.snapshot()).unwrap(), before);
        }
    }

    #[test]
    fn input_changes_reset_finished_batches_and_rescan_output_conflicts() {
        let service = Arc::new(CompressionService::default());
        let directory = test_directory("terminal-input-reset");
        fs::create_dir_all(&directory).unwrap();
        let first = directory.join("first.wav");
        let second = directory.join("second.wav");
        for source in [&first, &second] {
            fs::copy(fixture_directory().join("wav_44100_16_stereo.wav"), source).unwrap();
        }
        service.add_scan_inputs(vec![directory.clone()]).unwrap();
        assert_eq!(wait_for_scan(&service).ready_files, 2);
        prime_batch_snapshot(&service, 92, &first);
        service.snapshot.lock().unwrap().status = "completed".to_owned();
        fs::write(first.with_extension("flac"), b"existing output").unwrap();
        service.add_scan_inputs(vec![directory.clone()]).unwrap();
        assert_eq!(service.snapshot().status, "idle");
        assert_eq!(wait_for_scan(&service).ready_files, 1);
        prime_batch_snapshot(&service, 93, &second);
        service.snapshot.lock().unwrap().status = "cancelled".to_owned();
        service.remove_scan_inputs(vec![first.clone()]).unwrap();
        assert_eq!(service.snapshot().task_id, 0);
        assert_eq!(wait_for_scan(&service).ready_files, 1);
        prime_batch_snapshot(&service, 94, &second);
        service.snapshot.lock().unwrap().status = "completed_with_errors".to_owned();
        assert_eq!(service.clear_scan_inputs().unwrap().status, "idle");
        assert!(service.snapshot().items.is_empty());
        assert!(service.scan_snapshot().roots.is_empty());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn running_tasks_and_scans_serialize_input_changes_and_start() {
        let service = Arc::new(CompressionService::with_ffmpeg(
            std::env::current_exe().unwrap(),
        ));
        for status in ["running", "cancelling"] {
            prime_batch_snapshot(&service, 95, Path::new("active.wav"));
            service.snapshot.lock().unwrap().status = status.to_owned();
            assert_eq!(
                service
                    .add_scan_inputs(vec![PathBuf::from("other.wav")])
                    .unwrap_err()
                    .code,
                "compression_busy"
            );
            assert_eq!(
                service
                    .remove_scan_inputs(vec![PathBuf::from("active.wav")])
                    .unwrap_err()
                    .code,
                "compression_busy"
            );
            assert_eq!(
                service.clear_scan_inputs().unwrap_err().code,
                "compression_busy"
            );
            assert_eq!(service.snapshot().task_id, 95);
        }
        *service.snapshot.lock().unwrap() = CompressionSnapshot::idle();
        service.scan_snapshot.lock().unwrap().status = "scanning".to_owned();
        assert_eq!(
            service
                .start(
                    vec![PathBuf::from("active.wav")],
                    CompressionPreset::Fast,
                    false,
                    false
                )
                .unwrap_err()
                .code,
            "compression_scan_busy"
        );
        assert_eq!(service.snapshot().status, "idle");
    }

    #[test]
    fn active_work_is_reported_for_exit_coordination() {
        let service = CompressionService::default();
        assert!(!service.has_active_work());
        service
            .snapshot
            .lock()
            .expect("compression snapshot")
            .status = "running".to_owned();
        assert!(service.has_active_work());
        service
            .snapshot
            .lock()
            .expect("compression snapshot")
            .status = "completed".to_owned();
        service.scan_snapshot.lock().expect("scan snapshot").status = "scanning".to_owned();
        assert!(service.has_active_work());
    }

    #[test]
    fn system_install_excludes_file_tasks_and_rejects_active_work() {
        let service = Arc::new(CompressionService::default());
        let guard = service.system_install_guard().unwrap();
        assert!(service.system_install_guard().is_err());
        assert_eq!(
            service.clear_scan_inputs().unwrap_err().code,
            "compression_busy"
        );
        assert_eq!(
            service
                .add_scan_inputs(vec![PathBuf::from("test.wav")])
                .unwrap_err()
                .code,
            "compression_busy"
        );
        assert_eq!(
            service
                .start(
                    vec![PathBuf::from("test.wav")],
                    CompressionPreset::Fast,
                    false,
                    false
                )
                .unwrap_err()
                .code,
            "compression_busy"
        );
        drop(guard);
        service.snapshot.lock().unwrap().status = "running".into();
        assert!(service.system_install_guard().is_err());
        service.snapshot.lock().unwrap().status = "idle".into();
        assert!(service.system_install_guard().is_ok());
    }

    #[test]
    fn diagnostics_are_fully_drained_with_a_bounded_message() {
        let data = vec![b'x'; 1024 * 1024];
        let mut input = std::io::Cursor::new(&data);
        let message = read_diagnostics(&mut input).unwrap();
        assert_eq!(message.len(), 64 * 1024);
        assert_eq!(input.position(), data.len() as u64);
        assert!(read_diagnostics(&b""[..]).unwrap().is_empty());
    }

    #[test]
    fn diagnostic_writer_child() {
        if std::env::var_os("RESONA_TEST_DIAGNOSTIC_CHILD").is_none() {
            return;
        }
        use std::io::Write;
        std::io::stderr()
            .write_all(&vec![b'x'; 1024 * 1024])
            .unwrap();
        std::process::exit(1);
    }

    #[test]
    fn a_child_can_exit_after_writing_more_than_the_stderr_pipe_capacity() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "compression::tests::diagnostic_writer_child",
                "--nocapture",
            ])
            .env("RESONA_TEST_DIAGNOSTIC_CHILD", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let reader = thread::spawn(move || read_diagnostics(stderr));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                panic!("diagnostic pipe prevented child exit");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert!(!status.success());
        assert_eq!(reader.join().unwrap().unwrap().len(), 64 * 1024);
    }

    #[test]
    fn failed_start_cleans_only_its_reserved_temporary_file() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.wav");
        fs::copy(fixture_directory().join("wav_44100_16_stereo.wav"), &source).unwrap();
        let residual = directory.path().join(".source.resona-1-0.tmp.flac");
        fs::write(&residual, b"not owned by this conversion").unwrap();
        let service = CompressionService::with_ffmpeg(directory.path().join("missing-ffmpeg"));
        assert!(service
            .convert_one(1, 0, &source, CompressionPreset::Fast, None)
            .is_err());
        assert_eq!(
            fs::read(&residual).unwrap(),
            b"not owned by this conversion"
        );
        assert!(source.is_file());
        assert!(!source.with_extension("flac").exists());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancellation_reaps_an_active_ffmpeg_and_cleans_only_owned_temporaries() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.wav");
        fs::copy(fixture_directory().join("wav_44100_16_stereo.wav"), &source).unwrap();
        let residual = directory.path().join(".source.resona-1-0.tmp.flac");
        fs::write(&residual, b"unowned").unwrap();
        let executable = directory.path().join("ffmpeg");
        fs::write(
            &executable,
            b"#!/bin/sh\nprintf '%s' \"$$\" > \"$0.pid\"\nexec sleep 30\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let service = Arc::new(CompressionService::with_ffmpeg(executable.clone()));
        let worker_service = Arc::clone(&service);
        let worker_source = source.clone();
        let worker = thread::spawn(move || {
            worker_service.convert_one(1, 0, &worker_source, CompressionPreset::Fast, None)
        });
        let marker = executable.with_extension("pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !marker.is_file() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        service.cancel.store(true, Ordering::Release);
        assert_eq!(worker.join().unwrap().unwrap_err(), "cancelled");
        let pid = fs::read_to_string(marker).unwrap();
        assert!(!PathBuf::from(format!("/proc/{pid}")).exists());
        assert!(source.is_file());
        assert!(!source.with_extension("flac").exists());
        assert_eq!(fs::read(residual).unwrap(), b"unowned");
        assert!(!fs::read_dir(directory.path()).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".resona-")));
    }

    #[test]
    fn imports_reject_concurrent_file_tasks_and_release_after_failure() {
        let service = Arc::new(CompressionService::default());
        let failed_import = || -> Result<(), ()> {
            let _guard = service.file_import_guard().unwrap();
            assert!(service.file_import_snapshot().busy);
            assert!(service.file_import_snapshot().scanning);
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        assert_eq!(
                            service.file_import_guard().err().unwrap().code,
                            "file_import_busy"
                        );
                        assert!(service.system_install_guard().is_err());
                        assert_eq!(
                            service
                                .add_scan_inputs(vec!["test.wav".into()])
                                .unwrap_err()
                                .code,
                            "compression_busy"
                        );
                        assert_eq!(
                            service
                                .start(
                                    vec!["test.wav".into()],
                                    CompressionPreset::Fast,
                                    false,
                                    false
                                )
                                .unwrap_err()
                                .code,
                            "compression_busy"
                        );
                    })
                    .join()
                    .unwrap();
            });
            Err(())
        };
        assert!(failed_import().is_err());
        assert!(!service.file_import_snapshot().busy);
        assert!(!service.file_import_snapshot().scanning);
        assert!(service.file_import_guard().is_ok());
        for status in ["scanning", "cancelling"] {
            service.scan_snapshot.lock().unwrap().status = status.into();
            assert_eq!(
                service.file_import_guard().err().unwrap().code,
                "file_import_busy"
            );
            assert!(service.file_import_snapshot().scanning);
        }
        service.scan_snapshot.lock().unwrap().status = "idle".into();
        assert!(service.file_import_guard().is_ok());
        assert_eq!(
            service
                .add_scan_inputs(vec!["https://example.com/a.wav".into()])
                .unwrap_err()
                .code,
            "unsupported_location"
        );
        assert!(!service.file_import_snapshot().busy);
    }

    #[test]
    fn discarding_window_inputs_cancels_scan_and_resets_workspace() {
        let service = CompressionService::default();
        service
            .scan_workspace
            .lock()
            .expect("scan workspace")
            .roots
            .push(PathBuf::from("example"));
        *service.scan_snapshot.lock().expect("scan snapshot") = CompressionScanSnapshot {
            scan_id: 7,
            status: "scanning".to_owned(),
            input_roots: vec!["example".to_owned()],
            ..CompressionScanSnapshot::idle()
        };

        let previous = service.scan_snapshot();
        let snapshot = service.discard_scan_inputs();

        assert_eq!(snapshot.scan_id, 0);
        assert_eq!(snapshot.status, "idle");
        assert!(snapshot.input_roots.is_empty());
        assert!(snapshot.roots.is_empty());
        assert!(previous.cancel.load(Ordering::Acquire));
        assert!(scan_progress(&service.scan_snapshot, &previous.cancel).is_err());
        assert!(service
            .scan_workspace
            .lock()
            .expect("scan workspace")
            .roots
            .is_empty());
    }

    #[test]
    fn closing_an_inactive_window_resets_scan_task_and_errors() {
        let service = CompressionService::default();
        prime_batch_snapshot(&service, 9, Path::new("finished.wav"));
        {
            let mut task = service.snapshot.lock().expect("compression snapshot");
            task.status = "completed_with_errors".to_owned();
            task.items[0].status = "failed".to_owned();
            task.items[0].message = Some("conversion failed".to_owned());
        }
        service
            .scan_workspace
            .lock()
            .expect("scan workspace")
            .roots
            .push(PathBuf::from("album"));
        *service.scan_snapshot.lock().expect("scan snapshot") = CompressionScanSnapshot {
            scan_id: 4,
            status: "failed".to_owned(),
            input_roots: vec!["album".to_owned()],
            warnings: vec![CompressionScanWarning {
                path: "album\\broken.wav".to_owned(),
                code: "invalid_wav".to_owned(),
                message: "invalid input".to_owned(),
            }],
            ..CompressionScanSnapshot::idle()
        };

        service.window_closed();

        let task = service.snapshot();
        assert_eq!(task.task_id, 0);
        assert_eq!(task.status, "idle");
        assert!(task.items.is_empty());
        let scan = service.scan_snapshot();
        assert_eq!(scan.status, "idle");
        assert!(scan.input_roots.is_empty());
        assert!(scan.warnings.is_empty());
        assert!(service
            .scan_workspace
            .lock()
            .expect("scan workspace")
            .roots
            .is_empty());
    }

    #[test]
    fn closing_an_active_window_preserves_work_until_the_batch_finishes() {
        let service = CompressionService::default();
        prime_batch_snapshot(&service, 10, Path::new("active.wav"));
        *service.scan_snapshot.lock().expect("scan snapshot") = CompressionScanSnapshot {
            scan_id: 5,
            status: "ready".to_owned(),
            input_roots: vec!["active.wav".to_owned()],
            ..CompressionScanSnapshot::idle()
        };

        service.window_closed();

        assert_eq!(service.snapshot().status, "running");
        assert_eq!(service.scan_snapshot().scan_id, 5);
        assert!(service.discard_task_when_finished.load(Ordering::Acquire));

        service.finalize_batch();

        assert_eq!(service.snapshot().status, "idle");
        assert_eq!(service.scan_snapshot().status, "idle");
    }

    #[test]
    fn reopening_before_completion_keeps_the_finished_batch_visible() {
        let service = CompressionService::default();
        prime_batch_snapshot(&service, 11, Path::new("active.wav"));

        service.window_closed();
        service.window_opened();
        service.finalize_batch();

        let task = service.snapshot();
        assert_eq!(task.task_id, 11);
        assert_eq!(task.status, "completed");
        assert_eq!(task.items.len(), 1);
        assert!(!service.discard_task_when_finished.load(Ordering::Acquire));
    }

    #[test]
    #[ignore = "requires pinned FFmpeg test tools prepared by npm run prepare:test-tools"]
    fn pinned_ffmpeg_test_tools_preserve_matrix_and_quantize_32_bit_to_24() {
        let service = CompressionService::default();
        assert!(service.ffmpeg.is_file(), "bundled ffmpeg is required");
        let directory = test_directory("matrix");
        fs::create_dir_all(&directory).expect("create compression test directory");
        let fixtures = [
            ("wav_44100_16_stereo.wav", 44_100, 16),
            ("wav_48000_24_stereo.wav", 48_000, 24),
            ("wav_96000_32_stereo.wav", 96_000, 24),
            ("wav_192000_f32_stereo.wav", 192_000, 24),
        ];
        for (index, (name, expected_rate, expected_bits)) in fixtures.iter().enumerate() {
            let source = directory.join(name);
            fs::copy(fixture_directory().join(name), &source).expect("copy WAV fixture");
            let preset = match index % 3 {
                0 => CompressionPreset::Fast,
                1 => CompressionPreset::Balanced,
                _ => CompressionPreset::Smallest,
            };
            service
                .convert_one(100 + index as u64, index, &source, preset, None)
                .expect("convert fixture");
            let output = source.with_extension("flac");
            let probe = inspect_flac(&output).expect("inspect converted FLAC");
            assert_eq!(probe.sample_rate, *expected_rate);
            assert_eq!(probe.channels, 2);
            assert_eq!(probe.bits_per_sample, *expected_bits);
        }
        fs::remove_dir_all(directory).expect("remove compression test directory");
    }

    #[test]
    fn changed_source_is_retained_after_conversion() {
        for replace in [true, false] {
            let service = CompressionService::default();
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source.wav");
            fs::write(&source, b"original").unwrap();
            prime_batch_snapshot(&service, 7, &source);
            service.run_batch_with(
                7,
                vec![source.clone()],
                CompressionPreset::Fast,
                Some(vec![SourceVersion::capture(&source).unwrap()]),
                |_, _, input, _, _| {
                    fs::write(input.with_extension("flac"), b"output").unwrap();
                    if replace {
                        fs::rename(input, input.with_extension("bak")).unwrap();
                    }
                    fs::write(input, b"replacement").unwrap();
                    Ok(6)
                },
            );
            assert_eq!(fs::read(&source).unwrap(), b"replacement");
            let snapshot = service.snapshot();
            assert_eq!(snapshot.status, "completed_with_errors");
            assert!(!snapshot.items[0].source_deleted);
        }
    }

    #[test]
    fn exact_frames_required_before_commit() {
        let output = inspect_flac(&fixture_directory().join("flac_44100_16_stereo.flac")).unwrap();
        assert!(verify_frames(output.frames, output.frames).is_ok());
        assert!(verify_frames(output.frames + 1, output.frames).is_err());
        assert!(verify_frames(0, 0).is_err());
    }

    #[test]
    fn root_selection_scales_with_depth() {
        for n in [100, 1000, 5000] {
            let mut paths = (0..n)
                .map(|i| PathBuf::from(format!("audio/{i}.wav")))
                .collect::<Vec<_>>();
            normalize_scan_roots(&mut paths);
            assert_eq!(paths.len(), n);
            paths.push("audio".into());
            normalize_scan_roots(&mut paths);
            assert_eq!(paths, vec![PathBuf::from("audio")]);
        }
    }

    #[test]
    fn successful_confirmed_batch_deletes_source_after_commit() {
        let service = CompressionService::default();
        let directory = test_directory("delete");
        fs::create_dir_all(&directory).expect("create compression test directory");
        let source = directory.join("source.wav");
        fs::write(&source, b"source audio").expect("create source fixture");
        prime_batch_snapshot(&service, 7, &source);
        service.run_batch_with(
            7,
            vec![source.clone()],
            CompressionPreset::Balanced,
            Some(vec![SourceVersion::capture(&source).unwrap()]),
            |_, _, input, _, _| {
                let output = input.with_extension("flac");
                fs::write(&output, b"committed FLAC").map_err(|error| error.to_string())?;
                Ok(fs::metadata(output)
                    .map_err(|error| error.to_string())?
                    .len())
            },
        );
        let snapshot = service.snapshot();
        assert_eq!(snapshot.status, "completed");
        assert!(!source.exists());
        assert!(source.with_extension("flac").is_file());
        assert!(snapshot.items[0].source_deleted);
        fs::remove_dir_all(directory).expect("remove compression test directory");
    }

    #[test]
    fn batch_tracks_partial_results_and_output_sizes() {
        let service = CompressionService::default();
        let sources = [PathBuf::from("first.wav"), PathBuf::from("second.wav")];
        prime_batch_snapshots(&service, 8, &sources);
        service.run_batch_with(
            8,
            sources.to_vec(),
            CompressionPreset::Fast,
            None,
            |_, index, _, _, _| {
                if index == 0 {
                    Ok(240)
                } else {
                    Err("conversion failed".to_owned())
                }
            },
        );
        let snapshot = service.snapshot();
        assert_eq!(snapshot.status, "completed_with_errors");
        assert_eq!(snapshot.completed, 2);
        assert_eq!(snapshot.items[0].output_bytes, 240);
        assert_eq!(snapshot.items[0].progress, 1.0);
        assert_eq!(snapshot.items[1].status, "failed");
        assert_eq!(snapshot.items[1].output_bytes, 0);
    }

    #[test]
    fn item_progress_never_moves_backwards() {
        let service = CompressionService::default();
        prime_batch_snapshot(&service, 9, Path::new("progress.wav"));
        service.update_progress(0, 0.75);
        service.update_progress(0, 0.25);
        assert_eq!(service.snapshot().items[0].progress, 0.75);
    }

    #[test]
    fn batch_uses_bounded_parallel_workers_when_available() {
        let workers = compression_worker_count(8);
        assert!((1..=4).contains(&workers));
        if workers == 1 {
            return;
        }
        let service = CompressionService::default();
        let sources = (0..8)
            .map(|index| PathBuf::from(format!("parallel-{index}.wav")))
            .collect::<Vec<_>>();
        prime_batch_snapshots(&service, 10, &sources);
        let active = AtomicUsize::new(0);
        let maximum = AtomicUsize::new(0);
        service.run_batch_with(
            10,
            sources,
            CompressionPreset::Fast,
            None,
            |_, _, _, _, _| {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(now, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(30));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(1)
            },
        );
        assert!(maximum.load(Ordering::SeqCst) > 1);
        assert!(maximum.load(Ordering::SeqCst) <= workers);
        assert_eq!(service.snapshot().completed, 8);
    }

    #[test]
    fn output_conflict_retains_source_and_existing_output() {
        let directory = test_directory("conflict");
        fs::create_dir_all(&directory).expect("create compression test directory");
        let source = directory.join("source.wav");
        let output = source.with_extension("flac");
        let fake_ffmpeg = directory.join("ffmpeg.exe");
        fs::copy(fixture_directory().join("wav_44100_16_stereo.wav"), &source)
            .expect("copy WAV fixture");
        fs::write(&output, b"existing output").expect("create existing output");
        fs::write(&fake_ffmpeg, b"not executed").expect("create fake ffmpeg");
        let service = Arc::new(CompressionService::with_ffmpeg(fake_ffmpeg));
        service
            .start(vec![source.clone()], CompressionPreset::Fast, true, true)
            .expect("start conversion");
        let snapshot = wait_for_completion(&service);
        assert_eq!(snapshot.status, "completed_with_errors");
        assert!(source.is_file());
        assert_eq!(fs::read(&output).expect("read output"), b"existing output");
        assert!(!snapshot.items[0].source_deleted);
        fs::remove_dir_all(directory).expect("remove compression test directory");
    }

    #[test]
    fn cancellation_before_work_retains_all_sources() {
        let service = CompressionService::default();
        let source = PathBuf::from("source.wav");
        *service
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = CompressionSnapshot {
            task_id: 7,
            status: "running".to_owned(),
            completed: 0,
            total: 1,
            items: vec![CompressionItem {
                source: source.to_string_lossy().into_owned(),
                output: source.with_extension("flac").to_string_lossy().into_owned(),
                status: "pending".to_owned(),
                message: None,
                source_deleted: false,
                progress: 0.0,
                source_bytes: 0,
                output_bytes: 0,
            }],
        };
        service.cancel.store(true, Ordering::Release);
        service.run_batch_with(
            7,
            vec![source],
            CompressionPreset::Balanced,
            None,
            |_, _, _, _, _| panic!("cancelled job started"),
        );
        let snapshot = service.snapshot();
        assert_eq!(snapshot.status, "cancelled");
        assert_eq!(snapshot.items[0].status, "cancelled");
        assert!(!snapshot.items[0].source_deleted);
    }

    #[test]
    fn recursive_scan_builds_a_deduplicated_tree_and_marks_conflicts() {
        let service = Arc::new(CompressionService::default());
        let directory = test_directory("scan-tree");
        let nested = directory.join("disc-one").join("live");
        fs::create_dir_all(&nested).expect("create nested scan directory");
        let first = directory.join("disc-one").join("Track 01.WAV");
        let second = nested.join("Track 02.wav");
        fs::copy(fixture_directory().join("wav_44100_16_stereo.wav"), &first)
            .expect("copy first scan fixture");
        fs::copy(fixture_directory().join("wav_48000_24_stereo.wav"), &second)
            .expect("copy second scan fixture");
        fs::write(second.with_extension("flac"), b"existing").expect("create conflict");
        fs::write(nested.join("notes.txt"), b"ignored").expect("create ignored file");

        service
            .add_scan_inputs(vec![directory.clone(), nested.clone()])
            .expect("start recursive scan");
        let snapshot = wait_for_scan(&service);
        assert_eq!(snapshot.status, "ready");
        assert_eq!(snapshot.input_roots.len(), 1, "nested roots must collapse");
        assert_eq!(snapshot.candidate_files, 2);
        assert_eq!(snapshot.validated_files, 2);
        assert_eq!(snapshot.ready_files, 1);
        assert_eq!(snapshot.roots.len(), 1);
        assert_eq!(file_nodes(&snapshot.roots[0]).len(), 2);
        assert!(file_nodes(&snapshot.roots[0])
            .iter()
            .any(|node| node.issue_code.as_deref() == Some("output_exists")));

        service
            .remove_scan_inputs(vec![first])
            .expect("remove one scanned file");
        let snapshot = wait_for_scan(&service);
        assert_eq!(snapshot.ready_files, 0);
        assert_eq!(file_nodes(&snapshot.roots[0]).len(), 1);
        fs::remove_dir_all(directory).expect("remove scan test directory");
    }

    #[test]
    fn recursive_scan_isolates_invalid_and_missing_inputs() {
        let service = Arc::new(CompressionService::default());
        let directory = test_directory("scan-errors");
        fs::create_dir_all(&directory).expect("create scan error directory");
        let invalid = directory.join("broken.wav");
        fs::write(&invalid, b"not a wave file").expect("create invalid WAV");
        let missing = test_directory("missing-root");
        service
            .add_scan_inputs(vec![directory.clone(), missing])
            .expect("start scan with errors");
        let snapshot = wait_for_scan(&service);
        assert_eq!(snapshot.status, "ready");
        assert_eq!(snapshot.candidate_files, 1);
        assert_eq!(snapshot.ready_files, 0);
        assert!(snapshot
            .warnings
            .iter()
            .any(|warning| warning.code == "invalid_wav"));
        assert!(snapshot
            .warnings
            .iter()
            .any(|warning| warning.code == "path_unavailable"));
        fs::remove_dir_all(directory).expect("remove scan error directory");
    }

    #[test]
    fn batch_validation_deduplicates_and_rejects_non_wavs() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("track.wav");
        fs::write(&path, []).unwrap();
        let paths =
            validated_batch_paths(vec![path.clone(), root.path().join("./track.wav")]).unwrap();
        assert_eq!(paths, vec![fs::canonicalize(path).unwrap()]);
        assert!(validated_batch_paths(vec![root.path().join("track.mp3")]).is_err());
    }

    #[test]
    fn cancelled_scan_preserves_a_recoverable_snapshot() {
        let service = CompressionService::default();
        let workspace = ScanWorkspace {
            roots: vec![fixture_directory()],
            exclusions: Vec::new(),
        };
        let cancel = service.scan_snapshot().cancel;
        cancel.store(true, Ordering::Release);
        let result = scan_workspace(&workspace, &cancel, &service.scan_snapshot);
        assert!(matches!(result, Err(ScanInterrupted)));
        assert_eq!(service.scan_snapshot().status, "idle");
    }

    #[test]
    fn scan_many_wavs_does_not_depend_on_ffprobe_processes() {
        let service = Arc::new(CompressionService::default());
        let directory = test_directory("scan-many");
        fs::create_dir_all(&directory).expect("create bulk scan directory");
        let fixture = fixture_directory().join("wav_44100_16_stereo.wav");
        for index in 0..45 {
            fs::copy(&fixture, directory.join(format!("track-{index:02}.wav")))
                .expect("copy bulk scan fixture");
        }

        service
            .add_scan_inputs(vec![directory.clone()])
            .expect("start bulk WAV scan");
        let snapshot = wait_for_scan(&service);
        assert_eq!(snapshot.status, "ready");
        assert_eq!(snapshot.candidate_files, 45);
        assert_eq!(snapshot.validated_files, 45);
        assert_eq!(snapshot.ready_files, 45);
        assert!(snapshot.warnings.is_empty());
        fs::remove_dir_all(directory).expect("remove bulk scan directory");
    }

    #[test]
    fn in_process_wav_header_validation_accepts_supported_sample_formats() {
        for fixture in [
            "wav_44100_16_stereo.wav",
            "wav_48000_24_stereo.wav",
            "wav_96000_32_stereo.wav",
            "wav_192000_f32_stereo.wav",
        ] {
            validate_wav_header(&fixture_directory().join(fixture))
                .unwrap_or_else(|error| panic!("{fixture} header rejected: {error}"));
        }
    }

    #[test]
    fn linked_directories_are_not_followed_when_the_platform_can_create_one() {
        let service = Arc::new(CompressionService::default());
        let directory = test_directory("scan-link");
        let target = directory.join("target");
        let linked = directory.join("linked");
        fs::create_dir_all(&target).expect("create symlink target");
        fs::copy(
            fixture_directory().join("wav_44100_16_stereo.wav"),
            target.join("linked.wav"),
        )
        .expect("copy linked fixture");
        if !create_directory_link(&target, &linked) {
            fs::remove_dir_all(directory).expect("remove unsupported link test directory");
            return;
        }
        assert!(validated_batch_paths(vec![linked.join("linked.wav")]).is_err());
        service
            .add_scan_inputs(vec![linked.join("linked.wav")])
            .expect("scan linked directory");
        let snapshot = wait_for_scan(&service);
        assert_eq!(snapshot.ready_files, 0);
        assert!(snapshot
            .warnings
            .iter()
            .any(|warning| warning.code == "linked_path_skipped"));
        fs::remove_dir_all(directory).expect("remove link test directory");
    }

    fn wait_for_completion(service: &CompressionService) -> CompressionSnapshot {
        for _ in 0..200 {
            let snapshot = service.snapshot();
            if snapshot.status != "running" && snapshot.status != "cancelling" {
                return snapshot;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("compression task did not finish");
    }

    fn prime_batch_snapshot(service: &CompressionService, task_id: u64, source: &Path) {
        prime_batch_snapshots(service, task_id, &[source.to_path_buf()]);
    }

    fn prime_batch_snapshots(service: &CompressionService, task_id: u64, sources: &[PathBuf]) {
        *service
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = CompressionSnapshot {
            task_id,
            status: "running".to_owned(),
            completed: 0,
            total: sources.len(),
            items: sources
                .iter()
                .map(|source| CompressionItem {
                    source: source.to_string_lossy().into_owned(),
                    output: source.with_extension("flac").to_string_lossy().into_owned(),
                    status: "pending".to_owned(),
                    message: None,
                    source_deleted: false,
                    progress: 0.0,
                    source_bytes: fs::metadata(source).map_or(0, |value| value.len()),
                    output_bytes: 0,
                })
                .collect(),
        };
    }

    fn wait_for_scan(service: &CompressionService) -> CompressionScanSnapshot {
        for _ in 0..400 {
            let snapshot = service.scan_snapshot();
            if snapshot.status != "scanning" && snapshot.status != "cancelling" {
                return snapshot;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("compression scan did not finish");
    }

    fn file_nodes(node: &CompressionScanNode) -> Vec<&CompressionScanNode> {
        let mut files = Vec::new();
        if node.kind == "file" {
            files.push(node);
        }
        for child in &node.children {
            files.extend(file_nodes(child));
        }
        files
    }

    #[cfg(target_os = "windows")]
    fn create_directory_link(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }

    #[cfg(unix)]
    fn create_directory_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    fn fixture_directory() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("audio")
    }

    fn test_directory(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        std::env::temp_dir().join(format!("resona-compression-{label}-{nonce}"))
    }
}
