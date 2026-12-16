import { SettingsView } from "./SettingsView";
import { localizeFailure } from "../shared/i18n/playbackFailure";
import { Hint } from "../shared/ui/Hint";
import { useFileImportActivity } from "../shared/bridge/useFileImportActivity";
import { lazy, memo, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { useWheelHandler } from "../shared/ui/useWheelHandler";
import { onFileDragDropEvent } from "../shared/bridge/fileDrop";
import { listen } from "@tauri-apps/api/event";
import {
  ActionIcon,
  Badge,
  Button,
  Group,
  Loader,
  Menu,
  Modal,
  Paper,
  Popover,
  Progress,
  ScrollArea,
  Switch,
  Slider,
  Stack,
  Tabs,
  Text,
  TextInput,
  ThemeIcon,
  Title,
  UnstyledButton,
} from "@mantine/core";
import {
  Captions,
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Check,
  ChevronLeft,
  ChevronRight,
  Disc3,
  Eraser,
  ListX,
  ListMusic,
  Maximize2,
  Minimize2,
  Pause,
  Play,
  Plus,
  Pencil,
  Repeat,
  Repeat1,
  Settings,
  SkipBack,
  SkipForward,
  Shuffle,
  Tags,
  Trash2,
  Volume1,
  Volume2,
  VolumeX,
  Wrench,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { useDesktopLyricsWindow } from "../features/lyrics/useDesktopLyricsWindow";
import { compressionProgress } from "../features/compression/compressionProgress";
import { useAudioCompression } from "../features/compression/useAudioCompression";
import { useFfmpegDependency } from "../features/compression/useFfmpegDependency";
import { useLibrary } from "../features/library/useLibrary";
import { useTrackDetails } from "../features/metadata/useTrackDetails";
import { useTrackSummaries } from "../features/metadata/useTrackSummaries";
import { showAudioCompressionWindow } from "../shared/bridge/compressionWindow";
import { usePlaybackController } from "../features/playback/usePlaybackController";
import { usePlaybackShortcuts } from "../features/playback/usePlaybackShortcuts";
import { useSeekTransaction } from "../features/playback/useSeekTransaction";
import { useMainWindowLayout } from "../features/window/useMainWindowLayout";
import { useApplicationLifetime } from "../features/window/useApplicationLifetime";
import { useApplicationUpdate } from "../features/update/useApplicationUpdate";
import { isTauriRuntime } from "../shared/bridge/tauri";
import type {
  DefaultPlaylistItem,
  DefaultPlaylistSnapshot,
  PlaylistItem,
  PlaylistSummary,
} from "../shared/model/library";
import type { PlaybackSnapshot } from "../shared/model/playback";
import type { LyricsSnapshot } from "../shared/model/lyrics";
import type { TrackDetails } from "../shared/model/metadata";
import { fileNameFromPath, formatBytes, formatDuration, formatSampleRate } from "../shared/utils/format";
import { playlistDropPosition } from "../shared/ui/playlistDropPosition";
import { listInsertionPositionAtY, usePointerReorder } from "../shared/ui/usePointerReorder";
import { scrollViewportAtPointer, type ScrollAxis } from "../shared/ui/edgeAutoScroll";
import {
  PlaylistTrackList,
  type PlaylistTrackLocateRequest,
} from "../shared/ui/PlaylistTrackList";
import type { PlaylistFolderState } from "../shared/ui/playlistTree";
import { AddMediaMenu } from "../shared/ui/AddMediaMenu";
import {
  AppContextMenu,
  closeActiveContextMenu,
  type AppContextMenuItem,
} from "../shared/ui/AppContextMenu";
import { WindowTitleBar } from "../shared/ui/WindowTitleBar";
import { CompactTopNavigation, type CompactNavigationSelection } from "../shared/ui/CompactTopNavigation";
import { OverflowMarquee } from "../shared/ui/OverflowMarquee";
import {
  TransientNotice,
  type TransientNoticeMessage,
  type TransientNoticeTone,
} from "../shared/ui/TransientNotice";
import { AudioFileInfoDialog } from "./AudioFileInfoDialog";
import { usePreferences } from "./preferences";
import {
  adjacentFullPlayerPage,
  createFullPlayerPagingState,
  fullPlayerPages,
  reconcileFullPlayerPaging,
  selectFullPlayerPage,
  type FullPlayerPage,
} from "./fullPlayerPaging";
import artworkPlaceholder from "../../assets/resona-default-artwork.svg";

type Selection = CompactNavigationSelection;

type PlaylistDialog =
  | { kind: "clear"; playlistId: number | null }
  | { kind: "rename"; name: string; playlistId: number };

let startupUpdateCheckStarted = false;
const ApplicationUpdateDialog = lazy(() => import("./ApplicationUpdateDialog"));

type DropTarget =
  | { kind: "default" }
  | { kind: "default-track-gap"; position: number }
  | { kind: "playlist"; playlistId: number }
  | { kind: "playlist-gap"; position: number }
  | { kind: "track-gap"; playlistId: number; position: number };

export default function App() {
  const { t } = useTranslation();
  const fileImport = useFileImportActivity();
  const playback = usePlaybackController(fileImport);
  const library = useLibrary(fileImport);
  const desktopLyrics = useDesktopLyricsWindow();
  const applicationLifetime = useApplicationLifetime();
  const applicationUpdate = useApplicationUpdate();
  const { desktopLyrics: lyricsPreferences } = usePreferences();
  const mainWindow = useMainWindowLayout();
  const [selection, setSelection] = useState<Selection>({ kind: "default" });
  const [createPlaylistOpen, setCreatePlaylistOpen] = useState(false);
  const [playlistDialog, setPlaylistDialog] = useState<PlaylistDialog | null>(null);
  const [playlistDialogOpen, setPlaylistDialogOpen] = useState(false);
  const [rememberCloseDecision, setRememberCloseDecision] = useState(false);
  const [playlistName, setPlaylistName] = useState("");
  const [dropTarget, setDropTarget] = useState<DropTarget | null>(null);
  const [externalDragActive, setExternalDragActive] = useState(false);
  const [playerExpanded, setPlayerExpanded] = useState(false);
  const [updateDialogOpen, setUpdateDialogOpen] = useState(false);
  const [updateDialogMounted, setUpdateDialogMounted] = useState(false);
  const [notice, setNotice] = useState<TransientNoticeMessage | null>(null);
  const [fileInfoPath, setFileInfoPath] = useState<string | null>(null);
  const [playlistFolderStates, setPlaylistFolderStates] = useState<Map<string, PlaylistFolderState>>(
    () => new Map(),
  );
  const [playlistLocateRequest, setPlaylistLocateRequest] = useState<(
    PlaylistTrackLocateRequest & { treeKey: string }
  ) | null>(null);
  const playlistLocateRequestIdRef = useRef(0);
  const noticeIdRef = useRef(0);
  const dropActionsRef = useRef({ library, playback, t, fileImport });
  const autoLyricsPathRef = useRef<string | null>(null);
  dropActionsRef.current = { library, playback, t, fileImport };

  const openUpdateDialog = useCallback(() => {
    setUpdateDialogMounted(true);
    setUpdateDialogOpen(true);
  }, []);
  const publishNotice = useCallback((message: string, tone: TransientNoticeTone = "error") => {
    noticeIdRef.current += 1;
    setNotice({ id: noticeIdRef.current, message, tone });
  }, []);
  const dismissNotice = useCallback(() => setNotice(null), []);

  useEffect(() => {
    if (applicationLifetime.closePromptOpen) setRememberCloseDecision(false);
  }, [applicationLifetime.closePromptOpen]);

  useLayoutEffect(() => {
    if (applicationLifetime.closePromptOpen || applicationLifetime.exitConfirmationOpen) {
      closeActiveContextMenu();
    }
  }, [applicationLifetime.closePromptOpen, applicationLifetime.exitConfirmationOpen]);

  useEffect(() => {
    if (!applicationUpdate.snapshot.supported) return;
    let timer = 0;
    const frame = window.requestAnimationFrame(() => {
      if (startupUpdateCheckStarted) return;
      startupUpdateCheckStarted = true;
      timer = window.setTimeout(() => {
        void applicationUpdate.check({ silent: true }).then((release) => {
          if (release) openUpdateDialog();
        });
      }, 600);
    });
    return () => {
      window.cancelAnimationFrame(frame);
      window.clearTimeout(timer);
    };
  }, [applicationUpdate.check, applicationUpdate.snapshot.supported, openUpdateDialog]);

  const rejectedImportCount = library.rejectedCount + playback.defaultRejectedCount;
  const rejectedImportReasons = useMemo(() => [...new Set([
    ...library.rejectedPaths,
    ...playback.defaultRejectedPaths,
  ].map(({ reason }) => t(`import.reasons.${reason}`)))].join(t("import.reasonSeparator")), [
    library.rejectedPaths,
    playback.defaultRejectedPaths,
    t,
  ]);
  const dismissImportNotice = useCallback(() => {
    library.dismissRejected();
    playback.dismissDefaultRejected();
  }, [library.dismissRejected, playback.dismissDefaultRejected]);
  useEffect(() => {
    if (rejectedImportCount <= 0) return;
    publishNotice(
      t("import.rejected", { count: rejectedImportCount, reasons: rejectedImportReasons }),
      "warning",
    );
    dismissImportNotice();
  }, [
    dismissImportNotice,
    publishNotice,
    rejectedImportCount,
    rejectedImportReasons,
    t,
  ]);

  useEffect(() => {
    if (playback.directoryWarning) publishNotice(t(`playback.directoryWarnings.${playback.directoryWarning}`), "warning");
  }, [playback.directoryWarning, playback.openSequence, publishNotice, t]);

  const playbackFailure = playback.snapshot.error ?? playback.refreshError;
  useEffect(() => {
    if (playbackFailure) publishNotice(localizeFailure(playbackFailure, t));
  }, [playbackFailure, publishNotice, t]);

  useEffect(() => {
    if (library.error) publishNotice(library.error.code
      ? t(`errors.${library.error.code}`, { defaultValue: library.error.message }) : library.error.message);
  }, [library.error, publishNotice, t]);

  useEffect(() => {
    if (mainWindow.error) publishNotice(mainWindow.error.message);
  }, [mainWindow.error, publishNotice]);

  const currentPosition = useMemo(() => playback.snapshot.queue.findIndex(
    (item) => item.id === playback.snapshot.currentItemId,
  ), [playback.snapshot.queue, playback.snapshot.currentItemId]);
  const visibleActive = playback.snapshot.status === "playing" || playback.snapshot.status === "paused"
    ? playback.activePlaylist : null;
  const hasCurrentTrack = playback.snapshot.currentItemId !== null
    && playback.selectedPath !== null;
  const currentTitle = useMemo(
    () => playback.currentItem?.displayName
      || fileNameFromPath(playback.selectedPath)
      || t("playback.noTrack"),
    [playback.currentItem?.displayName, playback.selectedPath, t],
  );
  const trackDetails = useTrackDetails(playback.selectedPath);
  const runSeek = useCallback(
    (positionMs: number) => playback.run("seek_playback", { positionMs }),
    [playback.run],
  );
  const seek = useSeekTransaction(playback.snapshot.positionMs, runSeek,
    playback.snapshot.status === "playing" || playback.snapshot.status === "paused" ? playback.snapshot.currentItemId : null);
  const shortcuts = usePlaybackShortcuts({
    blocked: playback.dialogOpen || seek.dragging || createPlaylistOpen || playlistDialogOpen || updateDialogOpen || Boolean(fileInfoPath) || applicationLifetime.closePromptOpen || applicationLifetime.exitConfirmationOpen,
    run: (action, steps) => playback.run("control_playback", { action, steps }),
    onResult: (action, result) => {
      if (action === "seek_backward" || action === "seek_forward") seek.acceptControlPosition(result.positionMs);
    },
  });
  const volumeFeedback = shortcuts.feedback?.action.startsWith("volume_") ? shortcuts.feedback.id : 0;
  const compact = mainWindow.snapshot.layoutMode === "compact";

  useEffect(() => {
    if (!hasCurrentTrack) setPlayerExpanded(false);
  }, [hasCurrentTrack]);

  useEffect(() => {
    const path = playback.selectedPath;
    if (!isTauriRuntime() || !desktopLyrics.snapshot.supported || !lyricsPreferences.enabled || !hasCurrentTrack || !path) {
      if (!path) autoLyricsPathRef.current = null;
      return;
    }
    if (autoLyricsPathRef.current === path || desktopLyrics.snapshot.visible) return;
    autoLyricsPathRef.current = path;
    void desktopLyrics.run("show_desktop_lyrics_window", { fontSize: lyricsPreferences.fontSize });
  }, [desktopLyrics, hasCurrentTrack, lyricsPreferences.enabled, lyricsPreferences.fontSize, playback.selectedPath]);

  useEffect(() => {
    if (playback.openSequence > 0) setSelection({ kind: "default" });
  }, [playback.openSequence]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen("resona://open-settings", () => {
      setPlayerExpanded(false);
      setSelection({ kind: "settings" });
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    const suppressBrowserMenu = (event: MouseEvent) => {
      const target = event.target;
      if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement || (target instanceof HTMLElement && target.isContentEditable)) return;
      event.preventDefault();
    };
    window.addEventListener("contextmenu", suppressBrowserMenu);
    return () => window.removeEventListener("contextmenu", suppressBrowserMenu);
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlistenDrop: (() => void) | undefined;
    let edgeScrollFrame: number | null = null;
    let dragPointer: { x: number; y: number } | null = null;
    const stopEdgeScroll = () => {
      dragPointer = null;
      if (edgeScrollFrame !== null) {
        window.cancelAnimationFrame(edgeScrollFrame);
        edgeScrollFrame = null;
      }
    };
    const updateDropTarget = (clientX: number, clientY: number) => {
      const target = dropTargetAtPosition(clientX, clientY);
      setDropTarget((current) => dropTargetsEqual(current, target) ? current : target);
    };
    const scheduleEdgeScroll = () => {
      if (edgeScrollFrame !== null) return;
      const tick = () => {
        edgeScrollFrame = null;
        if (!dragPointer) return;
        const scrollTarget = dragScrollTargetAtPosition(dragPointer.x, dragPointer.y);
        if (!scrollTarget) return;
        if (!scrollViewportAtPointer(
          scrollTarget.viewport,
          scrollTarget.axis,
          dragPointer.x,
          dragPointer.y,
        )) return;
        updateDropTarget(dragPointer.x, dragPointer.y);
        edgeScrollFrame = window.requestAnimationFrame(tick);
      };
      edgeScrollFrame = window.requestAnimationFrame(tick);
    };
    void onFileDragDropEvent((event) => {
      if (event.payload.type === "leave") {
        stopEdgeScroll();
        setDropTarget(null);
        setExternalDragActive(false);
        return;
      }
      if (dropActionsRef.current.fileImport.busy) {
        stopEdgeScroll(); setDropTarget(null); setExternalDragActive(false); return;
      }
      const clientX = event.payload.position.x;
      const clientY = event.payload.position.y;
      const target = dropTargetAtPosition(clientX, clientY);
      if (event.payload.type === "enter" || event.payload.type === "over") {
        dragPointer = { x: clientX, y: clientY };
        setExternalDragActive(true);
        setDropTarget((current) => dropTargetsEqual(current, target) ? current : target);
        scheduleEdgeScroll();
        return;
      }
      stopEdgeScroll();
      setDropTarget(null);
      setExternalDragActive(false);
      if (!target || event.payload.paths.length === 0) return;
      const { library: actions, playback: playbackActions, t: translate } = dropActionsRef.current;
      if (target.kind === "default" || target.kind === "default-track-gap") {
        const position = target.kind === "default-track-gap" ? target.position : null;
        void playbackActions.addDefaultItems(event.payload.paths, position).then((result) => {
          if (result) setSelection({ kind: "default" });
        });
      } else if (target.kind === "playlist-gap") {
        void actions.createPlaylist({
          ensureUniqueName: true,
          name: translate("library.untitled"),
          paths: event.payload.paths,
          position: target.position,
          requireItems: true,
        }).then((result) => {
          if (!result) return;
          setSelection({ kind: "user", playlistId: result.playlist.id });
        });
      } else {
        const position = target.kind === "track-gap" ? target.position : null;
        void actions.addItems(target.playlistId, event.payload.paths, position).then((result) => {
          if (!result) return;
          actions.selectImportedPlaylist(result.playlist.id, result.items);
          setSelection({ kind: "user", playlistId: result.playlist.id });
          void playbackActions.refresh();
        });
      }
    }).then((stop) => {
      if (disposed) stop();
      else unlistenDrop = stop;
    }).catch((error) => {
      console.error("Unable to listen for native file drops", error);
    });
    return () => {
      disposed = true;
      stopEdgeScroll();
      unlistenDrop?.();
    };
  }, []);

  const selectUserPlaylist = useCallback((playlistId: number) => {
    setSelection({ kind: "user", playlistId });
    void library.selectPlaylist(playlistId);
  }, [library.selectPlaylist]);
  const openCreatePlaylist = useCallback(() => {
    setPlaylistName("");
    setCreatePlaylistOpen(true);
  }, []);
  const selectNavigation = useCallback((next: Selection) => {
    setPlayerExpanded(false);
    if (next.kind === "user") selectUserPlaylist(next.playlistId);
    else setSelection(next);
  }, [selectUserPlaylist]);

  const updatePlaylistFolderState = useCallback((treeKey: string, state: PlaylistFolderState) => {
    setPlaylistFolderStates((current) => {
      const next = new Map(current);
      next.set(treeKey, state);
      return next;
    });
  }, []);
  const updateDefaultFolderState = useCallback((state: PlaylistFolderState) => {
    updatePlaylistFolderState("default", state);
  }, [updatePlaylistFolderState]);
  const selectedPlaylistTreeKey = selection.kind === "user" ? `playlist-${selection.playlistId}` : null;
  const updateSelectedFolderState = useCallback((state: PlaylistFolderState) => {
    if (selectedPlaylistTreeKey) updatePlaylistFolderState(selectedPlaylistTreeKey, state);
  }, [selectedPlaylistTreeKey, updatePlaylistFolderState]);
  const handleLocateRequest = useCallback((requestId: number) => {
    setPlaylistLocateRequest((current) => current?.id === requestId ? null : current);
  }, []);
  const locateCurrentTrack = useCallback(() => {
    const active = playback.activePlaylist;
    const path = playback.selectedPath;
    if (!active || !path || currentPosition < 0) return;
    const treeKey = active.kind === "default" ? "default" : `playlist-${active.playlistId}`;
    setPlayerExpanded(false);
    if (active.kind === "user" && active.playlistId !== null) {
      selectUserPlaylist(active.playlistId);
    } else {
      setSelection({ kind: "default" });
    }
    playlistLocateRequestIdRef.current += 1;
    setPlaylistLocateRequest({
      id: playlistLocateRequestIdRef.current,
      position: currentPosition,
      path,
      cue: playback.currentItem?.cue ?? null,
      treeKey,
    });
  }, [currentPosition, playback.activePlaylist, playback.currentItem?.cue, playback.selectedPath, selectUserPlaylist]);

  const closePlayer = useCallback(() => setPlayerExpanded(false), []);
  const togglePlayer = useCallback(() => setPlayerExpanded((value) => !value), []);
  const selectedUserId = selection.kind === "user" ? selection.playlistId : null;
  const addUserFiles = useCallback(() => {
    if (selectedUserId === null) return;
    void library.chooseAndAddItems(selectedUserId).then((result) => {
      if (result) void playback.refresh();
    });
  }, [library.chooseAndAddItems, playback.refresh, selectedUserId]);
  const addUserFolders = useCallback(() => {
    if (selectedUserId === null) return;
    void library.chooseAndAddFolders(selectedUserId).then((result) => {
      if (result) void playback.refresh();
    });
  }, [library.chooseAndAddFolders, playback.refresh, selectedUserId]);
  const deleteUserPlaylist = useCallback((playlistId: number) => {
    void library.deletePlaylist(playlistId).then(async (deleted) => {
      if (!deleted) return;
      await Promise.all([playback.refresh(), playback.reloadDefaultPlaylist()]);
      setSelection((current) => current.kind === "user" && current.playlistId === playlistId ? { kind: "default" } : current);
    });
  }, [library.deletePlaylist, playback.refresh, playback.reloadDefaultPlaylist]);
  const deleteOtherUserPlaylists = useCallback((keepId: number | null) => {
    void library.deleteOtherPlaylists(keepId).then(async (deleted) => {
      if (!deleted) return;
      await Promise.all([playback.refresh(), playback.reloadDefaultPlaylist()]);
      if (keepId === null) setSelection({ kind: "default" });
      else selectUserPlaylist(keepId);
    });
  }, [library.deleteOtherPlaylists, playback.refresh, playback.reloadDefaultPlaylist, selectUserPlaylist]);
  const moveUserItem = useCallback((itemId: number, toPosition: number) => {
    if (selectedUserId === null) return;
    void library.moveItem(selectedUserId, itemId, toPosition).then((moved) => {
      if (moved) void playback.refresh();
    });
  }, [library.moveItem, playback.refresh, selectedUserId]);
  const playUserItem = useCallback((itemId: number) => {
    if (selectedUserId !== null) {
      void playback.playUserPlaylistItem(selectedUserId, itemId, library.selectedItems);
    }
  }, [library.selectedItems, playback.playUserPlaylistItem, selectedUserId]);
  const removeUserItems = useCallback((itemIds: number[]) => {
    if (selectedUserId === null) return;
    void library.removeItems(selectedUserId, itemIds).then((removed) => {
      if (removed) void playback.refresh();
    });
  }, [library.removeItems, playback.refresh, selectedUserId]);
  const clearUserItems = useCallback(() => {
    if (selectedUserId === null) return;
    setPlaylistDialog({ kind: "clear", playlistId: selectedUserId });
    setPlaylistDialogOpen(true);
  }, [selectedUserId]);
  const clearDefaultItems = useCallback(() => {
    setPlaylistDialog({ kind: "clear", playlistId: null });
    setPlaylistDialogOpen(true);
  }, []);
  const renameUserPlaylist = useCallback((name: string) => selectedUserId === null
    ? Promise.resolve(false)
    : library.renamePlaylist(selectedUserId, name), [library.renamePlaylist, selectedUserId]);
  const renamePlaylistById = useCallback((playlistId: number, name: string) => {
    void library.renamePlaylist(playlistId, name);
  }, [library.renamePlaylist]);
  const requestRenamePlaylist = useCallback((playlistId: number) => {
    const playlist = library.playlists.find((candidate) => candidate.id === playlistId);
    if (!playlist) return;
    setPlaylistDialog({ kind: "rename", name: playlist.name, playlistId });
    setPlaylistDialogOpen(true);
  }, [library.playlists]);
  const refreshOutputs = useCallback(() => {
    void playback.run("refresh_output_devices");
  }, [playback.run]);
  const selectOutput = useCallback((deviceId: string | null) => {
    void playback.run("select_output_device", { deviceId });
  }, [playback.run]);

  const selectedPlaylist = selection.kind === "user"
    ? library.playlists.find((playlist) => playlist.id === selection.playlistId) ?? null
    : null;
  const sidebar = (
    <MemoSidebar
      activePlaylist={visibleActive}
      dropTarget={dropTarget}
      externalDragActive={externalDragActive}
      moveDisabled={library.loading}
      onCreate={openCreatePlaylist}
      onClearDefault={clearDefaultItems}
      onDeleteOtherPlaylists={deleteOtherUserPlaylists}
      onDeletePlaylist={deleteUserPlaylist}
      onMovePlaylist={library.movePlaylist}
      onRenamePlaylist={requestRenamePlaylist}
      onSelect={selectNavigation}
      playlists={library.playlists}
      selection={selection}
    />
  );
  return (
    <main className="app-shell" data-playback={playback.snapshot.status} data-layout={mainWindow.snapshot.layoutMode}>
      <WindowTitleBar compact={compact} selection={selection.kind} onNavigate={(kind) => selectNavigation({ kind })} />
      {compact ? (
        <>
          <CompactTopNavigation
            activePlaylist={visibleActive}
            defaultDropActive={dropTarget?.kind === "default"}
            dropPlaylistId={dropTarget?.kind === "playlist" ? dropTarget.playlistId : null}
            dropPlaylistPosition={dropTarget?.kind === "playlist-gap" ? dropTarget.position : null}
            externalDragActive={externalDragActive}
            moveDisabled={library.loading}
            onClearDefault={clearDefaultItems}
            onCreatePlaylist={openCreatePlaylist}
            onDeleteOtherPlaylists={deleteOtherUserPlaylists}
            onDeletePlaylist={deleteUserPlaylist}
            onMovePlaylist={library.movePlaylist}
            onRenamePlaylist={requestRenamePlaylist}
            onSelect={selectNavigation}
            playlists={library.playlists}
            selection={selection}
          />
        </>
      ) : sidebar}

      <section className="main-region" data-importing={fileImport.showStatus || undefined} data-player-expanded={playerExpanded || undefined}>
        {externalDragActive && !fileImport.busy && <div className="file-drop-status" role="status" aria-live="polite">
          {dropTarget?.kind === "playlist-gap" ? t("library.dropCreate")
            : dropTarget ? t("library.dropAppend", { name:
              dropTarget.kind === "default" || dropTarget.kind === "default-track-gap"
                ? t("library.default")
                : library.playlists.find((playlist) => playlist.id === dropTarget.playlistId)?.name ?? "",
            }) : t("library.dropChoose")}
        </div>}
        {fileImport.showStatus && <div className="file-import-status" role="status" aria-live="polite">
          <Loader size="xs" /><Text size="sm">{t("library.importing")}</Text>
        </div>}
        {playerExpanded && hasCurrentTrack ? (
          <MemoFullPlayerView
            compact={compact}
            details={trackDetails.details}
            error={trackDetails.error}
            loading={trackDetails.loading}
            lyrics={playback.lyrics}
            onSeek={seek.requestSeek}
            onClose={closePlayer}
            output={playback.snapshot.output}
            seekable={playback.snapshot.seekable && (playback.snapshot.status === "playing" || playback.snapshot.status === "paused")}
            title={currentTitle}
            cue={playback.currentItem?.cue ?? null}
            trackKey={playback.selectedPath}
          />
        ) : (
          <section className="content-viewport">
          <div className="view-transition" key={`${selection.kind}-${selectedPlaylist?.id ?? ""}`}>
            {selection.kind === "default" && (
              <MemoDefaultPlaylistView
                busy={playback.busy || fileImport.busy}
                currentPosition={visibleActive?.kind === "default" ? currentPosition : -1}
                dropTarget={dropTarget}
                folderState={playlistFolderStates.get("default")}
                items={playback.defaultPlaylist.items}
                locateRequest={playlistLocateRequest?.treeKey === "default" ? playlistLocateRequest : null}
                onAddFiles={playback.chooseAndAddDefaultFiles}
                onAddFolders={playback.chooseAndAddDefaultFolders}
                onPlay={playback.playDefaultItem}
                onClear={clearDefaultItems}
                onFolderStateChange={updateDefaultFolderState}
                onLocateHandled={handleLocateRequest}
                onMove={playback.moveDefaultItem}
                onRemove={playback.removeDefaultItems}
                onShowInfo={setFileInfoPath}
                sourceDirectory={playback.defaultPlaylist.sourceDirectory}
              />
            )}
            {selection.kind === "user" && (
              <MemoUserPlaylistView
                busy={playback.busy || library.loading || library.mutating || fileImport.busy}
                currentPosition={visibleActive?.kind === "user" && visibleActive.playlistId === selectedUserId ? currentPosition : -1}
                dropTarget={dropTarget}
                externalDragActive={externalDragActive}
                folderState={selectedPlaylistTreeKey ? playlistFolderStates.get(selectedPlaylistTreeKey) : undefined}
                items={library.selectedItems}
                itemsLoading={library.itemsLoading}
                locateRequest={playlistLocateRequest?.treeKey === selectedPlaylistTreeKey ? playlistLocateRequest : null}
                onAddFiles={addUserFiles}
                onAddFolders={addUserFolders}
                onMove={moveUserItem}
                onPlay={playUserItem}
                onClear={clearUserItems}
                onFolderStateChange={updateSelectedFolderState}
                onLocateHandled={handleLocateRequest}
                onRemove={removeUserItems}
                onRename={renameUserPlaylist}
                onShowInfo={setFileInfoPath}
                playlist={selectedPlaylist}
              />
            )}
            {selection.kind === "tools" && <MemoToolsView onNotify={publishNotice} />}
            {selection.kind === "settings" && (
              <MemoSettingsView
                applicationLifetime={applicationLifetime}
                applicationUpdate={applicationUpdate}
                busy={playback.busy}
                desktopLyrics={desktopLyrics}
                layoutBusy={mainWindow.busy}
                layoutMode={mainWindow.snapshot.layoutMode}
                onRefresh={refreshOutputs}
                onOpenUpdate={openUpdateDialog}
                onSetLayoutMode={mainWindow.setLayoutMode}
                onSelectOutput={selectOutput}
                output={playback.snapshot.output}
              />
            )}
          </div>
          </section>
        )}

        <TransientNotice
          closeLabel={t("common.close")}
          notice={notice}
          onDismiss={dismissNotice}
        />
      </section>

      <PlayerBar
        volumeFeedback={volumeFeedback}
        busy={playback.busy}
        desktopLyrics={desktopLyrics}
        details={trackDetails.details}
        hasCurrentTrack={hasCurrentTrack}
        expanded={playerExpanded}
        canLocateCurrentTrack={Boolean(visibleActive && hasCurrentTrack)}
        onLocateCurrentTrack={locateCurrentTrack}
        onToggleExpanded={togglePlayer}
        onRun={playback.run}
        seek={seek}
        snapshot={playback.snapshot}
        title={currentTitle}
        compact={compact}
      />

      <Modal
        centered
        onClose={() => setCreatePlaylistOpen(false)}
        opened={createPlaylistOpen}
        title={t("library.create")}
      >
        <Stack>
          <TextInput
            autoFocus
            label={t("library.name")}
            onChange={(event) => setPlaylistName(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
              event.preventDefault();
              const name = playlistName.trim();
              if (!name || library.loading || fileImport.busy) return;
              void library.createPlaylist({ name }).then((result) => {
                if (!result) return;
                setSelection({ kind: "user", playlistId: result.playlist.id });
                setCreatePlaylistOpen(false);
              });
            }}
            value={playlistName}
          />
          <Group justify="flex-end">
            <Button onClick={() => setCreatePlaylistOpen(false)} variant="default">
              {t("common.cancel")}
            </Button>
            <Button
              disabled={!playlistName.trim() || library.loading || fileImport.busy}
              loading={library.loading}
              onClick={() => {
                const name = playlistName.trim();
                if (!name) return;
                void library.createPlaylist({ name }).then((result) => {
                  if (!result) return;
                  setSelection({ kind: "user", playlistId: result.playlist.id });
                  setCreatePlaylistOpen(false);
                });
              }}
            >
              {t("common.create")}
            </Button>
          </Group>
        </Stack>
      </Modal>
      <Modal
        centered
        onClose={() => setPlaylistDialogOpen(false)}
        onExitTransitionEnd={() => setPlaylistDialog(null)}
        opened={playlistDialogOpen}
        title={playlistDialog?.kind === "rename" ? t("library.rename") : t("library.clearTitle")}
      >
        {playlistDialog?.kind === "rename" ? (
          <Stack>
            <TextInput
              data-autofocus
              label={t("library.name")}
              onChange={(event) => setPlaylistDialog({
                ...playlistDialog,
                name: event.currentTarget.value,
              })}
              onKeyDown={(event) => {
                if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
                event.preventDefault();
                const name = playlistDialog.name.trim();
                if (!name) return;
                renamePlaylistById(playlistDialog.playlistId, name);
                setPlaylistDialogOpen(false);
              }}
              value={playlistDialog.name}
            />
            <Group justify="flex-end">
              <Button onClick={() => setPlaylistDialogOpen(false)} variant="default">
                {t("common.cancel")}
              </Button>
              <Button
                disabled={!playlistDialog.name.trim()}
                onClick={() => {
                  const name = playlistDialog.name.trim();
                  if (!name) return;
                  renamePlaylistById(playlistDialog.playlistId, name);
                  setPlaylistDialogOpen(false);
                }}
              >
                {t("common.save")}
              </Button>
            </Group>
          </Stack>
        ) : playlistDialog?.kind === "clear" ? (
          <Stack>
            <Text c="dimmed" size="sm">{t("library.clearConfirm")}</Text>
            <Group justify="flex-end">
              <Button onClick={() => setPlaylistDialogOpen(false)} variant="default">
                {t("common.cancel")}
              </Button>
              <Button color="red" onClick={() => {
                const playlistId = playlistDialog.playlistId;
                setPlaylistDialogOpen(false);
                if (playlistId === null) {
                  void playback.clearDefaultPlaylist();
                } else {
                  void library.clearItems(playlistId).then((cleared) => {
                    if (cleared) void playback.refresh();
                  });
                }
              }}>
                {t("common.clear")}
              </Button>
            </Group>
          </Stack>
        ) : null}
      </Modal>
      <Modal
        centered
        closeOnClickOutside={false}
        closeOnEscape={!applicationLifetime.pending}
        withCloseButton={!applicationLifetime.pending}
        onClose={applicationLifetime.dismissClosePrompt}
        opened={applicationLifetime.closePromptOpen}
        title={t("lifetime.closeTitle")}
      >
        <Stack>
          <Text c="dimmed" size="sm">{t("lifetime.closeBody")}</Text>
          <Switch
            disabled={applicationLifetime.pending}
            checked={rememberCloseDecision}
            label={t("lifetime.remember")}
            onChange={(event) => setRememberCloseDecision(event.currentTarget.checked)}
          />
          {applicationLifetime.error && (
            <Text c="red" role="alert" size="xs">{applicationLifetime.error}</Text>
          )}
          <Group justify="flex-end">
            <Button
              disabled={applicationLifetime.pending}
              onClick={() => void applicationLifetime.resolveClose(
                "hide_to_tray",
                rememberCloseDecision,
              )}
              variant="default"
              data-autofocus
            >
              {t("lifetime.hideToTray")}
            </Button>
            <Button
              color="red"
              disabled={applicationLifetime.pending}
              onClick={() => void applicationLifetime.resolveClose(
                "exit",
                rememberCloseDecision,
              )}
            >
              {t("lifetime.exit")}
            </Button>
          </Group>
        </Stack>
      </Modal>
      <Modal
        centered
        closeOnClickOutside={false}
        closeOnEscape={!applicationLifetime.pending}
        withCloseButton={!applicationLifetime.pending}
        onClose={applicationLifetime.dismissExitConfirmation}
        opened={applicationLifetime.exitConfirmationOpen}
        title={t("lifetime.activeWorkTitle")}
      >
        <Stack>
          <Text c="dimmed" size="sm">{t("lifetime.activeWorkBody")}</Text>
          {applicationLifetime.error && (
            <Text c="red" role="alert" size="xs">{applicationLifetime.error}</Text>
          )}
          <Group justify="flex-end">
            <Button
              data-autofocus
              disabled={applicationLifetime.pending}
              onClick={applicationLifetime.dismissExitConfirmation}
              variant="default"
            >
              {t("lifetime.goBack")}
            </Button>
            <Button color="red" disabled={applicationLifetime.pending} onClick={() => void applicationLifetime.confirmExit()}>
              {t("lifetime.exitAnyway")}
            </Button>
          </Group>
        </Stack>
      </Modal>
      {updateDialogMounted && (
        <Suspense fallback={null}>
          <ApplicationUpdateDialog
            applicationUpdate={applicationUpdate}
            onClose={() => setUpdateDialogOpen(false)}
            opened={updateDialogOpen}
          />
        </Suspense>
      )}
      <AudioFileInfoDialog onClose={() => setFileInfoPath(null)} path={fileInfoPath} />
    </main>
  );
}

function Sidebar({
  activePlaylist,
  dropTarget,
  externalDragActive,
  moveDisabled,
  onCreate,
  onClearDefault,
  onDeleteOtherPlaylists,
  onDeletePlaylist,
  onMovePlaylist,
  onRenamePlaylist,
  onSelect,
  playlists,
  selection,
}: {
  activePlaylist: ReturnType<typeof usePlaybackController>["activePlaylist"];
  dropTarget: DropTarget | null;
  externalDragActive: boolean;
  moveDisabled: boolean;
  onCreate: () => void;
  onClearDefault: () => void;
  onDeleteOtherPlaylists: (keepId: number | null) => void;
  onDeletePlaylist: (playlistId: number) => void;
  onMovePlaylist: (playlistId: number, toPosition: number) => Promise<boolean>;
  onRenamePlaylist: (playlistId: number) => void;
  onSelect: (selection: Selection) => void;
  playlists: PlaylistSummary[];
  selection: Selection;
}) {
  const { t } = useTranslation();
  const playlistViewportRef = useRef<HTMLDivElement | null>(null);
  const reorder = usePointerReorder({
    axis: "vertical",
    disabled: externalDragActive || moveDisabled,
    items: playlists,
    onMove: (playlistId, toPosition) => void onMovePlaylist(playlistId, toPosition),
    scrollViewportRef: playlistViewportRef,
  });
  return (
    <aside className="sidebar">

      <nav className="sidebar-primary" aria-label={t("app.name")}>
        <div className="playlist-nav-heading">
          <Text c="dimmed" fw={650} size="xs">{t("nav.playlists")}</Text>
        </div>
        <PlaylistNavItem
          active={selection.kind === "default"}
          dropActive={dropTarget?.kind === "default"}
          label={t("library.default")}
          contextMenuItems={[
            {
              destructive: true,
              icon: Eraser,
              id: "clear",
              label: t("common.clear"),
              onSelect: onClearDefault,
            },
            {
              destructive: true,
              disabled: playlists.length === 0,
              dividerBefore: true,
              icon: ListX,
              id: "delete-others",
              label: t("library.closeOthers"),
              onSelect: () => onDeleteOtherPlaylists(null),
            },
          ]}
          order={1}
          playing={activePlaylist?.kind === "default"}
          onClick={() => onSelect({ kind: "default" })}
        />
        <ScrollArea
          className="playlist-nav-scroll"
          styles={{ content: { minHeight: "100%", display: "flex", flexDirection: "column" } }}
          data-drag-scroll-axis="vertical"
          data-playlist-drop-axis="vertical"
          data-drop-kind="playlist-gap"
          data-position={playlists.length}
          data-drop-active={externalDragActive && dropTarget?.kind === "playlist-gap" && dropTarget.position === playlists.length || undefined}
          scrollHideDelay={700}
          type="scroll"
          viewportRef={playlistViewportRef}
        >
          <div
            className="playlist-nav-list"
            data-external-drag={externalDragActive || undefined}
            data-internal-drag={reorder.draggedId !== null || undefined}
            ref={reorder.listRef}
          >
            <PlaylistGap active={dropTarget?.kind === "playlist-gap" && dropTarget.position === 0 || reorder.insertionPosition === 0} position={0} />
            {playlists.map((playlist, index) => (
              <div key={playlist.id}>
                <PlaylistNavItem
                  active={selection.kind === "user" && selection.playlistId === playlist.id}
                  moveDisabled={moveDisabled}
                  dragging={reorder.draggedId === playlist.id}
                  dropActive={dropTarget?.kind === "playlist" && dropTarget.playlistId === playlist.id}
                  contextMenuItems={[
                    {
                      disabled: playlist.position <= 0,
                      icon: ArrowUp,
                      id: "move-up",
                      label: t("library.moveUp"),
                      onSelect: () => void onMovePlaylist(playlist.id, playlist.position - 1),
                    },
                    {
                      disabled: playlist.position >= playlists.length - 1,
                      icon: ArrowDown,
                      id: "move-down",
                      label: t("library.moveDown"),
                      onSelect: () => void onMovePlaylist(playlist.id, playlist.position + 1),
                    },
                    {
                      dividerBefore: true,
                      icon: Pencil,
                      id: "rename",
                      label: t("library.rename"),
                      onSelect: () => onRenamePlaylist(playlist.id),
                    },
                    {
                      destructive: true,
                      disabled: playlists.length <= 1,
                      dividerBefore: true,
                      icon: ListX,
                      id: "delete-others",
                      label: t("library.closeOthers"),
                      onSelect: () => onDeleteOtherPlaylists(playlist.id),
                    },
                    {
                      destructive: true,
                      icon: Trash2,
                      id: "delete",
                      label: t("library.delete"),
                      onSelect: () => onDeletePlaylist(playlist.id),
                    },
                  ]}
                  label={playlist.name}
                  onClick={() => {
                    if (!reorder.consumeClick()) onSelect({ kind: "user", playlistId: playlist.id });
                  }}
                  onDelete={() => onDeletePlaylist(playlist.id)}
                  onPointerCancel={reorder.onPointerCancel}
                  onPointerDown={(event) => reorder.onPointerDown(event, playlist.id)}
                  onPointerMove={reorder.onPointerMove}
                  onPointerUp={reorder.onPointerUp}
                  order={index + 2}
                  playing={activePlaylist?.kind === "user" && activePlaylist.playlistId === playlist.id}
                  playlistId={playlist.id}
                  reorderPosition={index}
                />
                <PlaylistGap
                  active={dropTarget?.kind === "playlist-gap" && dropTarget.position === index + 1 || reorder.insertionPosition === index + 1}
                  position={index + 1}
                />
              </div>
            ))}
          </div>
          <div className="playlist-drop-blank" aria-hidden="true">
            <span>{externalDragActive && dropTarget?.kind === "playlist-gap" && dropTarget.position === playlists.length
              ? t("library.dropCreate") : null}</span>
          </div>
        </ScrollArea>
        <Button
          className="playlist-create-button"
          disabled={moveDisabled}
          leftSection={<Plus size={16} />}
          onClick={onCreate}
          variant="subtle"
        >{t("library.create")}</Button>
      </nav>
      <nav className="sidebar-nav-bottom">
        <NavButton
          active={selection.kind === "tools"}
          icon={<Wrench />}
          label={t("nav.tools")}
          onClick={() => onSelect({ kind: "tools" })}
        />
        <NavButton
          active={selection.kind === "settings"}
          icon={<Settings />}
          label={t("nav.settings")}
          onClick={() => onSelect({ kind: "settings" })}
        />
      </nav>
    </aside>
  );
}

function NavButton({ active, icon, label, onClick }: {
  active: boolean;
  icon: ReactNode;
  label: string;
  onClick: () => void;
}) {
  return (
    <UnstyledButton
      aria-current={active ? "page" : undefined}
      className="nav-button resona-active"
      data-active={active || undefined}
      onClick={onClick}
    >
      <span className="nav-icon">{icon}</span>
      <OverflowMarquee className="nav-label" text={label} />
    </UnstyledButton>
  );
}

function PlaylistNavItem({ moveDisabled, active, contextMenuItems, dragging, dropActive, label, onClick, onDelete, onPointerCancel, onPointerDown, onPointerMove, onPointerUp, order, playing, playlistId, reorderPosition }: {
  active: boolean;
  contextMenuItems: AppContextMenuItem[];
  dragging?: boolean;
  moveDisabled?: boolean;
  dropActive?: boolean;
  label: string;
  onClick: () => void;
  onDelete?: () => void;
  onPointerCancel?: (event: React.PointerEvent<HTMLElement>) => void;
  onPointerDown?: (event: React.PointerEvent<HTMLElement>) => void;
  onPointerMove?: (event: React.PointerEvent<HTMLElement>) => void;
  onPointerUp?: (event: React.PointerEvent<HTMLElement>) => void;
  order: number;
  playing?: boolean;
  playlistId?: number;
  reorderPosition?: number;
}) {
  const { t } = useTranslation();
  return (
    <div className="playlist-nav-item-wrap"
      data-drop-kind={playlistId === undefined ? "default" : "playlist"}
      data-playlist-id={playlistId}
    >
      <AppContextMenu items={contextMenuItems}>
        <UnstyledButton
        aria-current={active ? "page" : undefined}
        className="playlist-nav-item"
        data-active={active || undefined}
        data-dragging={dragging || undefined}
        data-drop-active={dropActive || undefined}
        data-drop-kind={playlistId === undefined ? "default" : "playlist"}
        data-playlist-id={playlistId}
        data-playing={playing || undefined}
        data-reorder-position={reorderPosition}
        onClick={onClick}
        onPointerCancel={onPointerCancel}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
      >
        <span className="nav-icon playlist-order-slot">{playing
          ? <span aria-label={t("playback.playing")} className="playlist-playing-indicator"><i /><i /><i /></span>
          : <span className="playlist-order">{order}</span>}
        </span>
        <OverflowMarquee className="nav-label" text={label} />
        </UnstyledButton>
      </AppContextMenu>
      {onDelete && <Hint label={t("library.delete")}><ActionIcon aria-label={t("library.delete")} className="playlist-nav-delete" disabled={moveDisabled} color="red" onClick={(event) => { event.stopPropagation(); onDelete(); }} size="sm" variant="subtle"><Trash2 size={14} /></ActionIcon></Hint>}
    </div>
  );
}

function PlaylistGap({ active, position }: { active: boolean; position: number }) {
  return (
    <div
      className="playlist-nav-gap"
      data-active={active || undefined}
      data-drop-kind="playlist-gap"
      data-position={position}
    >
      <span />
    </div>
  );
}

function DefaultPlaylistView({
  busy,
  currentPosition,
  dropTarget,
  folderState,
  items,
  locateRequest,
  onAddFiles,
  onAddFolders,
  onClear,
  onFolderStateChange,
  onLocateHandled,
  onMove,
  onPlay,
  onRemove,
  onShowInfo,
  sourceDirectory,
}: {
  busy: boolean;
  currentPosition: number;
  dropTarget: DropTarget | null;
  folderState: PlaylistFolderState | undefined;
  items: DefaultPlaylistItem[];
  locateRequest: PlaylistTrackLocateRequest | null;
  onAddFiles: () => Promise<void>;
  onAddFolders: () => Promise<void>;
  onClear: () => void;
  onFolderStateChange: (state: PlaylistFolderState) => void;
  onLocateHandled: (requestId: number) => void;
  onMove: (itemId: number, toPosition: number) => Promise<unknown>;
  onPlay: (itemId: number) => Promise<PlaybackSnapshot | null>;
  onRemove: (itemIds: number[]) => Promise<DefaultPlaylistSnapshot | null>;
  onShowInfo: (path: string) => void;
  sourceDirectory: string | null;
}) {
  const { t } = useTranslation();
  const trackViewportRef = useRef<HTMLDivElement | null>(null);
  const summaryPaths = useMemo(() => items.map((item) => item.path), [items]);
  const summaries = useTrackSummaries(summaryPaths);
  return (
    <div className="page-content list-page">
      <div className="playlist-detail-heading">
        <div className="path-heading">
          <Title order={2}>{t("library.default")}</Title>
          <OverflowMarquee
            className="path-heading-copy"
            observe={false}
            text={sourceDirectory ?? (items.length > 0
              ? t("library.multipleSources")
              : t("library.defaultEmptyHint"))}
          />
        </div>
        <AddMediaMenu
          buttonLabel={t("common.add")}
          disabled={busy}
          fileLabel={t("library.addFiles")}
          folderLabel={t("library.addFolder")}
          onAddFiles={() => void onAddFiles()}
          onAddFolders={() => void onAddFolders()}
        />
      </div>
      {items.length === 0 ? (
        <div
          className="default-playlist-drop"
          data-drop-active={dropTarget?.kind === "default" || undefined}
          data-drop-kind="default"
        >
          <EmptyView icon={<Disc3 />} label={t("library.defaultEmpty")} />
        </div>
      ) : (
        <ScrollArea
          className="track-scroll"
          data-drag-scroll-axis="vertical"
          data-drop-kind="default-track-list"
          scrollHideDelay={700}
          type="scroll"
          viewportRef={trackViewportRef}
        >
          <PlaylistTrackList
            busy={busy}
            currentPosition={currentPosition}
            externalInsertionPosition={dropTarget?.kind === "default-track-gap" ? dropTarget.position : null}
            folderState={folderState}
            items={items}
            locateRequest={locateRequest}
            onAddFiles={() => void onAddFiles()}
            onAddFolders={() => void onAddFolders()}
            onClear={onClear}
            onFolderStateChange={onFolderStateChange}
            onLocateHandled={onLocateHandled}
            onMove={(itemId, position) => void onMove(itemId, position)}
            onPlay={(itemId) => void onPlay(itemId)}
            onRemove={(itemIds) => void onRemove(itemIds)}
            onShowInfo={onShowInfo}
            scrollViewportRef={trackViewportRef}
            summaries={summaries}
            treeKey="default"
          />
        </ScrollArea>
      )}
    </div>
  );
}

function UserPlaylistView({
  busy,
  currentPosition,
  dropTarget,
  externalDragActive,
  folderState,
  items,
  itemsLoading,
  locateRequest,
  onAddFiles,
  onAddFolders,
  onMove,
  onPlay,
  onClear,
  onFolderStateChange,
  onLocateHandled,
  onRemove,
  onRename,
  onShowInfo,
  playlist,
}: {
  busy: boolean;
  currentPosition: number;
  dropTarget: DropTarget | null;
  externalDragActive: boolean;
  folderState: PlaylistFolderState | undefined;
  items: PlaylistItem[];
  itemsLoading: boolean;
  locateRequest: PlaylistTrackLocateRequest | null;
  onAddFiles: () => void;
  onAddFolders: () => void;
  onMove: (itemId: number, toPosition: number) => void;
  onPlay: (itemId: number) => void;
  onClear: () => void;
  onFolderStateChange: (state: PlaylistFolderState) => void;
  onLocateHandled: (requestId: number) => void;
  onRemove: (itemIds: number[]) => void;
  onRename: (name: string) => Promise<boolean>;
  onShowInfo: (path: string) => void;
  playlist: PlaylistSummary | null;
}) {
  const { t } = useTranslation();
  const [name, setName] = useState(playlist?.name ?? "");
  const renameRevision = useRef(0);
  const cancelRename = useRef(false);
  const trackViewportRef = useRef<HTMLDivElement | null>(null);
  const summaryPaths = useMemo(() => items.map((item) => item.path), [items]);
  const summaries = useTrackSummaries(summaryPaths);
  useEffect(() => {
    renameRevision.current++;
    setName(playlist?.name ?? "");
  }, [playlist?.id, playlist?.name]);
  useEffect(() => {
    if (!itemsLoading && items.length === 0 && locateRequest) onLocateHandled(locateRequest.id);
  }, [itemsLoading, items.length, locateRequest, onLocateHandled]);

  if (!playlist) return <EmptyView icon={<ListMusic />} label={t("library.selectPrompt")} />;
  return (
    <div className="page-content list-page">
      <div className="playlist-detail-heading">
        <TextInput
          aria-label={t("library.name")}
          className="playlist-name-input"
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing || !["Escape", "Enter"].includes(event.key)) return;
            event.preventDefault();
            cancelRename.current = event.key === "Escape";
            event.currentTarget.blur();
          }}
          onBlur={() => {
            const next = name.trim();
            const revision = ++renameRevision.current;
            if (cancelRename.current || !next || next === playlist.name) {
              cancelRename.current = false;
              setName(playlist.name);
              return;
            }
            setName(next);
            void onRename(next).then((saved) => {
              if (!saved && revision === renameRevision.current) setName(playlist.name);
            });
          }}
          onChange={(event) => { renameRevision.current++; setName(event.currentTarget.value); }}
          value={name}
        />
        <AddMediaMenu
          buttonLabel={t("common.add")}
          disabled={busy}
          fileLabel={t("library.addFiles")}
          folderLabel={t("library.addFolder")}
          onAddFiles={onAddFiles}
          onAddFolders={onAddFolders}
        />
      </div>
      {itemsLoading ? (
        <div className="center-state"><Loader size="sm" /></div>
      ) : items.length === 0 ? (
        <div
          className="playlist-empty-drop"
          data-active={dropTarget?.kind === "track-gap" || undefined}
          data-drop-kind="track-gap"
          data-playlist-id={playlist.id}
          data-position={0}
        >
          <EmptyView icon={<ListMusic />} label={t("library.itemsEmptyDrop")} />
        </div>
      ) : (
        <ScrollArea
          className="track-scroll"
          data-drag-scroll-axis="vertical"
          data-drop-kind="track-list"
          data-playlist-id={playlist.id}
          scrollHideDelay={700}
          type="scroll"
          viewportRef={trackViewportRef}
        >
          <div>
            <PlaylistTrackList
              busy={busy}
              currentPosition={currentPosition}
              externalInsertionPosition={externalDragActive && dropTarget?.kind === "track-gap" && dropTarget.playlistId === playlist.id
                ? dropTarget.position
                : null}
              folderState={folderState}
              items={items}
              locateRequest={locateRequest}
              onAddFiles={onAddFiles}
              onAddFolders={onAddFolders}
              onClear={onClear}
              onFolderStateChange={onFolderStateChange}
              onLocateHandled={onLocateHandled}
              onMove={onMove}
              onPlay={onPlay}
              onRemove={onRemove}
              onShowInfo={onShowInfo}
              scrollViewportRef={trackViewportRef}
              summaries={summaries}
              treeKey={`playlist-${playlist.id}`}
            />
          </div>
        </ScrollArea>
      )}
    </div>
  );
}

function ToolsView({ onNotify }: {
  onNotify: (message: string, tone?: TransientNoticeTone) => void;
}) {
  const { t } = useTranslation();
  const compression = useAudioCompression();
  const dependency = useFfmpegDependency();
  const [openError, setOpenError] = useState<string | null>(null);
  useEffect(() => {
    const error = openError || dependency.commandError;
    if (!error) return;
    onNotify(error);
    setOpenError(null);
    dependency.dismissCommandError();
  }, [dependency.commandError, dependency.dismissCommandError, onNotify, openError]);
  const running = compression.snapshot.status === "running" || compression.snapshot.status === "cancelling";
  const progress = compressionProgress(compression.snapshot).percent;
  const dependencyBusy = ["downloading", "installing", "cancelling"].includes(
    dependency.snapshot.status,
  );
  const dependencyProgress = dependency.snapshot.totalBytes
    ? (dependency.snapshot.downloadedBytes / dependency.snapshot.totalBytes) * 100
    : 0;
  const dependencyDetail = dependency.snapshot.status === "ready"
    ? t(dependency.snapshot.managedBySystem ? "tools.systemFfmpegReady" : "tools.ffmpegReady", {
        version: dependency.snapshot.version,
        size: formatBytes(dependency.snapshot.installedBytes),
      })
    : dependencyBusy
      ? t(`tools.ffmpegStatus.${dependency.snapshot.status}`, {
          downloaded: formatBytes(dependency.snapshot.downloadedBytes),
          total: dependency.snapshot.totalBytes
            ? formatBytes(dependency.snapshot.totalBytes)
            : t("tools.unknownSize"),
        })
      : dependency.snapshot.status === "checking"
        ? t("tools.ffmpegStatus.checking")
        : dependency.snapshot.status === "failed"
          ? dependency.snapshot.error?.message ?? t("tools.ffmpegStatus.failed")
          : t(dependency.snapshot.managedBySystem ? "tools.systemFfmpegRequired" : "tools.ffmpegRequired");
  return (
    <ScrollArea className="page-scroll" scrollHideDelay={700} type="scroll">
    <div className="page-content tools-page">
      <Title className="page-heading" order={2}>{t("tools.title")}</Title>
      <div className="tool-list">
        <Paper className="tool-row tool-entry">
          <ThemeIcon size={38} variant="light"><Wrench size={19} /></ThemeIcon>
          <div className="tool-entry-copy">
            <Text fw={600}>{t("tools.compression")}</Text>
            <Text c="dimmed" lineClamp={2} size="xs">{dependencyDetail}</Text>
            {dependencyBusy && (
              <Progress
                animated={dependency.snapshot.totalBytes === null}
                mt={7}
                size="xs"
                value={dependency.snapshot.totalBytes === null ? 100 : dependencyProgress}
              />
            )}
            {running && <Progress mt={7} size="xs" value={progress} />}
          </div>
          {dependency.snapshot.status === "ready" ? (
            <Button
              onClick={() => void showAudioCompressionWindow()
                .then(() => setOpenError(null))
                .catch((error) => setOpenError(String(error)))}
              size="xs"
              variant="light"
            >{t("common.launch")}</Button>
          ) : dependencyBusy ? (
            <Button
              disabled={dependency.snapshot.status === "cancelling"}
              onClick={() => void dependency.cancel()}
              size="xs"
              variant="subtle"
            >{t("common.cancel")}</Button>
          ) : dependency.snapshot.status === "checking" ? (
            <Loader size="sm" />
          ) : (
            <Button
              onClick={() => void dependency.install()}
              size="xs"
              variant="light"
            >{dependency.snapshot.managedBySystem
              ? t("tools.recheckFfmpeg")
              : dependency.snapshot.status === "failed"
              ? t("tools.retryFfmpeg")
              : t("tools.downloadFfmpeg")}</Button>
          )}
        </Paper>
        <Paper className="tool-row" data-deferred>
          <ThemeIcon color="gray" size={38} variant="light"><Tags size={19} /></ThemeIcon>
          <Text fw={600}>{t("tools.tagEditor")}</Text>
          <Badge color="gray" ml="auto" variant="light">{t("common.later")}</Badge>
        </Paper>
      </div>
    </div>
    </ScrollArea>
  );
}

function PlayerBar({ busy, canLocateCurrentTrack, compact, desktopLyrics, details, expanded, hasCurrentTrack, onLocateCurrentTrack, onRun, onToggleExpanded, seek, snapshot, title, volumeFeedback }: {
  volumeFeedback: number;
  busy: boolean;
  canLocateCurrentTrack: boolean;
  compact: boolean;
  desktopLyrics: ReturnType<typeof useDesktopLyricsWindow>;
  details: ReturnType<typeof useTrackDetails>["details"];
  expanded: boolean;
  hasCurrentTrack: boolean;
  onLocateCurrentTrack: () => void;
  onRun: ReturnType<typeof usePlaybackController>["run"];
  onToggleExpanded: () => void;
  seek: ReturnType<typeof useSeekTransaction>;
  snapshot: PlaybackSnapshot;
  title: string;
}) {
  const { t } = useTranslation();
  const [changingVolume, setChangingVolume] = useState(false);
  const [volume, setVolume] = useState(Math.round(snapshot.volume * 100));
  const queuedVolumeRef = useRef<number | null>(null);
  const volumeDrainRef = useRef<Promise<void> | null>(null);
  const volumeInteractionRef = useRef(0);
  useEffect(() => {
    if (!changingVolume) setVolume(Math.round(snapshot.volume * 100));
  }, [changingVolume, snapshot.volume]);

  const canControl = snapshot.status === "playing" || snapshot.status === "paused";
  const currentId = snapshot.currentItemId ?? snapshot.queue[0]?.id;
  const queueVolumeChange = useCallback((value: number) => {
    queuedVolumeRef.current = value;
    if (volumeDrainRef.current) return volumeDrainRef.current;

    const drain = (async () => {
      while (queuedVolumeRef.current !== null) {
        const next = queuedVolumeRef.current;
        queuedVolumeRef.current = null;
        await onRun("set_playback_volume", { volume: next / 100 });
      }
    })();
    volumeDrainRef.current = drain;
    void drain.finally(() => {
      if (volumeDrainRef.current === drain) volumeDrainRef.current = null;
    });
    return drain;
  }, [onRun]);
  const changeVolume = (value: number) => {
    volumeInteractionRef.current += 1;
    setChangingVolume(true);
    setVolume(value);
    void queueVolumeChange(value);
  };
  const commitVolume = (value: number) => {
    const interaction = ++volumeInteractionRef.current;
    setVolume(value);
    void queueVolumeChange(value).finally(() => {
      if (volumeInteractionRef.current === interaction) setChangingVolume(false);
    });
  };
  const track = (
    <div className="player-track">
      <UnstyledButton
        aria-label={expanded ? t("playback.collapse") : t("playback.expand")}
        className="mini-artwork"
        data-testid="player-expand"
        disabled={!hasCurrentTrack}
        onClick={onToggleExpanded}
      >
        <img
          alt=""
          className="mini-artwork-image"
          draggable={false}
          src={details?.artworkDataUrl ?? artworkPlaceholder}
        />
        <span className="mini-artwork-action">
          {expanded ? <Minimize2 size={18} /> : <Maximize2 size={18} />}
        </span>
      </UnstyledButton>
      <div className="player-track-copy">
        <OverflowMarquee className="player-track-title" text={title} />
        <div className="player-track-meta">
          <Text c="dimmed" size="xs">
            {formatDuration(seek.displayPositionMs)} / {formatDuration(snapshot.durationMs)}
          </Text>
          <AudioQualityBadge quality={details?.quality ?? null} />
        </div>
      </div>
    </div>
  );
  return (
    <footer
      className="player-bar"
      data-empty={!hasCurrentTrack || undefined}
      data-expanded={expanded || undefined}
      data-layout={compact ? "compact" : "wide"}
    >
      <Slider
        aria-label={t("playback.progress")}
        className="player-progress"
        disabled={!canControl || !snapshot.seekable || busy}
        label={formatDuration}
        max={Math.max(snapshot.durationMs ?? 0, 1)}
        min={0}
        onChange={seek.setDragPosition}
        step={1000}
        onChangeEnd={(value) => {
          const focused = document.activeElement;
          if (focused instanceof HTMLElement && focused.closest(".player-progress")) focused.blur();
          void seek.requestSeek(value);
        }}
        size="xs"
        value={Math.min(seek.displayPositionMs, Math.max(snapshot.durationMs ?? 0, 1))}
      />
      {compact ? (
        <div className="compact-player-top-row">{track}</div>
      ) : track}
      {compact ? (
        <CompactPlayerControls
          volumeFeedback={volumeFeedback}
          busy={busy}
          canControl={canControl}
          canLocateCurrentTrack={canLocateCurrentTrack}
          currentId={currentId}
          desktopLyrics={desktopLyrics}
          hasCurrentTrack={hasCurrentTrack}
          onLocateCurrentTrack={onLocateCurrentTrack}
          onRun={onRun}
          snapshot={snapshot}
          onVolumeChange={changeVolume}
          onVolumeChangeEnd={commitVolume}
          volume={volume}
        />
      ) : (
        <>
          <PlaybackCoreControls
            busy={busy}
            canControl={canControl}
            currentId={currentId}
            onRun={onRun}
            snapshot={snapshot}
          />
          <div className="wide-player-actions">
            <VolumeButton
              feedback={volumeFeedback}
              busy={busy}
              onChange={changeVolume}
              onChangeEnd={commitVolume}
              volume={volume}
            />
            <div className="player-actions">
              <PlaybackModeButton busy={busy} mode={snapshot.playbackMode} onRun={onRun} />
              <DesktopLyricsButton busy={busy} controller={desktopLyrics} hasCurrentTrack={hasCurrentTrack} />
              <CurrentPlaylistButton
                disabled={!canLocateCurrentTrack}
                onClick={onLocateCurrentTrack}
              />
            </div>
          </div>
        </>
      )}
    </footer>
  );
}

function PlaybackCoreControls({ busy, canControl, currentId, onRun, snapshot }: {
  busy: boolean;
  canControl: boolean;
  currentId: number | undefined;
  onRun: ReturnType<typeof usePlaybackController>["run"];
  snapshot: PlaybackSnapshot;
}) {
  const { t } = useTranslation();
  const toggleLabel = snapshot.status === "playing"
    ? t("playback.pause")
    : snapshot.status === "paused"
      ? t("playback.resume")
      : t("playback.play");
  return (
    <Group className="player-controls" gap="xs" justify="center" wrap="nowrap">
      <Hint label={t("playback.previous")}>
        <ActionIcon aria-label={t("playback.previous")} className="player-control-action" color="gray" disabled={!canControl || busy} onClick={() => void onRun("previous_playback")} size="xl" variant="transparent">
          <SkipBack fill="currentColor" size={18} />
        </ActionIcon>
      </Hint>
      <Hint label={toggleLabel}>
        <ActionIcon
          aria-label={toggleLabel}
          aria-keyshortcuts="Space"
          className="player-control-action player-control-action-primary"
          color={currentId === undefined ? "gray" : undefined}
          disabled={currentId === undefined || busy}
          onClick={() => {
            if (snapshot.status === "playing") void onRun("pause_playback");
            else if (snapshot.status === "paused") void onRun("resume_playback");
            else if (currentId !== undefined) void onRun("play_queue_item", { id: currentId });
          }}
          radius="xl"
          size="xl"
          variant="filled"
        >
          {snapshot.status === "playing" ? <Pause fill="currentColor" size={20} /> : <Play fill="currentColor" size={20} />}
        </ActionIcon>
      </Hint>
      <Hint label={t("playback.next")}>
        <ActionIcon aria-label={t("playback.next")} className="player-control-action" color="gray" disabled={!canControl || busy || snapshot.canGoNext === false} onClick={() => void onRun("next_playback")} size="xl" variant="transparent">
          <SkipForward fill="currentColor" size={18} />
        </ActionIcon>
      </Hint>
    </Group>
  );
}

function CompactPlayerControls({ busy, canControl, canLocateCurrentTrack, currentId, desktopLyrics, hasCurrentTrack, onLocateCurrentTrack, onRun, onVolumeChange, onVolumeChangeEnd, snapshot, volume, volumeFeedback }: {
  busy: boolean;
  canControl: boolean;
  canLocateCurrentTrack: boolean;
  currentId: number | undefined;
  desktopLyrics: ReturnType<typeof useDesktopLyricsWindow>;
  hasCurrentTrack: boolean;
  onLocateCurrentTrack: () => void;
  onRun: ReturnType<typeof usePlaybackController>["run"];
  volumeFeedback: number;
  onVolumeChange: (value: number) => void;
  onVolumeChangeEnd: (value: number) => void;
  snapshot: PlaybackSnapshot;
  volume: number;
}) {
  return (
    <div className="compact-player-controls">
      <div className="compact-player-side compact-player-side-left">
        <div className="compact-player-volume">
          <VolumeButton
            feedback={volumeFeedback}
            busy={busy}
            onChange={onVolumeChange}
            onChangeEnd={onVolumeChangeEnd}
            volume={volume}
          />
        </div>
        <div className="compact-player-mode">
          <PlaybackModeButton busy={busy} mode={snapshot.playbackMode} onRun={onRun} />
        </div>
      </div>
      <PlaybackCoreControls
        busy={busy}
        canControl={canControl}
        currentId={currentId}
        onRun={onRun}
        snapshot={snapshot}
      />
      <div className="compact-player-side compact-player-side-right">
        <div className="compact-player-lyrics">
          <DesktopLyricsButton busy={busy} controller={desktopLyrics} hasCurrentTrack={hasCurrentTrack} />
        </div>
        <div className="compact-player-playlist">
          <CurrentPlaylistButton
            disabled={!canLocateCurrentTrack}
            onClick={onLocateCurrentTrack}
          />
        </div>
      </div>
    </div>
  );
}

function VolumeButton({ busy, onChange, onChangeEnd, volume, feedback }: {
  feedback: number;
  busy: boolean;
  onChange: (value: number) => void;
  onChangeEnd: (value: number) => void;
  volume: number;
}) {
  const { t } = useTranslation();
  const [manualOpen, setManualOpen] = useState(false);
  const [keyboardOpen, setKeyboardOpen] = useState(false);
  useEffect(() => {
    if (!feedback) return;
    setKeyboardOpen(true);
    const timer = window.setTimeout(() => setKeyboardOpen(false), 1200);
    return () => window.clearTimeout(timer);
  }, [feedback]);
  const open = manualOpen || keyboardOpen;
  const setOpen = (value: boolean) => { setManualOpen(value); setKeyboardOpen(false); };
  const VolumeIcon = volume === 0 ? VolumeX : volume < 50 ? Volume1 : Volume2;
  const volumeWheelRef = useWheelHandler((event) => {
    event.preventDefault();
    event.stopPropagation();
    if (busy || event.deltaY === 0) return;
    const next = Math.max(0, Math.min(100, volume + (event.deltaY < 0 ? 10 : -10)));
    if (next === volume) return;
    onChange(next);
    onChangeEnd(next);
  });
  return (
    <Popover
      onChange={setOpen}
      opened={open}
      position="top"
      shadow="md"
      width={76}
      withArrow
    >
      <Hint disabled={open} label={`${t("playback.volume")} ${Math.round(volume)}%`}>
        <Popover.Target>
          <ActionIcon
            aria-label={t("playback.volume")}
            aria-keyshortcuts="ArrowUp ArrowDown"
            className="player-control-action"
            color="gray"
            disabled={busy}
            onClick={() => setOpen(!manualOpen)}
            size="xl"
            variant="transparent"
          >
            <VolumeIcon size={19} />
          </ActionIcon>
        </Popover.Target>
      </Hint>
      <Popover.Dropdown
        className="player-volume-popover"
        onFocusCapture={() => setOpen(true)}
        onPointerDown={() => setOpen(true)}
        ref={volumeWheelRef}
        role="group"
      >
        <Text className="player-volume-value" fw={650} size="xs">{Math.round(volume)}%</Text>
        <Slider
          aria-label={t("playback.volume")}
          className="player-volume-slider"
          disabled={busy}
          label={(value) => `${Math.round(value)}%`}
          max={100}
          min={0}
          onChange={onChange}
          onChangeEnd={onChangeEnd}
          orientation="vertical"
          step={1}
          value={volume}
        />
      </Popover.Dropdown>
    </Popover>
  );
}

function DesktopLyricsButton({ busy, controller, hasCurrentTrack }: {
  busy: boolean;
  controller: ReturnType<typeof useDesktopLyricsWindow>;
  hasCurrentTrack: boolean;
}) {
  const { t } = useTranslation();
  const { desktopLyrics: preferences, setDesktopLyrics } = usePreferences();
  return (
    <Hint label={controller.snapshot.visible ? t("desktopLyrics.hide") : t("desktopLyrics.show")}>
      <ActionIcon
        aria-label={controller.snapshot.visible ? t("desktopLyrics.hide") : t("desktopLyrics.show")}
        className="player-control-action"
        color={controller.snapshot.visible ? undefined : "gray"}
        data-active={controller.snapshot.visible || undefined}
        disabled={busy || controller.busy || !hasCurrentTrack || !controller.snapshot.supported}
        onClick={() => {
          if (controller.snapshot.visible) {
            setDesktopLyrics({ enabled: false });
            void controller.run("hide_desktop_lyrics_window");
            return;
          }
          void controller.run("show_desktop_lyrics_window", { fontSize: preferences.fontSize }).then((success) => {
            if (success) setDesktopLyrics({ enabled: true });
          });
        }}
        size="xl"
        variant="transparent"
      >
        <Captions size={19} />
      </ActionIcon>
    </Hint>
  );
}

function AudioQualityBadge({ quality }: { quality: TrackDetails["quality"] }) {
  if (!quality) return <span aria-hidden="true" className="audio-quality-slot" />;
  const label = quality === "hi_res" ? "Hi-Res" : quality === "sq" ? "SQ" : "HQ";
  return (
    <span
      aria-label={label}
      className="audio-quality-badge"
      data-quality={quality}
      role="img"
    >
      <span className="audio-quality-label-full">{quality === "hi_res" ? "HI-RES" : label}</span>
      <span aria-hidden="true" className="audio-quality-label-compact">
        {quality === "hi_res" ? "HR" : label}
      </span>
    </span>
  );
}

function PlaybackModeButton({ busy, mode, onRun }: {
  busy: boolean;
  mode: PlaybackSnapshot["playbackMode"];
  onRun: ReturnType<typeof usePlaybackController>["run"];
}) {
  const { t } = useTranslation();
  const [menuOpen, setMenuOpen] = useState(false);
  const modes: { icon: ReactNode; value: PlaybackSnapshot["playbackMode"] }[] = [
    { icon: <ArrowRight size={19} />, value: "sequential" },
    { icon: <Repeat size={19} />, value: "repeat_all" },
    { icon: <Repeat1 size={19} />, value: "repeat_one" },
    { icon: <Shuffle size={19} />, value: "shuffle" },
  ];
  const active = modes.find((item) => item.value === mode) ?? modes[0];
  return (
    <Menu onChange={setMenuOpen} position="top-end" shadow="md" width={156}>
      <Hint disabled={menuOpen} label={t(`playback.modes.${mode}`)}>
        <Menu.Target>
        <ActionIcon
          aria-label={t(`playback.modes.${mode}`)}
          className="player-control-action"
          color={mode === "sequential" ? "gray" : undefined}
          data-active={mode !== "sequential" || undefined}
          disabled={busy}
          size="xl"
          variant="transparent"
        >
          {active.icon}
        </ActionIcon>
        </Menu.Target>
      </Hint>
      <Menu.Dropdown>
        {modes.map((item) => (
          <Menu.Item
            key={item.value}
            leftSection={item.icon}
            onClick={() => void onRun("set_playback_mode", { mode: item.value })}
            rightSection={item.value === mode ? <Check size={14} /> : null}
          >
            {t(`playback.modes.${item.value}`)}
          </Menu.Item>
        ))}
      </Menu.Dropdown>
    </Menu>
  );
}

function CurrentPlaylistButton({ disabled, onClick }: {
  disabled: boolean;
  onClick: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Hint label={t("library.locateCurrentTrack")}>
      <ActionIcon
        aria-label={t("library.locateCurrentTrack")}
        className="player-control-action"
        color="gray"
        disabled={disabled}
        onClick={onClick}
        size="xl"
        variant="transparent"
      >
        <ListMusic size={19} />
      </ActionIcon>
    </Hint>
  );
}

function FullPlayerView({ compact, cue, details, error, loading, lyrics, onClose, onSeek, output, seekable, title, trackKey }: {
  compact: boolean;
  cue: import("../shared/model/library").CueTrackSource | null;
  details: ReturnType<typeof useTrackDetails>["details"];
  error: string | null;
  loading: boolean;
  lyrics: LyricsSnapshot;
  onClose: () => void;
  onSeek: (positionMs: number) => Promise<boolean>;
  output: PlaybackSnapshot["output"];
  seekable: boolean;
  title: string;
  trackKey: string | null;
}) {
  const { t } = useTranslation();
  const lyricsMatchTrack = lyrics.audioPath === trackKey;
  const lyricsStatus = lyricsMatchTrack ? lyrics.status : "idle";
  const lines = lyricsMatchTrack ? lyrics.document?.lines ?? [] : [];
  const detailsMatchTrack = details?.path === trackKey;
  const artworkResolved = !loading && (detailsMatchTrack || error !== null);
  const hasArtwork = detailsMatchTrack && Boolean(details.artworkDataUrl);
  const [paging, setPaging] = useState(() => createFullPlayerPagingState({
    artworkResolved,
    compact,
    hasArtwork,
    lineCount: lines.length,
    lyricsStatus,
    trackKey,
  }));
  const activeLyricRef = useRef<HTMLButtonElement | null>(null);
  const lyricsViewportRef = useRef<HTMLDivElement | null>(null);
  const pages = fullPlayerPages(compact);
  const previousPage = adjacentFullPlayerPage(pages, paging.page, -1);
  const nextPage = adjacentFullPlayerPage(pages, paging.page, 1);

  useLayoutEffect(() => {
    setPaging((current) => reconcileFullPlayerPaging(current, {
      artworkResolved,
      compact,
      hasArtwork,
      lineCount: lines.length,
      lyricsStatus,
      trackKey,
    }));
  }, [artworkResolved, compact, hasArtwork, lines.length, lyricsStatus, trackKey]);

  useEffect(() => {
    if (paging.page !== "lyrics" || !lyricsMatchTrack || lyrics.activeLineIndex === null) return;
    const frame = requestAnimationFrame(() => {
      const activeLine = activeLyricRef.current;
      const viewport = lyricsViewportRef.current;
      if (!activeLine || !viewport) return;
      const lineBounds = activeLine.getBoundingClientRect();
      const viewportBounds = viewport.getBoundingClientRect();
      const top = viewport.scrollTop
        + lineBounds.top
        - viewportBounds.top
        - (viewport.clientHeight - lineBounds.height) / 2;
      viewport.scrollTo({
        behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth",
        top: Math.max(0, top),
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [lyrics.activeLineIndex, lyricsMatchTrack, paging.page]);

  const selectPage = (page: FullPlayerPage) => {
    setPaging((current) => selectFullPlayerPage(current, page));
  };
  const closeButton = (
    <ActionIcon
      aria-label={t("common.close")}
      className="full-player-close"
      data-testid="player-close"
      onClick={onClose}
      variant="subtle"
    >
      <X size={19} />
    </ActionIcon>
  );
  const artwork = (
    <div className="full-player-artwork">
      <img
        alt=""
        draggable={false}
        src={details?.artworkDataUrl ?? artworkPlaceholder}
      />
    </div>
  );

  return (
    <section className="full-player" aria-label={t("playback.nowPlaying")}>
      {compact ? (
        <div className="full-player-compact-header">
          <div className="full-player-compact-copy">
            <Title order={3} lineClamp={1}>{cue?.title || details?.title || title}</Title>
            <Text c="dimmed" lineClamp={1} size="sm">{cue?.performer || details?.artist || t("metadata.unknownArtist")}</Text>
          </div>
          {closeButton}
        </div>
      ) : (
        <>
          {closeButton}
          <div className="full-player-summary">
            {artwork}
            <div className="full-player-copy">
              <Title order={2}>{cue?.title || details?.title || title}</Title>
              <Text c="dimmed">{cue?.performer || details?.artist || t("metadata.unknownArtist")}</Text>
              {loading && <Loader size="xs" />}
              {(error || details?.metadataWarning) && <Text c="yellow" size="xs">{t("metadata.partial")}</Text>}
            </div>
          </div>
        </>
      )}
      <Tabs
        className="full-player-pager"
        keepMounted
        onChange={(value) => {
          if (value && pages.includes(value as FullPlayerPage)) selectPage(value as FullPlayerPage);
        }}
        value={paging.page}
        variant="none"
      >
        <div className="full-player-pages">
          {compact && (
            <Tabs.Panel className="full-player-page full-player-artwork-page" value="artwork">
              {artwork}
            </Tabs.Panel>
          )}
          <Tabs.Panel className="full-player-page" value="lyrics">
            {lines.length === 0 ? (
              <div
                aria-label={t("lyrics.region")}
                className="full-player-panel full-player-lyrics-empty"
                role="region"
              >
                <EmptyView icon={<Captions />} label={t("playback.noLyrics")} />
              </div>
            ) : (
              <ScrollArea
                aria-label={t("lyrics.region")}
                className="full-player-panel full-player-lyrics"
                type="never"
                viewportRef={lyricsViewportRef}
              >
                <div className="full-player-lyrics-content">
                  {lines.map((line, index) => (
                    <UnstyledButton
                      aria-label={`${line.text} · ${formatDuration(line.startMs)}`}
                      className="full-player-lyric-line"
                      data-active={index === lyrics.activeLineIndex || undefined}
                      disabled={!seekable}
                      key={`${line.startMs}-${index}`}
                      onClick={() => void onSeek(line.startMs)}
                      ref={index === lyrics.activeLineIndex ? activeLyricRef : undefined}
                    >{line.text}</UnstyledButton>
                  ))}
                </div>
              </ScrollArea>
            )}
          </Tabs.Panel>
          <Tabs.Panel className="full-player-page" value="details">
            <ScrollArea className="full-player-panel full-player-details" scrollHideDelay={700} type="scroll">
              <div className="full-player-details-content">
              <MetadataRow label={t("metadata.artist")} value={details?.artist} />
              <MetadataRow label={t("metadata.album")} value={details?.album} />
              <MetadataRow compact label={t("metadata.inputInfo")} value={formatInputAudioInfo(details, t)} />
              <MetadataRow compact label={t("metadata.outputInfo")} value={formatOutputAudioInfo(output, t)} />
              <MetadataRow label={t("metadata.path")} value={details?.path} />
              </div>
            </ScrollArea>
          </Tabs.Panel>
        </div>
        <div className="full-player-page-controls">
          <ActionIcon
            aria-label={t("common.previousPage")}
            className="full-player-page-arrow"
            data-hidden={!previousPage || undefined}
            disabled={!previousPage}
            onClick={() => previousPage && selectPage(previousPage)}
            size="sm"
            variant="subtle"
          >
            <ChevronLeft size={17} />
          </ActionIcon>
          <Tabs.List aria-label={t("playback.nowPlayingView")} className="full-player-page-dots">
            {pages.map((page) => (
              <Tabs.Tab
                aria-label={t(`playback.pages.${page}`)}
                className="full-player-page-dot"
                key={page}
                value={page}
              >
                <span aria-hidden="true" />
              </Tabs.Tab>
            ))}
          </Tabs.List>
          <ActionIcon
            aria-label={t("common.nextPage")}
            className="full-player-page-arrow"
            data-hidden={!nextPage || undefined}
            disabled={!nextPage}
            onClick={() => nextPage && selectPage(nextPage)}
            size="sm"
            variant="subtle"
          >
            <ChevronRight size={17} />
          </ActionIcon>
        </div>
      </Tabs>
    </section>
  );
}

function MetadataRow({ compact, label, value }: { compact?: boolean; label: string; value: string | null | undefined }) {
  const { t } = useTranslation();
  return (
    <div className="metadata-row" data-compact={compact || undefined}>
      <Text c="dimmed" size="sm">{label}</Text>
      <Hint label={value ?? undefined}><Text lineClamp={compact ? 1 : 2} size="sm">{value || t("metadata.unknown")}</Text></Hint>
    </div>
  );
}

function formatInputAudioInfo(
  details: ReturnType<typeof useTrackDetails>["details"],
  t: ReturnType<typeof useTranslation>["t"],
) {
  if (!details) return null;
  return [
    details.codec.toUpperCase(),
    details.sampleRate ? formatSampleRate(details.sampleRate) : null,
    details.bitDepth ? `${details.bitDepth}-bit` : null,
    details.channels ? t("metadata.channels", { count: details.channels }) : null,
    details.audioBitrate ? `${details.audioBitrate.toLocaleString()} kbps` : null,
  ].filter(Boolean).join(" · ");
}

function formatOutputAudioInfo(
  output: PlaybackSnapshot["output"],
  t: ReturnType<typeof useTranslation>["t"],
) {
  if (output.status !== "ready") return null;
  return [
    output.activeSampleRate ? formatSampleRate(output.activeSampleRate) : null,
    output.activeSampleFormat?.toUpperCase(),
    output.activeChannelCount
      ? t("metadata.channels", { count: output.activeChannelCount })
      : null,
    output.activeDeviceName,
  ].filter(Boolean).join(" · ");
}

function EmptyView({ icon, label }: { icon: ReactNode; label: string }) {
  return (
    <div className="empty-state">
      <ThemeIcon className="empty-state-icon" color="gray" size={48} variant="light">{icon}</ThemeIcon>
      <Text c="dimmed" size="sm">{label}</Text>
    </div>
  );
}

function dropTargetAtPosition(clientX: number, clientY: number): DropTarget | null {
  const hit = document.elementFromPoint(clientX, clientY);
  const navigation = hit?.closest<HTMLElement>("[data-playlist-drop-axis]");
  if (navigation) {
    const horizontal = navigation.dataset.playlistDropAxis === "horizontal";
    const bounds = navigation.getBoundingClientRect();
    const gaps = Array.from(navigation.querySelectorAll<HTMLElement>('[data-drop-kind="playlist-gap"]'))
      .map((gap) => {
        const rect = gap.getBoundingClientRect();
        return { center: horizontal ? (rect.left + rect.right) / 2 : (rect.top + rect.bottom) / 2,
          position: Number(gap.dataset.position) };
      })
      .filter((gap) => gap.center >= (horizontal ? bounds.left : bounds.top)
        && gap.center <= (horizontal ? bounds.right : bounds.bottom));
    const position = playlistDropPosition(horizontal ? clientX : clientY, gaps);
    if (position !== null) return { kind: "playlist-gap", position };
  }
  const element = hit?.closest<HTMLElement>("[data-drop-kind]");
  const trackList = hit?.closest<HTMLElement>(".track-scroll[data-drop-kind]");
  if (trackList) {
    const position = listInsertionPositionAtY(trackList, clientY);
    if (trackList.dataset.dropKind === "default-track-list") {
      return { kind: "default-track-gap", position };
    }
    const playlistId = Number(trackList.dataset.playlistId);
    if (Number.isFinite(playlistId)) return { kind: "track-gap", playlistId, position };
  }
  if (!element) return null;
  const kind = element.dataset.dropKind;
  const playlistId = Number(element.dataset.playlistId);
  const position = Number(element.dataset.position);
  if (kind === "default") return { kind };
  if (kind === "playlist" && Number.isFinite(playlistId)) return { kind, playlistId };
  if (kind === "playlist-gap" && Number.isFinite(position)) return { kind, position };
  if (kind === "track-gap" && Number.isFinite(playlistId) && Number.isFinite(position)) {
    return { kind, playlistId, position };
  }
  return null;
}

function dragScrollTargetAtPosition(clientX: number, clientY: number): {
  axis: ScrollAxis;
  viewport: HTMLElement;
} | null {
  const root = document.elementFromPoint(clientX, clientY)
    ?.closest<HTMLElement>("[data-drag-scroll-axis]");
  const axis = root?.dataset.dragScrollAxis;
  if (!root || (axis !== "horizontal" && axis !== "vertical")) return null;
  const viewport = root.querySelector<HTMLElement>(".mantine-ScrollArea-viewport");
  return viewport ? { axis, viewport } : null;
}

function dropTargetsEqual(left: DropTarget | null, right: DropTarget | null) {
  if (left?.kind !== right?.kind) return false;
  if (!left || !right) return left === right;
  if (left.kind === "default" && right.kind === "default") return true;
  if (left.kind === "default-track-gap" && right.kind === "default-track-gap") {
    return left.position === right.position;
  }
  if (left.kind === "playlist" && right.kind === "playlist") {
    return left.playlistId === right.playlistId;
  }
  if (left.kind === "playlist-gap" && right.kind === "playlist-gap") {
    return left.position === right.position;
  }
  return left.kind === "track-gap" && right.kind === "track-gap"
    && left.playlistId === right.playlistId
    && left.position === right.position;
}

const MemoSidebar = memo(Sidebar);
const MemoDefaultPlaylistView = memo(DefaultPlaylistView);
const MemoUserPlaylistView = memo(UserPlaylistView);
const MemoToolsView = memo(ToolsView);
const MemoSettingsView = memo(SettingsView);
const MemoFullPlayerView = memo(FullPlayerView);
