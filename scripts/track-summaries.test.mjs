import assert from "node:assert/strict";
import test from "node:test";
import { hookHost } from "../tests/hookHost.mjs";

test("summary cache keeps recently visited tracks and ignores late responses after disposal", async () => {
  const requests = [];
  const render = hookHost(new URL("../src/features/metadata/useTrackSummaries.ts", import.meta.url), "useTrackSummaries", {
    isTauriRuntime: () => true,
    invokeTauri: async (command, { paths }) => {
      requests.push({ command, paths });
      return paths.map((path) => ({ path, durationMs: 60_000, metadataWarning: path === "retry.wav" ? "unavailable" : null }));
    },
  });
  const load = async (paths, dispose = false) => {
    render(paths);
    const cleanup = render.effects[0]();
    if (dispose) cleanup();
    await new Promise(setImmediate);
    return render(paths);
  };
  const paths = Array.from({ length: 4096 }, (_, index) => index + ".wav");
  await load(paths);
  assert.equal(requests.length, 64);
  assert.ok(requests.every(({ command, paths }) => command === "get_track_summaries" && paths.length === 64));
  await load([paths[0]]);
  assert.equal(requests.length, 64);
  const cache = await load(["new.wav"]);
  assert.equal(cache.size, 1);
  await load([paths[0], paths[1]]);
  assert.deepEqual(requests.at(-1).paths, [paths[1]]);
  const large = Array.from({ length: 5000 }, (_, i) => i + ".wav");
  const visible = await load(large);
  assert.equal(visible.size, 5000);
  assert.equal([...visible.values()].reduce((sum, track) => sum + track.durationMs, 0), 300_000_000);
  await load(["retry.wav"]);
  const beforeRetry = requests.length;
  await load(["retry.wav"]);
  assert.equal(requests.length, beforeRetry + 1);
  assert.ok(large.every(path => visible.has(path)));
  const afterDispose = await load(["late.wav"], true);
  assert.ok(!afterDispose.has("late.wav"));
  const count = requests.length;
  assert.ok((await load(["late.wav"])).has("late.wav"));
  assert.equal(requests.length, count + 1);
});
