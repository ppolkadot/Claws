import assert from "node:assert/strict";
import { test } from "node:test";
import * as queue from "../../.test-build/queue-events.js";

const job = (id, revision, status = "downloading") => ({ id, revision, createdAt: 0, status });
const update = (item) => ({ schemaVersion: 1, jobId: item.id, revision: item.revision, job: item });
const deletion = (id, revision) => ({ schemaVersion: 1, jobId: id, revision });
const cut = (watermark, jobs = []) => ({ schemaVersion: 1, watermark, jobs });
const version = (item) => item.revision;

test("a snapshot covers removed rows but not newer events from unrelated jobs", () => {
  const table = new queue.JobTable();
  assert.equal(typeof table.installSnapshot, "function");
  assert.equal(table.installSnapshot(cut(100, [job("one", 88)]), version), true);
  assert.equal(table.apply(update(job("deleted-before-bootstrap", 99))).kind, "ignored");
  assert.equal(table.apply(update(job("later", 110))).kind, "added");
  assert.equal(table.apply(update(job("earlier", 101))).kind, "added");
  assert.equal(table.apply(update(job("bad", NaN))).kind, "ignored");
  assert.equal(table.installSnapshot(cut(109), version), false);
  assert.equal(table.get("later").revision, 110);
});

test("malformed envelopes are rejected without throwing or changing the current queue", () => {
  const table = new queue.JobTable();
  assert.equal(table.installSnapshot(cut(1, [job("keep", 1)]), version), true);
  assert.equal(table.installSnapshot(null, version), false);
  assert.equal(table.apply(null).kind, "ignored");
  assert.equal(table.apply({ schemaVersion: 1, revision: 2 }).kind, "ignored");
  assert.equal(table.applyBatch({ schemaVersion: 1, jobs: [null] }).added.length, 0);
  assert.equal(table.remove(null), false);
  assert.equal(table.get("keep").revision, 1);
});

test("more than 5000 deletions require a snapshot rather than evicting uncovered tombstones", () => {
  const table = new queue.JobTable();
  const x = job("gone", 1);
  table.apply(update(x));
  assert.equal(table.remove(deletion("gone", 2)), true);
  for (let i = 0; i < 5010; i++) table.remove(deletion("other" + i, i + 3));
  assert.equal(table.needsSnapshot, true);
  assert.equal(table.apply(update(x)).kind, "ignored");
  assert.equal(table.get("gone"), undefined);
  assert.equal(table.installSnapshot(cut(5012), version), true);
  assert.equal(table.needsSnapshot, false);
  assert.equal(table.applyBatch({ schemaVersion: 1, jobs: [update(x)] }).added.length, 0);
  assert.equal(table.apply(update(job("fresh", 5013))).kind, "added");
});

test("overflow invalidates an in-flight reading and replays only a bounded fresh tail", () => {
  const stage = new queue.QueueSnapshotStage(3);
  const first = stage.begin();
  const seen = [];
  assert.equal(stage.hold(2, () => seen.push("covered by next snapshot")), true);
  assert.equal(stage.hold(2, () => seen.push("overflow covered by next snapshot")), true);
  assert.equal(stage.finish(first), null);
  const next = stage.begin();
  assert.equal(stage.hold(1, () => seen.push("newer reply")), true);
  for (const replay of stage.finish(next)) replay();
  assert.deepEqual(seen, ["newer reply"]);
  assert.equal(stage.hold(1, () => assert.fail("live actions are not held")), false);
});

test("request-time minimum includes lost revisions without rejecting newer buffered events", () => {
  const stage = new queue.QueueSnapshotStage(1);
  stage.observe(105);
  const old = stage.begin();
  stage.observe(108);
  assert.equal(stage.covers(old, 104), false);
  assert.equal(stage.covers(old, 105), true);
  stage.hold(2, () => assert.fail("overflow discards the batch"));
  assert.equal(stage.covers(old, 108), false);
  const next = stage.begin();
  assert.equal(stage.covers(next, 107), false);
  assert.equal(stage.covers(next, 108), true);
});

test("rebase the notification tracker before staged events, preserving genuinely new completions", () => {
  const stage = new queue.QueueSnapshotStage(8);
  const table = new queue.JobTable();
  const tracker = new queue.StatusTransitions();
  table.load([job("A", 70), job("B", 71)], version);
  tracker.seed(table.values());
  const seen = [];
  const apply = (item) => {
    const outcome = table.apply(update(item));
    if (outcome.kind === "ignored") return;
    if (tracker.observe(item)) seen.push(item.id);
  };
  const generation = stage.begin();
  const finished = job("B", 87, "completed");
  stage.hold(1, () => apply(job("A", 86, "completed")));
  stage.hold(1, () => apply(finished));
  stage.hold(1, () => apply(finished));
  stage.hold(1, () => apply(job("C", 77)));
  assert.equal(table.installSnapshot(cut(85, [job("A", 80, "completed"), job("B", 71)]), version), true);
  tracker.seed(table.values());
  for (const replay of stage.finish(generation)) replay();
  assert.deepEqual(seen, ["B"]);
  assert.equal(table.get("C"), undefined);
});
