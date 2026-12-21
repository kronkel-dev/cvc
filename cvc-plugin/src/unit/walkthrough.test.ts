import * as assert from "assert";
import * as fs from "fs";
import * as path from "path";
import test from "node:test";
import { PRIVACY_STEP_ID, walkthroughStep, WELCOME_WALKTHROUGH_ID } from "../walkthrough";

const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "..", "package.json"), "utf8"));

// VS Code's openWalkthrough takes a category string or { category, step }; see src/walkthrough.ts.
test("a walkthrough step is the { category, step } object VS Code's openWalkthrough takes", () => {
  assert.deepStrictEqual(walkthroughStep("kronkel.cvc-vscode", "volute.welcome", "volute.welcome.privacy"), {
    category: "kronkel.cvc-vscode#volute.welcome",
    step: "volute.welcome.privacy",
  });
});

test("the privacy step is a step of the welcome walkthrough in the manifest", () => {
  const walkthrough = manifest.contributes.walkthroughs.find((entry: { id: string }) => entry.id === WELCOME_WALKTHROUGH_ID);
  assert.ok(walkthrough, "the welcome walkthrough is declared");
  assert.ok(walkthrough.steps.some((step: { id: string }) => step.id === PRIVACY_STEP_ID), "the privacy step is declared");
});

test("the manifest's publisher and name make the extension id the release publishes", () => {
  assert.strictEqual(`${manifest.publisher}.${manifest.name}`, "kronkel.cvc-vscode");
});
