import assert from "node:assert/strict";
import test from "node:test";
import { capacityForModel, contextOptionsForModel, contextTokensForModel, modelAvailabilityLabel, localFileActionLabel, savedContextCapacity, supportsExtendedQwen4Output } from "./availability.ts";

test("first presentation offers import while missing registered files offer locate", () => {
  assert.equal(modelAvailabilityLabel({ registrationState: "notInstalled" }), "Not installed");
  assert.equal(localFileActionLabel({ registrationState: "notInstalled", externalFiles: false }), "Import from local files");
  assert.equal(modelAvailabilityLabel({ registrationState: "unavailable" }), "Unavailable — file missing or inaccessible");
  assert.equal(localFileActionLabel({ registrationState: "unavailable", externalFiles: true }), "Locate files…");
});

test("Qwen4 exposes context choices through 1M with 32k as the default", () => {
  const qwen4 = { id: "qwen/qwen4-35b-a3b", contextLimitTokens: 1_048_576 };
  assert.deepEqual(contextOptionsForModel(qwen4).map(({ tokens }) => tokens),
    [16_384, 32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576]);
  assert.equal(contextTokensForModel(savedContextCapacity(undefined), qwen4), null);
  for (const { key, tokens } of contextOptionsForModel(qwen4).filter(({ key }) => key !== "default")) {
    assert.equal(contextTokensForModel(savedContextCapacity(key), qwen4), tokens);
    assert.equal(capacityForModel(key, qwen4), key);
  }
  assert.equal(contextTokensForModel("max", qwen4), 262_144);
});

test("a saved Qwen4 capacity respects the selected legacy model's limit", () => {
  const qwen38 = { id: "qwen3.8", contextLimitTokens: 262_144 };
  assert.equal(capacityForModel("1m", qwen38), "max");
  assert.equal(contextTokensForModel("512k", qwen38), 262_144);
  assert.equal(contextTokensForModel("max", qwen38), 262_144);
  assert.equal(capacityForModel("1m", { id: "small-model", contextLimitTokens: 32_768 }), "default");
});

test("extended output is available to Qwen4 at 64k and above", () => {
  const qwen4 = { id: "qwen/qwen4-35b-a3b", contextLimitTokens: 1_048_576 };
  for (const capacity of ["large", "extraLarge", "256k", "512k", "1m"]) {
    assert.equal(supportsExtendedQwen4Output(capacity, qwen4), true);
  }
  for (const capacity of ["small", "default"]) {
    assert.equal(supportsExtendedQwen4Output(capacity, qwen4), false);
  }
  assert.equal(supportsExtendedQwen4Output("1m", { ...qwen4, id: "qwen/qwen3.8-27b" }), false);
  assert.equal(supportsExtendedQwen4Output("1m", { ...qwen4, contextLimitTokens: 32_768 }), false);
});

test("changed files offer recovery while available models do not offer import", () => {
  assert.equal(modelAvailabilityLabel({ registrationState: "verificationFailed" }), "Verification failed — files changed");
  assert.equal(localFileActionLabel({ registrationState: "verificationFailed", externalFiles: true }), "Locate files…");
  assert.equal(modelAvailabilityLabel({ registrationState: "available" }), "Available");
  assert.equal(localFileActionLabel({ registrationState: "available", externalFiles: true }), null);
  assert.equal(localFileActionLabel({ registrationState: "available", externalFiles: false }), null);
});
