import assert from 'node:assert/strict';
import test from 'node:test';
import { amperLoad } from './load.js';

// Answers one request after another: a status, or 'drop' for a lost connection.
function server(t, ...answers) {
  const asked = [];
  t.mock.method(globalThis, 'setTimeout', done => done());
  t.mock.method(console, 'warn', () => {});
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    asked.push(options.cache);
    const answer = answers.shift();
    if (answer === 'drop') throw new TypeError('Failed to fetch');
    return new Response(answer === 200 ? 'file' : '', { status: answer });
  });
  return asked;
}
const text = response => response.text();

test('a file that fails is asked for again, past the cache', async t => {
  const asked = server(t, 503, 'drop', 200);
  assert.equal(await amperLoad('a', text), 'file');
  assert.deepEqual(asked, [undefined, 'reload', 'reload']);
});

test('a missing file is reported at once', async t => {
  const asked = server(t, 404, 200);
  await assert.rejects(amperLoad('a', text), /HTTP 404/);
  assert.equal(asked.length, 1);
});

test('it gives up after three more tries', async t => {
  const asked = server(t, 'drop', 'drop', 'drop', 'drop', 200);
  await assert.rejects(amperLoad('a', text), /Failed to fetch/);
  assert.equal(asked.length, 4);
});
