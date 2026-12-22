// Keeps docs/specs/feature-tests.md honest: every spec it names exists, and every spec is named in it.
//   node tests/e2e/check-features.mjs
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const table = readFileSync(join(here, '../../docs/specs/feature-tests.md'), 'utf8')
  .split('\n')
  .filter((line) => line.startsWith('|'));

const specs = (dir, prefix) =>
  readdirSync(join(here, dir))
    .filter((f) => f.endsWith('.spec.ts'))
    .map((f) => prefix + f.replace('.spec.ts', ''));
const existing = new Set([...specs('.', ''), ...specs('android', 'android/')]);
// In a row, a name in backticks that looks like a spec: lower case, dashes, one folder at most. The first
// cell is the feature's own text.
const named = new Set(
  table.flatMap((line) => {
    const cells = line.split('|').slice(2).join('|');
    return [...cells.matchAll(/`((?:android\/)?[a-z][a-z0-9-]*)`/g)].map((m) => m[1]);
  }),
);

const problems = [
  ...[...named].filter((n) => !existing.has(n)).map((n) => `feature-tests.md names ${n}, which has no spec`),
  ...[...existing].filter((n) => !named.has(n)).map((n) => `${n}.spec.ts is not in feature-tests.md`),
];
for (const p of problems) console.error(p);
console.log(`${existing.size} specs, ${named.size} named in the feature table`);
process.exit(problems.length > 0 ? 1 : 0);
