import { resolve } from '$app/paths';
import { error } from '@sveltejs/kit';
import { renderMarkdown } from '@dorsk/tsumikit';
import hljs from 'highlight.js/lib/core';
import bash from 'highlight.js/lib/languages/bash';
import ini from 'highlight.js/lib/languages/ini';
import json from 'highlight.js/lib/languages/json';
import typescript from 'highlight.js/lib/languages/typescript';
import yaml from 'highlight.js/lib/languages/yaml';
import { NAV, ORDER } from './nav';
import { sectionsOf } from './search.ts';
import shots from './shots.json';

const base = resolve('/').replace(/\/$/, '');

hljs.registerLanguage('sh', bash);
hljs.registerLanguage('toml', ini);
hljs.registerLanguage('json', json);
hljs.registerLanguage('ts', typescript);
hljs.registerLanguage('yaml', yaml);

export type Block =
	| { kind: 'text'; html: string }
	| { kind: 'heading'; level: 2 | 3; id: string; text: string }
	| { kind: 'code'; code: string; lang?: string; html?: string }
	| { kind: 'note'; tone: 'info' | 'warn'; html: string }
	| { kind: 'shot'; name: string; alt: string };

export type Doc = { slug: string; title: string; description: string; blocks: Block[] };

const files = import.meta.glob<string>('/content/*.md', {
	query: '?raw',
	import: 'default',
	eager: true
});

const plain = (s: string) => s.replace(/`([^`]*)`/g, '$1').replace(/\*\*([^*]*)\*\*/g, '$1');

export const anchor = (heading: string) =>
	plain(heading)
		.toLowerCase()
		.replace(/[^a-z0-9 _-]/g, '')
		.trim()
		.replace(/ +/g, '-');

function text(source: string): string {
	return renderMarkdown(source).replace(/href="(\/[^"]*)"/g, (_m, href) => `href="${base}${href}"`);
}

function parse(slug: string, source: string): Doc {
	const front = source.match(/^---\n([\s\S]*?)\n---\n/);
	if (!front) throw new Error(`content/${slug}.md: no front matter`);
	const field = (name: string) => {
		const value = front[1].match(new RegExp(`^${name}: *(.+)$`, 'm'))?.[1].trim();
		if (!value) throw new Error(`content/${slug}.md: no ${name}`);
		return value.replace(/^(['"])(.*)\1$/, '$2');
	};

	const blocks: Block[] = [];
	let run: string[] = [];
	const flush = () => {
		if (run.some((line) => line.trim())) blocks.push({ kind: 'text', html: text(run.join('\n')) });
		run = [];
	};

	const lines = source.slice(front[0].length).split('\n');
	for (let i = 0; i < lines.length; i++) {
		const line = lines[i];
		const fence = line.match(/^```(\w*)/);
		const heading = line.match(/^(#{2,3}) +(.+)$/);
		const shot = line.match(/^!\[(.+)\]\(shot:([a-z0-9-]+)\)$/);
		const note = line.match(/^> \[!(NOTE|WARNING)\]$/);
		if (!fence && !heading && !shot && !note) {
			run.push(line);
			continue;
		}
		flush();
		if (fence) {
			const end = lines.indexOf('```', i + 1);
			if (end < 0) throw new Error(`content/${slug}.md:${i + 1}: code block without an end`);
			const code = lines.slice(i + 1, end).join('\n');
			const lang = fence[1] || undefined;
			const html =
				lang && hljs.getLanguage(lang) ? hljs.highlight(code, { language: lang }).value : undefined;
			blocks.push({ kind: 'code', code, lang, html });
			i = end;
		} else if (heading) {
			const level = heading[1].length as 2 | 3;
			blocks.push({ kind: 'heading', level, id: anchor(heading[2]), text: plain(heading[2]) });
		} else if (shot) {
			blocks.push({ kind: 'shot', alt: shot[1], name: shot[2] });
		} else if (note) {
			const body: string[] = [];
			while (lines[i + 1]?.startsWith('>')) body.push(lines[++i].replace(/^> ?/, ''));
			blocks.push({
				kind: 'note',
				tone: note[1] === 'NOTE' ? 'info' : 'warn',
				html: text(body.join('\n'))
			});
		}
	}
	flush();
	return { slug, title: field('title'), description: field('description'), blocks };
}

const docs = new Map(
	Object.entries(files).map(([path, source]) => {
		const slug = path.replace(/^.*\/|\.md$/g, '');
		return [slug, parse(slug, source)];
	})
);

function check(): void {
	const wrong: string[] = [];
	for (const slug of docs.keys()) if (!ORDER.includes(slug)) wrong.push(`${slug}: not in nav.ts`);
	for (const slug of ORDER) if (!docs.has(slug)) wrong.push(`${slug}: no file in content/`);
	for (const doc of docs.values()) {
		for (const block of doc.blocks) {
			if (block.kind === 'shot' && !(block.name in shots) && block.name !== 'architecture')
				wrong.push(`${doc.slug}: no picture ${block.name}`);
			if (block.kind !== 'text' && block.kind !== 'note') continue;
			for (const [, href] of block.html.matchAll(/href="([^"]*)"/g)) {
				if (/^[a-z]+:/.test(href)) continue;
				const [path, id] = href.slice(href.startsWith('/') ? base.length : 0).split('#');
				const target = docs.get(path.replace(/\//g, '') || (path ? 'index' : doc.slug));
				if (!target) wrong.push(`${doc.slug}: link to ${href}, no such page`);
				else if (id && !target.blocks.some((b) => b.kind === 'heading' && b.id === id))
					wrong.push(`${doc.slug}: link to ${href}, no such heading`);
			}
		}
	}
	if (wrong.length) throw new Error(`The documentation has errors:\n${wrong.join('\n')}`);
}
check();

const href = (slug: string) => (slug === 'index' ? `${base}/` : `${base}/${slug}/`);
const link = (slug: string) => ({ slug, href: href(slug), title: docs.get(slug)?.title ?? slug });

export const sections = NAV.map(({ label, slugs }) => ({ label, links: slugs.map(link) }));

export const searchIndex = () => {
	const all = ORDER.map((slug) => docs.get(slug)).filter((doc) => doc !== undefined);
	return all.flatMap((doc) => sectionsOf(doc, href(doc.slug)));
};

export function page(slug: string) {
	const doc = docs.get(slug);
	if (!doc) error(404, 'There is no such page.');
	const next = ORDER[ORDER.indexOf(slug) + 1];
	return { doc, next: next ? link(next) : undefined };
}
