/**
 * Reads `ids` a few at a time and returns the results in the order of `ids`.
 *
 * One at a time, each read waits for its turn on a busy window; a handful in
 * flight overlap those waits. Bounded, so a store of thousands of records does
 * not open thousands of files at once.
 */
export async function readInBatches<TResult>(
  ids: readonly string[],
  read: (id: string) => Promise<TResult>,
  batchSize = 16,
): Promise<TResult[]> {
  const results: TResult[] = [];
  for (let index = 0; index < ids.length; index += batchSize) {
    results.push(...await Promise.all(ids.slice(index, index + batchSize).map(read)));
  }
  return results;
}
