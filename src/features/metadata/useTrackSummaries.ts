import { useEffect, useMemo, useRef, useState } from "react";

import { invokeTauri, isTauriRuntime } from "../../shared/bridge/tauri";
import type { TrackSummary } from "../../shared/model/metadata";
import { fileNameFromPath } from "../../shared/utils/format";

const BATCH_SIZE = 64;
const MAX_CACHE_ENTRIES = 4_096;

const summariesByPath = new Map<string, { value: TrackSummary; checked: number }>();
const MAX_AGE_MS = 60_000;

export function useTrackSummaries(paths: string[]) {
  const [revision, setRevision] = useState(0);
  const pathKey = useMemo(() => paths.join("\0"), [paths]);
  const active = useRef({ key: "", values: new Map<string, TrackSummary>() });

  useEffect(() => {
    const values = new Map<string, TrackSummary>();
    const pending: string[] = [];
    for (const path of new Set(paths)) {
      const cached = summariesByPath.get(path);
      if (!cached || Date.now() - cached.checked >= MAX_AGE_MS) {
        pending.push(path);
        continue;
      }
      values.set(path, cached.value);
      summariesByPath.delete(path);
      summariesByPath.set(path, cached);
    }
    active.current = { key: pathKey, values };
    setRevision((current) => current + 1);
    let published = performance.now();
    if (pending.length === 0) return;
    let disposed = false;
    void (async () => {
      for (let index = 0; index < pending.length && !disposed; index += BATCH_SIZE) {
        const batch = pending.slice(index, index + BATCH_SIZE);
        try {
          const summaries = isTauriRuntime()
            ? await invokeTauri<TrackSummary[]>("get_track_summaries", { paths: batch })
            : batch.map(previewSummary);
          if (disposed) return;
          for (const summary of summaries) {
            values.set(summary.path, summary);
            if (!summary.metadataWarning) cacheSummary(summary);
          }
        } catch (error) {
          if (disposed) return;
          console.warn("track metadata summary failed", error);
          for (const path of batch) {
            values.set(path, {
              path,
              title: null,
              trackNumber: null,
              durationMs: null,
              metadataWarning: String(error),
            });
          }
        }
        if (index + BATCH_SIZE >= pending.length || performance.now() - published >= 120) {
          setRevision((current) => current + 1);
          published = performance.now();
        }
      }
    })();
    return () => { disposed = true; };
  }, [pathKey]);

  return useMemo(() => new Map(active.current.key === pathKey ? active.current.values : []), [revision, pathKey]);
}

function cacheSummary(summary: TrackSummary) {
  const cache = summariesByPath;
  cache.delete(summary.path);
  cache.set(summary.path, { value: summary, checked: Date.now() });
  while (cache.size > MAX_CACHE_ENTRIES) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

function previewSummary(path: string): TrackSummary {
  const fileName = fileNameFromPath(path);
  const title = fileName.replace(/\.[^.]+$/, "");
  return {
    path,
    title,
    trackNumber: fileName === "Midnight Signal.flac" ? 2 : null,
    durationMs: 247_000,
    metadataWarning: null,
  };
}
