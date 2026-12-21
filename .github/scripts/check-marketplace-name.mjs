#!/usr/bin/env node
// Read-only pre-tag guard: the VS Code Marketplace requires an extension's short
// `name` to be unique across ALL publishers. v0.8.1 was rejected at publish time
// ("The extension 'cvc' already exists in the Marketplace") because publisher
// `volute` already held `cvc`. This asks the public gallery whether any extension
// OTHER than ours already uses cvc-plugin/package.json's `name` and fails if so.
//
// It publishes nothing and needs no credentials: one anonymous POST to the public
// gallery query API (filterType 10 = free-text search), filtered client-side to an
// exact `extensionName` match. A network failure, a non-200 reply or a reply it
// cannot read fails closed, because an unconfirmed name is not a free name.
//
// Usage:
//   node .github/scripts/check-marketplace-name.mjs [--name <name>] [--publisher <publisher>]
//   node .github/scripts/check-marketplace-name.mjs --self-test
// --name / --publisher default to the manifest; overriding them is for testing the
// guard itself (for example --name cvc must fail while publisher volute owns it).
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const QUERY_URL = 'https://marketplace.visualstudio.com/_apis/public/gallery/extensionquery';
const PAGE_SIZE = 100;
const MAX_PAGES = 20;
const MANIFEST = fileURLToPath(new URL('../../cvc-plugin/package.json', import.meta.url));

export function readManifestIdentity(path = MANIFEST) {
  const { name, publisher } = JSON.parse(readFileSync(path, 'utf8'));
  if (typeof name !== 'string' || !name || typeof publisher !== 'string' || !publisher) throw new Error(`${path} has no name or publisher`);
  return { name, publisher };
}

export function queryBody(searchText, pageNumber) {
  return {
    filters: [{ criteria: [{ filterType: 10, value: searchText }, { filterType: 8, value: 'Microsoft.VisualStudio.Code' }], pageNumber, pageSize: PAGE_SIZE }],
    flags: 0,
  };
}

/** Extensions of one gallery reply page as { id, name, publisher }; throws on an unreadable reply. */
export function parsePage(reply) {
  const extensions = reply?.results?.[0]?.extensions;
  if (!Array.isArray(extensions)) throw new Error('gallery reply has no results[0].extensions array');
  return extensions.map(entry => {
    const name = entry?.extensionName;
    const publisher = entry?.publisher?.publisherName;
    if (typeof name !== 'string' || typeof publisher !== 'string') throw new Error('gallery reply has an extension without extensionName or publisher.publisherName');
    return { id: `${publisher}.${name}`, name, publisher };
  });
}

/** Extensions named exactly `name` that belong to a publisher other than `publisher`. */
export function conflicts(extensions, name, publisher) {
  const lower = value => value.toLowerCase();
  return extensions.filter(entry => lower(entry.name) === lower(name) && lower(entry.publisher) !== lower(publisher));
}

export async function findConflicts({ name, publisher, post }) {
  const seen = [];
  for (let page = 1; page <= MAX_PAGES; page += 1) {
    const extensions = parsePage(await post(queryBody(name, page)));
    seen.push(...extensions);
    if (extensions.length < PAGE_SIZE) return conflicts(seen, name, publisher);
  }
  throw new Error(`gallery returned more than ${MAX_PAGES * PAGE_SIZE} results for ${JSON.stringify(name)}; cannot confirm the name is free`);
}

async function httpPost(body) {
  const response = await fetch(QUERY_URL, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'application/json;api-version=7.1-preview.1' },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(30_000),
  });
  if (!response.ok) throw new Error(`gallery answered HTTP ${response.status}`);
  return response.json();
}

function selfTest() {
  const assert = (condition, message) => { if (!condition) throw new Error(`self-test failed: ${message}`); };
  const entry = (publisher, name) => ({ extensionName: name, publisher: { publisherName: publisher } });
  const page = (...entries) => ({ results: [{ extensions: entries }] });
  const list = parsePage(page(entry('volute', 'cvc'), entry('nengneng', 'CVCode'), entry('kronkel', 'cvc-vscode')));
  assert(conflicts(list, 'cvc', 'kronkel').map(e => e.id).join() === 'volute.cvc', 'another publisher holding the name conflicts');
  assert(conflicts(list, 'cvc-vscode', 'kronkel').length === 0, 'our own listing is not a conflict');
  assert(conflicts(list, 'cvcode', 'kronkel').map(e => e.id).join() === 'nengneng.CVCode', 'names compare case-insensitively');
  assert(conflicts(list, 'cvc-v', 'kronkel').length === 0, 'a fuzzy search hit is not an exact match');
  assert(conflicts([], 'cvc', 'kronkel').length === 0, 'an empty result is free');
  for (const bad of [null, {}, { results: [] }, { results: [{}] }, page({ extensionName: 'x' }), page({ publisher: { publisherName: 'p' } })]) {
    let threw = false; try { parsePage(bad); } catch { threw = true; }
    assert(threw, `unreadable reply is rejected: ${JSON.stringify(bad)}`);
  }
  const body = queryBody('cvc', 2);
  assert(body.filters[0].criteria[0].filterType === 10 && body.filters[0].criteria[0].value === 'cvc' && body.filters[0].pageNumber === 2, 'query is a filterType 10 search');
  const manifest = readManifestIdentity();
  assert(manifest.publisher === 'kronkel' && /^[a-z0-9-]+$/.test(manifest.name), 'manifest identity is readable');
  return findConflicts({
    name: 'cvc', publisher: 'kronkel',
    post: async request => (request.filters[0].pageNumber === 1
      ? page(...Array.from({ length: PAGE_SIZE }, (_, i) => entry('other', `filler-${i}`)))
      : page(entry('volute', 'cvc'))),
  }).then(found => {
    assert(found.map(e => e.id).join() === 'volute.cvc', 'a conflict on the second page is found');
    console.log('check-marketplace-name self-test passed');
  });
}

async function main(argv) {
  if (argv.includes('--self-test')) return selfTest();
  const options = readManifestIdentity();
  for (let index = 0; index < argv.length; index += 1) {
    if (argv[index] === '--name') options.name = argv[++index];
    else if (argv[index] === '--publisher') options.publisher = argv[++index];
    else throw new Error(`Unknown argument ${JSON.stringify(argv[index])}`);
  }
  if (!options.name || !options.publisher) throw new Error('--name and --publisher need a value');
  const found = await findConflicts({ ...options, post: httpPost });
  if (found.length > 0) {
    console.error(`The Marketplace requires a unique extension name across all publishers. ${JSON.stringify(options.name)} is already used by ${found.map(e => e.id).join(', ')}; ${options.publisher}.${options.name} cannot be published. Rename "name" in cvc-plugin/package.json before tagging.`);
    process.exit(1);
  }
  console.log(`OK: no extension named ${JSON.stringify(options.name)} exists under a publisher other than ${options.publisher}; ${options.publisher}.${options.name} is free to publish.`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => { console.error(`check-marketplace-name: ${error.message}`); process.exit(1); });
}
