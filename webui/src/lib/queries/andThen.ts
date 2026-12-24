/** Runs `after` once `work` succeeded, and hands its result back. */
export async function andThen<T>(work: Promise<T>, after: () => unknown): Promise<T> {
  const result = await work;
  await after();
  return result;
}
