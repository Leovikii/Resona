import assert from "node:assert/strict";
import test from "node:test";
import { hookHost } from "../tests/hookHost.mjs";

test("summary cache keeps recently visited tracks and ignores late responses after disposal", async () => {
  const requests = [];
  const render = hookHost(new URL("../src/features/metadata/useTrackSummaries.ts", import.meta.url), "useTrackSummaries", {
    isTauriRuntime: () => true,
    invokeTauri: async (command, { paths }) => {
      requests.push({ command, paths });
      return paths.map((path) => ({ path }));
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
  assert.equal(cache.size, 4096);
  assert.ok(cache.has(paths[0]));
  assert.ok(!cache.has(paths[1]));
  const afterDispose = await load(["late.wav"], true);
  assert.ok(!afterDispose.has("late.wav"));
  assert.ok((await load(["late.wav"])).has("late.wav"));
});
