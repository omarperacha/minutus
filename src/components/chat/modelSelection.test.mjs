import assert from "node:assert/strict";
import test from "node:test";
import { resolveComposerModel } from "./modelSelection.ts";

const qwen4 = { modelId: "qwen/qwen4-35b-a3b", modelVersion: "4" };
const qwen38 = { modelId: "qwen/qwen3.8-27b", modelVersion: "3.8" };

test("the requested model survives first-send handoff before activation is saved", () => {
  const draft = "project:new";
  const conversation = "conversation";
  const picked = { scope: draft, selection: qwen4 };
  assert.deepEqual(resolveComposerModel(draft, null, picked, { scope: draft, selection: qwen38 }),
    { selection: qwen4, overridesSaved: true });

  const inFlight = { ...picked, scope: conversation };
  assert.deepEqual(resolveComposerModel(conversation, inFlight, null, { scope: conversation, selection: qwen38 }),
    { selection: qwen4, overridesSaved: true });
  assert.deepEqual(resolveComposerModel(conversation, null, null, { scope: conversation, selection: qwen4 }),
    { selection: qwen4, overridesSaved: false });
});

test("failed activation can reconcile to the saved model", () => {
  const scope = "conversation";
  const saved = { scope, selection: qwen38 };
  assert.equal(resolveComposerModel(scope, { scope, selection: qwen4 }, null, saved).selection, qwen4);
  assert.deepEqual(resolveComposerModel(scope, null, null, saved),
    { selection: qwen38, overridesSaved: false });
});

test("a pending draft or response never overrides a different chat", () => {
  const picked = { scope: "other-project:new", selection: qwen4 };
  const inFlight = { scope: "other-conversation", selection: qwen4 };
  const scope = "conversation";
  assert.deepEqual(resolveComposerModel(scope, inFlight, picked, { scope, selection: qwen38 }),
    { selection: qwen38, overridesSaved: false });
  assert.deepEqual(resolveComposerModel("new-conversation", null, null, { scope, selection: qwen38 }),
    { selection: null, overridesSaved: false });
});
