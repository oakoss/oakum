#!/usr/bin/env node
// Usage: node npm/build.mjs <version> <archives-dir> <out-dir>
//
// Writes one package directory per entry in platforms.json, then the
// @oakoss/oakum package that depends on them, from the release archives.
// publish.mjs publishes them in that order.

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

// The output documents' schemas, one file per version: the `.json` files
// `release-archive.sh` packs, `release-assets.sh` expects, and the package carries.
export const SCHEMAS = join(here, '..', 'crates', 'oakum', 'schemas');
export function schemaFiles() {
  const files = readdirSync(SCHEMAS).filter((file) => file.endsWith('.json') && !file.startsWith('.'));
  if (files.length === 0) throw new Error(`no schemas in ${SCHEMAS}`);
  return files.map((file) => join('schemas', file));
}

// The file the binary embeds, at the path intent reads (ADR-0017).
export const SKILL_SOURCE = join(here, '..', 'crates', 'oakum', 'skills', 'oakum', 'SKILL.md');
const SKILL_PATH = join('skills', 'oakum', 'SKILL.md');

// intent reports a skill whose library_version trails the installed package.
export function stampSkill(text, version) {
  const stamped = text.replace(/^( {2}library: .*)$/m, `$1\n  library_version: '${version}'`);
  if (stamped === text) throw new Error('the skill frontmatter has no metadata.library line');
  return stamped;
}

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
    // tanstack-intent: how intent finds the skill in node_modules.
    keywords: ['release', 'versioning', 'changelog', 'semver', 'monorepo', 'tanstack-intent'],
    bin: { oakum: 'oakum.js' },
    files: ['oakum.js', 'platforms.json', 'skills', 'schemas', ...DOCS],
    engines: { node: '>=14.14' },
    optionalDependencies: Object.fromEntries(table.packages.map((p) => [p.name, version])),
  };
}

function extract(archive, target, into) {
  try {
    if (archive.endsWith('.zip')) {
      execFileSync('unzip', ['-q', archive, '-d', into], { stdio: 'pipe' });
    } else {
      execFileSync('tar', ['-xJf', archive, '-C', into], { stdio: 'pipe' });
    }
  } catch (err) {
    throw new Error(`could not unpack ${archive}: ${String(err.stderr || err.message).trim()}`);
  }
  // The tarballs hold one `oakum-<target>/` directory; the zip is flat.
  const nested = join(into, `oakum-${target}`);
  return existsSync(nested) ? nested : into;
}

const exeName = (entry) => (entry.target.includes('windows') ? 'oakum.exe' : 'oakum');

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
  const found = table.packages.map((entry) => [entry, findArchive(archives, entry.target)]);
  const scratch = mkdtempSync(join(tmpdir(), 'oakum-npm-'));
  try {
    // Unpack and check every archive before writing, so a bad one leaves no
    // platform packages behind without the main package that names them.
    const unpacked = found.map(([entry, archive], i) => {
      const dir = extract(archive, entry.target, mkdtempSync(join(scratch, 'x-')));
      // The main package's docs come from the first archive.
      const needs = [exeName(entry), ...(i === 0 ? [...DOCS, ...schemaFiles()] : ['LICENSE'])];
      const missing = needs.filter((file) => !existsSync(join(dir, file)));
      if (missing.length > 0) {
        throw new Error(`${archive} lacks ${missing.join(', ')}`);
      }
      return dir;
    });
    const docsFrom = unpacked[0];
    rmSync(out, { recursive: true, force: true });
    for (const [i, [entry]] of found.entries()) {
      const exe = exeName(entry);
      const dir = packageDir(out, entry.name);
      const from = unpacked[i];
      mkdirSync(join(dir, 'bin'), { recursive: true });
      copyFileSync(join(from, exe), join(dir, 'bin', exe));
      chmodSync(join(dir, 'bin', exe), 0o755);
      copyFileSync(join(from, 'LICENSE'), join(dir, 'LICENSE'));
      writeJson(join(dir, 'package.json'), platformManifest(entry, version));
    }
    const main = packageDir(out, '@oakoss/oakum');
    mkdirSync(main, { recursive: true });
    mkdirSync(join(main, 'schemas'), { recursive: true });
    for (const doc of [...DOCS, ...schemaFiles()]) copyFileSync(join(docsFrom, doc), join(main, doc));
    copyFileSync(join(here, 'oakum.js'), join(main, 'oakum.js'));
    chmodSync(join(main, 'oakum.js'), 0o755);
    writeJson(join(main, 'platforms.json'), { packages: table.packages });
    mkdirSync(dirname(join(main, SKILL_PATH)), { recursive: true });
    writeFileSync(join(main, SKILL_PATH), stampSkill(readFileSync(SKILL_SOURCE, 'utf8'), version));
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
