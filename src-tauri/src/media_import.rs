// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::filesystem::{
    self, AudioFileContext, RejectedPath, RejectedPathReason, ResolvedAudioPaths,
};
use crate::media_source::MediaSource;
use crate::persistence::{
    PersistenceFailure, PersistenceService, PlaylistItemRecord, PlaylistSummary,
};
use crate::playback::{PlaybackEngine, PlaybackFailure, PlaybackSnapshot, RodioPlaybackEngine};
use crate::playlists::PlaylistMutationResult;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivePlaylistKind {
    Default,
    User,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePlaylistSnapshot {
    pub kind: ActivePlaylistKind,
    pub playlist_id: Option<i64>,
}

impl ActivePlaylistSnapshot {
    fn default_playlist() -> Self {
        Self {
            kind: ActivePlaylistKind::Default,
            playlist_id: None,
        }
    }

    fn user_playlist(playlist_id: i64) -> Self {
        Self {
            kind: ActivePlaylistKind::User,
            playlist_id: Some(playlist_id),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultPlaylistItem {
    pub id: u64,
    pub path: String,
    pub display_name: String,
    pub folder_root: Option<String>,
    pub cue: Option<crate::media_source::CueTrackSource>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultPlaylistSnapshot {
    pub revision: u64,
    pub source_directory: Option<String>,
    pub selected_index: Option<usize>,
    pub items: Vec<DefaultPlaylistItem>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenMediaResult {
    pub warning: Option<filesystem::DirectoryWarning>,
    pub playback: PlaybackSnapshot,
    pub default_playlist: DefaultPlaylistSnapshot,
    pub active_playlist: ActivePlaylistSnapshot,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistPlaybackResult {
    pub playback: PlaybackSnapshot,
    pub active_playlist: ActivePlaylistSnapshot,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultPlaylistMutationResult {
    pub default_playlist: DefaultPlaylistSnapshot,
    pub rejected: Vec<RejectedPath>,
}

#[derive(Clone, Default)]
struct DefaultPlaylistState {
    revision: u64,
    source_directory: Option<PathBuf>,
    selected_index: Option<usize>,
    sources: Vec<MediaSource>,
    folder_roots: Vec<Option<PathBuf>>,
    item_ids: Vec<u64>,
    next_item_id: u64,
    active_playlist: Option<ActivePlaylistSnapshot>,
}

pub struct MediaImportService {
    engine: Arc<RodioPlaybackEngine>,
    state: Mutex<DefaultPlaylistState>,
    user_changes: Mutex<()>,
    external_result: Mutex<Option<Result<OpenMediaResult, PlaybackFailure>>>,
}

impl MediaImportService {
    pub fn new(engine: Arc<RodioPlaybackEngine>) -> Self {
        Self {
            engine,
            state: Mutex::new(DefaultPlaylistState::default()),
            user_changes: Mutex::new(()),
            external_result: Mutex::new(None),
        }
    }

    pub fn store_external_result(
        &self,
        result: Result<OpenMediaResult, PlaybackFailure>,
    ) -> Result<(), PlaybackFailure> {
        *self.external_result.lock().map_err(|_| state_poisoned())? = Some(result);
        Ok(())
    }

    pub fn take_external_result(&self) -> Result<Option<OpenMediaResult>, PlaybackFailure> {
        self.external_result
            .lock()
            .map_err(|_| state_poisoned())?
            .take()
            .transpose()
    }

    pub fn snapshot(&self) -> Result<DefaultPlaylistSnapshot, PlaybackFailure> {
        let state = self.state.lock().map_err(|_| state_poisoned())?;
        Ok(snapshot_from_state(&state))
    }

    pub fn active_playlist(&self) -> Result<Option<ActivePlaylistSnapshot>, PlaybackFailure> {
        let state = self.state.lock().map_err(|_| state_poisoned())?;
        Ok(state.active_playlist.clone())
    }

    pub fn open_media_context(&self, path: &Path) -> Result<OpenMediaResult, PlaybackFailure> {
        let context = filesystem::audio_file_context(path)?;
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        let playback =
            self.play_sources(&state.sources, &context.sources, context.selected_index)?;
        let warning = context.warning;
        commit_context(&mut state, context);
        state.active_playlist = Some(ActivePlaylistSnapshot::default_playlist());
        Ok(OpenMediaResult {
            warning,
            playback,
            default_playlist: snapshot_from_state(&state),
            active_playlist: ActivePlaylistSnapshot::default_playlist(),
        })
    }

    pub fn add_paths(
        &self,
        paths: Vec<PathBuf>,
        position: Option<usize>,
    ) -> Result<DefaultPlaylistMutationResult, PlaybackFailure> {
        let resolved = filesystem::resolve_audio_paths(paths);
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        let previous = state.clone();
        let (result, added, insertion) = insert_resolved_paths(&mut state, resolved, position);
        if !added.is_empty()
            && state.active_playlist == Some(ActivePlaylistSnapshot::default_playlist())
        {
            let queue = self.engine.snapshot().map_err(|error| error.failure())?;
            if !queue_sources_match(&queue, &previous.sources) {
                *state = previous;
                return Err(sequence_mismatch());
            }
            if let Err(error) = self.engine.insert_queue(added, insertion) {
                *state = previous;
                return Err(error.failure());
            }
        }
        Ok(result)
    }

    pub fn play_item(&self, item_id: u64) -> Result<OpenMediaResult, PlaybackFailure> {
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        let selected_index = state
            .item_ids
            .iter()
            .position(|candidate| *candidate == item_id)
            .ok_or_else(|| {
                PlaybackFailure::task_failed("default playlist target is unavailable".to_owned())
            })?;
        let playback = self.play_sources(&state.sources, &state.sources, selected_index)?;
        state.selected_index = Some(selected_index);
        state.active_playlist = Some(ActivePlaylistSnapshot::default_playlist());
        Ok(OpenMediaResult {
            warning: None,
            playback,
            default_playlist: snapshot_from_state(&state),
            active_playlist: ActivePlaylistSnapshot::default_playlist(),
        })
    }

    pub fn remove_items(
        &self,
        item_ids: &[u64],
    ) -> Result<DefaultPlaylistSnapshot, PlaybackFailure> {
        if item_ids.is_empty() {
            return self.snapshot();
        }
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        self.remove_locked(&mut state, item_ids)
    }

    fn remove_locked(
        &self,
        state: &mut DefaultPlaylistState,
        item_ids: &[u64],
    ) -> Result<DefaultPlaylistSnapshot, PlaybackFailure> {
        let removed: HashSet<_> = item_ids.iter().copied().collect();
        if removed.len() != item_ids.len() {
            return Err(PlaybackFailure::task_failed(
                "default playlist item selection contains duplicates".to_owned(),
            ));
        }
        if state.item_ids.len() != state.sources.len()
            || state.item_ids.len() != state.folder_roots.len()
        {
            return Err(PlaybackFailure::task_failed(
                "default playlist is inconsistent".to_owned(),
            ));
        }
        let positions: Vec<_> = state
            .item_ids
            .iter()
            .enumerate()
            .filter_map(|(i, id)| removed.contains(id).then_some(i))
            .collect();
        if positions.len() != removed.len() {
            return Err(PlaybackFailure::task_failed(
                "default playlist item not found".to_owned(),
            ));
        }
        if state.active_playlist == Some(ActivePlaylistSnapshot::default_playlist()) {
            self.remove_queue_positions(&state.sources, &positions)?;
        }
        state.selected_index =
            state
                .selected_index
                .and_then(|index| match positions.binary_search(&index) {
                    Ok(_) => None,
                    Err(before) => Some(index - before),
                });
        let mut ids = state.item_ids.iter();
        state
            .sources
            .retain(|_| !removed.contains(ids.next().unwrap()));
        let mut ids = state.item_ids.iter();
        state
            .folder_roots
            .retain(|_| !removed.contains(ids.next().unwrap()));
        state.item_ids.retain(|id| !removed.contains(id));
        state.revision = state.revision.wrapping_add(1).max(1);
        state.source_directory = common_parent(&state.sources);
        Ok(snapshot_from_state(state))
    }

    fn remove_queue_positions(
        &self,
        previous: &[MediaSource],
        positions: &[usize],
    ) -> Result<PlaybackSnapshot, PlaybackFailure> {
        let queue = self.engine.snapshot().map_err(|error| error.failure())?;
        if !queue_sources_match(&queue, previous) {
            return Err(sequence_mismatch());
        }
        let ids = positions
            .iter()
            .map(|&index| queue.queue.get(index).map(|item| item.id))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(sequence_mismatch)?;
        self.engine
            .remove_queue_items(ids)
            .map_err(|error| error.failure())
    }

    pub fn clear_default_playlist(&self) -> Result<DefaultPlaylistSnapshot, PlaybackFailure> {
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        if state.item_ids.is_empty() {
            return Ok(snapshot_from_state(&state));
        }
        let ids = state.item_ids.clone();
        self.remove_locked(&mut state, &ids)
    }

    pub fn move_item(
        &self,
        item_id: u64,
        to_position: usize,
    ) -> Result<DefaultPlaylistSnapshot, PlaybackFailure> {
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        let from_position = state
            .item_ids
            .iter()
            .position(|candidate| *candidate == item_id)
            .ok_or_else(|| {
                PlaybackFailure::task_failed("default playlist item not found".to_owned())
            })?;
        let target = to_position.min(state.sources.len().saturating_sub(1));
        if from_position == target {
            return Ok(snapshot_from_state(&state));
        }
        if state.active_playlist == Some(ActivePlaylistSnapshot::default_playlist()) {
            let queue = self.engine.snapshot().map_err(|error| error.failure())?;
            if !queue_sources_match(&queue, &state.sources) {
                return Err(sequence_mismatch());
            }
            let queue_item = queue
                .queue
                .get(from_position)
                .ok_or_else(sequence_mismatch)?;
            self.engine
                .move_queue_item(queue_item.id, target)
                .map_err(|error| error.failure())?;
        }
        let selected_id = state
            .selected_index
            .and_then(|index| state.item_ids.get(index))
            .copied();
        let source = state.sources.remove(from_position);
        let folder_root = state.folder_roots.remove(from_position);
        let id = state.item_ids.remove(from_position);
        state.sources.insert(target, source);
        state.folder_roots.insert(target, folder_root);
        state.item_ids.insert(target, id);
        state.selected_index = selected_id
            .and_then(|selected_id| state.item_ids.iter().position(|id| *id == selected_id));
        state.revision = state.revision.wrapping_add(1).max(1);
        Ok(snapshot_from_state(&state))
    }

    pub fn play_user_playlist(
        &self,
        database: &PersistenceService,
        playlist_id: i64,
        item_id: i64,
    ) -> Result<PlaylistPlaybackResult, PlaybackFailure> {
        let _guard = self.user_changes.lock().map_err(|_| state_poisoned())?;
        let items = database
            .list_playlist_items(playlist_id)
            .map_err(|error| PlaybackFailure::task_failed(error.to_string()))?;
        let selected_index = items
            .iter()
            .position(|item| item.id == item_id)
            .ok_or_else(|| PlaybackFailure::task_failed("playlist item not found".to_owned()))?;
        let sources = playlist_paths(&items);
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        let playback = self
            .engine
            .replace_queue_and_play(sources, selected_index)
            .map_err(|error| error.failure())?;
        let active_playlist = ActivePlaylistSnapshot::user_playlist(playlist_id);
        state.active_playlist = Some(active_playlist.clone());
        Ok(PlaylistPlaybackResult {
            playback,
            active_playlist,
        })
    }

    pub fn sync_user_insert(
        &self,
        playlist_id: i64,
        previous_sources: &[MediaSource],
        next_sources: &[MediaSource],
    ) -> Result<Option<PlaybackSnapshot>, PlaybackFailure> {
        let state = self.state.lock().map_err(|_| state_poisoned())?;
        if state.active_playlist != Some(ActivePlaylistSnapshot::user_playlist(playlist_id)) {
            return Ok(None);
        }
        let queue = self.engine.snapshot().map_err(|error| error.failure())?;
        if !queue_sources_match(&queue, previous_sources) {
            return Err(sequence_mismatch());
        }
        let (position, added) =
            inserted_segment(previous_sources, next_sources).ok_or_else(sequence_mismatch)?;
        let playback = if position == previous_sources.len() {
            self.engine.append_queue(added.to_vec())
        } else {
            self.engine.insert_queue(added.to_vec(), position)
        }
        .map_err(|error| error.failure())?;
        Ok(Some(playback))
    }

    fn sync_user_remove_many(
        &self,
        playlist_id: i64,
        previous_sources: &[MediaSource],
        positions: Vec<usize>,
    ) -> Result<Option<PlaybackSnapshot>, PlaybackFailure> {
        let state = self.state.lock().map_err(|_| state_poisoned())?;
        if state.active_playlist != Some(ActivePlaylistSnapshot::user_playlist(playlist_id)) {
            return Ok(None);
        }
        self.remove_queue_positions(previous_sources, &positions)
            .map(Some)
    }

    pub fn sync_user_move(
        &self,
        playlist_id: i64,
        previous_sources: &[MediaSource],
        from_position: usize,
        to_position: usize,
    ) -> Result<Option<PlaybackSnapshot>, PlaybackFailure> {
        let state = self.state.lock().map_err(|_| state_poisoned())?;
        if state.active_playlist != Some(ActivePlaylistSnapshot::user_playlist(playlist_id)) {
            return Ok(None);
        }
        let queue = self.engine.snapshot().map_err(|error| error.failure())?;
        if !queue_sources_match(&queue, previous_sources) {
            return Err(sequence_mismatch());
        }
        let queue_item = queue
            .queue
            .get(from_position)
            .ok_or_else(sequence_mismatch)?;
        self.engine
            .move_queue_item(queue_item.id, to_position)
            .map(Some)
            .map_err(|error| error.failure())
    }

    pub fn detach_deleted_user_playlists(
        &self,
        playlist_ids: &[i64],
    ) -> Result<Option<DefaultPlaylistSnapshot>, PlaybackFailure> {
        let mut state = self.state.lock().map_err(|_| state_poisoned())?;
        let deleted_active_playlist = state
            .active_playlist
            .as_ref()
            .and_then(|playlist| playlist.playlist_id)
            .is_some_and(|playlist_id| playlist_ids.contains(&playlist_id));
        if !deleted_active_playlist {
            return Ok(None);
        }
        let playback = self.engine.snapshot().map_err(|error| error.failure())?;
        replace_default_sources(
            &mut state,
            playback
                .queue
                .iter()
                .map(|item| MediaSource {
                    path: PathBuf::from(&item.path),
                    cue: item.cue.clone(),
                })
                .collect(),
        );
        state.revision = state.revision.wrapping_add(1).max(1);
        state.source_directory = common_parent(&state.sources);
        state.selected_index = playback
            .current_item_id
            .and_then(|id| playback.queue.iter().position(|item| item.id == id));
        state.active_playlist = Some(ActivePlaylistSnapshot::default_playlist());
        Ok(Some(snapshot_from_state(&state)))
    }

    pub fn delete_user_playlist(
        &self,
        database: &PersistenceService,
        id: i64,
    ) -> Result<(), PersistenceFailure> {
        self.coordinate_user_change(|| {
            database
                .delete_playlist(id)
                .map_err(|error| error.failure())?;
            self.detach_deleted_user_playlists(&[id])
                .map_err(playlist_sync_failure)?;
            Ok(())
        })
    }

    pub fn delete_other_user_playlists(
        &self,
        database: &PersistenceService,
        keep_id: Option<i64>,
    ) -> Result<Vec<PlaylistSummary>, PersistenceFailure> {
        self.coordinate_user_change(|| {
            let deleted_ids = database
                .delete_other_playlists(keep_id)
                .map_err(|error| error.failure())?;
            self.detach_deleted_user_playlists(&deleted_ids)
                .map_err(playlist_sync_failure)?;
            database.list_playlists().map_err(|error| error.failure())
        })
    }

    pub fn add_user_playlist_items(
        &self,
        database: &PersistenceService,
        playlist_id: i64,
        paths: Vec<String>,
        position: Option<i64>,
    ) -> Result<PlaylistMutationResult, PersistenceFailure> {
        self.coordinate_user_change(|| {
            let previous = database
                .list_playlist_items(playlist_id)
                .map_err(|error| error.failure())?;
            let result = crate::playlists::add_playlist_items(
                database,
                playlist_id,
                paths.into_iter().map(PathBuf::from).collect(),
                position,
            )
            .map_err(|error| error.failure())?;
            self.sync_user_insert(
                playlist_id,
                &playlist_paths(&previous),
                &playlist_paths(&result.items),
            )
            .map_err(playlist_sync_failure)?;
            Ok(result)
        })
    }

    pub fn remove_user_playlist_item(
        &self,
        database: &PersistenceService,
        playlist_id: i64,
        item_id: i64,
    ) -> Result<Vec<PlaylistItemRecord>, PersistenceFailure> {
        self.coordinate_user_change(|| {
            let previous = database
                .list_playlist_items(playlist_id)
                .map_err(|error| error.failure())?;
            let items = database
                .remove_playlist_item(playlist_id, item_id)
                .map_err(|error| error.failure())?;
            let position = previous.iter().position(|item| item.id == item_id);
            let position = position.ok_or_else(|| playlist_sync_failure(sequence_mismatch()))?;
            self.sync_user_remove_many(playlist_id, &playlist_paths(&previous), vec![position])
                .map_err(playlist_sync_failure)?;
            Ok(items)
        })
    }

    pub fn remove_user_playlist_items(
        &self,
        database: &PersistenceService,
        playlist_id: i64,
        item_ids: Vec<i64>,
    ) -> Result<Vec<PlaylistItemRecord>, PersistenceFailure> {
        self.coordinate_user_change(|| {
            let previous = database
                .list_playlist_items(playlist_id)
                .map_err(|error| error.failure())?;
            let items = database
                .remove_playlist_items(playlist_id, &item_ids)
                .map_err(|error| error.failure())?;
            let removed: HashSet<_> = item_ids.into_iter().collect();
            let positions = previous
                .iter()
                .enumerate()
                .filter_map(|(index, item)| removed.contains(&item.id).then_some(index))
                .collect();
            self.sync_user_remove_many(playlist_id, &playlist_paths(&previous), positions)
                .map_err(playlist_sync_failure)?;
            Ok(items)
        })
    }

    pub fn clear_user_playlist_items(
        &self,
        database: &PersistenceService,
        playlist_id: i64,
    ) -> Result<Vec<PlaylistItemRecord>, PersistenceFailure> {
        self.coordinate_user_change(|| {
            let previous = database
                .list_playlist_items(playlist_id)
                .map_err(|error| error.failure())?;
            let items = database
                .clear_playlist_items(playlist_id)
                .map_err(|error| error.failure())?;
            self.sync_user_remove_many(
                playlist_id,
                &playlist_paths(&previous),
                (0..previous.len()).collect(),
            )
            .map_err(playlist_sync_failure)?;
            Ok(items)
        })
    }

    pub fn move_user_playlist_item(
        &self,
        database: &PersistenceService,
        playlist_id: i64,
        item_id: i64,
        to_position: i64,
    ) -> Result<Vec<PlaylistItemRecord>, PersistenceFailure> {
        self.coordinate_user_change(|| {
            let previous = database
                .list_playlist_items(playlist_id)
                .map_err(|error| error.failure())?;
            let from_position = previous
                .iter()
                .position(|item| item.id == item_id)
                .ok_or_else(|| {
                    crate::persistence::PersistenceError::PlaylistItemNotFound.failure()
                })?;
            let items = database
                .move_playlist_item(playlist_id, item_id, to_position)
                .map_err(|error| error.failure())?;
            let next_position = items
                .iter()
                .position(|item| item.id == item_id)
                .ok_or_else(|| {
                    crate::persistence::PersistenceError::PlaylistItemNotFound.failure()
                })?;
            self.sync_user_move(
                playlist_id,
                &playlist_paths(&previous),
                from_position,
                next_position,
            )
            .map_err(playlist_sync_failure)?;
            Ok(items)
        })
    }

    fn coordinate_user_change<T>(
        &self,
        operation: impl FnOnce() -> Result<T, PersistenceFailure>,
    ) -> Result<T, PersistenceFailure> {
        let _guard = self
            .user_changes
            .lock()
            .map_err(|_| playlist_sync_failure(state_poisoned()))?;
        let result = operation();
        if let Err(error) = &result {
            if error.code == "playback_sequence_sync_failed" {
                // The database is committed: preserve execution as a default list instead of binding it to stale rows.
                let active = self.active_playlist().map_err(playlist_sync_failure)?;
                if let Some(id) = active.and_then(|playlist| playlist.playlist_id) {
                    self.detach_deleted_user_playlists(&[id])
                        .map_err(playlist_sync_failure)?;
                }
            }
        }
        result
    }

    fn play_sources(
        &self,
        current_sources: &[MediaSource],
        target_sources: &[MediaSource],
        selected_index: usize,
    ) -> Result<PlaybackSnapshot, PlaybackFailure> {
        let queue = self.engine.snapshot().map_err(|error| error.failure())?;
        if current_sources == target_sources && queue_sources_match(&queue, target_sources) {
            let item = queue.queue.get(selected_index).ok_or_else(|| {
                PlaybackFailure::task_failed("default playlist target is unavailable".to_owned())
            })?;
            self.engine
                .play_queue_item(item.id)
                .map_err(|error| error.failure())
        } else {
            self.engine
                .replace_queue_and_play(target_sources.to_vec(), selected_index)
                .map_err(|error| error.failure())
        }
    }
}

pub fn external_media_path<I, S>(
    arguments: I,
    current_directory: &Path,
) -> Result<Option<PathBuf>, PlaybackFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for argument in arguments.into_iter().skip(1) {
        let argument = argument.as_ref();
        if argument.starts_with('-') {
            continue;
        }
        let candidate = crate::platform::file_access::resolve_location(argument)?;
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            current_directory.join(candidate)
        };
        if filesystem::is_supported_audio(&candidate) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn commit_context(state: &mut DefaultPlaylistState, context: AudioFileContext) {
    if state.sources != context.sources {
        state.revision = state.revision.wrapping_add(1).max(1);
        state.source_directory = context
            .sources
            .first()
            .and_then(|source| source.path.parent())
            .map(Path::to_owned);
        replace_default_sources(state, context.sources);
    }
    state.selected_index = Some(context.selected_index);
}

fn insert_resolved_paths(
    state: &mut DefaultPlaylistState,
    resolved: ResolvedAudioPaths,
    position: Option<usize>,
) -> (DefaultPlaylistMutationResult, Vec<MediaSource>, usize) {
    let mut rejected = resolved.rejected;
    let mut known = state.sources.iter().cloned().collect::<HashSet<_>>();
    let mut accepted = Vec::new();
    for item in resolved.items {
        if known.insert(item.source.clone()) {
            accepted.push(item);
        } else {
            rejected.push(RejectedPath {
                path: item.source.path.to_string_lossy().into_owned(),
                reason: RejectedPathReason::Duplicate,
            });
        }
    }
    let insertion = position
        .unwrap_or(state.sources.len())
        .min(state.sources.len());
    if !accepted.is_empty() {
        let item_ids = (0..accepted.len())
            .map(|_| next_default_item_id(state))
            .collect::<Vec<_>>();
        state.sources.splice(
            insertion..insertion,
            accepted.iter().map(|item| item.source.clone()),
        );
        state.folder_roots.splice(
            insertion..insertion,
            accepted.iter().map(|item| item.folder_root.clone()),
        );
        state.item_ids.splice(insertion..insertion, item_ids);
        if let Some(selected) = state.selected_index.as_mut() {
            if *selected >= insertion {
                *selected += accepted.len();
            }
        }
        state.revision = state.revision.wrapping_add(1).max(1);
        state.source_directory = common_parent(&state.sources);
    }
    (
        DefaultPlaylistMutationResult {
            default_playlist: snapshot_from_state(state),
            rejected,
        },
        accepted.into_iter().map(|item| item.source).collect(),
        insertion,
    )
}

fn common_parent(sources: &[MediaSource]) -> Option<PathBuf> {
    let first = sources.first()?.path.parent()?;
    sources
        .iter()
        .all(|source| source.path.parent() == Some(first))
        .then(|| first.to_owned())
}

fn queue_sources_match(snapshot: &PlaybackSnapshot, sources: &[MediaSource]) -> bool {
    snapshot.queue.len() == sources.len()
        && snapshot
            .queue
            .iter()
            .zip(sources)
            .all(|(item, source)| Path::new(&item.path) == source.path && item.cue == source.cue)
}

fn inserted_segment<'a>(
    previous: &[MediaSource],
    next: &'a [MediaSource],
) -> Option<(usize, &'a [MediaSource])> {
    let added_count = next.len().checked_sub(previous.len())?;
    if added_count == 0 {
        return Some((previous.len(), &next[next.len()..]));
    }
    let prefix = previous
        .iter()
        .zip(next)
        .take_while(|(left, right)| left == right)
        .count();
    (previous[prefix..] == next[prefix + added_count..])
        .then_some((prefix, &next[prefix..prefix + added_count]))
}

fn snapshot_from_state(state: &DefaultPlaylistState) -> DefaultPlaylistSnapshot {
    DefaultPlaylistSnapshot {
        revision: state.revision,
        source_directory: state
            .source_directory
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        selected_index: state.selected_index,
        items: state
            .sources
            .iter()
            .zip(&state.folder_roots)
            .zip(&state.item_ids)
            .map(|((source, folder_root), id)| DefaultPlaylistItem {
                id: *id,
                path: source.path.to_string_lossy().into_owned(),
                display_name: source.display_name(),
                folder_root: folder_root
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                cue: source.cue.clone(),
            })
            .collect(),
    }
}

fn replace_default_sources(state: &mut DefaultPlaylistState, sources: Vec<MediaSource>) {
    let mut known_ids = state
        .sources
        .iter()
        .cloned()
        .zip(state.item_ids.iter().copied())
        .collect::<std::collections::HashMap<_, _>>();
    let item_ids = sources
        .iter()
        .map(|path| {
            known_ids
                .remove(path)
                .unwrap_or_else(|| next_default_item_id(state))
        })
        .collect();
    state.sources = sources;
    state.folder_roots = vec![None; state.sources.len()];
    state.item_ids = item_ids;
}

fn next_default_item_id(state: &mut DefaultPlaylistState) -> u64 {
    state.next_item_id = state.next_item_id.wrapping_add(1).max(1);
    state.next_item_id
}

fn state_poisoned() -> PlaybackFailure {
    PlaybackFailure::task_failed("default playlist state is unavailable".to_owned())
}

fn sequence_mismatch() -> PlaybackFailure {
    PlaybackFailure::task_failed(
        "active playlist and playback sequence are inconsistent".to_owned(),
    )
}

fn playlist_paths(items: &[PlaylistItemRecord]) -> Vec<crate::media_source::MediaSource> {
    items.iter().map(PlaylistItemRecord::source).collect()
}

fn playlist_sync_failure(failure: PlaybackFailure) -> PersistenceFailure {
    PersistenceFailure {
        code: "playback_sequence_sync_failed".to_owned(),
        message: failure.message,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[test]
    fn identical_directory_snapshot_keeps_revision_and_updates_selection() {
        let root = test_directory();
        let first = root.join("1.wav");
        let second = root.join("2.flac");
        File::create(&first).expect("create first audio");
        File::create(&second).expect("create second audio");

        let mut state = DefaultPlaylistState::default();
        commit_context(
            &mut state,
            filesystem::audio_file_context(&first).expect("first context"),
        );
        let revision = state.revision;
        commit_context(
            &mut state,
            filesystem::audio_file_context(&second).expect("second context"),
        );
        assert_eq!(state.revision, revision);
        assert_eq!(state.selected_index, Some(1));
        let ids = state.item_ids.clone();

        File::create(root.join("3.mp3")).expect("create third audio");
        commit_context(
            &mut state,
            filesystem::audio_file_context(&second).expect("changed context"),
        );
        assert_eq!(state.revision, revision + 1);
        assert_eq!(state.sources.len(), 3);
        assert_eq!(state.item_ids[..2], ids);
        assert_ne!(state.item_ids[2], ids[0]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn external_error_is_retained_until_consumed_once() {
        let service = MediaImportService::new(Arc::new(RodioPlaybackEngine::new()));
        service
            .store_external_result(Err(PlaybackFailure::task_failed("test".into())))
            .unwrap();
        assert!(service.take_external_result().is_err());
        assert!(service.take_external_result().unwrap().is_none());
    }

    #[test]
    fn failed_playlist_switch_commits_matching_sequence_and_allows_edits() {
        let dir = tempfile::tempdir().unwrap();
        let database = PersistenceService::open(&dir.path().join("lists.sqlite")).unwrap();
        let default = dir.path().join("default.wav");
        let user = dir.path().join("user.wav");
        File::create(&default).unwrap();
        File::create(&user).unwrap();
        let list =
            crate::playlists::create_playlist(&database, "invalid", vec![user], None, false, true)
                .unwrap();
        let engine = Arc::new(RodioPlaybackEngine::new());
        let service = MediaImportService::new(Arc::clone(&engine));
        let added = service.add_paths(vec![default], None).unwrap();
        let id = added.default_playlist.items[0].id;
        service.play_item(id).unwrap();
        let result = service
            .play_user_playlist(&database, list.playlist.id, list.items[0].id)
            .unwrap();
        assert!(result.playback.error.is_some());
        assert_eq!(
            service.active_playlist().unwrap(),
            Some(ActivePlaylistSnapshot::user_playlist(list.playlist.id))
        );
        service
            .remove_user_playlist_item(&database, list.playlist.id, list.items[0].id)
            .unwrap();
        assert!(engine.snapshot().unwrap().queue.is_empty());
        let result = service.play_item(id).unwrap();
        assert!(result.playback.error.is_some());
        assert_eq!(
            service.active_playlist().unwrap(),
            Some(ActivePlaylistSnapshot::default_playlist())
        );
        service.remove_items(&[id]).unwrap();
        assert!(engine.snapshot().unwrap().queue.is_empty());
    }

    #[test]
    fn deleting_duplicate_tracks_preserves_the_other_queue_ids() {
        let directory = tempfile::tempdir().unwrap();
        let database = PersistenceService::open(&directory.path().join("lists.sqlite")).unwrap();
        let path = directory.path().join("duplicate.wav");
        File::create(&path).unwrap();
        let inputs = [(); 4].map(|_| crate::persistence::PlaylistItemInput {
            source: MediaSource::file(path.clone()),
            folder_root: None,
        });
        let list = database
            .create_playlist_with_items("duplicates", &inputs, None, false)
            .unwrap();
        let id = list.playlist.id;
        let engine = Arc::new(RodioPlaybackEngine::new());
        let initial = engine
            .restore_session(crate::playback::RestoredPlaybackSession {
                paths: vec![path; 4],
                current_path: None,
                position_ms: 0,
                volume: 1.0,
                playback_mode: crate::playback::PlaybackMode::Sequential,
            })
            .unwrap();
        let service = MediaImportService::new(Arc::clone(&engine));
        service.state.lock().unwrap().active_playlist =
            Some(ActivePlaylistSnapshot::user_playlist(id));
        service
            .remove_user_playlist_item(&database, id, list.items[0].id)
            .unwrap();
        assert_eq!(engine.snapshot().unwrap().queue[0].id, initial.queue[1].id);
        service
            .remove_user_playlist_items(&database, id, vec![list.items[3].id, list.items[1].id])
            .unwrap();
        let remaining = engine.snapshot().unwrap().queue;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, initial.queue[2].id);
    }

    #[test]
    fn committed_edit_detaches_a_mismatched_execution_sequence() {
        let directory = tempfile::tempdir().unwrap();
        let database = PersistenceService::open(&directory.path().join("lists.sqlite")).unwrap();
        let source = directory.path().join("track.wav");
        File::create(&source).unwrap();
        let list =
            crate::playlists::create_playlist(&database, "test", vec![source], None, false, true)
                .unwrap();
        let service = MediaImportService::new(Arc::new(RodioPlaybackEngine::new()));
        service.state.lock().unwrap().active_playlist =
            Some(ActivePlaylistSnapshot::user_playlist(list.playlist.id));
        let error = service
            .clear_user_playlist_items(&database, list.playlist.id)
            .unwrap_err();
        assert_eq!(error.code, "playback_sequence_sync_failed");
        assert!(database
            .list_playlist_items(list.playlist.id)
            .unwrap()
            .is_empty());
        assert_eq!(
            service.active_playlist().unwrap(),
            Some(ActivePlaylistSnapshot::default_playlist())
        );
        assert!(service
            .clear_user_playlist_items(&database, list.playlist.id)
            .is_ok());
    }

    #[test]
    fn concurrent_edits_keep_inactive_lists_consistent_and_deleted_items_cannot_activate() {
        let directory = tempfile::tempdir().unwrap();
        let database =
            Arc::new(PersistenceService::open(&directory.path().join("lists.sqlite")).unwrap());
        let paths = ["first.wav", "second.wav"].map(|name| {
            let path = directory.path().join(name);
            File::create(&path).unwrap();
            path
        });
        let list =
            crate::playlists::create_playlist(&database, "test", paths.to_vec(), None, false, true)
                .unwrap();
        let service = Arc::new(MediaImportService::new(
            Arc::new(RodioPlaybackEngine::new()),
        ));
        std::thread::scope(|scope| {
            for item in &list.items {
                scope.spawn(|| {
                    service
                        .remove_user_playlist_item(&database, list.playlist.id, item.id)
                        .unwrap();
                });
            }
        });
        assert!(database
            .list_playlist_items(list.playlist.id)
            .unwrap()
            .is_empty());
        assert!(service
            .play_user_playlist(&database, list.playlist.id, list.items[0].id)
            .is_err());
        assert_eq!(service.active_playlist().unwrap(), None);
    }

    #[test]
    fn external_arguments_accept_supported_relative_or_absolute_files() {
        let root = test_directory();
        let audio = root.join("track.flac");
        File::create(&audio).expect("create audio");
        assert_eq!(
            external_media_path(["resona.exe", "track.flac"], &root).unwrap(),
            Some(audio.clone())
        );
        assert_eq!(
            external_media_path(
                [
                    "resona.exe".to_owned(),
                    audio.to_string_lossy().into_owned()
                ],
                &root,
            )
            .unwrap(),
            Some(audio)
        );
        assert_eq!(
            external_media_path(["resona.exe", "--flag"], &root).unwrap(),
            None
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn appends_resolved_paths_without_persisting_duplicates() {
        let root = test_directory();
        let first = root.join("1.wav");
        let second = root.join("2.flac");
        File::create(&first).expect("create first audio");
        File::create(&second).expect("create second audio");

        let mut state = DefaultPlaylistState::default();
        let (first_result, _, _) = insert_resolved_paths(
            &mut state,
            filesystem::resolve_audio_paths(vec![root.clone()]),
            None,
        );
        assert_eq!(first_result.default_playlist.items.len(), 2);
        assert_eq!(first_result.default_playlist.revision, 1);
        assert_eq!(state.source_directory.as_deref(), Some(root.as_path()));

        let (duplicate_result, _, _) = insert_resolved_paths(
            &mut state,
            filesystem::resolve_audio_paths(vec![first]),
            None,
        );
        assert_eq!(duplicate_result.default_playlist.revision, 1);
        assert_eq!(duplicate_result.rejected.len(), 1);
        assert_eq!(
            duplicate_result.rejected[0].reason,
            RejectedPathReason::Duplicate
        );

        let other_root = test_directory();
        let other = other_root.join("3.mp3");
        File::create(&other).expect("create other audio");
        let (mixed_result, _, _) = insert_resolved_paths(
            &mut state,
            filesystem::resolve_audio_paths(vec![other]),
            None,
        );
        assert_eq!(mixed_result.default_playlist.items.len(), 3);
        assert_eq!(mixed_result.default_playlist.revision, 2);
        assert_eq!(mixed_result.default_playlist.source_directory, None);

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(other_root);
    }

    #[test]
    fn inserts_resolved_paths_at_the_requested_default_playlist_gap() {
        let root = test_directory();
        let first = root.join("1.wav");
        let second = root.join("2.flac");
        let inserted = root.join("3.mp3");
        for path in [&first, &second, &inserted] {
            File::create(path).expect("create audio");
        }

        let mut state = DefaultPlaylistState::default();
        let _ = insert_resolved_paths(
            &mut state,
            filesystem::resolve_audio_paths(vec![first.clone(), second.clone()]),
            None,
        );
        state.selected_index = Some(1);
        let (_, added, position) = insert_resolved_paths(
            &mut state,
            filesystem::resolve_audio_paths(vec![inserted.clone()]),
            Some(1),
        );

        assert_eq!(position, 1);
        assert_eq!(added, [MediaSource::file(inserted.clone())]);
        assert_eq!(
            state.sources,
            [
                MediaSource::file(first),
                MediaSource::file(inserted),
                MediaSource::file(second)
            ]
        );
        assert_eq!(state.selected_index, Some(2));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inserting_into_the_active_default_playlist_updates_the_runtime_sequence() {
        let root = test_directory();
        let first = root.join("1.wav");
        let second = root.join("2.flac");
        let inserted = root.join("3.mp3");
        for path in [&first, &second, &inserted] {
            File::create(path).expect("create audio");
        }
        let engine = Arc::new(RodioPlaybackEngine::new());
        engine
            .restore_session(crate::playback::RestoredPlaybackSession {
                paths: vec![first.clone(), second.clone()],
                current_path: None,
                position_ms: 0,
                volume: 1.0,
                playback_mode: crate::playback::PlaybackMode::Sequential,
            })
            .expect("restore sequence");
        let service = MediaImportService::new(Arc::clone(&engine));
        {
            let mut state = service.state.lock().expect("lock playlist state");
            let _ = insert_resolved_paths(
                &mut state,
                filesystem::resolve_audio_paths(vec![first.clone(), second.clone()]),
                None,
            );
            state.active_playlist = Some(ActivePlaylistSnapshot::default_playlist());
        }

        service
            .add_paths(vec![inserted.clone()], Some(1))
            .expect("insert active default item");

        assert_eq!(
            engine
                .snapshot()
                .expect("sequence snapshot")
                .queue
                .iter()
                .map(|item| PathBuf::from(&item.path))
                .collect::<Vec<_>>(),
            [first, inserted, second]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn active_user_playlist_edits_update_the_runtime_sequence() {
        let root = test_directory();
        let first = root.join("1.wav");
        let second = root.join("2.flac");
        let inserted = root.join("3.mp3");
        for path in [&first, &second, &inserted] {
            File::create(path).expect("create audio");
        }
        let engine = Arc::new(RodioPlaybackEngine::new());
        engine
            .restore_session(crate::playback::RestoredPlaybackSession {
                paths: vec![first.clone(), second.clone()],
                current_path: None,
                position_ms: 0,
                volume: 1.0,
                playback_mode: crate::playback::PlaybackMode::Sequential,
            })
            .expect("restore sequence");
        let service = MediaImportService::new(Arc::clone(&engine));
        service
            .state
            .lock()
            .expect("lock playlist state")
            .active_playlist = Some(ActivePlaylistSnapshot::user_playlist(7));

        service
            .sync_user_insert(
                7,
                &[
                    MediaSource::file(first.clone()),
                    MediaSource::file(second.clone()),
                ],
                &[
                    MediaSource::file(first.clone()),
                    MediaSource::file(inserted.clone()),
                    MediaSource::file(second.clone()),
                ],
            )
            .expect("insert active item");
        service
            .sync_user_move(
                7,
                &[
                    MediaSource::file(first.clone()),
                    MediaSource::file(inserted.clone()),
                    MediaSource::file(second.clone()),
                ],
                2,
                0,
            )
            .expect("move active item");
        service
            .sync_user_remove_many(
                7,
                &[
                    MediaSource::file(second.clone()),
                    MediaSource::file(first.clone()),
                    MediaSource::file(inserted.clone()),
                ],
                vec![1],
            )
            .expect("remove active item");

        let snapshot = engine.snapshot().expect("sequence snapshot");
        assert_eq!(
            snapshot
                .queue
                .iter()
                .map(|item| PathBuf::from(&item.path))
                .collect::<Vec<_>>(),
            [second, inserted]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inactive_user_playlist_edits_do_not_change_the_runtime_sequence() {
        let root = test_directory();
        let first = root.join("1.wav");
        let second = root.join("2.flac");
        for path in [&first, &second] {
            File::create(path).expect("create audio");
        }
        let engine = Arc::new(RodioPlaybackEngine::new());
        engine
            .restore_session(crate::playback::RestoredPlaybackSession {
                paths: vec![first.clone()],
                current_path: None,
                position_ms: 0,
                volume: 1.0,
                playback_mode: crate::playback::PlaybackMode::Sequential,
            })
            .expect("restore sequence");
        let service = MediaImportService::new(Arc::clone(&engine));

        assert!(service
            .sync_user_insert(
                7,
                &[MediaSource::file(first.clone())],
                &[MediaSource::file(first), MediaSource::file(second)]
            )
            .expect("ignore inactive edit")
            .is_none());
        assert_eq!(engine.snapshot().expect("sequence snapshot").queue.len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn batch_playlist_deletion_detaches_the_active_playlist_once() {
        let engine = Arc::new(RodioPlaybackEngine::new());
        let service = MediaImportService::new(engine);
        service
            .state
            .lock()
            .expect("playlist state")
            .active_playlist = Some(ActivePlaylistSnapshot::user_playlist(7));

        assert!(service
            .detach_deleted_user_playlists(&[5, 6])
            .expect("ignore retained active playlist")
            .is_none());
        assert!(service
            .detach_deleted_user_playlists(&[6, 7, 8])
            .expect("detach deleted active playlist")
            .is_some());
        assert_eq!(
            service.active_playlist().expect("active playlist"),
            Some(ActivePlaylistSnapshot::default_playlist())
        );
    }

    fn test_directory() -> PathBuf {
        static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before epoch")
            .as_nanos();
        let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "resona-default-list-test-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test directory");
        path
    }
}
