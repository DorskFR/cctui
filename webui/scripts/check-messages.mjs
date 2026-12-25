// paraglide-js only warns when it cannot load its plugin or read a catalogue, and
// then writes one without texts: every `m.x()` would throw in the finished app.
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');

/** Throws unless every message of the base locale was compiled, in either output structure. */
export function checkMessages(dir = root) {
	const { $schema, ...messages } = JSON.parse(readFileSync(join(dir, 'messages/en.json'), 'utf8'));
	const wanted = Object.keys(messages).length;
	const index = readFileSync(join(dir, 'src/lib/paraglide/messages/_index.js'), 'utf8');
	const compiled = index.match(/^export (const |\* from )/gm)?.length ?? 0;
	if (wanted === 0 || compiled < wanted)
		throw new Error(`paraglide compiled ${compiled} of ${wanted} messages, see its warnings above`);
	return compiled;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) checkMessages();
