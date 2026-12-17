import { readInBatches } from '@/core/execution/readInBatches';

describe('readInBatches', () => {
  it('keeps the order of the ids and never has more than a batch in flight', async () => {
    const ids = Array.from({ length: 40 }, (_, i) => `r${i}`);
    let inFlight = 0;
    let most = 0;

    const results = await readInBatches(ids, async id => {
      inFlight += 1;
      most = Math.max(most, inFlight);
      await new Promise(resolve => setTimeout(resolve, id === 'r0' ? 5 : 0));
      inFlight -= 1;
      return id.toUpperCase();
    }, 8);

    expect(results).toEqual(ids.map(id => id.toUpperCase()));
    expect(most).toBeGreaterThan(1);
    expect(most).toBeLessThanOrEqual(8);
  });

  it('rejects when a read does', async () => {
    await expect(readInBatches(['a', 'b'], async id => {
      if (id === 'b') throw new Error('unreadable');
      return id;
    })).rejects.toThrow('unreadable');
  });
});
