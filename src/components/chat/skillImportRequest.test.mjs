import assert from "node:assert/strict";
import test from "node:test";
import { skillImportRequest } from "../skills/importRequest.ts";

test("an explicit chat add request routes exactly one GitHub URL", () => {
  assert.deepEqual(skillImportRequest("Add this skill: https://github.com/anthropics/skills"), {
    kind: "github", url: "https://github.com/anthropics/skills",
  });
  assert.deepEqual(skillImportRequest("add this skill"), { kind: "source" });
  assert.deepEqual(
    skillImportRequest("add this skill https://github.com/one/repo https://github.com/two/repo"),
    { kind: "source" },
  );
});

test("ordinary chat, quotes, and lookalike hosts cannot initiate a GitHub import", () => {
  assert.equal(skillImportRequest("Should we add this skill https://github.com/one/repo"), null);
  assert.equal(skillImportRequest("> add this skill https://github.com/one/repo"), null);
  assert.equal(skillImportRequest("add this skill to the project plan"), null);
  assert.deepEqual(skillImportRequest("add this skill https://github.com.example.net/one/repo"), { kind: "source" });
});
