const assert = require('node:assert/strict');
const test = require('node:test');
const { boot, choose, event, texts } = require('./account-fixture.cjs');

const generation = 'linked-account';
const endpoint = '/v1/account/group-send-grants/taxi';
const policy = { group_send_clients: [
  { id: 'taxi', name: 'Example Taxi', group_refs: ['supergroup:42'] },
  { id: 'paused', group_refs: [] },
] };

async function open(groups = [], revision = 0) {
  const f = await boot('linked', policy);
  assert.equal(f.el('group-send-panel')?.hidden, false, 'show personal sending separately');
  assert.match(texts(f.el('writer')).join(' '), /Example Taxi.*taxi/);
  f.el('writer').value = 'taxi';
  f.el('writer').onchange();
  await f.reply(endpoint, { generation, revision, group_refs: groups });
  return f;
}

test('personal sending stays hidden without a restricted client', async () => {
  const f = await boot();
  assert.equal(f.el('group-send-panel')?.hidden, true);
});

test('a new client starts with no consent and can request only joined, permitted groups', async () => {
  const f = await open();
  await f.reply('/v1/account/groups?offset=0&limit=100', { generation, total: 3, groups: [
    { name: 'Village', group_ref: 'chat:42', eligible: true },
    { name: 'Taxi rides', group_ref: 'supergroup:42', eligible: true },
    { name: 'Private', group_ref: 'supergroup:77', eligible: true },
  ] });
  const choices = f.el('writer-pick');
  assert.deepEqual([...choices.children].map(row => row.children[0].value), ['supergroup:42']);
  assert.match(texts(choices).join(' '), /Taxi rides/);
  assert.equal(choices.children[0].children[0].checked, false);
  assert.equal(f.el('writer-save').disabled, true);
  choose(choices, 'supergroup:42', true);
  f.el('writer-form').onsubmit(event);
  f.el('writer-form').onsubmit(event);
  const writes = f.requests.filter(request => request.options.method !== 'GET');
  assert.equal(writes.length, 1);
  assert.equal(writes[0].url, endpoint);
  assert.equal(writes[0].options.method, 'PUT');
  assert.equal(writes[0].options.headers['X-CSRF-Token'], 'test-token');
  assert.deepEqual(JSON.parse(writes[0].options.body), {
    generation, expected_revision: 0, group_refs: ['supergroup:42'],
  });
  await f.reply(endpoint, { generation, revision: 1, group_refs: ['supergroup:42'] });
  assert.match(f.el('writer-status').textContent, /saved/i);
  assert.equal(f.el('writer-save').disabled, true);
});

test('an excluded grant can be revoked even if the group directory fails', async () => {
  const f = await open(['supergroup:77'], 3);
  await f.reply('/v1/account/groups?offset=0&limit=100', { error: { code: 'timeout' } }, 504);
  const chip = f.el('writer-chips').children[0];
  assert.match(chip.textContent, /supergroup:77/);
  chip.onclick();
  f.el('writer-form').onsubmit(event);
  assert.deepEqual(JSON.parse(f.requests.at(-1).options.body), { generation, expected_revision: 3, group_refs: [] });
  await f.reply(endpoint, { error: { code: 'conflict' } }, 409);
  assert.equal(f.el('writer-form').hidden, true);
  assert.match(f.el('writer-error').textContent, /reload/i);
  const count = f.requests.length;
  f.el('writer-form').onsubmit(event);
  assert.equal(f.requests.length, count);
});

test('changing clients discards unfinished selections and stale directory responses', async () => {
  const f = await open(['supergroup:42'], 3);
  const stale = f.requests.at(-1);
  f.el('writer').value = 'paused';
  f.el('writer').onchange();
  await f.reply('/v1/account/group-send-grants/paused', { generation, revision: 2, group_refs: ['supergroup:88'] });
  stale.respond({ generation, total: 0, groups: [] });
  const chip = f.el('writer-chips').children[0];
  assert.match(chip.textContent, /supergroup:88/);
  chip.onclick();
  f.el('writer-form').onsubmit(event);
  assert.equal(f.requests.at(-1).url, '/v1/account/group-send-grants/paused');
  assert.deepEqual(JSON.parse(f.requests.at(-1).options.body), { generation, expected_revision: 2, group_refs: [] });
  f.windowEvents.pagehide();
  assert.equal(f.el('writer-chips').children.length, 0);
  assert.equal(f.el('writer').children.length, 0);
});

test('a missing directory cannot strand a revocation on the same link', async () => {
  const f = await open(['supergroup:42'], 2);
  await f.reply('/v1/account/groups?offset=0&limit=100', { error: { code: 'unavailable_resource' } }, 404);
  await f.reply('/v1/account', { state: 'linked', generation, ...policy });
  assert.equal(f.el('writer-form').hidden, false);
  f.el('writer-chips').children[0].onclick();
  f.el('writer-form').onsubmit(event);
  assert.deepEqual(JSON.parse(f.requests.at(-1).options.body), { generation, expected_revision: 2, group_refs: [] });
});
