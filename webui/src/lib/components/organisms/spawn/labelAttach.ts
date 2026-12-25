const LOOK_EVERY_MS = 5_000;
/** A container may wait for a node and pull its image first. */
const LOOK_FOR_MS = 20 * 60_000;

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export interface LabelAttacher {
  attachLabel: (sessionId: string, labelId: string) => Promise<unknown>;
  /** Fails while the server does not know the session. */
  session: (sessionId: string) => Promise<unknown>;
}

async function appears(api: LabelAttacher, sessionId: string): Promise<boolean> {
  for (let waited = 0; waited <= LOOK_FOR_MS; waited += LOOK_EVERY_MS) {
    const known = await api.session(sessionId).then(
      () => true,
      () => false,
    );
    if (known) return true;
    await pause(LOOK_EVERY_MS);
  }
  return false;
}

/** Labels a dispatched session once its worker has registered it, and returns
 *  the ids it could not attach. Machine spawns and draft launches send
 *  `label_ids` and the server attaches them on registration. */
export async function attachLabelsTo(
  api: LabelAttacher,
  sessionId: string,
  ids: string[],
): Promise<string[]> {
  if (!ids.length) return [];
  if (!(await appears(api, sessionId))) return ids;
  const missed: string[] = [];
  for (const id of ids) {
    try {
      await api.attachLabel(sessionId, id);
    } catch {
      missed.push(id);
    }
  }
  return missed;
}
