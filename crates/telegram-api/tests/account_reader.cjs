const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const service = path.join(__dirname, '../src/service');
const settled = () => new Promise(resolve => setImmediate(resolve));

class Element {
  constructor(tagName) {
    this.tagName = tagName;
    this.children = [];
    this.dataset = {};
    this.textContent = '';
    this.hidden = false;
  }
  setAttribute(name, value) { this[name] = value; }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  get text() { return [this.textContent, ...this.children.map(child => child.text)].join(' '); }
  find(tag) {
    return this.children.flatMap(child => child.tagName === tag ? [child, ...child.find(tag)] : child.find(tag));
  }
}

const directory = [
  { peer_ref: 'chat:42', name: 'TaxMax', history_eligible: false, recording_eligible: true },
  { peer_ref: 'supergroup:42', name: 'TL', history_eligible: true, recording_eligible: true },
  { peer_ref: 'channel:9', name: 'News', history_eligible: true, recording_eligible: false },
  { peer_ref: 'chat:8', name: 'Restricted', history_eligible: false, recording_eligible: false },
];
const clients = [{ id: 'web', name: 'Account browser' }, { id: 'app', name: 'Ledger' }];
const grant = (ids = [], refs = []) => ({ generation: 'link', revision: 4,
  read: ids.length ? { kind: 'channels', channel_ids: ids } : { kind: 'none' }, group_refs: refs, send_enabled: true });
const recording = refs => ({ generation: 'link', revision: 3, group_refs: refs });
const recorded = (text, id = 17) => ({ message_id: id, text, author: { display_name: 'Rowan' }, posted_at: '2026-11-27T10:10:00Z' });
const post = (text, id = 17, channel_id = '42') => ({ channel_id, id, text, timestamp: '2026-11-27T10:10:00Z' });
const journal = (messages, extra = {}) => ({ messages, projection_version: 'original', has_changes: messages.length > 0,
  recording_started_at: '2026-11-26T06:30:00Z', retained_from: '2026-11-26T07:00:00Z', has_gap: false, ...extra });

function fixture() {
  const script = fs.readFileSync(path.join(service, 'account-reader.js'), 'utf8');
  const markup = fs.readFileSync(path.join(service, 'account-reader.html'), 'utf8');
  const elements = new Map(Array.from(markup.matchAll(/<(\w+)\b[^>]*\bid="([^"]+)"[^>]*>/g),
    ([attrs, tag, id]) => [id, Object.assign(new Element(tag), { hidden: /\bhidden\b/.test(attrs) })]));
  const el = id => { assert.ok(elements.has(id), 'Missing element ' + id); return elements.get(id); };
  el('reader').querySelector = selector => el(selector.slice(1));
  const document = { getElementById: el, createElement: tag => new Element(tag) };
  const requests = [], timers = new Map();
  let timer = 0;
  const factory = vm.runInNewContext(script + '\ncreateAccountReader', { document, AbortController,
    setTimeout: fn => (timers.set(++timer, fn), timer), clearTimeout: id => timers.delete(id) });
  const reader = factory((url, method = 'GET', body, signal) => new Promise((resolve, reject) => {
    requests.push({ url, method, body, signal, resolve, reject });
  }), () => ({ generation: 'link', client_id: 'web', scopes: ['telegram.read'] }));
  const respond = (url, body) => {
    const request = requests.find(r => r.url === url && !r.done && !r.signal?.aborted);
    assert.ok(request, 'Expected request ' + url + ', received ' + requests.map(r => r.url));
    request.done = true;
    request.resolve(body);
  };
  const open = async (peers = directory, total = peers.length) => {
    reader.open();
    assert.match(requests.at(-1).url, /^\/v1\/account\/conversations\?/);
    respond(requests.at(-1).url, { generation: 'link', conversations: peers, total, clients });
    await settled();
  };
  const pick = name => {
    const button = el('source-list').find('button').find(item => item.textContent === name);
    assert.ok(button, 'Missing ' + name);
    button.onclick();
  };
  const access = async (browser = grant(), refs = [], app = grant()) => {
    respond('/v1/account/grants/web', browser);
    if (requests.some(r => !r.done && !r.signal?.aborted && r.url === '/v1/account/recordings')) respond('/v1/account/recordings', recording(refs));
    if (requests.some(r => !r.done && !r.signal?.aborted && r.url === '/v1/account/grants/app')) respond('/v1/account/grants/app', app);
    await settled();
  };
  const history = async body => { respond(requests.at(-1).url, { readVersion: 'link:4', ...body }); await settled(); };
  const check = (id, checked) => { el(id).checked = checked; el(id).onchange(); };
  return { el, requests, reader, open, respond, pick, access, history, check, timers };
}

test('one searchable directory uses names, stable typed peers and read-only discovery', async () => {
  const f = fixture();
  await f.open([...directory, directory[1]], 6);
  assert.deepEqual(f.el('source-list').find('button').map(b => b.textContent), ['TaxMax', 'TL', 'News', 'Restricted']);
  assert.equal(f.requests.length, 1);
  assert.equal(f.el('more-sources').hidden, false);
  f.el('more-sources').onclick();
  assert.match(f.requests.at(-1).url, /offset=5/);
  f.el('search').value = 'tax & max';
  f.el('search-form').onsubmit({ preventDefault() {} });
  assert.match(f.requests.at(-1).url, /q=tax%20%26%20max/);
  f.requests.at(-1).resolve({ generation: 'link', conversations: [], total: 0, clients });
  await settled();
  f.requests[1].resolve({ generation: 'link', conversations: directory, total: 6, clients });
  await settled();
  assert.match(f.el('source-status').text, /no .*match/i);
  assert.equal(f.el('source-list').children.length, 0);
  assert.ok(f.requests.every(r => r.method === 'GET'));
});

test('renders actual group and channel texts, with separate identities even on shared numeric IDs', async () => {
  const f = fixture();
  await f.open();
  f.pick('TaxMax');
  await f.access(grant(['42'], ['chat:42']), ['chat:42']);
  assert.match(f.requests.at(-1).url, /groups\/chat%3A42\/messages/);
  await f.history(journal([recorded('TaxMax test <script>')], { next_cursor: 'older/item', has_gap: true }));
  assert.match(f.el('posts').text, /TaxMax test <script>/);
  assert.match(f.el('feed-summary').text, /26 Nov.*2026/);
  assert.match(f.el('feed-summary').text, /gap/i);
  f.el('older').onclick();
  assert.match(f.requests.at(-1).url, /before=older%2Fitem/);
  await f.history(journal([recorded('TaxMax test <script>'), recorded('Earlier group post', 16)]));
  assert.equal(f.el('posts').find('article').length, 2);
  f.pick('TL');
  assert.equal(f.el('posts').children.length, 0);
  await f.access(grant(['42'], ['chat:42']), ['chat:42']);
  assert.match(f.requests.at(-1).url, /channels\/42\/messages/);
  await f.history({ messages: [post('TL test post')] });
  assert.match(f.el('posts').text, /TL test post/);
  assert.doesNotMatch(f.el('posts').text, /TaxMax test/);
  f.pick('News');
  await f.access(grant(['9']));
  await f.history({ messages: [post('Broadcast update', 17, '9')] });
  assert.match(f.el('posts').text, /Broadcast update/);
  assert.equal(f.el('posts').find('strong')[0].textContent, 'News');
});

test('recorded posts label the original sender when the journal lacks a display name', async () => {
  const f = fixture();
  await f.open();
  f.pick('TaxMax');
  await f.access(grant([], ['chat:42']), ['chat:42']);
  const authors = [
    { kind: 'user', display_name: 'Rowan', username: 'rowan' },
    { kind: 'user', username: 'ro' },
    { kind: 'unknown', user_id: '9007199254740993' },
    { kind: 'bot', user_id: '9007199254740995' },
    { kind: 'chat' },
    { kind: 'unknown' },
    null,
  ];
  await f.history(journal(authors.map((author, index) => ({
    message_id: String(index + 1), text: 'Edited text', author, edited_at: '2026-11-28T08:49:31Z',
  }))));
  const labels = f.el('posts').find('strong').map(name => name.textContent);
  assert.deepEqual(labels, ['Rowan', '@ro', 'User 9007199254740993', 'Bot 9007199254740995',
    'Chat sender', 'Unknown sender', 'Unknown sender']);
  assert.doesNotMatch(f.el('posts').text, /TaxMax/);
});

test('adapter-only visibility, service exclusion and successful waiting have distinct explanations', async () => {
  const f = fixture();
  await f.open();
  f.pick('TaxMax');
  await f.access(grant(), ['chat:42'], grant([], ['chat:42']));
  assert.match(f.el('feed-status').text, /Read in this browser/);
  assert.equal(f.el('app-read').checked, true);
  assert.equal(f.requests.some(r => r.url.includes('/messages')), false);
  f.pick('Restricted');
  assert.match(f.el('feed-status').text, /service operator/i);
  f.pick('TL');
  await f.access(grant(['42']));
  await f.history({ messages: [], partial: true });
  assert.doesNotMatch(f.el('feed-status').text, /no messages/i);
  f.pick('TaxMax');
  await f.access(grant([], ['chat:42']), ['chat:42']);
  await f.history(journal([]));
  assert.match(f.el('feed-status').text, /Waiting for the first new message/);
  assert.match(f.el('feed-summary').text, /26 Nov.*2026/);
});

test('revocation clears an open reader, and a late response cannot restore messages', async () => {
  const f = fixture();
  await f.open();
  f.pick('TL');
  await f.access(grant(['42']));
  await f.history({ messages: [post('private history')], next_before_id: 17 });
  f.el('older').onclick();
  const old = f.requests.at(-1);
  f.el('refresh-messages').onclick();
  const refresh = f.requests.at(-1);
  refresh.reject(Object.assign(new Error(), { status: 404 }));
  await settled();
  old.resolve({ readVersion: 'link:4', messages: [post('stale post')] });
  await settled();
  assert.equal(f.el('posts').children.length, 0);
  assert.doesNotMatch(f.el('feed-status').text, /no messages/i);
});

test('records and grants only the chosen conversation after explicit review and preserves other permissions', async () => {
  const f = fixture();
  await f.open();
  f.pick('TaxMax');
  await f.access(grant(['42'], ['supergroup:42']), ['supergroup:42'], grant(['9']));
  assert.match(f.el('feed-status').text, /Start recording new messages/);
  f.check('record-peer', true);
  f.check('browser-read', true);
  f.check('app-read', true);
  f.el('review-changes').onclick();
  assert.match(f.el('review-list').text, /TaxMax/);
  assert.match(f.el('review-list').text, /Ledger/);
  assert.ok(f.requests.every(r => r.method === 'GET'));
  f.el('confirm-changes').onclick();
  for (let i = 0; i < 3; i++) {
    const req = f.requests.at(-1);
    assert.equal(req.method, 'PUT');
    assert.equal(req.body.generation, 'link');
    if (req.url.endsWith('/recordings')) {
      assert.deepEqual(Array.from(req.body.group_refs), ['supergroup:42', 'chat:42']);
      assert.equal(req.body.expected_revision, 3);
    } else {
      assert.equal(req.body.send_enabled, true);
      assert.deepEqual(Array.from(req.body.read.channel_ids), [req.url.endsWith('/web') ? '42' : '9']);
      assert.ok(req.body.group_refs.includes('chat:42'));
    }
    req.resolve({});
    await settled();
  }
  assert.equal(f.requests.filter(r => r.method === 'PUT').length, 3);
});

test('existing empty grants omit group_refs on the wire and allow reviewing browser history access', async () => {
  const f = fixture();
  await f.open();
  f.pick('News');
  const empty = grant();
  delete empty.group_refs;
  await f.access(empty);
  assert.match(f.el('feed-status').text, /Enable Read in this browser/);
  f.check('browser-read', true);
  f.el('review-changes').onclick();
  assert.match(f.el('review-list').text, /News/);
});

test('existing recorded-only supergroup grants read the journal and an expired cursor resets the range', async () => {
  const f = fixture();
  await f.open();
  f.pick('TL');
  await f.access(grant([], ['supergroup:42']), ['supergroup:42']);
  assert.match(f.requests.at(-1).url, /supergroup%3A42/);
  await f.history(journal([recorded('original')], { next_cursor: 'older' }));
  f.el('older').onclick();
  f.requests.at(-1).reject(Object.assign(new Error(), { status: 410 }));
  await settled();
  assert.equal(f.el('posts').children.length, 0);
  assert.match(f.el('feed-status').text, /range changed/i);
  f.el('refresh-messages').onclick();
  assert.doesNotMatch(f.requests.at(-1).url, /before=/);
  await f.history(journal([recorded('edited body')]));
  assert.match(f.el('posts').text, /edited body/);
  f.el('refresh-messages').onclick();
  await f.history(journal([], { has_changes: true }));
  assert.equal(f.el('posts').children.length, 0);
  assert.match(f.el('feed-status').text, /no messages/i);
});

test('periodic authorization check clears previously rendered messages and handles a replaced grant', async () => {
  const f = fixture();
  await f.open();
  f.pick('TL');
  await f.access(grant(['42']));
  await f.history({ messages: [post('do not retain')] });
  [...f.timers.values()][0]();
  f.requests.at(-1).resolve({ readVersion: 'different-link:4', messages: [post('other owner')] });
  await settled();
  assert.equal(f.el('posts').children.length, 0);
  assert.doesNotMatch(f.el('feed-status').text, /no messages/i);
});

test('failed multi-client save reports completed steps, reloads revisions and keeps the chosen application', async () => {
  const f = fixture();
  f.reader.open();
  f.respond(f.requests[0].url, { generation: 'link', clients: [...clients, { id: 'tools', name: 'Reports' }],
    total: 1, conversations: [directory[0]] });
  await settled();
  f.pick('TaxMax');
  await f.access();
  f.el('application').value = 'tools';
  f.el('application').onchange();
  f.respond('/v1/account/grants/tools', grant());
  await settled();
  f.check('browser-read', true);
  assert.equal(f.el('record-peer').checked, true, 'starting browser reading includes required recording in the review');
  f.check('app-read', true);
  f.el('review-changes').onclick();
  f.el('confirm-changes').onclick();
  f.requests.at(-1).resolve({});
  await settled();
  f.requests.at(-1).reject(Object.assign(new Error(), { status: 409 }));
  await settled();
  assert.match(f.el('save-status').text, /saved.*browser.*review/i);
  assert.equal(f.el('application').value, 'tools');
  assert.ok(f.requests.at(-1).method === 'GET');
  assert.equal(f.el('review').hidden, true);
});

test('a journal refresh while the reader stays open reflects edits and deletes on the visible first page', async () => {
  const f = fixture();
  await f.open();
  f.pick('TaxMax');
  await f.access(grant([], ['chat:42']), ['chat:42']);
  await f.history(journal([recorded('deleted post', '18'), recorded('original text', '17')]));
  [...f.timers.values()].at(-1)();
  await f.history(journal([recorded('edited text', '17')], { projection_version: 'updated' }));
  assert.match(f.el('posts').text, /edited text/);
  assert.doesNotMatch(f.el('posts').text, /deleted post|original text/);
});

test('reopening a name search restores the peer only after directory and grant revalidation', async () => {
  const f = fixture();
  await f.open();
  f.el('search').value = 'TaxMax';
  f.el('search-form').onsubmit({ preventDefault() {} });
  f.respond(f.requests.at(-1).url, { generation: 'link', total: 1, conversations: [directory[0]], clients });
  await settled();
  f.pick('TaxMax');
  await f.access(grant([], ['chat:42']), ['chat:42']);
  await f.history(journal([recorded('private')]));
  f.reader.close();
  assert.equal(f.el('posts').children.length, 0);
  assert.equal(f.el('search').value, '');
  f.reader.open();
  assert.match(f.requests.at(-1).url, /q=TaxMax/);
  f.respond(f.requests.at(-1).url, { generation: 'link', total: 1, conversations: [directory[0]], clients });
  await settled();
  await f.access(grant(), ['chat:42']);
  assert.match(f.el('feed-status').text, /Read in this browser/);
  assert.doesNotMatch(f.el('posts').text, /private/);
});

test('timed out older history without a continuation keeps the attempted cursor for retry', async () => {
  const f = fixture();
  await f.open();
  f.pick('TL');
  await f.access(grant(['42']));
  await f.history({ messages: [post('newest')], next_before_id: 9 });
  f.el('older').onclick();
  const url = f.requests.at(-1).url;
  await f.history({ messages: [post('overlap', 8)], timed_out: true });
  assert.equal(f.el('older').hidden, false);
  assert.match(f.el('older').text, /retry/i);
  f.el('older').onclick();
  assert.equal(f.requests.at(-1).url, url);
  await f.history({ messages: [post('overlap', 8), post('earlier', 6)] });
  assert.equal(f.el('posts').find('article').length, 3);
  assert.equal(f.el('older').hidden, true);
});

for (const kind of ['channels', 'all_joined']) {
  test('adds explicit supergroup application replay access without replacing ' + kind + ' history', async () => {
    const f = fixture();
    await f.open();
    f.pick('TL');
    const app = { ...grant(['42'], ['chat:42']), read: kind === 'channels'
      ? { kind, channel_ids: ['42'] } : { kind } };
    await f.access(grant(), ['supergroup:42'], app);
    assert.equal(f.el('app-read').checked, kind === 'channels');
    if (kind === 'all_joined') {
      assert.equal(f.el('app-read').indeterminate, true);
      assert.match(f.el('access-note').text, /direct API.*MCP/i);
    }
    assert.equal(f.el('app-journal').checked, false);
    f.check('app-journal', true);
    f.el('review-changes').onclick();
    assert.match(f.el('review-list').text, /Ledger.*recorded changes.*TL/);
    f.el('confirm-changes').onclick();
    const req = f.requests.at(-1);
    assert.equal(req.url, '/v1/account/grants/app');
    assert.deepEqual(JSON.parse(JSON.stringify(req.body.read)), app.read);
    assert.deepEqual(Array.from(req.body.group_refs), ['chat:42', 'supergroup:42']);
  });
}

for (const history of [true, false]) {
  test('removing browser access clears both supergroup rights despite partial policy, preserving basic-group collisions ' + history, async () => {
    const f = fixture();
    await f.open([{ ...directory[1], history_eligible: history, recording_eligible: !history }]);
    f.pick('TL');
    await f.access(grant(['42', '9'], ['chat:42', 'supergroup:42']), ['supergroup:42']);
    f.check('browser-read', false);
    f.el('review-changes').onclick();
    f.el('confirm-changes').onclick();
    const req = f.requests.at(-1);
    assert.deepEqual(Array.from(req.body.group_refs), ['chat:42']);
    assert.deepEqual(Array.from(req.body.read.channel_ids), ['9']);
  });
}

test('a partially restricted browser grant can be removed or extended to the eligible source', async () => {
  const f = fixture();
  await f.open([{ ...directory[1], history_eligible: false }]);
  f.pick('TL');
  await f.access(grant(['42']), ['supergroup:42']);
  assert.equal(f.el('browser-read').checked, false);
  assert.match(f.el('access-note').text, /restricted/i);
  f.check('remove-restricted', true);
  f.el('review-changes').onclick();
  f.el('confirm-changes').onclick();
  assert.equal(f.requests.at(-1).body.read.kind, 'none');
});

test('confirmed writes finish while navigation and a page visibility change are pending', async () => {
  const f = fixture();
  await f.open();
  f.pick('TaxMax');
  await f.access();
  f.check('browser-read', true);
  f.check('app-read', true);
  f.el('review-changes').onclick();
  f.el('confirm-changes').onclick();
  assert.equal(f.reader.saving, true);
  f.pick('TL');
  f.el('search-form').onsubmit({ preventDefault() {} });
  f.reader.close();
  assert.equal(f.el('reader').hidden, true);
  for (let i = 0; i < 2; i++) {
    const req = f.requests.at(-1);
    assert.equal(req.method, 'PUT');
    assert.equal(req.signal.aborted, false);
    req.resolve({});
    await settled();
  }
  f.requests.at(-1).reject(Object.assign(new Error(), { status: 409 }));
  await settled();
  assert.equal(f.reader.saving, false);
  f.reader.open();
  f.respond(f.requests.at(-1).url, { generation: 'link', total: directory.length, conversations: directory, clients });
  await settled();
  assert.match(f.el('save-status').text, /already saved.*Ledger/i);
});

test('a stale directory page cannot interrupt a confirmed sequence of grants and recording changes', async () => {
  const f = fixture();
  await f.open([directory[0]], 2);
  f.pick('TaxMax');
  await f.access();
  f.el('more-sources').onclick();
  const pending = f.requests.at(-1);
  f.check('browser-read', true);
  f.check('app-read', true);
  f.el('review-changes').onclick();
  f.el('confirm-changes').onclick();
  const firstPut = f.requests.at(-1);
  pending.resolve({ generation: 'link', total: 1, conversations: [], clients });
  await settled();
  assert.equal(f.reader.saving, true);
  firstPut.resolve({});
  await settled();
  assert.equal(f.requests.at(-1).method, 'PUT');
  assert.notEqual(f.requests.at(-1), firstPut);
});

test('an excluded supergroup only offers removal of saved permissions and explains service policy', async () => {
  const f = fixture();
  await f.open([{ ...directory[1], history_eligible: false, recording_eligible: false }]);
  f.pick('TL');
  await f.access(grant(['42'], ['supergroup:42']), ['supergroup:42'], grant(['42'], ['supergroup:42']));
  assert.match(f.el('feed-status').text, /service operator/);
  assert.doesNotMatch(f.el('access-note').text, /Recorded changes are available/);
  assert.equal(f.el('restricted-choice').hidden, false);
  assert.equal(f.el('browser-read').disabled, true);
  assert.equal(f.el('app-read').checked, true);
  assert.equal(f.el('app-journal').checked, true);
  assert.equal(f.requests.some(r => r.url.includes('/messages')), false);
});

test('Refresh retries a failed application grant even when the browser can already read messages', async () => {
  const f = fixture();
  await f.open();
  f.pick('News');
  f.respond('/v1/account/grants/web', grant(['9']));
  f.requests.find(req => req.url.endsWith('/grants/app')).reject(new Error('temporary'));
  await settled();
  await f.history({ messages: [post('broadcast', 1, '9')] });
  assert.match(f.el('access-note').text, /Refresh/);
  f.el('refresh-messages').onclick();
  assert.equal(f.requests.filter(req => req.url.endsWith('/grants/app')).length, 2);
});
