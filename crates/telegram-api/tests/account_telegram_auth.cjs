const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');

const root = path.join(__dirname, '../src/service/telegram_auth');
const login = '/v1/telegram/login';
const decision = '/v1/telegram/decision';
const retain = '/v1/telegram/retain';
const grant = '/v1/account/group-send-grants/example';
const groups = '/v1/account/groups';
const ready = { step: 'ready', csrf_token: 'attempt', app: 'Example', client_id: 'example', scope: 'identity' };
const verified = { ...ready, step: 'verified', csrf_token: 'owner', telegram_user_id: '101', retained: false };
const owner = { ...verified, app: undefined, client_id: undefined, scope: undefined, retained: true, generation: 'current' };
const writer = { ...verified, scope: 'identity telegram.group_send' };
const revision = { generation: 'current', revision: 3, group_refs: ['supergroup:11'] };
const first = {group_ref:'supergroup:11', name:'First'};
const second = {group_ref:'supergroup:22', name:'Second'};
const tick = () => new Promise(resolve => setImmediate(resolve));
const event = { preventDefault() {} };

function fixture(language = 'en') {
  const requests = [], links = [], timers = new Map(), events = {}, elements = new Map();
  let next = 0;
  class Element {
    constructor(tag = '') {
      this.children = [];
      this.value = this.textContent = '';
      this.checked = false;
      this.hidden = /\bhidden\b/.test(tag);
      this.disabled = /\bdisabled\b/.test(tag);
      this.cells = [];
    }
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children = children; }
    setAttribute() {}
    focus() {}
    getContext() { return { fillRect: (...cell) => this.cells.push(cell) }; }
    set width(n) { this.size = n; this.cells = []; }
    get width() { return this.size; }
  }
  const html = fs.readFileSync(path.join(root, 'account.html'), 'utf8');
  for (const [tag, id] of html.matchAll(/<[^>]*?\bid="([^"]+)"[^>]*>/g)) elements.set(id, new Element(tag));
  const el = id => elements.get(id);
  vm.runInNewContext(fs.readFileSync(path.join(root, 'account.js'), 'utf8'), {
    document: { getElementById: el, createElement: () => new Element() },
    window: { addEventListener(name, handler) { events[name] = handler; } },
    location: { assign(url) { links.push(url); } },
    setTimeout(fn, ms) { timers.set(++next, {fn, ms}); return next; },
    clearTimeout(id) { timers.delete(id); },
    AbortController, URL, navigator: {language},
    fetch(url, options) {
      return new Promise(resolve => requests.push({ url, options, respond(body, status = 200, wait) {
        resolve({ok: status < 400, status, headers: {get: key => key === 'Retry-After' ? wait : null}, json: async () => body});
      } }));
    },
  });
  function latest(url, method = 'GET', csrf) {
    const req = requests.at(-1);
    assert.equal(req.url, url);
    assert.equal(req.options.method, method);
    assert.equal(req.options.credentials, 'same-origin');
    assert.equal(req.options.redirect, 'error');
    assert.equal(req.options.cache, 'no-store');
    if (csrf) assert.equal(req.options.headers['X-CSRF-Token'], csrf);
    return req.options.body && JSON.parse(req.options.body);
  }
  async function reply(...args) { requests.at(-1).respond(...args); await tick(); }
  function runSoonest() {
    const [id, {fn}] = [...timers].sort((a,b) => a[1].ms-b[1].ms)[0];
    timers.delete(id);
    fn();
  }
  return { el, requests, links, events, latest, reply, runSoonest };
}

async function openPicker(language) {
  const f = fixture(language);
  await f.reply({...writer, retained:true, generation:'current'});
  f.latest(grant);
  await f.reply(revision);
  f.latest(groups);
  return f;
}

test('opening an app link only identifies the request, QR login is deliberate and stale scans are ignored', async () => {
  const f = fixture();
  f.latest(login);
  await f.reply(ready);
  assert.equal(f.requests.length, 1);
  assert.match(f.el('app').textContent, /Example/);
  f.el('start-qr').onclick();
  f.el('start-qr').onclick();
  assert.equal(f.requests.length, 2);
  assert.deepEqual(f.latest(login, 'POST', 'attempt'), {method:'qr'});
  const qr = Array(21).fill('1'.repeat(21));
  await f.reply({...ready,step:'qr',qr,expires_at:Math.floor(Date.now()/1000)+30});
  const canvas = f.el('qr');
  assert.ok(canvas.cells.length >= 441);
  const size = canvas.width/29;
  assert.deepEqual(canvas.cells.at(-1), [24*size,24*size,size,size]);
  f.runSoonest();
  f.latest(login);
  const poll = f.requests.at(-1);
  f.el('cancel').onclick();
  f.latest(login, 'DELETE', 'attempt');
  assert.equal(canvas.cells.length, 0);
  poll.respond(verified);
  await tick();
  assert.equal(f.el('identity').textContent, '');
  await f.reply(null, 204);
  assert.deepEqual(f.links, ['/account']);
});

test('phone, code and password stay on the connector, approval rotates CSRF and shares only identity', async () => {
  const f = fixture();
  await f.reply(ready);
  for (const [id, secret, url, body, next] of [
    ['phone', '+10000000000', login, {method:'phone',phone:'+10000000000'}, {...ready,step:'code'}],
    ['code', '01234', login+'/code', {code:'01234'}, {...ready,step:'password'}],
    ['password', 'test secret', login+'/password', {password:'test secret'}, verified],
  ]) {
    f.el(id).value = secret;
    f.el(id+'-form').onsubmit(event);
    assert.equal(f.el(id).value, '');
    assert.deepEqual(f.latest(url, 'POST', 'attempt'), body);
    await f.reply(next);
  }
  assert.match(f.el('identity').textContent, /101/);
  assert.equal(f.requests.length, 4);
  assert.equal(f.el('approve').disabled, false);
  f.el('approve').onclick();
  assert.deepEqual(f.latest(decision,'POST','owner'), {approve:true});
  const callback = 'https://example.org/return?state=fixture&code=one';
  await f.reply({redirect_uri:callback});
  assert.deepEqual(f.links,[callback]);
  assert.equal(f.el('identity').textContent,'');
});

test('persistent login requires retention and allows denial without granting messaging rights', async () => {
  const f = fixture('ru');
  const persistent = {...verified, persistent_session:true};
  await f.reply(persistent);
  assert.equal(f.el('retention').hidden, false);
  assert.match(f.el('rights').textContent, /без права отправ/);
  assert.match(f.el('rights').textContent, /список чатов.*архив/);
  assert.match(f.el('rights').textContent, /содержимое сообщений/i);
  assert.match(f.el('rights').textContent, /групп.*состоите/);
  assert.match(f.el('consent-note').textContent, /Настройки.*Устройства/);
  assert.equal(f.el('approve').disabled, true);
  f.el('retain').onclick();
  assert.deepEqual(f.latest(retain, 'POST', 'owner'), {replace:false});
  await f.reply({...persistent,retained:true,generation:'current'});
  assert.doesNotMatch(f.el('consent-note').textContent, /сохраните подключение/);
  assert.match(f.el('consent-note').textContent, /Настройки.*Устройства/);
  assert.equal(f.el('approve').disabled, false);
  assert.equal(f.el('picker').hidden, true);
  f.el('approve').onclick();
  assert.deepEqual(f.latest(decision,'POST','owner'), {approve:true});
  const denied = fixture();
  await denied.reply(persistent);
  assert.match(denied.el('rights').textContent, /supported groups you belong to/);
  assert.match(denied.el('rights').textContent, /chat list.*archive/);
  assert.match(denied.el('rights').textContent, /discards message content/);
  assert.match(denied.el('rights').textContent, /no permission to send/);
  denied.el('deny').onclick();
  assert.deepEqual(denied.latest(decision,'POST','owner'), {approve:false});
});

test('writer requires separate retention, explicit replacement and a fresh group selection', async () => {
  const f = fixture();
  await f.reply(writer);
  assert.equal(f.el('approve').disabled, true);
  f.el('retain').onclick();
  assert.deepEqual(f.latest(retain, 'POST', 'owner'), {replace:false});
  await f.reply({}, 409);
  assert.equal(f.el('replace').hidden, false);
  f.el('replace').onclick();
  assert.deepEqual(f.latest(retain, 'POST', 'owner'), {replace:true});
  await f.reply({...writer,retained:true,generation:'current'});
  f.latest(grant);
  await f.reply(revision);
  f.latest('/v1/account/groups');
  await f.reply({groups: [{group_ref:'supergroup:11',name:'First'}, {group_ref:'supergroup:22',name:'Second'}]});
  const choices = f.el('groups').children.map(row => row.children[0]);
  assert.equal(choices[0].checked, false);
  assert.equal(f.el('approve').disabled, true);
  choices[1].checked = true;
  choices[1].onchange();
  assert.equal(f.el('approve').disabled, false);
  f.el('approve').onclick();
  assert.deepEqual(f.latest(decision,'POST','owner'), {
    approve:true, grant:{generation:'current',expected_revision:3,group_refs:['supergroup:22']},
  });
});

test('a changed generation blocks new grants but still permits denial', async () => {
  const f = fixture();
  await f.reply({...writer, retained:true, generation:'current'});
  f.latest(grant);
  await f.reply({...revision,generation:'other'});
  assert.equal(f.el('approve').disabled, true);
  f.el('deny').onclick();
  assert.deepEqual(f.latest(decision,'POST','owner'), {approve:false});
  await f.reply({redirect_uri:'javascript:alert(1)'});
  assert.deepEqual(f.links,[]);
});

test('confirmed empty membership explains how to retry or cancel through the app callback', async () => {
  for (const [language, guidance, cancel] of [
    ['en', /join.*Telegram.*again/i, /cancel.*return/i],
    ['ru-RU', /вступ.*Telegram.*снова/i, /отмен.*вернут/i],
  ]) {
    const f = await openPicker(language);
    await f.reply({groups:[]});
    assert.match(f.el('selection').textContent, guidance);
    assert.equal(f.el('picker').hidden, false);
    assert.equal(f.el('check-groups').disabled, false);
    assert.equal(f.el('approve').disabled, true);
    f.el('approve').onclick();
    assert.equal(f.requests.length, 3);
    assert.match(f.el('deny').textContent, cancel);
    f.el('deny').onclick();
    assert.deepEqual(f.latest(decision, 'POST', 'owner'), {approve:false});
    const callback = 'https://example.org/return?error=access_denied&state=fixture';
    await f.reply({redirect_uri:callback});
    assert.deepEqual(f.links, [callback]);
  }
});

test('rechecking replaces choices and revision, requires fresh selection and coalesces clicks', async () => {
  const f = await openPicker();
  await f.reply({groups:[]});
  for (const [number, rows] of [[4, [first, second]], [5, [{...second, name:''}]]]) {
    const count = f.requests.length;
    f.el('check-groups').onclick();
    f.el('check-groups').onclick();
    f.el('approve').onclick();
    assert.equal(f.requests.length, count + 1);
    f.latest(grant, 'GET', 'owner');
    assert.equal(f.el('check-groups').disabled, true);
    assert.equal(f.el('approve').disabled, true);
    assert.deepEqual(f.el('groups').children, []);
    await f.reply({...revision, revision:number});
    f.latest(groups, 'GET', 'owner');
    await f.reply({groups:rows});
    assert.equal(f.requests.length, count + 2);
    assert.equal(f.el('approve').disabled, true);
    const labels = f.el('groups').children;
    assert.equal(labels.length, rows.length);
    assert.ok(labels.at(-1).children.some(item => item.textContent === second.group_ref));
    const box = labels[0].children[0];
    assert.equal(box.checked, false);
    box.checked = true;
    box.onchange();
    assert.equal(f.el('approve').disabled, false);
  }
  f.el('approve').onclick();
  assert.deepEqual(f.latest(decision, 'POST', 'owner'), {
    approve:true, grant:{generation:'current', expected_revision:5, group_refs:['supergroup:22']},
  });
});

test('inconclusive membership never looks empty and allows retry and cancellation', async () => {
  for (const [status, language, unavailable] of [
    [503, 'en', /couldn.t check/i], [504, 'ru', /не удалось проверить/i], [429, 'en', /wait 12 seconds/i],
  ]) {
    const f = await openPicker(language);
    await f.reply({error:{message:'do not display'}}, status, '12');
    assert.match(f.el('selection').textContent, unavailable);
    assert.doesNotMatch(f.el('selection').textContent, /do not display/);
    assert.equal(f.el('picker').hidden, false);
    assert.equal(f.el('approve').disabled, true);
    assert.equal(f.requests.length, 3);
    f.el('check-groups').onclick();
    f.latest(grant);
    await f.reply(revision);
    f.latest(groups);
    await f.reply({}, 503);
    f.el('deny').onclick();
    assert.deepEqual(f.latest(decision, 'POST', 'owner'), {approve:false});
  }
});

test('invalid directories never expose partial, duplicate or out-of-scope options', async () => {
  for (const body of [
    null, {}, {groups:null}, {groups:[], partial:true}, {groups:[first, null]},
    {groups:[first, first]}, {groups:[{name:'Missing ref'}]}, {groups:[{group_ref:'supergroup:5'}]},
    {groups:[{...second, group_ref:'chat:1'}]}, {groups:[{...first, group_ref:'supergroup:0'}]},
    {groups:[{...first, group_ref:'supergroup:999999999999'}]},
    {groups:[{...first, eligible:false}], generation:'current', total:1},
    {groups:Array.from({length:21}, (_,i) => ({name:'Group', group_ref:'supergroup:' + (i+1)}))},
  ]) {
    const f = await openPicker();
    await f.reply(body);
    assert.match(f.el('selection').textContent, /couldn.t check/i);
    assert.deepEqual(f.el('groups').children, []);
    assert.equal(f.el('approve').disabled, true);
    assert.equal(f.el('check-groups').disabled, false);
  }
});

test('partial HTTP responses cannot establish membership or an empty result', async () => {
  for (const rows of [[], [first]]) {
    const f = await openPicker();
    await f.reply({groups:rows}, 206);
    assert.match(f.el('selection').textContent, /couldn.t check/i);
    assert.deepEqual(f.el('groups').children, []);
    assert.equal(f.el('approve').disabled, true);
  }
});

test('malformed grants block discovery until a fresh valid grant is loaded', async () => {
  const f = fixture();
  await f.reply({...writer, retained:true, generation:'current'});
  for (const invalid of [
    {generation:'current', revision:3}, {...revision, group_refs:['chat:1']},
    {...revision, revision:-1}, {...revision, generation:''},
  ]) {
    f.latest(grant);
    const count = f.requests.length;
    await f.reply(invalid);
    assert.equal(f.requests.length, count);
    assert.match(f.el('selection').textContent, /couldn.t check/i);
    assert.equal(f.el('approve').disabled, true);
    f.el('check-groups').onclick();
  }
  await f.reply({...revision, group_refs:[]});
  f.latest(groups);
  await f.reply({groups:[first]});
  assert.equal(f.el('groups').children.length, 1);
  assert.equal(f.el('approve').disabled, true);
});

test('generation change during a retry clears the previous choice before any further lookup', async () => {
  const f = await openPicker();
  await f.reply({groups:[first]});
  const box = f.el('groups').children[0].children[0];
  box.checked = true;
  box.onchange();
  f.el('check-groups').onclick();
  await f.reply({...revision, generation:'changed'});
  assert.equal(f.requests.length, 4);
  assert.deepEqual(f.el('groups').children, []);
  assert.equal(f.el('approve').disabled, true);
  assert.match(f.el('error').textContent, /connection changed/i);
  f.el('deny').onclick();
  assert.deepEqual(f.latest(decision, 'POST', 'owner'), {approve:false});
});

test('switching accounts supersedes recheck without displaying a late group result', async () => {
  const f = await openPicker();
  await f.reply({groups:[]});
  f.el('check-groups').onclick();
  await f.reply(revision);
  f.latest(groups);
  const pending = f.requests.at(-1);
  f.el('cancel').onclick();
  f.latest(login, 'DELETE', 'owner');
  pending.respond({groups:[first]});
  await tick();
  assert.deepEqual(f.el('groups').children, []);
  assert.equal(f.el('approve').disabled, true);
  await f.reply(null, 204);
  assert.deepEqual(f.links, ['/account']);
});

test('revoking sending names the affected right and does not unlink or log out', async () => {
  const f = fixture();
  await f.reply(owner);
  f.latest('/v1/account');
  await f.reply({generation:'current',group_send_clients:[{id:'example',name:'Example'}]});
  const revoke = f.el('clients').children[0];
  assert.match(revoke.textContent, /Revoke sending.*Example/);
  revoke.onclick();
  f.latest(grant);
  await f.reply(revision);
  assert.deepEqual(f.latest(grant,'PUT','owner'),{generation:'current',expected_revision:3,group_refs:[]});
  await f.reply({...revision,group_refs:[],revision:4});
  assert.match(revoke.textContent, /Sending revoked.*Example/);
  assert.equal(f.requests.length,4);
  assert.deepEqual(f.links,[]);
});

test('browser logout and confirmed unlink are distinct actions', async () => {
  for (const [id,path] of [['logout','/v1/session'],['unlink','/v1/account/link']]) {
    const f = fixture();
    await f.reply(owner);
    await f.reply({generation:'current',group_send_clients:[]});
    f.el(id).onclick();
    f.latest(path,'DELETE','owner');
    await f.reply(null,204);
    assert.deepEqual(f.links,['/account']);
  }
});

test('errors and pagehide clear secrets and ignore late replies', async () => {
  const f = fixture();
  await f.reply({...ready,step:'password'});
  f.el('password').value = 'test secret';
  f.el('password-form').onsubmit(event);
  await f.reply({error:{message:'never echoed'}},403);
  assert.doesNotMatch(f.el('error').textContent,/never echoed/);
  assert.equal(f.el('password').value,'');
  const next = fixture();
  next.events.pagehide();
  await next.reply(verified);
  assert.equal(next.el('identity').textContent,'');
  assert.equal(next.el('approve').disabled,true);
});

test('preserve the mutation Origin under no-referrer and show a safe fallback for unsupported phone delivery', async () => {
  const f = fixture();
  await f.reply(ready);
  f.el('phone').value = '+10000000000';
  f.el('phone-form').onsubmit(event);
  const {options} = f.requests.at(-1);
  // Fetch §3.2 serializes Origin as null in same-origin mode under no-referrer.
  assert.equal(options.referrerPolicy, 'no-referrer');
  assert.equal(options.mode, 'cors');
  await f.reply({},403);
  assert.match(f.el('error').textContent, /QR/);
  assert.equal(f.el('status').textContent,'');
});

test('a timed-out first status request offers recovery and an expired attempt opens a clean page', async () => {
  const f = fixture();
  f.runSoonest();
  // Simulate the response arriving as the request times out.
  await f.reply(ready);
  assert.equal(f.el('retry').hidden, false);
  assert.equal(f.el('ready').hidden, true);
  f.el('retry').onclick();
  await f.reply({}, 401);
  f.el('retry').onclick();
  assert.deepEqual(f.links, ['/account']);
});

test('app names are paired with registered IDs even when two clients share a display name', async () => {
  const f = fixture();
  await f.reply(ready);
  assert.match(f.el('app').textContent, /Example.*example/);
  const o = fixture();
  await o.reply(owner);
  await o.reply({generation:'current',group_send_clients:[
    {id:'first',name:'Example'}, {id:'second',name:'Example'}
  ]});
  assert.match(o.el('clients').children[0].textContent, /Example.*first/);
  assert.match(o.el('clients').children[1].textContent, /Example.*second/);
});

test('both joined groups require independent selection before consent replaces the prior grant', async () => {
  const f = fixture();
  await f.reply({...writer, retained:true, generation:'current'});
  f.latest(grant);
  await f.reply(revision);
  f.latest('/v1/account/groups');
  await f.reply({groups: [{group_ref:'supergroup:11',name:'First'}, {group_ref:'supergroup:22',name:'Second'}]});
  const choices = f.el('groups').children.map(row => row.children[0]);
  assert.equal(choices.length, 2);
  for (const box of choices) {
    assert.equal(box.checked, false);
    box.checked = true;
    box.onchange();
  }
  f.el('approve').onclick();
  assert.deepEqual(f.latest(decision, 'POST', 'owner'), {
    approve:true, grant:{generation:'current',expected_revision:3,group_refs:['supergroup:11','supergroup:22']},
  });
});

test('Russian guidance distinguishes retention, replacement and revocation', async () => {
  const f = fixture('ru-RU');
  await f.reply(writer);
  assert.match(f.el('retain-note').textContent, /доступ к чатам/);
  f.el('retain').onclick();
  await f.reply({}, 409);
  assert.match(f.el('replacement').textContent, /все разрешения/);
  f.el('replace').onclick();
  await f.reply({...writer, retained:true, generation:'current'});
  await f.reply(revision);
  await f.reply({groups:[{group_ref:'supergroup:11',name:'Учебная'}]});
  assert.match(f.el('group-note').textContent, /заменит прежний/);
  assert.equal(f.el('approve').disabled, true);
  const link = fixture('ru');
  await link.reply(owner);
  await link.reply({generation:'current', group_send_clients:[{id:'example',name:'Example'}]});
  assert.match(link.el('disconnect-note').textContent, /проверять.*сеанс/);
  assert.match(link.el('disconnect-note').textContent, /Настройки.*Устройства/);
  const revoke = link.el('clients').children[0];
  assert.match(revoke.textContent, /Отозвать право на отправку.*Example/);
  revoke.onclick();
  await link.reply(revision);
  assert.deepEqual(link.latest(grant,'PUT','owner').group_refs,[]);
  await link.reply({...revision,group_refs:[],revision:4});
  assert.match(revoke.textContent, /Право на отправку отозвано.*Example/);
});
