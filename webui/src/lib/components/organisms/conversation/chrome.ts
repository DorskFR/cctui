/** Which shell a `ConversationPane` is mounted in. `drawer` is the side panel
 *  (back chevron, document scroll locked); `dock` the same pane pinned beside
 *  the list; `tile` is one cell of the Sessions
 *  tiles grid (no back control, maximize toggle, scrolls inside the cell). */
export type ConversationChrome = 'drawer' | 'dock' | 'tile';
