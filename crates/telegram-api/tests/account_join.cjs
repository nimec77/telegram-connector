const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const root = path.join(__dirname, '../src/service/telegram_auth');
const session = '/v1/session';
const review = '/v1/telegram/group-join-review';
const decision = '/v1/telegram/group-join-decision';
const opaque = seed => Buffer.alloc(32, seed).toString('base64url');
const intent = opaque(1), confirmation = opaque(2), csrf = opaque(3);
const callback = 'https://example.org/return?operation_id=1800000000-' + 'a'.repeat(32) + '&state=' + opaque(4);
const now = 1_800_000_000;
const owner = {
  client_id: 'telegram-owner', kind: 'browser_owner', scopes: ['telegram.link'],
  expires_at_unix: now + 900, csrf_token: csrf,
};
const first = {group_ref:'supergroup:11', username:'first', title:'First group', action:'join'};
const second = {group_ref:'supergroup:22', username:'second', title:'', action:'request_approval'};
const preview = {
  app: 'Example app', client_id: 'app-id', telegram_user_id: '111',
  confirmation, expires_at: now + 300, groups: [first, second],
};
const tick = () => new Promise(resolve => setImmediate(resolve));

// Run the shipped controller with a local DOM, controllable clock and deferred fetch replies.
function fixture({hash = '#' + intent, language = 'en', search = ''} = {}) {
  const elements = new Map(), events = {}, requests = [], links = [], timers = new Map();
  const history = [];
  let clock = now * 1000, serial = 0;
  class Element {
    constructor(tag = '') {
      this.hidden = /\bhidden\b/.test(tag);
      this.disabled = /\bdisabled\b/.test(tag);
      this.children = [];
    }
    get textContent() { return this.children.map(c => c.textContent ?? c).join(''); }
    set textContent(text) { this.replaceChildren(text); }
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children = children; }
    focus() {}
  }
  const html = fs.readFileSync(path.join(root, 'join.html'), 'utf8');
  for (const [tag, id] of html.matchAll(/<[^>]*?\bid="([^"]+)"[^>]*>/g)) elements.set(id, new Element(tag));
  const el = id => elements.get(id);
  const document = {documentElement: {}, getElementById: el, createElement: () => new Element()};
  vm.runInNewContext(fs.readFileSync(path.join(root, 'join.js'), 'utf8'), {
    document, navigator: {language}, URL, AbortController,
    Date: class extends Date { static now() { return clock; } },
    location: {hash, search, replace(url) { links.push(url); }},
    history: {replaceState(...args) { history.push(args); }},
    window: {addEventListener(name, listener) { events[name] = listener; }},
    setTimeout(fn, delay) { timers.set(++serial, {fn, deadline: clock + delay}); return serial; },
    clearTimeout(id) { timers.delete(id); },
    fetch(url, options) {
      return new Promise((resolve, reject) => requests.push({
        url, options, reject, stripped: history.length > 0,
        respond(body, status = 200, retry) {
          resolve({ok: status < 400, status, headers: {get: h => h === 'Retry-After' ? retry : null}, json: async () => body});
        },
      }));
    },
  });
  function advance(seconds, runTimers = true) {
    clock += seconds * 1000;
    for (const [id, timer] of timers) {
      if (runTimers && timer.deadline <= clock) {
        timers.delete(id);
        timer.fn();
      }
    }
  }
  function latest(url) {
    const request = requests.at(-1);
    assert.equal(request.url, url);
    assert.ok(request.stripped);
    const options = request.options;
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.mode, 'cors');
    assert.equal(options.redirect, 'error');
    assert.equal(options.referrerPolicy, 'no-referrer');
    assert.equal(options.cache, 'no-store');
    assert.equal(options.method, url === session ? 'GET' : 'POST');
    if (url === session) {
      assert.equal(options.body, undefined);
      return;
    }
    assert.equal(options.headers['X-CSRF-Token'], csrf);
    assert.equal(options.headers['Content-Type'], 'application/json');
    return JSON.parse(options.body);
  }
  async function reply(...args) { requests.at(-1).respond(...args); await tick(); }
  return {el, document, history, events, requests, links, latest, reply, advance};
}

async function open(data = preview, options) {
  const f = fixture(options);
  assert.deepEqual(f.history, [[null, '', '/account/join']]);
  f.latest(session);
  await f.reply(owner);
  assert.deepEqual(f.latest(review), {intent});
  await f.reply(data);
  return f;
}

test('review strips the fragment and displays the exact app, owner and requested actions before consent', async () => {
  const f = await open();
  assert.deepEqual(f.requests.map(r => r.url), [session, review]);
  assert.equal(f.el('review').hidden, false);
  assert.equal(f.el('app').textContent, 'Example app');
  assert.equal(f.el('client').textContent, 'app-id');
  assert.equal(f.el('identity').textContent, '111');
  const rows = f.el('targets').children;
  assert.equal(rows.length, 2);
  for (const item of ['@first', 'First group', 'supergroup:11', 'Join']) assert.ok(rows[0].textContent.includes(item));
  for (const item of ['@second', 'supergroup:22', 'Request']) assert.ok(rows[1].textContent.includes(item));
  assert.equal(f.el('approve').disabled, false);
  assert.equal(f.el('deny').disabled, false);
  assert.deepEqual(f.links, []);
});

for (const approve of [true, false]) {
  test('explicit ' + (approve ? 'approval' : 'decline') + ' consumes confirmation once and follows the registered callback', async () => {
    const f = await open();
    f.el(approve ? 'approve' : 'deny').onclick();
    assert.ok(f.el('approve').disabled && f.el('deny').disabled);
    f.el('approve').onclick();
    f.el('deny').onclick();
    assert.deepEqual(f.requests.map(r => r.url), [session, review, decision]);
    assert.deepEqual(f.latest(decision), {confirmation, approve});
    const redirect = approve ? callback : callback + '&error=access_denied';
    await f.reply({redirect_uri:redirect});
    assert.deepEqual(f.links, [redirect]);
    assert.equal(f.el('targets').children.length, 0);
    assert.equal(f.el('identity').textContent, '');
  });
}

test('only a valid private fragment starts review and caller URLs are never followed', () => {
  for (const options of [{hash:''}, {hash:'#bad'}, {hash:'#' + intent + '='},
    {hash:'#' + intent + '&approve=true'}, {search:'?return=https://example.net'}]) {
    const f = fixture(options);
    assert.deepEqual(f.history, [[null, '', '/account/join']]);
    assert.equal(f.requests.length, 0);
    assert.deepEqual(f.links, []);
    assert.ok(f.el('review').hidden && f.el('error').textContent);
  }
});

test('a missing or non-owner CSRF session never sends the intent for review', async () => {
  for (const data of [{...owner, csrf_token:''}, {...owner, kind:'direct'}, {...owner, client_id:'other'}]) {
    const f = fixture();
    await f.reply(data);
    assert.deepEqual(f.requests.map(r => r.url), [session]);
    assert.ok(f.el('review').hidden && f.el('approve').disabled);
  }
});

test('malformed selections and identity evidence fail closed before showing any target', async () => {
  const tooMany = Array.from({length:21}, (_, n) => ({...first, group_ref:'supergroup:' + (n + 1), username:'test' + n}));
  const invalid = [
    {groups:[]}, {groups:tooMany}, {groups:[first, {...second, group_ref:first.group_ref}]},
    {groups:[first, {...second, username:'FIRST'}]}, {app:''}, {client_id:'http://client'},
    {confirmation:'other'}, {telegram_user_id:11}, {telegram_user_id:'0111'}, {expires_at:null},
    ...[{group_ref:'chat:11'}, {group_ref:'supergroup:01'}, {group_ref:'supergroup:997852516353'},
      {username:'@alias'}, {username:'https://example.org'}, {username:'3abc'}, {title:null},
      {action:'other'}, {action:'toString'}].map(fields => ({groups:[{...first,...fields}]})),
  ];
  for (const data of invalid) {
    const f = await open({...preview,...data});
    f.el('approve').onclick();
    f.el('deny').onclick();
    assert.ok(f.el('review').hidden && f.el('error').textContent);
    assert.equal(f.el('targets').children.length, 0);
    assert.equal(f.el('identity').textContent, '');
    assert.equal(f.requests.length, 2);
  }
});

test('member and unavailable groups can be declined but never submitted for joining', async () => {
  const groups = [{...first,action:'already_member'}, {...second,action:'unavailable'}];
  const f = await open({...preview, groups});
  assert.match(f.el('targets').children[0].textContent, /Already a member/);
  assert.match(f.el('targets').children[1].textContent, /Unavailable/);
  assert.ok(f.el('approve').disabled);
  f.el('approve').onclick();
  assert.equal(f.requests.length, 2);
  f.el('deny').onclick();
  assert.deepEqual(f.latest(decision), {confirmation, approve:false});
});

test('Russian mixed review explains pending approval and preserves untrusted names as literal text', async () => {
  const groups = [{...first, title:'<img src=bad>', action:'unavailable'}, second];
  const f = await open({...preview, groups}, {language:'ru-RU'});
  assert.equal(f.document.documentElement.lang, 'ru');
  assert.match(f.el('targets').children[0].textContent, /<img src=bad>.*Недоступно/);
  assert.match(f.el('targets').children[1].textContent, /заявку/);
  assert.match(f.el('notice').textContent, /отправлять сообщения/);
  assert.match(f.el('approve').textContent, /заявк/);
  assert.equal(f.el('approve').disabled, false);
  f.el('approve').onclick();
  assert.deepEqual(f.latest(decision), {confirmation, approve:true});
});

test('sign-in happens separately, then explicit retry checks the owner and reviews without approval', async () => {
  for (const status of [401, 403]) {
    const f = fixture();
    if (status === 403) await f.reply(owner);
    await f.reply({error:'secret'}, status);
    assert.equal(f.el('signin').hidden, false);
    assert.equal(f.el('retry').hidden, false);
    assert.equal(f.el('retry').disabled, false);
    assert.doesNotMatch(f.el('error').textContent, /secret/);
    f.el('retry').onclick();
    f.el('retry').onclick();
    f.latest(session);
    await f.reply(owner);
    assert.deepEqual(f.latest(review), {intent});
    await f.reply({...preview,groups:[first]});
    f.el('retry').onclick();
    assert.deepEqual(f.requests.map(r => r.url), status === 403
      ? [session,review,session,review] : [session,session,review]);
    assert.equal(f.el('retry').hidden, true);
    assert.equal(f.el('signin').hidden, true);
    assert.equal(f.el('targets').children.length, 1);
    assert.equal(f.el('approve').disabled, false);
  }
});

test('review rate limits pause explicit retry and never echo an unsafe hint or response', async () => {
  for (const hint of ['12', 'secret']) {
    const f = fixture();
    await f.reply(owner);
    await f.reply({error:'secret'}, 429, hint);
    assert.doesNotMatch(f.el('error').textContent, /secret/);
    assert.match(f.el('error').textContent, /wait/i);
    if (hint === '12') assert.match(f.el('error').textContent, /12/);
    assert.ok(f.el('retry').disabled);
    f.el('retry').onclick();
    f.advance(12);
    assert.equal(f.requests.length, 2);
    if (hint === '12') {
      assert.equal(f.el('retry').disabled, false);
      f.el('retry').onclick();
      f.latest(session);
    }
  }
});

test('cooldowns longer than the remaining review window require returning to the app', async () => {
  for (const [elapsed, wait] of [[0, 90000], [212, 90]]) {
    const f = fixture();
    await f.reply(owner);
    f.advance(elapsed, false);
    await f.reply({}, 429, String(wait));
    assert.ok(f.el('error').textContent.includes(String(wait)));
    assert.match(f.el('error').textContent, /return to the app/i);
    assert.ok(f.el('retry').hidden);
    f.advance(wait);
    f.el('retry').onclick();
    assert.equal(f.requests.length, 2);
  }
});

test('expired links, timer expiry and delayed browser timers cannot submit or display old data', async () => {
  for (const mode of ['expired', 'timer', 'delayed']) {
    const f = await open({...preview, expires_at: mode === 'expired' ? now : now + 10});
    if (mode !== 'expired') {
      assert.ok(f.el('expiry').textContent);
      f.advance(10, mode === 'timer');
    }
    if (mode !== 'delayed') assert.ok(f.el('review').hidden);
    f.el('approve').onclick();
    f.el('deny').onclick();
    assert.deepEqual(f.requests.map(r => r.url), [session,review]);
    assert.equal(f.el('targets').children.length, 0);
    assert.match(f.el('error').textContent, /expired/i);
  }
});

test('earlier owner-session expiry clears the review and blocks stale confirmation', async () => {
  const f = fixture();
  await f.reply({...owner,expires_at_unix:now + 1});
  await f.reply(preview);
  assert.equal(f.el('review').hidden, false);
  f.advance(1);
  assert.ok(f.el('review').hidden);
  f.el('approve').onclick();
  assert.equal(f.requests.length, 2);
});

test('same-document navigation cannot carry old consent to a changed fragment', async () => {
  const f = await open();
  f.events.hashchange?.();
  assert.ok(f.el('review').hidden);
  assert.deepEqual(f.history.at(1), [null, '', '/account/join']);
  f.el('approve').onclick();
  assert.equal(f.requests.length, 2);
});

test('leaving during any step aborts pending requests and ignores late results on back navigation', async () => {
  for (const step of ['session', 'preview', 'ready', 'deciding']) {
    const f = fixture();
    if (step !== 'session') await f.reply(owner);
    if (step === 'ready' || step === 'deciding') await f.reply(preview);
    if (step === 'deciding') f.el('approve').onclick();
    const pending = f.requests.at(-1), count = f.requests.length;
    f.events.pagehide();
    if (step !== 'ready') assert.ok(pending.options.signal.aborted);
    f.events.pageshow({persisted:true});
    await f.reply(step === 'session' ? owner : step === 'preview' ? preview : {redirect_uri:callback});
    f.el('retry').onclick();
    f.el('approve').onclick();
    assert.equal(f.requests.length, count);
    assert.ok(f.el('review').hidden && f.el('approve').disabled);
    assert.equal(f.el('targets').children.length, 0);
    assert.equal(f.el('app').textContent, '');
    assert.deepEqual(f.links, []);
  }
});

test('ambiguous submission, timeout, throttling and stale confirmations send the user to app status without resending', async () => {
  for (const status of [401, 403, 409, 429, 503, 504, 'timeout', 'lost']) {
    const f = await open();
    f.el('approve').onclick();
    if (status === 'timeout') {
      f.advance(36);
      assert.ok(f.requests.at(-1).options.signal.aborted);
      await f.reply({redirect_uri:callback});
    } else if (status === 'lost') {
      f.requests.at(-1).reject(new Error('secret'));
      await tick();
    } else {
      await f.reply({error:'secret'}, status, '60');
    }
    assert.match(f.el('error').textContent, /app/);
    assert.doesNotMatch(f.el('error').textContent, /secret/);
    if (status === 429) assert.match(f.el('error').textContent, /60/);
    assert.ok(f.el('retry').hidden);
    f.el('retry').onclick();
    f.el('approve').onclick();
    f.el('deny').onclick();
    assert.deepEqual(f.requests.map(r => r.url), [session, review, decision]);
    assert.deepEqual(f.links, []);
  }
});

test('decision redirects reject malformed URLs, credentials, fragments and missing or ambiguous callback fields', async () => {
  for (const redirect_uri of ['javascript:alert(1)', '//example.net', callback.replace('https:', 'http:'),
    callback.replace('example.org', 'user:pass@example.org'), callback + '#token', callback + '&state=other',
    'https://example.org/return', callback + '&code=other']) {
    const f = await open();
    f.el('approve').onclick();
    await f.reply({redirect_uri});
    assert.deepEqual(f.links, []);
    assert.match(f.el('error').textContent, /app/);
    assert.ok(f.el('retry').hidden);
  }
});
