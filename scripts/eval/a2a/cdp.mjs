// Evaluates a file or an expression in the evaluation's Obsidian window.
//   node cdp.mjs file lib.js | file scenarios/<name>.js | eval "<expression>" | shot <png>
import { readFileSync, writeFileSync } from 'node:fs';
const [, , mode, value] = process.argv;
const pages = await (await fetch('http://127.0.0.1:9333/json/list')).json();
const page = pages.find(entry => entry.type === 'page' && entry.url.startsWith('app://'));
if (!page) { console.log(JSON.stringify(pages.map(entry => [entry.type, entry.url]))); process.exit(1); }
const socket = new WebSocket(page.webSocketDebuggerUrl);
await new Promise(resolve => socket.addEventListener('open', resolve));
let next = 0;
const call = (method, params) => new Promise(resolve => {
  const id = ++next;
  const listener = event => { const message = JSON.parse(event.data); if (message.id === id) { socket.removeEventListener('message', listener); resolve(message); } };
  socket.addEventListener('message', listener);
  socket.send(JSON.stringify({ id, method, params }));
});
if (mode === 'shot') {
  const answer = await call('Page.captureScreenshot', { format: 'png' });
  writeFileSync(value, Buffer.from(answer.result.data, 'base64'));
} else {
  const expression = mode === 'file' ? readFileSync(value, 'utf8') : value;
  const answer = await call('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  console.log(JSON.stringify(answer.result?.exceptionDetails?.exception?.description ?? answer.result?.result?.value));
}
socket.close();
