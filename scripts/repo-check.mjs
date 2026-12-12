#!/usr/bin/env node
// icesuite-devkit shim: moved to icesuite-devkit as `icesuite repo-check` (version pinned in .icesuite.json). Removed in the cleanup.
import { spawnSync } from 'node:child_process'; import { readFileSync } from 'node:fs'; import { dirname, resolve } from 'node:path'; import { fileURLToPath } from 'node:url';
const root = process.env.ICESUITE_ROOT || resolve(dirname(fileURLToPath(import.meta.url)), '..'); const env = { ...process.env, ICESUITE_ROOT: root };
let r = spawnSync('icesuite', ['repo-check', ...process.argv.slice(2)], { stdio: 'inherit', env });
if (r.error && r.error.code === 'ENOENT') { const v = JSON.parse(readFileSync(resolve(root, '.icesuite.json'), 'utf8')).devkit;
  r = spawnSync('npx', ['-y', `--package=https://github.com/Stealthx3/icesuite-devkit/releases/download/v${v}/icesuite-devkit-${v}.tgz`, 'icesuite', 'repo-check', ...process.argv.slice(2)], { stdio: 'inherit', env }); }
process.exit(r.status ?? 1);
