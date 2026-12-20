#!/usr/bin/env node
/** Dependency-free check of the CVC Agent Skill.
 *
 * The skill lives in skills/cvc/SKILL.md, where agents that load skills find it.
 * The Claude Code plugin is fetched from plugins/claude-code alone (a git-subdir
 * source), so it carries its own copy in plugins/claude-code/skills/cvc/SKILL.md.
 * This script requires the two to be byte-identical and the frontmatter to
 * follow the agentskills.io format (name equal to the directory name, a
 * description of 1 to 1024 characters). The agentskills reference validator
 * (skills-ref) is the fuller check; run it locally before changing the format.
 *
 *   node .github/scripts/check-agent-skill.mjs
 */
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const CANONICAL = 'skills/cvc/SKILL.md';
const BUNDLED = 'plugins/claude-code/skills/cvc/SKILL.md';
const problems = [];
const read = path => { try { return readFileSync(resolve(root, path), 'utf8'); } catch { problems.push(`${path}: file is missing`); return null; } };

const canonical = read(CANONICAL);
const bundled = read(BUNDLED);
if (canonical !== null && bundled !== null && canonical !== bundled) {
  problems.push(`${BUNDLED} differs from ${CANONICAL}; copy it: cp ${CANONICAL} ${BUNDLED}`);
}
if (canonical !== null) {
  const match = /^---\n([\s\S]*?)\n---\n/.exec(canonical);
  if (!match) problems.push(`${CANONICAL}: frontmatter between --- lines is missing`);
  else {
    const field = key => new RegExp(`^${key}: (.+)$`, 'm').exec(match[1])?.[1].trim();
    const name = field('name');
    const description = field('description');
    if (name !== 'cvc') problems.push(`${CANONICAL}: name must be "cvc" (the directory name); found ${JSON.stringify(name)}`);
    if (!description || description.length > 1024) problems.push(`${CANONICAL}: description must be 1 to 1024 characters; found ${description?.length ?? 0}`);
  }
}
if (problems.length > 0) {
  for (const problem of problems) console.error(problem);
  console.error(`Agent Skill check failed with ${problems.length} problem${problems.length === 1 ? '' : 's'}.`);
  process.exit(1);
}
console.log('Agent Skill check passed: skills/cvc and the Claude Code plugin copy are identical.');
