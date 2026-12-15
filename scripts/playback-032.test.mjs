import assert from "node:assert/strict";
import test from "node:test";
import { hookHost } from "../tests/hookHost.mjs";
import { emptySnapshot, mergePlaybackSnapshot, previewSnapshot } from "../src/shared/model/playback.ts";
import { emptyLyricsSnapshot, mergeLyricsSnapshot } from "../src/shared/model/lyrics.ts";
import { emptyCompressionSnapshot, emptyCompressionScanSnapshot } from "../src/shared/model/compression.ts";

const feature = (path) => new URL("../src/features/" + path + ".ts", import.meta.url);

test("an unchanged poll reuses the queue and a new empty revision clears it", () => {
  const before = { ...previewSnapshot(), queueRevision: 4 };
  const poll = { ...before, queue: [], positionMs: 800 };
  assert.equal(mergePlaybackSnapshot(before, poll).queue, before.queue);
  assert.deepEqual(mergePlaybackSnapshot(before, { ...poll, queueRevision: 5 }).queue, []);
});

test("track changes release a pending seek even when the old command finishes late", async () => {
  const render = hookHost(feature("playback/useSeekTransaction"), "useSeekTransaction", {});
  let finish;
  const seek = () => new Promise((resolve) => { finish = resolve; });
  const pending = render(0, seek, 1).requestSeek(98_000);
  assert.equal(render(0, seek, 1).displayPositionMs, 98_000);
  render(0, seek, 2);
  render.effects[0]();
  finish({ positionMs: 98_000, currentItemId: 1 });
  await pending;
  assert.equal(render(1_500, seek, 2).displayPositionMs, 1_500);
  assert.equal(render(3_000, seek, 2).pending, false);
});

for (const [file, name, key] of [
  ["playback/usePlaybackController", "usePlaybackController", "snapshot"],
  ["lyrics/useDesktopLyricsNowPlaying", "useDesktopLyricsNowPlaying", "playback"],
]) {
  test(name + " accepts a response slower than the timer without stacking requests", async () => {
    let tick, finish;
    let reads = 0;
    const render = hookHost(feature(file), name, {
      emptySnapshot, previewSnapshot, mergePlaybackSnapshot, emptyLyricsSnapshot, mergeLyricsSnapshot,
      isTauriRuntime: () => true, useDocumentVisibility: () => true,
      invokeTauri: () => new Promise((resolve) => { reads++; finish = resolve; }),
      window: { setInterval: (callback, period) => { assert.equal(period, 750); tick = callback; }, clearInterval() {} },
    });
    const args = { run: (op) => op() };
    render(args);
    const cleanup = render.effects.at(key === "snapshot" ? -2 : -1)();
    await tick();
    await tick();
    assert.equal(reads, 1);
    finish({ playback: { ...emptySnapshot, positionMs: 900 }, lyrics: emptyLyricsSnapshot, activePlaylist: null });
    await new Promise(setImmediate);
    assert.equal(render(args)[key].positionMs, 900);
    cleanup();
  });
}

test("a late scan or task poll cannot roll back a new input selection", async () => {
  const pending = [];
  const render = hookHost(feature("compression/useAudioCompression"), "useAudioCompression", {
    emptyCompressionSnapshot, emptyCompressionScanSnapshot,
    isTauriRuntime: () => true, useDocumentVisibility: () => true,
    invokeTauri: (name) => new Promise(resolve => pending.push({ name, resolve })),
  });
  const state = render();
  const old = [state.refresh(), state.refreshScan()];
  const next = state.addInputs(["new.wav"]);
  pending[2].resolve({ ...emptyCompressionScanSnapshot, status: "scanning", scanId: 2 });
  await new Promise(setImmediate);
  pending[3].resolve(emptyCompressionSnapshot);
  assert.ok(await next);
  pending[0].resolve({ ...emptyCompressionSnapshot, status: "completed", taskId: 1 });
  pending[1].resolve({ ...emptyCompressionScanSnapshot, status: "ready", scanId: 1 });
  await Promise.all(old);
  assert.equal(render().snapshot.status, "idle");
  assert.equal(render().scan.scanId, 2);
  assert.equal(render().scan.status, "scanning");
});
