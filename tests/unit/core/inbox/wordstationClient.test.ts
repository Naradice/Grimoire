import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';

import { WordstationSseClient } from '@/core/inbox/wordstationClient';

describe('WordstationSseClient', () => {
  it('can be disposed while the stream request is still unanswered', async () => {
    const server = createServer(() => {});
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    const received = new Promise(resolve => server.once('request', resolve));
    const client = new WordstationSseClient({
      baseUrl: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
      token: 'token',
      adapter: 'grimoire',
      onEvent: () => {},
    });

    client.start();
    await received;
    // Without an error listener, destroying the request throws outside every caller.
    expect(() => client.dispose()).not.toThrow();
    await new Promise(resolve => setTimeout(resolve, 100));

    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  });
});
