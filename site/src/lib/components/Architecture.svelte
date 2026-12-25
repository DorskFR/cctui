<script lang="ts">
	let { alt }: { alt: string } = $props();
</script>

<!-- Scrolls sideways on a phone: scaled down, the labels would be too small to read. -->
<div class="scroll">
	<svg viewBox="0 0 740 380" role="img" aria-label={alt}>
		<defs>
			<marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
				<path d="M0 0L10 5L0 10z" />
			</marker>
		</defs>

		<g class="edges">
			<path d="M190 68H280" />
			<path d="M480 68H560" />
			<path d="M380 120V160" />
			<path d="M150 250V200Q150 104 280 104" />
			<path d="M590 250V200Q590 104 480 104" />
			<path class="direct" d="M230 326V342Q230 350 238 350H698Q706 350 706 342V120" />
		</g>

		<g class="box">
			<rect x="10" y="30" width="180" height="76" rx="8" />
			<text class="name" x="24" y="56">Clients</text>
			<text x="24" y="76">Web page, cctui,</text>
			<text x="24" y="94">your programs</text>
		</g>
		<g class="box main">
			<rect x="280" y="20" width="200" height="100" rx="8" />
			<text class="name" x="294" y="46">cctui-server</text>
			<text x="294" y="68">Sessions, accounts,</text>
			<text x="294" y="86">permissions, gateway</text>
			<text x="294" y="104">to the providers</text>
		</g>
		<g class="box">
			<rect x="560" y="30" width="170" height="90" rx="8" />
			<text class="name" x="574" y="56">Model providers</text>
			<text x="574" y="76">Anthropic, OpenAI,</text>
			<text x="574" y="94">Google, Fireworks,</text>
			<text x="574" y="112">compatible ones</text>
		</g>
		<g class="box">
			<rect x="310" y="160" width="140" height="44" rx="8" />
			<text class="name" x="324" y="187">PostgreSQL</text>
		</g>
		<g class="box">
			<rect x="10" y="250" width="270" height="76" rx="8" />
			<text class="name" x="24" y="276">Your machines</text>
			<text x="24" y="296">cctui-daemon starts and watches</text>
			<text x="24" y="314">Claude Code, Codex and others</text>
		</g>
		<g class="box">
			<rect x="430" y="250" width="250" height="76" rx="8" />
			<text class="name" x="444" y="276">Kubernetes (optional)</text>
			<text x="444" y="296">A dispatcher starts one worker</text>
			<text x="444" y="314">per task, behind a guard proxy</text>
		</g>

		<g class="labels">
			<text x="160" y="228">WebSocket, opened</text>
			<text x="160" y="243">by the machine</text>
			<text x="600" y="243">WebSocket</text>
			<text x="300" y="368">Agents that use the login of the machine go there directly</text>
		</g>
	</svg>
</div>

<style>
	.scroll {
		overflow-x: auto;
	}
	svg {
		display: block;
		width: 100%;
		min-width: 42rem;
		height: auto;
		font-size: 14px;
	}
	rect {
		fill: var(--bg-elevated);
		stroke: var(--border-strong);
	}
	.main rect {
		stroke: var(--accent);
	}
	text {
		fill: var(--text-muted);
	}
	.name {
		fill: var(--text);
		font-weight: var(--fw-semibold);
	}
	.labels text {
		font-size: 12px;
	}
	.edges path {
		fill: none;
		stroke: var(--text-muted);
		stroke-width: 1.5;
		marker-end: url(#arrow);
	}
	.edges .direct {
		stroke-dasharray: 5 4;
	}
	marker path {
		fill: var(--text-muted);
	}
</style>
