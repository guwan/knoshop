import { cpSync, existsSync, mkdirSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const source = resolve(root, '../knoshop-web/dist');
const target = resolve(root, 'assets/web');

if (existsSync(source)) {
  mkdirSync(dirname(target), { recursive: true });
  cpSync(source, target, { recursive: true, force: true });
  console.log(`copied ${source} -> ${target}`);
} else {
  console.warn(`skip web assets: ${source} does not exist (run knoshop-web build first)`);
}
