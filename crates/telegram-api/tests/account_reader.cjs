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

function fixture() {
  const script = fs.readFileSync(path.join(service, 'account-reader.js'), 'utf8');
  const markup = fs.readFileSync(path.join(service, 'account-reader.html'), 'utf8');
  const elements = new Map(Array.from(markup.matchAll(/<(\w+)\b[^>]*\bid="([^"]+)"[^>]*>/g),
    ([attrs, tag, id]) => [id, Object.assign(new Element(tag), { hidden: /\bhidden\b/.test(attrs) })]));
  const el = id => {
    assert.ok(elements.has(id), `Missing element ${id}`);
    return elements.get(id);
  };
  el('reader').querySelector = selector => el(selector.slice(1));
  const requests = [];
  const document = { getElementById: el, createElement: tag => new Element(tag) };
  const factory = vm.runInNewContext(`${script}\ncreateAccountReader`, { document, AbortController });
  const reader = factory((url, method, body, signal) => new Promise((resolve, reject) => {
    assert.equal(method, 'GET');
    assert.equal(body, undefined);
    requests.push({ url, signal, resolve: body => resolve({ readVersion: 'first-revision', ...body }), reject });
  }));
  const toggle = (id, checked) => {
    const input = el('source-list').find('input').find(input => input.value === id);
    assert.ok(input, `Missing channel ${id}`);
    input.checked = checked;
    input.onchange();
  };
  const open = async channels => {
    const opening = reader.open();
    requests.at(-1).resolve({ channels, total: channels.length });
    await opening;
  };
  return { el, reader, requests, toggle, open, posts: () => el('posts').find('article') };
}

const channel = (channel_id, name) => ({ channel_id, name });
const message = (channel_id, id, timestamp, text) => ({ channel_id, id, timestamp, text, has_media: false, media_type: 'none' });
const page = (messages, extra) => ({ messages, partial: false, timed_out: false, ...extra });
const error = (status, code) => Object.assign(new Error(code), { status, code });

test('only pages through the browser grant, fetching history on selection', async () => {
  const { el, reader, requests, toggle } = fixture();
  const opening = reader.open();
  assert.equal(requests[0].url, '/v1/channels?offset=0&limit=50');
  const channels = Array.from({ length: 50 }, (_, i) => channel(String(i + 1), `Channel ${i + 1}`));
  requests[0].resolve({ channels, total: 51 });
  await opening;
  assert.equal(requests.length, 1);
  assert.equal(el('more-sources').hidden, false);
  assert.match(el('posts').text, /select a channel/i);
  el('more-sources').onclick();
  assert.equal(requests[1].url, '/v1/channels?offset=50&limit=50');
  requests[1].resolve({ channels: [channel('9007199254740993', 'Last')], total: 51 });
  await settled();
  assert.equal(el('source-list').find('input').length, 51);
  assert.equal(el('more-sources').hidden, true);
  toggle('9007199254740993', true);
  assert.equal(requests[2].url, '/v1/channels/9007199254740993/messages?limit=20');
  requests[2].resolve(page([]));
  await settled();
  assert.match(el('posts').text, /no messages/i);
  assert.equal(el('feed-foot').hidden, true);
});

test('merges by UTC timestamp, groups by UTC day and pages each selected channel independently', async () => {
  const { el, requests, open, toggle, posts } = fixture();
  await open([channel('42', '<img>'), channel('73', 'Second')]);
  toggle('42', true);
  toggle('73', true);
  const first = message('42', 11, '2026-11-26T01:13:00+02:00', '<script>');
  const second = { ...message('73', 11, '2026-11-26T00:01:00Z', ''), has_media: true, media_type: 'video_note' };
  requests[2].resolve(page([second], { next_before_id: 8 }));
  requests[1].resolve(page([first], { next_before_id: 10 }));
  await settled();
  assert.deepEqual(posts().map(item => item.dataset.key), ['73/11', '42/11']);
  assert.deepEqual(el('posts').find('h3').map(item => item.textContent), ['26 November 2026', '25 November 2026']);
  assert.match(posts()[0].text, /Video note/);
  assert.match(posts()[1].text, /23:13/);
  assert.match(posts()[1].text, /<script>/);
  assert.match(posts()[1].text, /<img>/);
  assert.equal(el('feed-foot').hidden, false);
  el('older').onclick();
  assert.deepEqual(requests.slice(3).map(req => req.url), [
    '/v1/channels/42/messages?limit=20&before_id=10', '/v1/channels/73/messages?limit=20&before_id=8',
  ]);
  requests[3].resolve(page([first, message('42', 9, '2026-11-25T22:32:00Z', 'Earlier')]));
  requests[4].resolve(page([]));
  await settled();
  assert.deepEqual(posts().map(item => item.dataset.key), ['73/11', '42/11', '42/9']);
  assert.equal(el('older').hidden, true);
  toggle('42', false);
  assert.deepEqual(posts().map(item => item.dataset.key), ['73/11']);
});

test('bounds concurrent reads and discards queued, late and deselected responses', async () => {
  const { el, reader, requests, open, toggle, posts } = fixture();
  const ids = ['1', '2', '3', '4'];
  await open(ids.map(id => channel(id, `Name ${id}`)));
  for (const id of ids) toggle(id, true);
  assert.equal(requests.length, 4);
  toggle('2', false);
  assert.equal(requests[2].signal.aborted, true);
  assert.match(requests[4].url, /\/4\/messages/);
  toggle('2', true);
  requests[2].resolve(page([message('2', 1, '2026-11-25T00:01:00Z', 'Old selection')]));
  await settled();
  assert.equal(posts().length, 0);
  reader.reset();
  assert.equal(el('reader').hidden, true);
  assert.equal(el('source-list').text.trim(), '');
  for (const req of requests.slice(1)) {
    assert.equal(req.signal.aborted, true);
    req.resolve(page([message('1', 1, '2026-11-25T00:01:00Z', 'Previous account')]));
  }
  const oldOpening = reader.open();
  const newOpening = reader.open();
  assert.equal(requests[5].signal.aborted, true);
  requests[6].resolve({ channels: [], total: 0 });
  await newOpening;
  requests[5].resolve({ channels: [channel('99', 'Old account')], total: 1 });
  await oldOpening;
  await settled();
  assert.equal(requests.length, 7);
  assert.equal(el('source-list').find('input').length, 0);
  assert.match(el('source-status').textContent, /read access|readable channels/i);
  assert.equal(posts().length, 0);
});

test('retains successful posts and retries incomplete pages only on demand', async () => {
  const { el, requests, open, toggle, posts } = fixture();
  await open([channel('42', 'March'), channel('73', 'Notes')]);
  toggle('42', true);
  toggle('73', true);
  requests[1].resolve(page([message('42', 5, '2026-11-25T00:00:00Z', 'Partial')], { partial: true, timed_out: true }));
  requests[2].reject(error(503, 'unavailable'));
  await settled();
  assert.equal(requests.length, 3);
  assert.match(el('feed-status').text, /March.*timed out/i);
  assert.match(el('feed-status').text, /Notes/);
  assert.equal(posts().length, 1);
  assert.equal(el('older').hidden, false);
  el('older').onclick();
  assert.deepEqual(requests.slice(3).map(req => req.url), requests.slice(1, 3).map(req => req.url));
  requests[3].resolve(page([message('42', 5, '2026-11-25T00:00:00Z', 'Complete')], { partial: true, next_before_id: 5 }));
  requests[4].resolve(page([]));
  await settled();
  assert.match(el('feed-status').text, /March.*partial/i);
  assert.equal(posts().length, 1);
  el('older').onclick();
  assert.match(requests.at(-1).url, /before_id=5$/);
  requests.at(-1).resolve(page([]));
  await settled();
  assert.equal(el('older').hidden, true);
});

test('an access change clears all cached names and messages, cancels other reads and allows relisting', async () => {
  const { el, requests, open, toggle, posts } = fixture();
  await open([channel('42', 'Private'), channel('73', 'Other')]);
  toggle('42', true);
  requests[1].resolve(page([message('42', 5, '2026-11-25T00:00:00Z', 'Private post')], { next_before_id: 5 }));
  await settled();
  toggle('73', true);
  requests[2].resolve(page([], { next_before_id: 4 }));
  await settled();
  el('older').onclick();
  requests[3].reject(error(404, 'unavailable_resource'));
  await settled();
  assert.equal(requests[4].signal.aborted, true);
  requests[4].resolve(page([message('73', 2, '2026-11-25T00:00:00Z', 'Stale post')]));
  await settled();
  assert.equal(posts().length, 0);
  assert.equal(el('source-list').find('input').length, 0);
  assert.doesNotMatch(el('source-status').text, /Private/);
  assert.equal(el('more-sources').hidden, false);
  el('more-sources').onclick();
  assert.equal(requests[5].url, '/v1/channels?offset=0&limit=50');
  requests[5].reject(error(403, 'forbidden'));
  await settled();
  assert.equal(el('source-list').text.trim(), '');
  assert.equal(el('older').hidden, true);
});

test('a grant that shrinks while listing channels removes previous pages and their messages', async () => {
  const { el, reader, requests, toggle, posts } = fixture();
  const opening = reader.open();
  const channels = Array.from({ length: 50 }, (_, i) => channel(String(i + 1), `Channel ${i + 1}`));
  requests[0].resolve({ channels, total: 51 });
  await opening;
  toggle('42', true);
  requests[1].resolve(page([message('42', 1, '2026-11-25T00:00:00Z', 'Private')]));
  await settled();
  el('more-sources').onclick();
  requests[2].resolve({ channels: [], total: 0 });
  await settled();
  assert.equal(el('source-list').find('input').length, 0);
  assert.equal(posts().length, 0);
  assert.match(el('source-status').text, /readable channels/i);
});

test('successful pages from a different account or grant cannot mix with previously displayed posts', async () => {
  for (const changeDuring of ['history', 'directory']) {
    const { el, reader, requests, toggle, posts } = fixture();
    const opening = reader.open();
    requests[0].resolve({ channels: [channel('42', 'Old channel')], total: 55 });
    await opening;
    toggle('42', true);
    requests[1].resolve(page([message('42', 7, '2026-11-25T00:00:00Z', 'Old message')], { next_before_id: 7 }));
    await settled();
    if (changeDuring === 'history') {
      el('older').onclick();
      requests[2].resolve(page([message('42', 5, '2026-11-24T00:00:00Z', 'Another account')], { readVersion: 'changed-revision' }));
    } else {
      el('more-sources').onclick();
      requests[2].resolve({ channels: [channel('73', 'Different grant')], total: 55, readVersion: 'changed-revision' });
    }
    await settled();
    assert.equal(posts().length, 0, changeDuring);
    assert.equal(el('source-list').find('input').length, 0);
    assert.equal(el('more-sources').hidden, false);
    el('more-sources').onclick();
    assert.match(requests[3].url, /offset=0/);
    requests[3].resolve({ channels: [channel('73', 'New channel')], total: 1, readVersion: 'changed-revision' });
    await settled();
    assert.match(el('source-list').text, /New channel/);
  }
});

test('an unversioned page asks to reload before displaying private history', async () => {
  const { el, requests, open, toggle, posts } = fixture();
  await open([channel('42', 'Notes')]);
  toggle('42', true);
  requests[1].resolve(page([message('42', 7, '2026-11-25T00:00:00Z', 'Other account')], { readVersion: undefined }));
  await settled();
  assert.equal(posts().length, 0);
  assert.equal(el('more-sources').hidden, false);
});

test('returning restores channel selection only after a fresh list with the same read version', async () => {
  const { el, reader, requests, open, toggle, posts } = fixture();
  await open([channel('42', 'TL')]);
  toggle('42', true);
  requests[1].resolve(page([message('42', 15, '2026-11-25T00:00:00Z', 'Previous visit')]));
  await settled();
  const mark = el('source-list').find('label')[0].children[0];
  assert.equal(mark.textContent, 'TL');
  assert.equal(posts()[0].children[0].className, mark.className);
  reader.close();
  assert.equal(posts().length, 0);
  await open([channel('42', 'TL')]);
  assert.equal(el('source-list').find('input')[0].checked, true);
  assert.match(requests.at(-1).url, /channels\/42\/messages/);
  reader.close();
  const opening = reader.open();
  requests.at(-1).resolve({ channels: [channel('42', 'Another account')], total: 1, readVersion: 'new-account' });
  await opening;
  assert.equal(el('source-list').find('input')[0].checked, false);
  assert.match(requests.at(-1).url, /channels\?offset=0/);
});
