// Writes build/_app/shell.json: every script and style of the build, so the
// service worker can bring a version onto the device before it is needed.
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, posix, relative, sep } from 'node:path';

const BUILD = 'build';
/** What `vite preview` serves instead of the build. */
const PREVIEW = '.svelte-kit/output/client';
const walk = (dir) =>
	readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
		e.isDirectory() ? walk(join(dir, e.name)) : [join(dir, e.name)]
	);

const { version } = JSON.parse(readFileSync(join(BUILD, '_app/version.json'), 'utf8'));
const entry = /\/_app\/immutable\/entry\/start\.[\w-]+\.js/.exec(
	readFileSync(join(BUILD, 'index.html'), 'utf8')
)?.[0];
if (!entry) throw new Error('build/index.html names no start script');
const files = walk(join(BUILD, '_app/immutable'))
	.filter((f) => /\.(js|css|woff2)$/.test(f))
	.map((f) => `/${relative(BUILD, f).split(sep).join(posix.sep)}`)
	.sort();
if (!files.includes(entry)) throw new Error(`${entry} is not among the built files`);
for (const site of [BUILD, PREVIEW])
	if (existsSync(join(site, '_app')))
		writeFileSync(join(site, '_app/shell.json'), JSON.stringify({ version, entry, files }));
console.log(`shell.json: ${files.length} files of ${version}`);
