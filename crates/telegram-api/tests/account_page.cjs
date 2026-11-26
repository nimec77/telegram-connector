const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const service = path.join(__dirname, '../src/service');
const page = fs.readFileSync(path.join(service, 'account.html'), 'utf8');
const script = fs.readFileSync(path.join(service, 'account.js'), 'utf8');
const event = { preventDefault() {} };
const tick = () => new Promise(resolve => setImmediate(resolve));
const owner = {
  kind: 'browser_owner', client_id: 'owner-web', scopes: ['telegram.link', 'telegram.read'],
  csrf_token: 'test-token', expires_at_unix: Math.floor(Date.now() / 1000) + 900,
};

class Element {
  constructor() {
    this.value = '';
    this.textContent = '';
    this.children = [];
    this.checked = this.disabled = false;
    this.attributes = new Map();
  }
  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  toggleAttribute(name, on) { if (on) this.setAttribute(name, ''); else this.removeAttribute(name); }
  removeAttribute(name) { this.attributes.delete(name); }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  focus() {}
}

function fixture() {
  const requests = [];
  const elements = new Map();
  const windowEvents = {};
  const timers = new Map();
  let timerId = 0;
  for (const [tag, id] of page.matchAll(/<[^>]*?\bid="([^"]+)"[^>]*>/g)) {
    const el = new Element();
    el.hidden = /\bhidden\b/.test(tag);
    el.disabled = /\bdisabled\b/.test(tag);
    elements.set(id, el);
  }
  const el = id => elements.get(id);
  const reader = {
    visible: false, opens: 0,
    reset() { this.visible = false; },
    close() { this.visible = false; },
    open() { this.visible = true; this.opens++; },
  };
  const addEventListener = (name, handler) => { windowEvents[name] = handler; };
  const document = { getElementById: el, createElement: () => new Element(), addEventListener, hidden: false };
  vm.runInNewContext(script, {
    document,
    fetch: (url, options) => new Promise(resolve => {
      requests.push({ url, options, respond(body, status = 200, headers) {
        resolve({ ok: status >= 200 && status < 300, status, headers, json: async () => body });
      } });
    }),
    createAccountReader: api => { reader.api = api; return reader; },
    addEventListener, window: { addEventListener },
    setTimeout: (fn, delay) => { timers.set(++timerId, { fn, delay }); return timerId; },
    clearTimeout: id => timers.delete(id),
    AbortController, DOMException, TextEncoder,
  });
  async function reply(url, data, status) {
    assert.equal(requests.at(-1)?.url, url);
    requests.at(-1).respond(data, status);
    await tick();
  }
  return { el, requests, reply, reader, timers, windowEvents, document };
}

async function boot(state = 'linked') {
  const f = fixture();
  await f.reply('/v1/session', owner);
  await f.reply('/v1/account', { state });
  return f;
}
function grant(ids = ['42'], groups = ['chat:42']) {
  return { generation: 'linked-account', revision: 7, read: { kind: 'channels', channel_ids: ids },
    send_enabled: false, group_refs: groups };
}
function load(f, name) {
  f.el('client').value = name;
  f.el('client').oninput();
  f.el('client-form').onsubmit(event);
  return f.requests.at(-1);
}
async function edit(f, data = grant()) {
  load(f, 'reader').respond(data);
  await tick();
  assert.equal(f.el('summary').hidden, false);
  f.el('edit').onclick();
  assert.equal(f.el('grant').hidden, false);
}

test('signed-out owners are directed to sign in without fetching account or reader data', async () => {
  const f = fixture();
  await f.reply('/v1/session', { error: { code: 'unauthenticated' } }, 401);
  assert.equal(f.el('signin').hidden, false);
  assert.match(f.el('status').textContent, /signed out/i);
  assert.equal(f.el('sections').hidden, true);
  assert.equal(f.requests.length, 1);
});

test('linked account opens settings, revalidates the reader on entry and clears on exit', async () => {
  const f = await boot('linked_with_manual_revocation');
  assert.equal(f.el('client').value, 'owner-web');
  assert.equal(f.el('linked').hidden, false);
  assert.equal(f.el('retire').hidden, false);
  assert.match(f.el('retire').textContent, /Devices/);
  assert.equal(f.reader.opens, 0);
  f.el('messages-tab').onclick();
  assert.equal(f.reader.visible, true);
  f.el('messages-tab').onclick();
  assert.equal(f.reader.opens, 1, 'clicking the active tab keeps its selection and posts');
  f.el('settings-tab').onclick();
  assert.equal(f.reader.visible, false);
  f.el('messages-tab').onclick();
  assert.equal(f.reader.opens, 2);
});

test('out-of-order permission loads retain only the latest snapshot and scopes', async () => {
  const f = await boot();
  const first = load(f, 'first');
  const second = load(f, 'second');
  assert.equal(second.url, '/v1/account/grants/second');
  assert.equal(f.el('save').disabled, true);
  f.el('grant').onsubmit(event);
  assert.equal(f.requests.length, 4);
  second.respond(grant(['42'], ['supergroup:73']));
  await tick();
  first.respond(grant(['99']));
  await tick();
  assert.equal(f.el('client-label').textContent, 'second');
  assert.equal(f.el('summary').hidden, false);
  f.el('edit').onclick();
  assert.equal(f.el('save').disabled, true);
  f.el('send').checked = true;
  f.el('send').onchange();
  f.el('grant').onsubmit(event);
  const put = f.requests.at(-1);
  assert.equal(put.url, '/v1/account/grants/second');
  assert.equal(put.options.method, 'PUT');
  assert.equal(put.options.headers['X-CSRF-Token'], 'test-token');
  assert.deepEqual(JSON.parse(put.options.body), { generation: 'linked-account', expected_revision: 7,
    read: { kind: 'channels', channel_ids: ['42'] }, send_enabled: true, group_refs: ['supergroup:73'] });
  put.respond({ ...grant(['42'], ['supergroup:73']), revision: 8, send_enabled: true });
  await tick();
  assert.equal(f.el('summary').hidden, false);
  assert.match(f.el('saved').textContent, /saved/i);
});

test('channel choices survive pagination, manual entry and group chip edits', async () => {
  const f = await boot();
  await edit(f);
  f.el('list-channels').onclick();
  await f.reply('/v1/account/channels?offset=0&limit=100', { channels: [{ name: 'First', channel_id: '50' }], total: 101 });
  assert.equal(f.el('previous-channels').hidden, true);
  assert.equal(f.el('next-channels').hidden, false);
  f.el('next-channels').onclick();
  await f.reply('/v1/account/channels?offset=100&limit=100', { channels: [{ name: 'Later', channel_id: '73' }], total: 101 });
  assert.equal(f.el('previous-channels').hidden, false);
  assert.equal(f.el('next-channels').hidden, true);
  const checkbox = f.el('pick').children[0].children[0];
  assert.equal(checkbox.value, '73');
  checkbox.checked = true;
  checkbox.onchange();
  f.el('channel-input').value = '91';
  f.el('channel-add').onclick();
  f.el('chips').children[0].onclick();
  f.el('group-input').value = 'supergroup:73';
  f.el('grant').onsubmit(event);
  const body = JSON.parse(f.requests.at(-1).options.body);
  assert.deepEqual(body.read, { kind: 'channels', channel_ids: ['42', '73', '91'] });
  assert.deepEqual(body.group_refs, ['supergroup:73']);
});

test('a stale grant requires a fresh load before saving', async () => {
  const f = await boot();
  await edit(f);
  f.el('access').value = 'all_joined';
  f.el('access').onchange();
  f.el('grant').onsubmit(event);
  assert.deepEqual(JSON.parse(f.requests.at(-1).options.body).read, { kind: 'all_joined' });
  await f.reply('/v1/account/grants/reader', { error: { code: 'conflict' } }, 409);
  assert.equal(f.el('client-form').hidden, false);
  assert.equal(f.el('save').disabled, true);
  assert.match(f.el('client-error').textContent, /load|reload/i);
});

test('an expired session clears drafts, joined channels and late responses', async () => {
  const f = await boot();
  await edit(f);
  f.el('list-channels').onclick();
  const pending = f.requests.at(-1);
  f.el('messages-tab').onclick();
  const check = f.reader.api('/v1/channels');
  f.requests.at(-1).respond({ error: { code: 'unauthenticated' } }, 401);
  await assert.rejects(check, err => err.status === 401 && err.code === 'unauthenticated');
  pending.respond({ channels: [{ name: 'Private', channel_id: '42' }], total: 1 });
  await tick();
  assert.equal(f.reader.visible, false);
  assert.equal(f.el('sections').hidden, true);
  assert.equal(f.el('joined').children.length, 0);
  assert.equal(f.el('client').value, '');
  assert.equal(f.el('client-label').textContent, '');
  assert.equal(f.el('signin').hidden, false);
  assert.match(f.el('status').textContent, /expired/i);
});

test('phone, code and password are posted to their challenge with no retained secrets', async () => {
  const f = await boot('linking');
  for (const [type, value, route, body, result] of [
    ['tel', '+15550101000', '/v1/account/link', { phone_number: '+15550101000' }, { challenge: 'fresh', step: 'code' }],
    ['text', '12345', '/v1/account/link/fresh/code', { code: '12345' }, { challenge: 'fresh', step: 'password' }],
    ['password', 'p&ss', '/v1/account/link/fresh/password', { password: 'p&ss' }, { step: 'linked' }],
  ]) {
    assert.equal(f.el('secret').type, type);
    f.el('secret').value = value;
    f.el('link').onsubmit(event);
    assert.equal(f.el('secret').value, '');
    assert.deepEqual(JSON.parse(f.requests.at(-1).options.body), body);
    await f.reply(route, result);
  }
  await f.reply('/v1/account', { state: 'linked_with_revocation_pending' });
  assert.equal(f.el('linked').hidden, false);
  assert.match(f.el('retire').textContent, /pending|ending|retry/i);
});

test('a consumed code challenge can restart from the phone step', async () => {
  const f = await boot('unlinked');
  f.el('secret').value = '+15550101000';
  f.el('link').onsubmit(event);
  await f.reply('/v1/account/link', { step: 'code', challenge: 'old' });
  f.el('secret').value = '12345';
  f.el('link').onsubmit(event);
  await f.reply('/v1/account/link/old/code', { error: { code: 'unavailable_resource' } }, 404);
  assert.equal(f.el('secret').type, 'tel');
  assert.equal(f.el('secret').value, '');
  assert.equal(f.el('link').hidden, false);
});

test('directory rows from a retired generation clear on a conflicting save', async () => {
  const f = await boot();
  await edit(f);
  f.el('list-channels').onclick();
  await f.reply('/v1/account/channels?offset=0&limit=100', { channels: [{ name: 'Private', channel_id: '73' }], total: 1 });
  assert.equal(f.el('joined').children.length, 1);
  f.el('send').checked = true;
  f.el('send').onchange();
  f.el('grant').onsubmit(event);
  await f.reply('/v1/account/grants/reader', { error: { code: 'conflict' } }, 409);
  assert.equal(f.el('joined').children.length, 0);
});

test('a grant from a new generation invalidates an older directory request', async () => {
  const f = await boot();
  await edit(f);
  f.el('discard').onclick();
  f.el('list-channels').onclick();
  const oldDirectory = f.requests.at(-1);
  f.el('change').onclick();
  load(f, 'other').respond({ ...grant(), generation: 'new-generation' });
  await tick();
  oldDirectory.respond({ channels: [{ name: 'Old channel', channel_id: '99' }], total: 1 });
  await tick();
  assert.equal(f.el('joined').children.length, 0);
  assert.equal(f.el('client-label').textContent, 'other');
});

test('unlink requires opening the confirmation and clears visible and pending private data', async () => {
  const f = await boot();
  await edit(f);
  f.el('discard').onclick();
  await f.el('unlink').onclick();
  assert.equal(f.requests.length, 3);
  f.el('manage').onclick();
  assert.equal(f.el('connection').hidden, false);
  f.el('cancel-unlink').onclick();
  assert.equal(f.el('connection').hidden, true);
  f.el('list-channels').onclick();
  const late = f.requests.at(-1);
  f.el('messages-tab').onclick();
  f.el('manage').onclick();
  f.el('unlink').onclick();
  assert.equal(f.reader.visible, false);
  assert.equal(f.el('client-label').textContent, '');
  assert.equal(f.requests.at(-1).options.method, 'DELETE');
  await f.reply('/v1/account/link', { state: 'manual_revocation' });
  late.respond({ channels: [{ name: 'Expired', channel_id: '99' }], total: 1 });
  await tick();
  assert.equal(f.el('joined').children.length, 0);
  assert.equal(f.el('link').hidden, false);
  assert.equal(f.el('sections').hidden, true);
  assert.match(f.el('retire').textContent, /Devices/);
});

test('known session expiration purges account data even without another request', async () => {
  const f = await boot();
  f.el('messages-tab').onclick();
  assert.equal(f.timers.size, 1);
  Array.from(f.timers.values())[0].fn();
  assert.equal(f.reader.visible, false);
  assert.equal(f.el('client').value, '');
  assert.equal(f.el('sections').hidden, true);
  assert.equal(f.el('signin').hidden, false);
});

test('leaving the page dismisses a pending unlink confirmation', async () => {
  const f = await boot();
  f.el('manage').onclick();
  assert.equal(f.el('connection').hidden, false);
  f.document.hidden = true;
  await f.windowEvents.visibilitychange();
  assert.equal(f.el('connection').hidden, true);
});

test('group references respect each peer namespace limit and channel IDs preserve i64 precision', async () => {
  const f = await boot();
  await edit(f, grant([], []));
  for (const [field, value, accepted] of [
    ['group', 'chat:999999999999', true], ['group', 'chat:1000000000000', false],
    ['group', 'supergroup:997852516352', true], ['group', 'supergroup:997852516353', false],
    ['group', 'supergroup:073', false], ['channel', '9223372036854775807', true],
    ['channel', '9223372036854775808', false], ['channel', '0001', false],
  ]) {
    f.el(field + '-input').value = value;
    f.el(field + '-add').onclick();
    assert.equal(f.el(field + '-input').value === '', accepted, value);
  }
});

test('an oversized two-step password is rejected by UTF-8 byte length before sending', async () => {
  const f = await boot('unlinked');
  f.el('secret').value = '+15550101000';
  f.el('link').onsubmit(event);
  await f.reply('/v1/account/link', { step: 'code', challenge: 'fresh' });
  f.el('secret').value = '12345';
  f.el('link').onsubmit(event);
  await f.reply('/v1/account/link/fresh/code', { step: 'password', challenge: 'fresh' });
  f.el('secret').value = '💬'.repeat(257);
  f.el('link').onsubmit(event);
  assert.equal(f.requests.length, 4);
  assert.match(f.el('link-error').textContent, /password/i);
  assert.equal(f.el('secret').type, 'password');
});

test('returning to the page with a replaced session clears earlier owner data', async () => {
  const f = await boot();
  await edit(f);
  f.document.hidden = true;
  await f.windowEvents.visibilitychange?.();
  f.document.hidden = false;
  f.windowEvents.visibilitychange?.();
  await f.reply('/v1/session', { ...owner, csrf_token: 'new-owner-session', client_id: 'other-owner' });
  assert.equal(f.el('client-label').textContent, '');
  await f.reply('/v1/account', { state: 'unlinked' });
  assert.equal(f.el('link').hidden, false);
  assert.equal(f.el('sections').hidden, true);
});

test('checking Telegram for a code in another tab keeps the active challenge', async () => {
  const f = await boot('unlinked');
  f.el('secret').value = '+15550101000';
  f.el('link').onsubmit(event);
  await f.reply('/v1/account/link', { step: 'code', challenge: 'existing' });
  f.document.hidden = true;
  await f.windowEvents.visibilitychange?.();
  f.document.hidden = false;
  f.windowEvents.visibilitychange?.();
  await f.reply('/v1/session', owner);
  assert.equal(f.el('secret').type, 'text');
  f.el('secret').value = '12345';
  f.el('link').onsubmit(event);
  assert.equal(f.requests.at(-1).url, '/v1/account/link/existing/code');
});

test('returning to settings preserves edits for the same link and clears them for a replacement', async () => {
  const f = fixture();
  await f.reply('/v1/session', owner);
  await f.reply('/v1/account', { state: 'linked', generation: 'linked-account' });
  await edit(f);
  f.el('list-channels').onclick();
  await f.reply('/v1/account/channels?offset=0&limit=100', { channels: [{ name: 'Private', channel_id: '42' }], total: 1 });
  for (const generation of ['linked-account', 'replacement']) {
    f.document.hidden = true;
    await f.windowEvents.visibilitychange();
    f.document.hidden = false;
    const checking = f.windowEvents.visibilitychange();
    await f.reply('/v1/session', owner);
    await f.reply('/v1/account', { state: 'linked', generation });
    await checking;
    assert.equal(f.el('grant').hidden, generation === 'replacement');
  }
  assert.equal(f.el('joined').children.length, 0);
  assert.equal(f.el('client-label').textContent, '');
  assert.equal(f.el('client-form').hidden, false);
});

test('losing access to the owner directory removes the last private page and checks the account', async () => {
  const f = await boot();
  await edit(f);
  f.el('list-channels').onclick();
  await f.reply('/v1/account/channels?offset=0&limit=100', { channels: [{ name: 'Private', channel_id: '73' }], total: 1 });
  f.el('list-channels').onclick();
  await f.reply('/v1/account/channels?offset=0&limit=100', { error: { code: 'unavailable_resource' } }, 404);
  assert.equal(f.el('joined').children.length, 0);
  assert.equal(f.el('client-label').textContent, '');
  await f.reply('/v1/account', { state: 'unlinked' });
  assert.equal(f.el('link').hidden, false);
});

test('reader responses carry the server authorization version on pages that provide it', async () => {
  const f = await boot();
  const pending = f.reader.api('/v1/channels?offset=0&limit=50');
  const version = new Map([['X-Telegram-Read-Version', 'read-v2']]);
  f.requests.at(-1).respond({ channels: [], total: 0 }, 200, version);
  const data = await pending;
  assert.equal(data.readVersion, 'read-v2');
});
