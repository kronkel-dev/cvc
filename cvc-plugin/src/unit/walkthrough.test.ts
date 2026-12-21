import * as assert from "assert";
import * as fs from "fs";
import * as path from "path";
import test from "node:test";
import { PRIVACY_STEP_ID, walkthroughStepId, WELCOME_WALKTHROUGH_ID } from "../walkthrough";

const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "..", "package.json"), "utf8"));

test("a walkthrough step id starts with the extension id", () => {
  assert.strictEqual(walkthroughStepId("kronkel.cvc", "volute.welcome", "volute.welcome.privacy"), "kronkel.cvc#volute.welcome#volute.welcome.privacy");
});

test("the privacy step is a step of the welcome walkthrough in the manifest", () => {
  const walkthrough = manifest.contributes.walkthroughs.find((entry: { id: string }) => entry.id === WELCOME_WALKTHROUGH_ID);
  assert.ok(walkthrough, "the welcome walkthrough is declared");
  assert.ok(walkthrough.steps.some((step: { id: string }) => step.id === PRIVACY_STEP_ID), "the privacy step is declared");
});

test("the manifest's publisher and name make the extension id the release publishes", () => {
  assert.strictEqual(`${manifest.publisher}.${manifest.name}`, "kronkel.cvc");
});
