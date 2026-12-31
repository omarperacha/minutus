import assert from "node:assert/strict";
import test from "node:test";
import { settingsCatalogueOrder } from "./catalogueOrder.ts";

const qwen = { id: "qwen/qwen4-35b-a3b" };
const glimmer = { id: "meta-models/muse-glimmer-1.5-30b" };
const inkling = { id: "thinkingmachines/inkling-2-mini" };

test("Settings puts Glimmer above Inkling while preserving recommendation order and the input", () => {
  const other = { id: "other/model" };
  const catalogue = [qwen, inkling, other, glimmer];
  assert.deepEqual(settingsCatalogueOrder(catalogue), [qwen, glimmer, inkling, other]);
  assert.deepEqual(catalogue, [qwen, inkling, other, glimmer]);
});

test("Settings preserves the supplied order when no move is needed", () => {
  for (const catalogue of [[qwen, glimmer], [qwen, inkling], [qwen, glimmer, inkling]]) {
    assert.deepEqual(settingsCatalogueOrder(catalogue), catalogue);
  }
});
