const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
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
  contains(other) { return this === other || this.children.some(child => child.contains(other)); }
  focus() { if (this.document) this.document.activeElement = this; }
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
  const document = { getElementById: el, createElement() {
    const item = new Element();
    item.document = document;
    return item;
  }, addEventListener, hidden: false };
  for (const item of elements.values()) item.document = document;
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

async function boot(state = 'linked', extra = {}) {
  const f = fixture();
  await f.reply('/v1/session', owner);
  await f.reply('/v1/account', { state, generation: 'linked-account', ...extra });
  if (state === 'linked') f.el('settings-tab').onclick();
  return f;
}
function texts(node) {
  return [node.textContent, ...node.children.flatMap(texts)];
}

function press(container, name) {
  const find = item => item.textContent === name && item.onclick
    ? item : item.children.map(find).find(Boolean);
  const button = find(container);
  assert.ok(button, 'Missing button ' + name);
  assert.equal(button.disabled, false);
  button.onclick();
}

function choose(container, value, selected) {
  const row = container.children.find(row => row.children[0].value === value);
  const box = row.children[0];
  assert.equal(box.disabled, false);
  box.checked = selected;
  box.onchange();
}

module.exports = { boot, choose, event, fixture, owner, press, texts, tick };
