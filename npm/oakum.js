#!/usr/bin/env node
'use strict';

const { spawnSync } = require('child_process');
const path = require('path');
const { packages } = require('./platforms.json');

function fail(message) {
  console.error(`oakum: ${message}`);
  process.exit(1);
}

const host = `${process.platform}-${process.arch}`;
const entry = packages.find((p) => p.hosts.includes(host));
if (!entry) {
  fail(`no npm package carries a binary for ${host}; \`cargo install oakum\` builds one`);
}

let dir;
try {
  dir = path.dirname(require.resolve(`${entry.name}/package.json`));
} catch (_err) {
  const libc = entry.libc ? ` It needs ${entry.libc.join(' or ')}.` : '';
  fail(
    `${entry.name} is not installed. @oakoss/oakum lists it in optionalDependencies, so an install with optional dependencies omitted, or one that skipped it as unsupported here, leaves no binary.${libc}`,
  );
}

const binary = path.join(dir, 'bin', process.platform === 'win32' ? 'oakum.exe' : 'oakum');
const result = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit' });
if (result.error) {
  fail(`could not run ${binary}: ${result.error.message}`);
}
if (result.signal) {
  process.kill(process.pid, result.signal);
}
process.exit(result.status === null ? 1 : result.status);
