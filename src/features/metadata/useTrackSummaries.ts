import { useEffect, useMemo, useState } from "react";

import { invokeTauri, isTauriRuntime } from "../../shared/bridge/tauri";
import type { TrackSummary } from "../../shared/model/metadata";
import { fileNameFromPath } from "../../shared/utils/format";

const BATCH_SIZE = 64;
const MAX_CACHE_ENTRIES = 4_096;

const summariesByPath = new Map<string, TrackSummary>();

export function useTrackSummaries(paths: string[]) {
  const [revision, setRevision] = useState(0);
  const pathKey = paths.join("\0");

  useEffect(() => {
    const uniquePaths = [...new Set(paths)];
    for (const path of uniquePaths) {
      const cached = summariesByPath.get(path);
      if (!cached) continue;
      summariesByPath.delete(path);
      summariesByPath.set(path, cached);
    }
    const pending = uniquePaths.filter((path) => !summariesByPath.has(path));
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
          for (const summary of summaries) cacheSummary(summary);
        } catch (error) {
          if (disposed) return;
          console.warn("track metadata summary failed", error);
          for (const path of batch) {
            cacheSummary({
              path,
              title: null,
              trackNumber: null,
              durationMs: null,
              metadataWarning: String(error),
            });
          }
        }
        setRevision((current) => current + 1);
      }
    })();
    return () => { disposed = true; };
  }, [pathKey]);

  return useMemo(() => new Map(summariesByPath), [revision, pathKey]);
}

function cacheSummary(summary: TrackSummary) {
  const cache = summariesByPath;
  cache.delete(summary.path);
  cache.set(summary.path, summary);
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
