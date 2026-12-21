/**
 * The id `workbench.action.openWalkthrough` takes for one step of a walkthrough:
 * `<publisher>.<name>#<walkthrough id>#<step id>`. The extension id comes from
 * `context.extension.id`, so a change of publisher cannot leave a stale id here.
 */
export const WELCOME_WALKTHROUGH_ID = "volute.welcome";
export const PRIVACY_STEP_ID = "volute.welcome.privacy";

export function walkthroughStepId(extensionId: string, walkthroughId: string, stepId: string): string {
  return `${extensionId}#${walkthroughId}#${stepId}`;
}
