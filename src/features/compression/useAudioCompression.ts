import { errorMessage } from "../../shared/utils/format";
import { useCallback, useEffect, useRef, useState } from "react";

import { invokeTauri, isTauriRuntime } from "../../shared/bridge/tauri";
import {
  emptyCompressionSnapshot,
  emptyCompressionScanSnapshot,
  type CompressionPreset,
  type CompressionScanSnapshot,
  type CompressionSnapshot,
} from "../../shared/model/compression";
import { useDocumentVisibility } from "../../shared/ui/useDocumentVisibility";

export function useAudioCompression() {
  const documentVisible = useDocumentVisibility();
  const preview = import.meta.env.DEV && !isTauriRuntime();
  const [snapshot, setSnapshot] = useState(emptyCompressionSnapshot);
  const [scan, setScan] = useState<CompressionScanSnapshot>(() =>
    preview && new URLSearchParams(window.location.search).get("preview") === "ready"
      ? previewScan(["C:\\Music"])
      : emptyCompressionScanSnapshot);
  const scanRef = useRef(scan);
  scanRef.current = scan;
  const requestRef = useRef(false);
  const taskRead = useRef(0);
  const scanRead = useRef(0);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    if (!isTauriRuntime()) return;
    if (requestRef.current) return;
    const ticket = ++taskRead.current;
    try {
      const next = await invokeTauri<CompressionSnapshot>("get_audio_compression_state");
      if (ticket === taskRead.current) setSnapshot(next);
    } catch (nextError) {
      if (ticket === taskRead.current) setError(errorMessage(nextError));
    }
  }, []);

  const refreshScan = useCallback(async () => {
    if (!isTauriRuntime()) return;
    if (requestRef.current) return;
    const ticket = ++scanRead.current;
    try {
      const next = await invokeTauri<CompressionScanSnapshot>("get_audio_compression_scan_state");
      if (ticket === scanRead.current) setScan(next);
    } catch (nextError) {
      if (ticket === scanRead.current) setError(errorMessage(nextError));
    }
  }, []);

  useEffect(() => {
    void refresh();
    void refreshScan();
  }, [refresh, refreshScan]);

  useEffect(() => {
    if (
      !documentVisible
      || (snapshot.status !== "running" && snapshot.status !== "cancelling")
    ) return;
    let inFlight = false;
    const poll = async () => {
      if (inFlight) return;
      inFlight = true;
      try { await refresh(); } finally { inFlight = false; }
    };
    void poll();
    const timer = window.setInterval(poll, 300);
    return () => window.clearInterval(timer);
  }, [documentVisible, refresh, snapshot.status]);

  useEffect(() => {
    if (
      !documentVisible
      || (scan.status !== "scanning" && scan.status !== "cancelling")
    ) return;
    let inFlight = false;
    const poll = async () => {
      if (inFlight) return;
      inFlight = true;
      try { await refreshScan(); } finally { inFlight = false; }
    };
    void poll();
    const timer = window.setInterval(poll, 250);
    return () => window.clearInterval(timer);
  }, [documentVisible, refreshScan, scan.status]);

  const changeInputs = useCallback(async (command: string, paths: string[] = []) => {
    if (requestRef.current || (command !== "clear_audio_compression_inputs" && paths.length === 0)) return false;
    requestRef.current = true;
    scanRead.current++;
    taskRead.current++;
    setPending(true);
    try {
      const next = isTauriRuntime()
        ? await invokeTauri<CompressionScanSnapshot>(command, { paths })
        : command === "scan_audio_compression_inputs" ? previewScan(paths)
        : command === "remove_audio_compression_inputs" ? removePreviewNodes(scanRef.current, new Set(paths))
        : emptyCompressionScanSnapshot;
      setScan(next);
      setSnapshot(isTauriRuntime()
        ? await invokeTauri<CompressionSnapshot>("get_audio_compression_state")
        : emptyCompressionSnapshot);
      setError(null);
      return true;
    } catch (nextError) {
      setError(errorMessage(nextError));
      return false;
    } finally {
      requestRef.current = false;
      setPending(false);
    }
  }, []);

  const addInputs = useCallback((paths: string[]) => changeInputs("scan_audio_compression_inputs", paths), [changeInputs]);
  const removeInputs = useCallback((paths: string[]) => changeInputs("remove_audio_compression_inputs", paths), [changeInputs]);
  const clearInputs = useCallback(() => changeInputs("clear_audio_compression_inputs"), [changeInputs]);

  const cancelScan = useCallback(async () => {
    if (!isTauriRuntime()) {
      setScan((current) => ({ ...current, status: "cancelled" }));
      return;
    }
    if (requestRef.current) return;
    requestRef.current = true;
    scanRead.current++;
    try {
      setScan(await invokeTauri<CompressionScanSnapshot>("cancel_audio_compression_scan"));
      setError(null);
    } catch (nextError) {
      setError(errorMessage(nextError));
    } finally {
      requestRef.current = false;
    }
  }, []);

  const start = useCallback(async (
    paths: string[],
    preset: CompressionPreset,
    deleteSource: boolean,
    deletionConfirmed: boolean,
  ) => {
    if (requestRef.current || snapshot.status !== "idle" || scan.status !== "ready" || paths.length === 0) return false;
    requestRef.current = true;
    scanRead.current++;
    taskRead.current++;
    setPending(true);
    try {
      const next = isTauriRuntime()
        ? await invokeTauri<CompressionSnapshot>("start_audio_compression", {
            paths,
            preset,
            deleteSource,
            deletionConfirmed,
          })
        : {
            ...emptyCompressionSnapshot,
            taskId: 1,
            status: "completed" as const,
            completed: paths.length,
            total: paths.length,
            items: paths.map((source) => ({
              source,
              output: source.replace(/\.wav$/i, ".flac"),
              status: "completed" as const,
              message: null,
              sourceDeleted: deleteSource,
              progress: 1,
              sourceBytes: 42_000_000,
              outputBytes: 24_000_000,
            })),
          };
      setSnapshot(next);
      setError(null);
      return true;
    } catch (nextError) {
      setError(errorMessage(nextError));
      return false;
    } finally {
      requestRef.current = false;
      setPending(false);
    }
  }, [scan.status, snapshot.status]);

  const cancel = useCallback(async () => {
    if (!isTauriRuntime()) return;
    if (requestRef.current) return;
    requestRef.current = true;
    taskRead.current++;
    try {
      setSnapshot(await invokeTauri<CompressionSnapshot>("cancel_audio_compression"));
      setError(null);
    } catch (nextError) {
      setError(errorMessage(nextError));
    } finally {
      requestRef.current = false;
    }
  }, []);

  return {
    addInputs,
    cancel,
    cancelScan,
    clearInputs,
    error,
    refresh,
    refreshScan,
    removeInputs,
    pending,
    scan,
    snapshot,
    start,
  };
}

function previewScan(paths: string[]): CompressionScanSnapshot {
  const roots = paths.map((path, index) => ({
    path,
    name: path.split(/[\\/]/).filter(Boolean).pop() || path,
    kind: "root" as const,
    ready: false,
    issueCode: null,
    sourceBytes: 0,
    children: [
      {
        path: `${path}\\Album ${index + 1}`,
        name: `Album ${index + 1}`,
        kind: "directory" as const,
        ready: false,
        issueCode: null,
        sourceBytes: 0,
        children: [
          {
            path: `${path}\\Album ${index + 1}\\Track 01.wav`,
            name: "Track 01.wav",
            kind: "file" as const,
            ready: true,
            issueCode: null,
            sourceBytes: 42_000_000,
            children: [],
          },
          {
            path: `${path}\\Album ${index + 1}\\Track 02.wav`,
            name: "Track 02.wav",
            kind: "file" as const,
            ready: false,
            issueCode: "output_exists",
            sourceBytes: 38_000_000,
            children: [],
          },
        ],
      },
    ],
  }));
  return {
    ...emptyCompressionScanSnapshot,
    scanId: 1,
    status: "ready",
    inputRoots: paths,
    scannedEntries: paths.length * 4,
    candidateFiles: paths.length * 2,
    validatedFiles: paths.length * 2,
    readyFiles: paths.length,
    roots,
  };
}

function removePreviewNodes(snapshot: CompressionScanSnapshot, removed: Set<string>) {
  const filter = (nodes: CompressionScanSnapshot["roots"]): CompressionScanSnapshot["roots"] => nodes
    .filter((node) => !removed.has(node.path))
    .map((node) => ({ ...node, children: filter(node.children) }));
  const roots = filter(snapshot.roots);
  const readyFiles = countReady(roots);
  const candidateFiles = countFiles(roots);
  return {
    ...snapshot,
    candidateFiles,
    inputRoots: roots.map((root) => root.path),
    roots,
    readyFiles,
    validatedFiles: candidateFiles,
  };
}

function countReady(nodes: CompressionScanSnapshot["roots"]): number {
  return nodes.reduce((total, node) => total + (node.ready ? 1 : 0) + countReady(node.children), 0);
}

function countFiles(nodes: CompressionScanSnapshot["roots"]): number {
  return nodes.reduce(
    (total, node) => total + (node.kind === "file" ? 1 : 0) + countFiles(node.children),
    0,
  );
}
