import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { invokeTauri, isTauriRuntime, listenTauri } from "../../shared/bridge/tauri";
import {
  defaultApplicationUpdateSnapshot,
  type ApplicationUpdateCheckResult,
  type ApplicationUpdateFailure,
  type ApplicationUpdateProgress,
  type ApplicationUpdateRelease,
  type ApplicationUpdateSnapshot,
} from "../../shared/model/applicationUpdate";

type ApplicationUpdateStatus = "idle" | "checking" | "installing" | "cancelling";

const previewUpdateAvailable =
  import.meta.env.DEV
  && !isTauriRuntime()
  && new URLSearchParams(window.location.search).get("update") === "available";
const previewPhase = previewUpdateAvailable
  ? new URLSearchParams(window.location.search).get("updateStage") ?? ""
  : "";

const previewUpdateRelease: ApplicationUpdateRelease = {
  tag: "v0.1.0",
  version: "0.1.0",
  title: "Resona 0.1.0",
  notes: [
    "## Highlights",
    "",
    "- Shared artwork across the player and Windows media surfaces",
    "- Faster WAV to FLAC batches with per-file progress",
    "- Safer update notes with [release details](https://github.com/Leovikii/Resona)",
    "",
    "`0.1.0` keeps playback data local.",
  ].join("\n"),
  publishedAt: "2026-07-23T12:00:00Z",
  releaseUrl: "https://github.com/Leovikii/Resona/releases/tag/v0.1.0",
  installerSize: 6 * 1024 * 1024,
  prerelease: false,
};

export function useApplicationUpdate() {
  const operationRef = useRef<ApplicationUpdateStatus>("idle");
  const [snapshot, setSnapshot] = useState<ApplicationUpdateSnapshot>(() => ({
    ...defaultApplicationUpdateSnapshot,
    supported: !isTauriRuntime(),
    distribution: new URLSearchParams(window.location.search).get("platform") === "linux" ? "pacman" : "nsis",
    updaterConfigured: previewUpdateAvailable,
    stage: { phase: previewPhase, changes: previewPhase === "prepared"
      ? Array.from({ length: 20 }, (_, i) => `package-${i + 1} 1.0.0-1`)
      : [] },
  }));
  const [available, setAvailable] = useState<ApplicationUpdateRelease | null>(
    previewUpdateAvailable ? previewUpdateRelease : null,
  );
  const [checked, setChecked] = useState(previewUpdateAvailable);
  const [status, setStatus] = useState<ApplicationUpdateStatus>(
    ["downloading", "verifying", "preparing", "installing"].includes(previewPhase) ? "installing" : "idle",
  );
  const [progress, setProgress] = useState<ApplicationUpdateProgress>({
    downloadedBytes: 0,
    totalBytes: null,
  });
  const [error, setError] = useState<ApplicationUpdateFailure | null>(null);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    void invokeTauri<ApplicationUpdateSnapshot>("get_application_update_state")
      .then((next) => {
        if (disposed) return;
        setSnapshot(next);
        setError(null);
      })
      .catch((nextError) => { if (!disposed) setError(normalizeFailure(nextError)); });
    return () => { disposed = true; };
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listenTauri<ApplicationUpdateProgress>(
      "resona://application-update-progress",
      (payload) => { if (!disposed) setProgress(payload); },
    ).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch((cause) => { if (!disposed) setError(normalizeFailure(cause)); });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const setReceivePrereleaseUpdates = useCallback(async (enabled: boolean) => {
    try {
      const next = isTauriRuntime()
        ? await invokeTauri<ApplicationUpdateSnapshot>(
            "set_receive_prerelease_updates",
            { enabled },
          )
        : { ...snapshot, receivePrereleaseUpdates: enabled };
      setSnapshot(next);
      setAvailable(null);
      setChecked(false);
      setError(null);
      return true;
    } catch (nextError) {
      setError(normalizeFailure(nextError));
      return false;
    }
  }, [snapshot]);

  const check = useCallback(async ({ silent = false }: { silent?: boolean } = {}) => {
    if (!snapshot.supported || operationRef.current !== "idle") return null;
    operationRef.current = "checking";
    setStatus("checking");
    setChecked(false);
    setError(null);
    try {
      const result = isTauriRuntime()
        ? await invokeTauri<ApplicationUpdateCheckResult>("check_application_update")
        : {
            currentVersion: snapshot.currentVersion,
            update: previewUpdateAvailable ? previewUpdateRelease : null,
          };
      if (isTauriRuntime()) {
        setSnapshot(await invokeTauri<ApplicationUpdateSnapshot>("get_application_update_state"));
      }
      setAvailable(result.update);
      setChecked(true);
      return result.update;
    } catch (nextError) {
      setAvailable(null);
      if (!silent) setError(normalizeFailure(nextError));
      return null;
    } finally {
      operationRef.current = "idle";
      setStatus(["downloading", "verifying", "preparing", "installing"].includes(previewPhase)
        ? "installing" : "idle");
    }
  }, [snapshot.currentVersion, snapshot.supported]);

  const install = useCallback(async () => {
    if (!available || operationRef.current !== "idle") return false;
    operationRef.current = "installing";
    setStatus("installing");
    setProgress({ downloadedBytes: 0, totalBytes: available.installerSize });
    setError(null);
    try {
      if (isTauriRuntime()) {
        await invokeTauri<void>("install_application_update", { tag: available.tag, confirm: snapshot.stage.phase === "prepared" });
        setSnapshot(await invokeTauri<ApplicationUpdateSnapshot>("get_application_update_state"));
      } else if (snapshot.distribution === "pacman") {
        setSnapshot({ ...snapshot, stage: snapshot.stage.phase === "prepared"
          ? { phase: "complete", changes: [] }
          : { phase: "prepared", changes: ["resona 0.3.1-1"] } });
      }
      return true;
    } catch (nextError) {
      if (isTauriRuntime()) {
        try {
          setSnapshot(await invokeTauri<ApplicationUpdateSnapshot>("get_application_update_state"));
        } catch {
          // Preserve the installation error when refreshing its state also fails.
        }
      }
      const failure = normalizeFailure(nextError);
      if (failure.code !== "update_cancelled") setError(failure);
      return false;
    } finally {
      operationRef.current = "idle";
      setStatus("idle");
    }
  }, [available, snapshot]);

  useEffect(() => {
    if (!isTauriRuntime() || status !== "installing") return;
    let disposed = false;
    const timer = window.setInterval(() => {
      void invokeTauri<ApplicationUpdateSnapshot>("get_application_update_state").then(next => {
        if (!disposed && operationRef.current === "installing") setSnapshot(next);
      }).catch(cause => { if (!disposed) setError(normalizeFailure(cause)); });
    }, 200);
    return () => { disposed = true; window.clearInterval(timer); };
  }, [status]);

  const cancel = useCallback(async () => {
    if (operationRef.current !== "installing") return;
    operationRef.current = "cancelling";
    setStatus("cancelling");
    try {
      if (isTauriRuntime()) await invokeTauri<void>("cancel_application_update");
    } catch (nextError) {
      if (operationRef.current !== "cancelling") return;
      setError(normalizeFailure(nextError));
      operationRef.current = "installing";
      setStatus("installing");
    }
  }, []);

  return useMemo(() => ({
    available,
    cancel,
    check,
    checked,
    error,
    install,
    progress,
    setReceivePrereleaseUpdates,
    snapshot,
    status,
  }), [available, cancel, check, checked, error, install, progress, setReceivePrereleaseUpdates, snapshot, status]);
}

function normalizeFailure(error: unknown): ApplicationUpdateFailure {
  if (typeof error === "object" && error !== null) {
    const value = error as { code?: unknown; message?: unknown };
    if (typeof value.code === "string" && typeof value.message === "string") {
      return { code: value.code, message: value.message };
    }
  }
  return { code: "update_failed", message: String(error) };
}
