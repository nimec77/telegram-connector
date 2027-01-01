(() => {
  'use strict';
  let intent = location.search ? '' : location.hash.slice(1);
  const latestReview = Date.now() + 300000;
  history.replaceState(null, '', '/account/join');

  const el = id => document.getElementById(id);
  const write = (id, text) => { el(id).textContent = text; };
  const show = (id, on) => { el(id).hidden = !on; };
  const russian = /^ru(?:-|$)/i.test(navigator.language);
  const text = (en, ru) => russian ? ru : en;
  const invalid = text('Could not verify this request. Return to the app.',
    'Не удалось проверить запрос. Вернитесь в приложение.');
  if (russian) {
    document.documentElement.lang = 'ru';
    document.title = 'Вступление в группы Telegram · Telegram MCP Connector';
    const labels = {
      title: 'Вступление в группы Telegram', status: 'Проверяем запрос…',
      from: 'Запрос от приложения', 'client-label': 'ID приложения',
      owner: 'Ваш Telegram ID', selection: 'Выбранные группы',
      notice: 'Другие люди могут увидеть вашу заявку или участие в группе. Вступление не даёт приложению права отправлять сообщения.',
      deny: 'Отменить и вернуться в приложение', retry: 'Проверить снова',
      account: 'Открыть аккаунт в новой вкладке',
    };
    for (const [id, label] of Object.entries(labels)) write(id, label);
  }
  const actions = {
    join: text('Join', 'Вступить'),
    request_approval: text('Request to join (admin approval required)', 'Подать заявку на вступление (решает администратор)'),
    already_member: text('Already a member · no action', 'Вы уже в группе · без изменений'),
    unavailable: text('Unavailable · no action', 'Недоступно · без изменений'),
  };
  let consent, timer, pending, closed = false;

  const opaque = value => typeof value === 'string' && /^[a-zA-Z0-9_-]{43}$/.test(value);

  function valid(view) {
    if (!opaque(view?.confirmation) || !Number.isSafeInteger(view.expires_at) ||
        typeof view.app !== 'string' || !view.app.trim() ||
        typeof view.client_id !== 'string' || !/^[a-zA-Z0-9._-]+$/.test(view.client_id) ||
        typeof view.telegram_user_id !== 'string' || !/^[1-9][0-9]{0,18}$/.test(view.telegram_user_id) ||
        !Array.isArray(view.groups) || !view.groups.length || view.groups.length > 20) return false;
    const refs = new Set(), names = new Set();
    for (const group of view.groups) {
      const ref = typeof group?.group_ref === 'string' && /^supergroup:([1-9][0-9]{0,11})$/.exec(group.group_ref);
      if (!ref || Number(ref[1]) > 997_852_516_352 || typeof group.title !== 'string' ||
          typeof group.username !== 'string' || !/^[a-zA-Z_][a-zA-Z0-9_]{0,31}$/.test(group.username) ||
          typeof group.action !== 'string' || !Object.hasOwn(actions, group.action)) return false;
      refs.add(group.group_ref);
      names.add(group.username.toLowerCase());
    }
    return refs.size === view.groups.length && names.size === refs.size;
  }

  async function api(path, csrf, body) {
    // As on /account, keep Origin for CSRF checks with no-referrer POSTs.
    // Only literal same-origin paths are used. Redirects are forbidden.
    const request = pending = new AbortController();
    const timeout = setTimeout(() => request.abort(), 35000);
    try {
      const response = await fetch(path, {
        method: body ? 'POST' : 'GET', mode: 'cors', credentials: 'same-origin',
        cache: 'no-store', redirect: 'error', referrerPolicy: 'no-referrer', signal: request.signal,
        headers: body ? {'X-CSRF-Token': csrf, 'Content-Type': 'application/json'} : {},
        body: body ? JSON.stringify(body) : undefined,
      });
      if (response.status !== 200) {
        const hint = Number(response.headers.get('Retry-After'));
        const wait = Number.isSafeInteger(hint) && hint > 0 ? hint : 60;
        throw {status:response.status, wait};
      }
      const data = await response.json();
      if (request.signal.aborted) throw {status:504};
      return data;
    } finally {
      pending = undefined;
      clearTimeout(timeout);
    }
  }

  function limited(wait) {
    return text('Too many attempts. Please wait ' + wait + ' seconds.',
      'Слишком много попыток. Подождите ' + wait + ' с.');
  }

  function row(group) {
    const item = document.createElement('li');
    const name = document.createElement('bdi');
    name.textContent = group.title;
    const handle = document.createElement('bdi');
    handle.textContent = '@' + group.username;
    const ref = document.createElement('code');
    ref.textContent = group.group_ref;
    const action = document.createElement('strong');
    action.textContent = actions[group.action];
    if (group.title) item.append(name, ' ');
    item.append(handle, document.createElement('br'), ref, ' · ', action);
    return item;
  }

  function clear() {
    clearTimeout(timer);
    consent = undefined;
    el('approve').disabled = el('deny').disabled = el('retry').disabled = true;
    for (const id of ['request', 'review', 'signin', 'retry']) show(id, false);
    el('targets').replaceChildren();
    for (const id of ['app', 'client', 'identity', 'status', 'error', 'expiry']) write(id, '');
  }

  function closePage() {
    closed = true;
    pending?.abort();
    intent = '';
    clear();
  }

  function expire() {
    closePage();
    write('error', text('This request expired. Return to the app.',
      'Срок действия запроса истёк. Вернитесь в приложение.'));
  }

  function abandon() {
    closePage();
    write('error', text('Return to the app to check this request.', 'Проверьте запрос в приложении.'));
  }

  function reviewError(error) {
    clear();
    const signIn = error?.status === 401 || error?.status === 403;
    if (signIn) {
      write('error', text(
        'Open your account and sign in with the same Telegram account. Check your saved connection, then return here and review again.',
        'Войдите в тот же аккаунт Telegram и проверьте сохранённое подключение. Затем вернитесь сюда и проверьте запрос снова.'));
      show('signin', true);
    } else if (error?.status === 429) {
      if (error.wait >= (latestReview - Date.now()) / 1000) {
        intent = '';
        write('error', limited(error.wait) + ' ' + text(
          'This request will expire before then. Return to the app.',
          'К этому времени запрос истечёт. Вернитесь в приложение.'));
        return;
      }
      write('error', limited(error.wait));
      timer = setTimeout(() => { el('retry').disabled = false; }, error.wait * 1000);
    } else {
      write('error', invalid);
      intent = '';
      return;
    }
    show('retry', true);
    el('retry').disabled = !signIn;
  }

  async function review() {
    clear();
    write('status', text('Checking your request…', 'Проверяем запрос…'));
    try {
      const session = await api('/v1/session');
      if (closed) return;
      const csrf = session?.csrf_token;
      if (!opaque(csrf) || session.kind !== 'browser_owner' || session.client_id !== 'telegram-owner' ||
          !Number.isSafeInteger(session.expires_at_unix) || session.expires_at_unix * 1000 <= Date.now()) {
        throw {status:401};
      }
      const view = await api('/v1/telegram/group-join-review', csrf, {intent});
      intent = '';
      if (closed) return;
      if (!valid(view)) throw {status:400};
      const expires = Math.min(view.expires_at * 1000, session.expires_at_unix * 1000, Date.now() + 300000);
      if (expires <= Date.now()) return expire();
      timer = setTimeout(expire, expires - Date.now());
      consent = {csrf, confirmation:view.confirmation, expires};
      const time = new Date(expires).toLocaleTimeString(russian ? 'ru' : 'en');
      write('expiry', text('Review by ', 'Подтвердите до ') + time);
      write('app', view.app);
      write('client', view.client_id);
      write('identity', view.telegram_user_id);
      el('targets').replaceChildren(...view.groups.map(row));
      write('status', '');
      const join = view.groups.some(group => group.action === 'join');
      const request = view.groups.some(group => group.action === 'request_approval');
      write('approve', join && request ? text('Join and request approval as shown', 'Вступить и подать заявки по списку')
        : join ? text('Join selected groups', 'Вступить в выбранные группы')
        : request ? text('Request to join', 'Подать заявки на вступление')
        : text('No groups to join', 'Нет групп для вступления'));
      el('approve').disabled = !join && !request;
      el('deny').disabled = false;
      show('request', true);
      show('review', true);
      el('title').focus();
    } catch (error) {
      if (!closed) reviewError(error);
    }
  }

  function callback(uri, approve) {
    const target = new URL(uri);
    const query = target.searchParams;
    if (target.protocol !== 'https:' || target.username || target.password || target.hash ||
        !opaque(query.get('state')) || !/^[1-9][0-9]{0,18}-[0-9a-f]{32}$/.test(query.get('operation_id')) ||
        [...query].length !== (approve ? 2 : 3) || (!approve && query.get('error') !== 'access_denied')) {
      throw {status:400};
    }
    return target.href;
  }

  async function decide(approve) {
    if (!consent || (approve && el('approve').disabled)) return;
    if (consent.expires <= Date.now()) return expire();
    // Consume locally before the first await. A missing reply can still mean a submitted decision.
    const {csrf, confirmation} = consent;
    clear();
    write('status', text('Submitting your decision…', 'Передаём ваше решение…'));
    try {
      const answer = await api('/v1/telegram/group-join-decision', csrf, {confirmation, approve});
      if (!closed) location.replace(callback(answer.redirect_uri, approve));
    } catch (error) {
      if (closed) return;
      write('status', '');
      const prefix = error?.status === 429 ? limited(error.wait) + ' ' : '';
      write('error', prefix + text('Check the result in the app. Do not submit this request again.',
        'Проверьте результат в приложении. Не отправляйте запрос повторно.'));
    }
  }

  el('retry').onclick = () => { if (intent && !el('retry').disabled) review(); };
  el('approve').onclick = () => decide(true);
  el('deny').onclick = () => decide(false);
  window.addEventListener('pagehide', closePage);
  window.addEventListener('pageshow', event => { if (event.persisted) abandon(); });
  window.addEventListener('hashchange', () => {
    abandon();
    history.replaceState(null, '', '/account/join');
  });
  if (opaque(intent)) review();
  else {
    clear();
    write('error', invalid);
  }
})();
