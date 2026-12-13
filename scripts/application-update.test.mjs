import assert from "node:assert/strict";
import test from "node:test";
import { hookHost } from "../tests/hookHost.mjs";

test("late cancellation failure cannot put a finished update back into installing", async () => {
  const install = Promise.withResolvers();
  const cancel = Promise.withResolvers();
  const hook = hookHost(new URL("../src/features/update/useApplicationUpdate.ts", import.meta.url), "useApplicationUpdate", {
    window: { location: { search: "" } },
    defaultApplicationUpdateSnapshot: {},
    isTauriRuntime: () => true,
    invokeTauri: async (command) => {
      switch (command) {
        case "get_application_update_state": return { supported: true, stage: { phase: "idle" } };
        case "check_application_update": return { update: { tag: "v1.0.0", installerSize: 100 } };
        case "install_application_update": return install.promise;
        case "cancel_application_update": return cancel.promise;
        default: throw new Error(command);
      }
    },
  });
  hook();
  hook.effects[0]();
  await new Promise(setImmediate);
  await hook().check();
  const installing = hook().install();
  const cancelling = hook().cancel();
  install.resolve();
  assert.equal(await installing, true);
  cancel.reject(new Error("already finished"));
  await cancelling;
  assert.equal(hook().status, "idle");
  assert.equal(hook().error, null);
  assert.ok(await hook().check());
});
