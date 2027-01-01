// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import { collapseRepeatedLines, renderImageMarkers, renderMarkdown } from './markdown';

describe('renderMarkdown cctui-img rendering', () => {
	const sid = 'sess-abc';

	it('renders a cctui-img marker as a session-scoped <img> when a sessionId is given', () => {
		const html = renderMarkdown('here ![a shot](cctui-img://img-123)', { sessionId: sid });
		expect(html).toContain(
			'<img class="md-img" src="/api/v1/sessions/sess-abc/images/img-123"',
		);
		expect(html).toContain('alt="a shot"');
		expect(html).toContain('data-lightbox="/api/v1/sessions/sess-abc/images/img-123"');
	});

	it('leaves the marker as escaped text when no sessionId is in scope (export/preview)', () => {
		const html = renderMarkdown('![a shot](cctui-img://img-123)');
		expect(html).not.toContain('<img');
		expect(html).toContain('cctui-img://img-123');
	});

	it('does NOT turn remote/model-authored image URLs into <img> (XSS/track guard)', () => {
		const html = renderMarkdown('![evil](https://tracker.example/x.png)', { sessionId: sid });
		expect(html).not.toContain('<img');
	});

	it('escapes a hostile alt attribute so it cannot break out', () => {
		const html = renderMarkdown('![" onerror=alert(1) x](cctui-img://id1)', {
			sessionId: sid,
		});
		// The double-quote is entity-escaped, so the attribute can't be closed
		// early — the payload is inert text inside alt=".
		expect(html).toContain('alt="&quot; onerror=alert(1) x"');
		expect(html).not.toContain('alt="" onerror=alert(1)');
	});

	it('fetches a qualified marker from the session that owns the image', () => {
		const html = renderMarkdown('peer says ![shot](cctui-img://sender-1/img-9)', {
			sessionId: sid,
		});
		expect(html).toContain('src="/api/v1/sessions/sender-1/images/img-9"');
		expect(html).toContain('data-lightbox="/api/v1/sessions/sender-1/images/img-9"');
		expect(html).not.toContain('/sessions/sess-abc/');
	});

	it('leaves a qualified marker with an unsafe owner as text', () => {
		for (const text of [
			'![x](cctui-img://../admin/img-9)',
			'![x](cctui-img://a b/img-9)',
			'![x](cctui-img://a/b/img-9)',
			'![x](cctui-img://%2e%2e/img-9)',
		]) {
			expect(renderMarkdown(text, { sessionId: sid })).not.toContain('<img');
		}
	});

	it('mixes own-session and cross-session markers in one body', () => {
		const html = renderMarkdown('![a](cctui-img://one) ![b](cctui-img://child_2/two)', {
			sessionId: sid,
		});
		expect(html).toContain('src="/api/v1/sessions/sess-abc/images/one"');
		expect(html).toContain('src="/api/v1/sessions/child_2/images/two"');
	});

	it('renderImageMarkers yields only the images, owner-resolved', () => {
		const html = renderImageMarkers(
			'{"message":"see ![a](cctui-img://sender-1/img-9) and ![b](cctui-img://img-2)"}',
			sid,
		);
		expect(html).toContain('src="/api/v1/sessions/sender-1/images/img-9"');
		expect(html).toContain('src="/api/v1/sessions/sess-abc/images/img-2"');
		expect(html).not.toContain('message');
		expect(renderImageMarkers('no images', sid)).toBe('');
	});

	it('renders multiple markers', () => {
		const html = renderMarkdown('![a](cctui-img://one) ![b](cctui-img://two)', {
			sessionId: sid,
		});
		expect(html).toContain('/images/one');
		expect(html).toContain('/images/two');
	});
});

describe('renderMarkdown local path links', () => {
	const opts = { machineId: 'mach-1', sessionId: 'sess-1' };
	const anchors = (html: string) => {
		const host = document.createElement('div');
		host.innerHTML = html;
		return [...host.querySelectorAll('a')].map((a) => ({
			href: a.getAttribute('href'),
			text: a.textContent,
			cls: a.className,
			name: a.getAttribute('data-file-name')
		}));
	};

	it('links absolute and ~ paths to the machine read-file route with the session', () => {
		const got = anchors(renderMarkdown('see /home/u/out/report.md and ~/shots/x.png.', opts));
		expect(got).toEqual([
			{
				href: '/api/v1/machines/mach-1/fs/file?path=%2Fhome%2Fu%2Fout%2Freport.md&session_id=sess-1',
				text: '/home/u/out/report.md',
				cls: 'md-file',
				name: 'report.md'
			},
			{
				href: '/api/v1/machines/mach-1/fs/file?path=~%2Fshots%2Fx.png&session_id=sess-1',
				text: '~/shots/x.png',
				cls: 'md-file',
				name: 'x.png'
			}
		]);
	});

	it('links paths inside inline code, parentheses and table cells', () => {
		expect(anchors(renderMarkdown('run `/tmp/a.sh` (see /tmp/b.txt)', opts)).map((a) => a.text)).toEqual([
			'/tmp/a.sh',
			'/tmp/b.txt'
		]);
		const table = '| f | n |\n|---|---|\n| /tmp/c.log | 1 |';
		expect(anchors(renderMarkdown(table, opts)).map((a) => a.text)).toEqual(['/tmp/c.log']);
	});

	it('does not link without both ids, inside URLs, code blocks, or extension-less paths', () => {
		expect(anchors(renderMarkdown('see /tmp/x.png'))).toEqual([]);
		expect(anchors(renderMarkdown('see /tmp/x.png', { sessionId: 'sess-1' }))).toEqual([]);
		expect(anchors(renderMarkdown('see /tmp/x.png', { machineId: 'mach-1' }))).toEqual([]);
		const url = anchors(renderMarkdown('https://ok.example/dir/file.md', opts));
		expect(url).toHaveLength(1);
		expect(url[0].href).toBe('https://ok.example/dir/file.md');
		expect(anchors(renderMarkdown('```\n/tmp/x.png\n```', opts))).toEqual([]);
		expect(anchors(renderMarkdown('cd /home/u/proj and /usr/bin', opts))).toEqual([]);
		expect(anchors(renderMarkdown('a/b.txt and 1/2.5', opts))).toEqual([]);
	});

	it('links a name with spaces without swallowing the prose around it', () => {
		const shot = '/Users/u/Desktop/Screenshot 2026-09-29 at 10.11.12.png';
		const got = anchors(renderMarkdown(`Attached file(s): ${shot}`, opts));
		expect(got).toEqual([
			{
				href: `/api/v1/machines/mach-1/fs/file?path=${encodeURIComponent(shot)}&session_id=sess-1`,
				text: shot,
				cls: 'md-file',
				name: 'Screenshot 2026-09-29 at 10.11.12.png'
			}
		]);
		expect(
			anchors(renderMarkdown('see ~/Documents/My Report v2.pdf please', opts)).map((a) => a.text)
		).toEqual(['~/Documents/My Report v2.pdf']);
	});

	// The server serves what its own scan found, which ends at the first extension.
	it.each([
		['/a/my shot.png and b.txt', ['/a/my shot.png']],
		['/a/my shot.png, then the b.txt', ['/a/my shot.png']],
		['/a/my e.g. thing.txt', ['/a/my e.g']],
		['~/x y v1.2 z.tar.gz or w.zip', ['~/x y v1.2 z.tar.gz']],
		['/a/b c.png and /d/e f.txt or g.txt', ['/a/b c.png', '/d/e f.txt']]
	])('ends a name with spaces at its first extension: %s', (text, want) => {
		expect(anchors(renderMarkdown(text, opts)).map((a) => a.text)).toEqual(want);
	});

	it('does not join two paths or a dotted version into one spaced name', () => {
		expect(anchors(renderMarkdown('wrote /tmp/a.png and /tmp/b.png', opts)).map((a) => a.text)).toEqual([
			'/tmp/a.png',
			'/tmp/b.png'
		]);
		expect(anchors(renderMarkdown('/tmp/notes at version 1.2', opts))).toEqual([]);
	});

	it('keeps trailing punctuation out of the path', () => {
		const got = anchors(renderMarkdown('open /tmp/x.md, then /tmp/y.md; done /tmp/z.md.', opts));
		expect(got.map((a) => a.text)).toEqual(['/tmp/x.md', '/tmp/y.md', '/tmp/z.md']);
	});
});

describe('renderMarkdown user-redacted pill', () => {
	it('renders [REDACTED:user] as a pill with the hidden-by-you tooltip', () => {
		const html = renderMarkdown('token is [REDACTED:user], ok');
		expect(html).toContain('<span class="md-redacted" data-redacted="user" title="hidden by you">');
		expect(html).not.toContain('[REDACTED:user]');
	});

	it('leaves other redaction categories and code blocks alone', () => {
		expect(renderMarkdown('[REDACTED:aws_key]')).not.toContain('md-redacted');
		expect(renderMarkdown('```\n[REDACTED:user]\n```')).not.toContain('md-redacted');
	});
});

describe('collapseRepeatedLines', () => {
	const mark = (n: number) => `×${n}`;

	it('folds a run of identical lines into one line plus its count', () => {
		const src = `start\n${'</function>\n'.repeat(500)}end`;
		expect(collapseRepeatedLines(src, mark)).toBe('start\n</function> ×500\nend');
	});

	it('leaves runs under the threshold, blank runs and distinct lines alone', () => {
		const src = `a\na\na\na\n\n\n\n\n\n\nb\nc`;
		expect(collapseRepeatedLines(src, mark)).toBe(src);
	});

	it('folds each separate run on its own', () => {
		const src = `${'x\n'.repeat(6)}y\n${'x\n'.repeat(5)}`;
		expect(collapseRepeatedLines(src, mark)).toBe('x ×6\ny\nx ×5\n');
	});
});

describe('renderMarkdown runaway output', () => {
	it('renders 500 identical lines as one muted line with a count chip', () => {
		const html = renderMarkdown(`calling\n${'</function>\n'.repeat(500)}done`);
		expect(html.match(/&lt;\/function&gt;/g)).toHaveLength(1);
		expect(html).toContain('<span class="md-meta-tag">&lt;/function&gt;</span>');
		expect(html).toMatch(/<span class="md-meta-tag md-run" title="[^"]*500[^"]*">×500<\/span>/);
		expect(html).toContain('done');
	});

	it('leaves repeated lines inside a fenced code block untouched', () => {
		const html = renderMarkdown(`\`\`\`\n${'same\n'.repeat(6)}\`\`\``);
		expect(html).not.toContain('md-run');
		expect(html.match(/same/g)).toHaveLength(6);
	});

	it.each(['</function>', '<function=Bash>', '<invoke name="Read">', '</invoke>', '<function_calls>', '</function_calls>'])(
		'mutes leaked call markup %s',
		(tag) => {
			expect(renderMarkdown(`x ${tag} y`)).toContain('<span class="md-meta-tag">');
		}
	);

	it('does not mute look-alike tags', () => {
		expect(renderMarkdown('<functional> <invoker> <function-x>')).not.toContain('md-meta-tag');
	});
});

describe('renderMarkdown quotes', () => {
	const dom = (src: string) => {
		const el = document.createElement('div');
		el.innerHTML = renderMarkdown(src, { sessionId: 's1' });
		return el;
	};
	const quote = (src: string) =>
		src
			.split('\n')
			.map((l) => (l ? `> ${l}` : '>'))
			.join('\n');

	it('formats quoted markdown exactly as it is formatted unquoted', () => {
		const src = [
			'# Title',
			'',
			'Intro with **bold** and `code`:',
			'',
			'| | Plans | Campaign |',
			'|---|---|---|',
			'| **Who** | Everyone | Some |',
			'',
			'- one',
			'- two',
			'',
			'1. The price.',
			'',
			'```ts',
			'const a = 1;',
			'',
			'> not a quote',
			'```',
			'',
			'![shot](cctui-img://img-1)',
		].join('\n');
		const el = dom(quote(src));
		expect(el.children).toHaveLength(1);
		expect(el.querySelector('blockquote.md-quote')?.innerHTML).toBe(dom(src).innerHTML);
		expect(el.querySelector('table strong')?.textContent).toBe('Who');
	});

	it('leaves no marker behind after an empty quoted line', () => {
		expect(dom('> a\n>\n> b').textContent).toBe('ab');
	});

	it('keeps the lines around a quote apart from it, without an extra line', () => {
		expect(renderMarkdown('# T\n> q\n# U')).toBe(
			'<span class="md-h">T</span><br /><blockquote class="md-quote">q</blockquote><span class="md-h">U</span>',
		);
	});

	it('keeps a blank line on either side of a quote', () => {
		expect(renderMarkdown('a\n\n> q\n\nb')).toBe(
			'a<br /><br /><blockquote class="md-quote">q</blockquote><br />b',
		);
	});

	it('nests, up to a limit', () => {
		expect(dom('> a\n> > b').querySelector('blockquote blockquote')?.textContent).toBe('b');
		expect(dom('>'.repeat(5000)).querySelectorAll('blockquote')).toHaveLength(8);
	});

	it('leaves `>` lines of code and of an unredacted span as written', () => {
		expect(dom('```\n> x\n```').querySelector('code')?.textContent).toBe('> x');
		expect(dom('<unredacted>a\n> b</unredacted>').querySelector('code')?.textContent).toBe(
			'a\n> b',
		);
		expect(dom('``` open\n> x').querySelector('blockquote')?.textContent).toBe('x');
	});

	it('escapes HTML inside a quote', () => {
		expect(dom('> <img src=x onerror=alert(1)>').querySelector('img')).toBeNull();
	});
});
