import { cp, rm } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const project = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dist = resolve(project, 'dist');
// Start from an empty dist/ so files removed from site/ do not linger in the build.
await rm(dist, { recursive: true, force: true });
await cp(resolve(project, 'site'), dist, { recursive: true });
console.log('Built static website in dist/');
