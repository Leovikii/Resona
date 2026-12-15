// SPDX-License-Identifier: GPL-3.0-only

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::metadata::{Artwork, CachedTrackMetadata, MetadataService};
use crate::playback::{PlaybackEngine, PlaybackSnapshot, RodioPlaybackEngine};

const PUBLISH_INTERVAL: Duration = Duration::from_millis(500);

enum ProjectionCommand {
    MetadataReady,
    Shutdown,
}

pub struct NativePlaybackProjection {
    subscribers: Arc<Mutex<Vec<mpsc::SyncSender<NativePlaybackSnapshot>>>>,
    commands: Sender<ProjectionCommand>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct NativePlaybackSnapshot {
    pub playback: PlaybackSnapshot,
    pub artwork: Option<Arc<Artwork>>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

// Even a cache hit can stat an SMB path. Keep file I/O off the publisher and
// allow a new track to bypass one stalled read. Never queue intermediate tracks.
#[derive(Default)]
struct ProjectedMetadata {
    path: Option<String>,
    generation: u64,
    loaded: Option<CachedTrackMetadata>,
    in_flight: Vec<(u64, Receiver<CachedTrackMetadata>)>,
}

impl ProjectedMetadata {
    fn update(
        &mut self,
        path: Option<&str>,
        wake: &Sender<ProjectionCommand>,
        load: impl FnOnce(&str) -> CachedTrackMetadata + Send + 'static,
    ) {
        if self.path.as_deref() != path {
            self.path = path.map(str::to_owned);
            self.generation = self.generation.wrapping_add(1);
            self.loaded = None;
        }
        self.in_flight.retain(|(generation, result)| {
            match result.try_recv() {
                Ok(metadata) => {
                    if *generation == self.generation {
                        self.loaded = Some(metadata);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    log::warn!("Native metadata worker disconnected")
                }
            }
            false
        });
        let Some(path) = path else { return };
        if self.loaded.is_some()
            || self.in_flight.len() >= 2
            || self.in_flight.iter().any(|(id, _)| *id == self.generation)
        {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let path = path.to_owned();
        let wake = wake.clone();
        match thread::Builder::new()
            .name("resona-native-metadata".into())
            .spawn(move || {
                // The projection may have shut down while a network read was pending.
                if sender.send(load(&path)).is_ok() {
                    let _ = wake.send(ProjectionCommand::MetadataReady);
                }
            }) {
            Ok(_) => self.in_flight.push((self.generation, receiver)),
            Err(error) => log::warn!("Unable to start native metadata worker: {error}"),
        }
    }
}

impl NativePlaybackProjection {
    pub fn start(
        engine: Arc<RodioPlaybackEngine>,
        metadata: Arc<MetadataService>,
    ) -> Result<Self, String> {
        let subscribers = Arc::new(Mutex::new(
            Vec::<mpsc::SyncSender<NativePlaybackSnapshot>>::new(),
        ));
        let subscribers_for_worker = Arc::clone(&subscribers);
        let (commands, receiver) = mpsc::channel();
        let wake = commands.clone();
        let worker = thread::Builder::new()
            .name("resona-native-playback-projection".to_owned())
            .spawn(move || {
                let mut current = ProjectedMetadata::default();
                loop {
                    match receiver.recv_timeout(PUBLISH_INTERVAL) {
                        Ok(ProjectionCommand::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                            break
                        }
                        Ok(ProjectionCommand::MetadataReady) | Err(RecvTimeoutError::Timeout) => {}
                    }
                    let Ok(snapshot) = engine.snapshot() else {
                        continue;
                    };
                    let service = Arc::clone(&metadata);
                    current.update(snapshot.path.as_deref(), &wake, move |path| {
                        service.load(std::path::Path::new(path))
                    });
                    let loaded = current.loaded.as_ref();
                    let (title, artist, album) =
                        projected_tags(&snapshot, loaded.map(|item| &item.details));
                    let projection = NativePlaybackSnapshot {
                        playback: snapshot,
                        artwork: loaded.and_then(|item| item.artwork.clone()),
                        title,
                        artist,
                        album,
                    };
                    subscribers_for_worker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .retain(|subscriber| {
                            !matches!(
                                subscriber.try_send(projection.clone()),
                                Err(mpsc::TrySendError::Disconnected(_))
                            )
                        });
                }
            })
            .map_err(|error| format!("failed to start native playback projection: {error}"))?;
        Ok(Self {
            subscribers,
            commands,
            worker: Mutex::new(Some(worker)),
        })
    }

    pub fn subscribe(&self) -> Receiver<NativePlaybackSnapshot> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(sender);
        receiver
    }
}

impl Drop for NativePlaybackProjection {
    fn drop(&mut self) {
        let _ = self.commands.send(ProjectionCommand::Shutdown);
        if let Ok(mut worker) = self.worker.lock() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}

fn projected_tags(
    snapshot: &PlaybackSnapshot,
    details: Option<&crate::metadata::TrackDetails>,
) -> (Option<String>, Option<String>, Option<String>) {
    let cue = snapshot
        .current_item_id
        .and_then(|id| snapshot.queue.iter().find(|item| item.id == id))
        .and_then(|item| item.cue.as_ref());
    (
        cue.and_then(|cue| cue.title.clone())
            .or_else(|| details.and_then(|details| details.title.clone())),
        cue.and_then(|cue| cue.performer.clone())
            .or_else(|| details.and_then(|details| details.artist.clone())),
        cue.and_then(|cue| cue.album.clone())
            .or_else(|| details.and_then(|details| details.album.clone())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_load_does_not_block_new_track_or_overwrite_its_metadata() {
        let (wake, ready) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let mut current = ProjectedMetadata::default();
        let load = |path: &str| MetadataService::default().load(std::path::Path::new(path));
        current.update(Some("slow.wav"), &wake, move |path| {
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            load(path)
        });
        assert!(current.loaded.is_none());
        current.update(Some("fast.wav"), &wake, load);
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        current.update(Some("fast.wav"), &wake, load);
        assert_eq!(current.loaded.as_ref().unwrap().details.path, "fast.wav");
        release.send(()).unwrap();
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        current.update(Some("fast.wav"), &wake, load);
        assert!(current.in_flight.is_empty());
        assert_eq!(current.loaded.as_ref().unwrap().details.path, "fast.wav");
        current.update(None, &wake, load);
        assert!(current.loaded.is_none());
    }

    #[test]
    fn slow_reads_only_defer_the_latest_track() {
        let (wake, ready) = mpsc::channel();
        let mut current = ProjectedMetadata::default();
        let mut releases = Vec::new();
        for path in ["a.wav", "b.wav"] {
            let (release, blocked) = mpsc::channel();
            releases.push(release);
            current.update(Some(path), &wake, move |path| {
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                MetadataService::default().load(std::path::Path::new(path))
            });
        }
        let load = |path: &str| MetadataService::default().load(std::path::Path::new(path));
        for path in ["skip.wav", "latest.wav"] {
            current.update(Some(path), &wake, load);
            assert_eq!(current.in_flight.len(), 2);
        }
        for release in releases {
            release.send(()).unwrap();
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        current.update(Some("latest.wav"), &wake, load);
        assert!(current.loaded.is_none());
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        current.update(Some("latest.wav"), &wake, load);
        assert_eq!(current.loaded.unwrap().details.path, "latest.wav");
    }

    #[test]
    fn cue_tags_follow_the_current_logical_track() {
        let mut snapshot = PlaybackSnapshot {
            current_item_id: Some(7),
            queue: vec![crate::playback::QueueItemSnapshot {
                id: 7,
                path: "album.flac".into(),
                display_name: "Track 2".into(),
                duration_ms: Some(1000),
                status: crate::playback::QueueItemStatus::Playing,
                error: None,
                cue: Some(crate::media_source::CueTrackSource {
                    cue_path: "album.cue".into(),
                    track_number: 2,
                    title: Some("Logical title".into()),
                    performer: Some("Performer".into()),
                    album: Some("Album".into()),
                    start_ms: 1000,
                    end_ms: Some(2000),
                }),
            }]
            .into(),
            ..Default::default()
        };
        assert_eq!(
            projected_tags(&snapshot, None),
            (
                Some("Logical title".into()),
                Some("Performer".into()),
                Some("Album".into())
            )
        );
        snapshot.current_item_id = Some(8);
        assert_eq!(projected_tags(&snapshot, None), (None, None, None));
    }
}
