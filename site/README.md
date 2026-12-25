# Documentation site

The documentation of cctui as a static website: SvelteKit and [Tsumikit](https://github.com/DorskFR/tsumikit), no other runtime dependency.

```sh
npm ci
npm run dev       # http://localhost:5173
npm run build     # writes build/; BASE_PATH=/cctui for a site under a path
npm test          # the search, and the links of the index in build/
```

- `content/*.md` holds the text, one file per page. `src/lib/nav.ts` holds the order. `src/lib/docs.server.ts` renders the Markdown at build time and stops the build when a link, an anchor or a picture leads nowhere.
- Supported Markdown: headings of level 2 and 3, paragraphs on one line, flat lists, tables, code blocks, `> [!NOTE]` and `> [!WARNING]`, and pictures as `![what one sees](shot:name)`.
- The search is our own: `src/lib/search.ts` makes an index of all pages and headings at build time (`search.json`, loaded with the first search) and searches it in the browser.
- `static/shots` holds the pictures. `demo/shots.mjs` takes them from a local stack filled with invented data. From the root of the repository:

```sh
bash site/demo/up.sh
source site/demo/env.sh
node site/demo/shots.mjs [name...]
```

Text: plain and short. Say what something does, how to use it and where it ends. Check every sentence against the code.
