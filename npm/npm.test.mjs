import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { constants, tmpdir } from 'node:os';
import { dirname, join, relative } from 'node:path';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { build, packageDir, schemaFiles, SKILL_SOURCE } from './build.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const table = JSON.parse(readFileSync(join(here, 'platforms.json'), 'utf8'));
const unix = { skip: process.platform === 'win32' && 'needs sh, xz tar and zip' };

const scratch = mkdtempSync(join(tmpdir(), 'oakum-npm-test-'));
after(() => rmSync(scratch, { recursive: true, force: true }));

// release.yml's matrix is the one list of release targets.
test('every release target is packaged or excluded with a reason', () => {
  const workflow = readFileSync(join(here, '..', '.github', 'workflows', 'release.yml'), 'utf8');
  const built = [...workflow.matchAll(/^ {10}- target: (\S+)$/gm)].map((m) => m[1]).sort();
  const covered = [...table.packages.map((p) => p.target), ...Object.keys(table.excluded)];
  assert.ok(built.length > 0, 'no `- target:` lines in release.yml');
  assert.deepEqual(covered.sort(), built);
});

// pnpm reads `musl` in a package name as a libc requirement and skips it on
// glibc hosts (pnpm 12.16.1, measured), whatever the manifest says.
test('no package name carries a libc or toolchain word', () => {
  for (const { name } of table.packages) {
    assert.doesNotMatch(name, /musl|gnu|glibc|msvc/, name);
  }
});

// A stand-in binary: prints its arguments, exits with `exit <n>`, and kills
// itself with `signal <name>`.
const STUB = `#!/bin/sh
case "$1" in
  exit) exit "$2" ;;
  signal) kill -s "$2" $$ ;;
esac
echo "args:$*"
`;

function archives() {
  const dir = join(scratch, 'archives');
  mkdirSync(dir, { recursive: true });
  for (const { target } of table.packages) {
    const stage = join(scratch, 'stage', target);
    const inner = target.includes('windows') ? stage : join(stage, `oakum-${target}`);
    mkdirSync(inner, { recursive: true });
    const exe = target.includes('windows') ? 'oakum.exe' : 'oakum';
    writeFileSync(join(inner, exe), STUB);
    chmodSync(join(inner, exe), 0o755);
    for (const doc of ['README.md', 'LICENSE', 'CHANGELOG.md', 'schema.json']) {
      writeFileSync(join(inner, doc), `${doc}\n`);
    }
    mkdirSync(join(inner, 'schemas'));
    for (const schema of schemaFiles()) writeFileSync(join(inner, schema), '{}\n');
    if (target.includes('windows')) {
      execFileSync('zip', ['-qr', join(dir, `oakum-${target}.zip`), '.'], { cwd: stage });
    } else {
      execFileSync('tar', ['-cJf', join(dir, `oakum-${target}.tar.xz`), '-C', stage, `oakum-${target}`]);
    }
  }
  return dir;
}

let built;
function packages() {
  built ??= build('1.2.3', archives(), join(scratch, 'out'));
  return built;
}
const manifest = (dir) => JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));

test('the main package pins every platform package at its own version', unix, () => {
  const dirs = packages();
  const main = manifest(dirs.at(-1));
  assert.equal(main.name, '@oakoss/oakum');
  assert.equal(main.scripts, undefined);
  assert.deepEqual(main.bin, { oakum: 'oakum.js' });
  assert.ok(main.files.includes('schema.json'));
  assert.ok(main.files.includes('schemas'));
  assert.equal(readFileSync(join(dirs.at(-1), 'schemas', 'release-state.v1.json'), 'utf8'), '{}\n');
  const platforms = dirs.slice(0, -1).map(manifest);
  assert.deepEqual(
    main.optionalDependencies,
    Object.fromEntries(platforms.map((p) => [p.name, '1.2.3'])),
  );
  for (const p of platforms) {
    assert.equal(p.version, '1.2.3');
    assert.equal(p.scripts, undefined);
    assert.equal(p.repository.url, main.repository.url);
  }
});

test('os, cpu, and libc come from the hosts a package serves', unix, () => {
  const byName = Object.fromEntries(packages().map(manifest).map((m) => [m.name, m]));
  const win = byName['@oakoss/oakum-win32-x64'];
  assert.deepEqual([win.os, win.cpu, win.libc], [['win32'], ['x64'], undefined]);
  const winArm = byName['@oakoss/oakum-win32-arm64'];
  assert.deepEqual([winArm.os, winArm.cpu, winArm.libc], [['win32'], ['arm64'], undefined]);
  const x64 = byName['@oakoss/oakum-linux-x64'];
  assert.deepEqual([x64.os, x64.cpu, x64.libc], [['linux'], ['x64'], undefined]);
  const arm = byName['@oakoss/oakum-linux-arm64'];
  assert.deepEqual([arm.os, arm.cpu, arm.libc], [['linux'], ['arm64'], undefined]);
});

test('a missing archive writes nothing', unix, () => {
  packages();
  const partial = join(scratch, 'partial-archives');
  cpSync(join(scratch, 'archives'), partial, { recursive: true });
  const last = table.packages.at(-1).target;
  rmSync(join(partial, `oakum-${last}.zip`), { force: true });
  rmSync(join(partial, `oakum-${last}.tar.xz`), { force: true });
  const out = join(scratch, 'partial-out');
  assert.throws(() => build('1.2.3', partial, out), new RegExp(`no archive for ${last}`));
  assert.equal(existsSync(out), false);
});

// A copy of the stub archives with the last tarball target's archive replaced.
function archivesWith(name, write) {
  packages();
  const dir = join(scratch, name);
  cpSync(join(scratch, 'archives'), dir, { recursive: true });
  const { target } = table.packages.findLast((p) => !p.target.includes('windows'));
  write(join(dir, `oakum-${target}.tar.xz`), target);
  return { dir, target };
}

test('an archive missing a file is named before anything is written', unix, () => {
  const { dir, target } = archivesWith('no-license', (archive, target) => {
    const stage = join(scratch, 'no-license-stage');
    mkdirSync(stage, { recursive: true });
    execFileSync('tar', ['-xJf', archive, '-C', stage]);
    rmSync(join(stage, `oakum-${target}`, 'LICENSE'));
    execFileSync('tar', ['-cJf', archive, '-C', stage, `oakum-${target}`]);
  });
  const out = join(scratch, 'no-license-out');
  assert.throws(() => build('1.2.3', dir, out), new RegExp(`oakum-${target}\\.tar\\.xz lacks LICENSE`));
  assert.equal(existsSync(out), false);
});

test('an archive missing a schema is named before anything is written', unix, () => {
  packages();
  const dir = join(scratch, 'no-schemas');
  cpSync(join(scratch, 'archives'), dir, { recursive: true });
  const { target } = table.packages[0];
  const archive = join(dir, `oakum-${target}.tar.xz`);
  const stage = join(scratch, 'no-schemas-stage');
  mkdirSync(stage, { recursive: true });
  execFileSync('tar', ['-xJf', archive, '-C', stage]);
  rmSync(join(stage, `oakum-${target}`, 'schemas', 'release-state.v1.json'));
  execFileSync('tar', ['-cJf', archive, '-C', stage, `oakum-${target}`]);
  const out = join(scratch, 'no-schemas-out');
  assert.throws(
    () => build('1.2.3', dir, out),
    new RegExp(`oakum-${target}\\.tar\\.xz lacks schemas/release-state\\.v1\\.json`),
  );
  assert.equal(existsSync(out), false);
});

test('a corrupt archive writes nothing and keeps an earlier build', unix, () => {
  const { dir, target } = archivesWith('corrupt', (archive) => writeFileSync(archive, 'not an archive'));
  const out = join(scratch, 'corrupt-out');
  mkdirSync(out);
  writeFileSync(join(out, 'earlier'), '');
  assert.throws(() => build('1.2.3', dir, out), new RegExp(`could not unpack .*oakum-${target}`));
  assert.deepEqual(readdirSync(out), ['earlier']);
  build('1.2.3', join(scratch, 'archives'), out);
  assert.equal(existsSync(join(out, 'earlier')), false);
});

function install() {
  const dirs = packages();
  const tgz = join(scratch, 'tgz');
  mkdirSync(tgz, { recursive: true });
  const packed = (dir) =>
    join(tgz, execFileSync('npm', ['pack', '--silent', '--pack-destination', tgz], { cwd: dir, encoding: 'utf8' }).trim());
  const main = packed(dirs.at(-1));
  const overrides = Object.fromEntries(
    dirs.slice(0, -1).map((dir) => [manifest(dir).name, `file:${packed(dir)}`]),
  );
  const project = join(scratch, 'project');
  mkdirSync(project, { recursive: true });
  writeFileSync(
    join(project, 'package.json'),
    JSON.stringify({ name: 'p', private: true, devDependencies: { '@oakoss/oakum': `file:${main}` }, overrides }),
  );
  execFileSync('npm', ['install', '--offline', '--no-audit', '--no-fund', '--silent'], { cwd: project });
  return project;
}

let project;
function oakum(...args) {
  project ??= install();
  return spawnSync(join(project, 'node_modules', '.bin', 'oakum'), args, { encoding: 'utf8' });
}

test('the launcher passes arguments and output through', unix, () => {
  const run = oakum('check', '--strict');
  assert.equal(run.stdout, 'args:check --strict\n');
  assert.equal(run.status, 0);
});

test('the installed main package carries the docs and schema', unix, () => {
  oakum('exit', '0');
  for (const doc of ['README.md', 'LICENSE', 'CHANGELOG.md', 'schema.json']) {
    const installed = join(project, 'node_modules', '@oakoss', 'oakum', doc);
    assert.equal(readFileSync(installed, 'utf8'), `${doc}\n`);
  }
});

// The npm copy is the file the binary embeds, stamped with the package version.
test('the installed main package carries the embedded skill where intent reads it', unix, () => {
  oakum('exit', '0');
  const installed = join(project, 'node_modules', '@oakoss', 'oakum');
  assert.ok(manifest(installed).keywords.includes('tanstack-intent'));
  const skill = readFileSync(join(installed, 'skills', 'oakum', 'SKILL.md'), 'utf8');
  const source = readFileSync(SKILL_SOURCE, 'utf8');
  assert.equal(skill.replace("\n  library_version: '1.2.3'", ''), source);
  assert.match(skill, /^ {2}library: '@oakoss\/oakum'\n {2}library_version: '1\.2\.3'$/m);
});

test('the launcher exits with the binary’s exit code', unix, () => {
  for (const code of [1, 2, 3]) assert.equal(oakum('exit', String(code)).status, code);
});

test('a binary killed by a signal exits 128 plus its number', unix, () => {
  for (const signal of ['TERM', 'USR1', 'PIPE']) {
    const run = oakum('signal', signal);
    assert.equal(run.status, 128 + constants.signals[`SIG${signal}`], signal);
  }
});

test('a binary that cannot run is named, and is not a success', unix, () => {
  oakum('exit', '0');
  const host = table.packages.find((p) => p.hosts.includes(`${process.platform}-${process.arch}`));
  const binary = join(project, 'node_modules', ...host.name.split('/'), 'bin', 'oakum');
  chmodSync(binary, 0o644);
  try {
    const run = oakum('exit', '0');
    assert.equal(run.status, 1);
    assert.match(run.stderr, /could not run .*bin\/oakum/);
  } finally {
    chmodSync(binary, 0o755);
  }
});

test('a host with no package is named, and is not a success', unix, () => {
  oakum('exit', '0');
  const launcher = join(project, 'node_modules', '@oakoss', 'oakum', 'oakum.js');
  const run = spawnSync(
    process.execPath,
    ['-e', `Object.defineProperty(process, 'arch', { value: 'ia32' }); require(${JSON.stringify(launcher)})`],
    { encoding: 'utf8' },
  );
  assert.equal(run.status, 1);
  assert.match(run.stderr, new RegExp(`no npm package carries a binary for ${process.platform}-ia32`));
});

test('a missing platform package is named, and is not a success', unix, () => {
  oakum('exit', '0');
  const host = table.packages.find((p) => p.hosts.includes(`${process.platform}-${process.arch}`));
  rmSync(join(project, 'node_modules', ...host.name.split('/')), { recursive: true, force: true });
  const run = oakum('exit', '0');
  assert.equal(run.status, 1);
  assert.match(run.stderr, new RegExp(`${host.name} is not installed`));
  project = undefined;
});

// A fake npm: `view` answers from FAKE_PUBLISHED (or FAKE_VIEW_FAILS),
// `publish` fails for FAKE_PUBLISH_FAILS and for a relative directory, which
// real npm reads as a GitHub repository, and every call is appended to FAKE_LOG.
const FAKE_NPM = `#!/usr/bin/env node
const fs = require('fs');
const path = require('path');
const args = process.argv.slice(2);
fs.appendFileSync(process.env.FAKE_LOG, args.join(' ') + '\\n');
if (args[0] === 'publish') {
  const dir = args.at(-1);
  if (!path.isAbsolute(dir)) { console.error('not a directory: ' + dir); process.exit(128); }
  const { name } = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
  if (name === process.env.FAKE_PUBLISH_FAILS) process.exit(1);
}
if (args[0] === 'view') {
  if (process.env.FAKE_VIEW_FAILS) { console.log(JSON.stringify({ error: { code: 'ECONNREFUSED' } })); process.exit(1); }
  const spec = args[2];
  const at = spec.lastIndexOf('@');
  const name = spec.slice(0, at);
  const version = spec.slice(at + 1);
  if ((process.env.FAKE_PUBLISHED || '').split(',').includes(name)) { console.log(JSON.stringify(version)); process.exit(0); }
  console.log(JSON.stringify({ error: { code: 'E404' } }));
  process.exit(1);
}
`;

function publishWith(env) {
  const fake = join(scratch, 'fake-npm');
  writeFileSync(fake, FAKE_NPM);
  chmodSync(fake, 0o755);
  const log = join(scratch, `npm-${Math.random()}.log`);
  writeFileSync(log, '');
  // Relative, as release.yml passes them.
  const dirs = packages().map((dir) => relative(scratch, dir));
  const run = spawnSync(process.execPath, [join(here, 'publish.mjs'), ...dirs], {
    cwd: scratch,
    env: { ...process.env, OAKUM_NPM: fake, FAKE_LOG: log, ...env },
    encoding: 'utf8',
  });
  const published = readFileSync(log, 'utf8')
    .split('\n')
    .filter((line) => line.startsWith('publish '))
    .map((line) => manifest(line.split(' ').at(-1)).name);
  return { run, published };
}

test('platform packages publish before the main package, and published ones are skipped', unix, () => {
  const { run, published } = publishWith({ FAKE_PUBLISHED: '@oakoss/oakum-darwin-x64' });
  assert.equal(run.status, 0, run.stderr);
  const expected = table.packages.map((p) => p.name).filter((n) => n !== '@oakoss/oakum-darwin-x64');
  assert.deepEqual(published, [...expected, '@oakoss/oakum']);
});

test('a registry that cannot be asked publishes nothing', unix, () => {
  const { run, published } = publishWith({ FAKE_VIEW_FAILS: '1' });
  assert.notEqual(run.status, 0);
  assert.match(run.stderr, /could not tell whether/);
  assert.deepEqual(published, []);
});

test('a failed publish stops before the main package', unix, () => {
  const failing = table.packages[1].name;
  const { run, published } = publishWith({ FAKE_PUBLISH_FAILS: failing });
  assert.notEqual(run.status, 0);
  assert.deepEqual(published, [table.packages[0].name, failing]);
});

test('the scripts run when reached through a symlink', unix, () => {
  const link = join(scratch, 'linked-npm');
  symlinkSync(here, link);
  for (const script of ['build.mjs', 'publish.mjs']) {
    const run = spawnSync(process.execPath, [join(link, script)], { encoding: 'utf8' });
    assert.equal(run.status, 64, `${script}: ${run.stderr}`);
  }
});

test('package directories are named without the scope', () => {
  assert.equal(packageDir('out', '@oakoss/oakum-linux-x64'), join('out', 'oakum-linux-x64'));
});
