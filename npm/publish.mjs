#!/usr/bin/env node
// Usage: node npm/publish.mjs <package-dir>...
//
// Publishes in the order given and stops at the first failure, so the main
// package, listed last, never goes out without its platform packages. A
// version already on the registry is skipped, so a re-run finishes the job.

import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const npm = process.env.OAKUM_NPM || 'npm';

// `npm view` exits 1 both for a version the registry lacks and for a registry
// it could not reach; only the JSON error code tells them apart.
export function published(name, version) {
  const run = spawnSync(npm, ['view', '--json', `${name}@${version}`, 'version'], {
    encoding: 'utf8',
    shell: process.platform === 'win32',
  });
  let body;
  try {
    body = JSON.parse(run.stdout || 'null');
  } catch (_err) {
    body = null;
  }
  if (run.status === 0 && body === version) return true;
  if (body && body.error && body.error.code === 'E404') return false;
  throw new Error(
    `could not tell whether ${name}@${version} is published (npm view exit ${run.status}): ${run.stderr || run.stdout}`,
  );
}

export function publish(dirs) {
  // npm reads a relative `a/b` as a GitHub repository, not a directory.
  for (const dir of dirs.map((d) => resolve(d))) {
    const { name, version } = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
    if (published(name, version)) {
      console.log(`${name}@${version} is already published; skipped`);
      continue;
    }
    execFileSync(npm, ['publish', '--access', 'public', dir], {
      stdio: 'inherit',
      shell: process.platform === 'win32',
    });
  }
}

if (import.meta.main) {
  const dirs = process.argv.slice(2);
  if (dirs.length === 0) {
    console.error('usage: node npm/publish.mjs <package-dir>...');
    process.exit(64);
  }
  publish(dirs);
}
