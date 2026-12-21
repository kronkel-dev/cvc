/**
 * The argument `workbench.action.openWalkthrough` takes to open one step of a
 * walkthrough: `{ category: "<publisher>.<name>#<walkthrough id>", step: "<step id>" }`.
 * VS Code's handler (src/vs/workbench/contrib/welcomeGettingStarted/browser/
 * gettingStarted.contribution.ts, `run`: `walkthroughID: string | { category: string; step: string }`)
 * takes the category from the string or the object and, for an object, forms the
 * step as `${walkthroughID.category}#${walkthroughID.step}`. A three-part string
 * would be taken whole as a category and match nothing. The extension id comes from
 * `context.extension.id`, so a change of publisher cannot leave it stale.
 */
export const WELCOME_WALKTHROUGH_ID = "volute.welcome";
export const PRIVACY_STEP_ID = "volute.welcome.privacy";

export function walkthroughStep(extensionId: string, walkthroughId: string, stepId: string): { category: string; step: string } {
  return { category: `${extensionId}#${walkthroughId}`, step: stepId };
}
