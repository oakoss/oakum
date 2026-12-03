#!/usr/bin/env node
// Usage: node npm/build.mjs <version> <archives-dir> <out-dir>
//
// Writes one package directory per entry in platforms.json, then the
// @oakoss/oakum package that depends on them, from cargo-dist's release
// archives. publish.mjs publishes them in that order.

import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const table = JSON.parse(readFileSync(join(here, 'platforms.json'), 'utf8'));

const shared = {
  description: 'A polyglot release tool that derives dependent version bumps from the dependency graph',
  license: 'MIT',
  author: 'Jace Babin',
  homepage: 'https://github.com/oakoss/oakum',
  // npm provenance rejects a publish whose repository is not the building one.
  repository: { type: 'git', url: 'git+https://github.com/oakoss/oakum.git' },
};

const DOCS = ['README.md', 'LICENSE', 'CHANGELOG.md', 'schema.json'];

export function packageDir(out, name) {
  return join(out, name.replace(/^@[^/]+\//, ''));
}

export function platformManifest(entry, version) {
  const unique = (values) => [...new Set(values)];
  const manifest = {
    name: entry.name,
    version,
    ...shared,
    description: `The ${entry.target} binary for @oakoss/oakum`,
    os: unique(entry.hosts.map((h) => h.split('-')[0])),
    cpu: unique(entry.hosts.map((h) => h.split('-')[1])),
  };
  if (entry.libc) manifest.libc = entry.libc;
  manifest.files = ['bin', 'LICENSE'];
  manifest.preferUnplugged = true;
  return manifest;
}

export function mainManifest(version) {
  return {
    name: '@oakoss/oakum',
    version,
    ...shared,
    keywords: ['release', 'versioning', 'changelog', 'semver', 'monorepo'],
    bin: { oakum: 'oakum.js' },
    files: ['oakum.js', 'platforms.json', ...DOCS],
    engines: { node: '>=14.14' },
    optionalDependencies: Object.fromEntries(table.packages.map((p) => [p.name, version])),
  };
}

function extract(archive, into) {
  if (archive.endsWith('.zip')) {
    execFileSync('unzip', ['-q', archive, '-d', into]);
  } else {
    execFileSync('tar', ['-xJf', archive, '-C', into]);
  }
  // cargo-dist's tarballs hold one `oakum-<target>/` directory; its zips are flat.
  const [only] = readdirSync(into);
  const nested = join(into, only);
  return existsSync(join(nested, 'LICENSE')) ? nested : into;
}

function findArchive(archives, target) {
  for (const ext of ['.tar.xz', '.zip']) {
    const path = join(archives, `oakum-${target}${ext}`);
    if (existsSync(path)) return path;
  }
  throw new Error(`no archive for ${target} in ${archives}`);
}

const writeJson = (path, value) => writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`);

export function build(version, archives, out) {
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error(`not a version: ${version}`);
  }
  // Every archive must exist before anything is written, so a missing target
  // leaves no main package that names it.
  const found = table.packages.map((entry) => [entry, findArchive(archives, entry.target)]);
  rmSync(out, { recursive: true, force: true });
  const scratch = mkdtempSync(join(tmpdir(), 'oakum-npm-'));
  try {
    let docsFrom;
    for (const [entry, archive] of found) {
      const unpacked = extract(archive, mkdtempSync(join(scratch, 'x-')));
      docsFrom ??= unpacked;
      const exe = entry.target.includes('windows') ? 'oakum.exe' : 'oakum';
      const dir = packageDir(out, entry.name);
      mkdirSync(join(dir, 'bin'), { recursive: true });
      copyFileSync(join(unpacked, exe), join(dir, 'bin', exe));
      chmodSync(join(dir, 'bin', exe), 0o755);
      copyFileSync(join(unpacked, 'LICENSE'), join(dir, 'LICENSE'));
      writeJson(join(dir, 'package.json'), platformManifest(entry, version));
    }
    const main = packageDir(out, '@oakoss/oakum');
    mkdirSync(main, { recursive: true });
    for (const doc of DOCS) copyFileSync(join(docsFrom, doc), join(main, doc));
    copyFileSync(join(here, 'oakum.js'), join(main, 'oakum.js'));
    chmodSync(join(main, 'oakum.js'), 0o755);
    writeJson(join(main, 'platforms.json'), { packages: table.packages });
    writeJson(join(main, 'package.json'), mainManifest(version));
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
  return [...table.packages.map((p) => p.name), '@oakoss/oakum'].map((name) => packageDir(out, name));
}

if (import.meta.main) {
  const [version, archives, out] = process.argv.slice(2);
  if (!out) {
    console.error('usage: node npm/build.mjs <version> <archives-dir> <out-dir>');
    process.exit(64);
  }
  for (const dir of build(version, archives, out)) console.log(dir);
}
