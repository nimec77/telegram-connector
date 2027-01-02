(() => {
  'use strict';
  const el = id => document.getElementById(id);
  const write = (id, text) => { el(id).textContent = text; };
  const show = (id, on) => { el(id).hidden = !on; };
  const russian = /^ru(?:-|$)/i.test(globalThis.navigator?.language || '');
  if (russian) {
    const guidance = {
      'retain-title': 'Сохранить подключение?',
      'retain-note': 'Сохранённый сеанс даёт коннектору доступ к чатам и отправке сообщений. Выход из браузера не завершает сеанс Telegram.',
      retain: 'Сохранить подключение',
      replacement: 'Замена завершит старый сеанс и удалит все разрешения приложений. Их придётся выдать заново.',
      replace: 'Заменить сеанс и удалить разрешения',
      'group-title': 'Группы для отправки',
      'group-note': 'Приложение сможет отправлять текст от вашего имени. Новый выбор заменит прежний список. Для неотмеченных групп доступ будет отозван.',
      'check-groups': 'Проверить группы снова',
      deny: 'Отказать',
      'disconnect-title': 'Право на отправку сообщений',
      'disconnect-note': 'Отзыв права на отправку сохраняет вход на сайты. Приложения по-прежнему смогут проверять сеанс и участие в доступных им группах. Чтобы выйти, отключите Telegram ниже или завершите сеанс в Telegram в разделе «Настройки → Устройства».',
      'unlink-title': 'Отключить Telegram',
      'unlink-note': 'Все приложения потеряют доступ. Проверьте в Telegram раздел «Настройки → Устройства» и завершите сеанс, если он остался активным.',
      unlink: 'Удалить все разрешения и отключить Telegram',
      logout: 'Выйти из браузера',
    };
    for (const [id, label] of Object.entries(guidance)) {
      write(id, label);
      el(id).setAttribute('lang', 'ru');
    }
    el('groups').setAttribute('aria-label', 'Доступные группы');
    el('picker').setAttribute('lang', 'ru');
  }
  const login = '/v1/telegram/login';
  const grantPath = id => '/v1/account/group-send-grants/' + encodeURIComponent(id);
  const titles = {
    ready: 'Sign in to Telegram', qr: 'Scan with Telegram', code: 'Enter your code',
    password: 'Two-step verification', verified: 'Review your account',
  };
  let session, grant, poll, expiry, busy = false, choices = [];
  let controller = new AbortController();

  function clearQr() {
    clearTimeout(poll);
    clearTimeout(expiry);
    el('qr').width = el('qr').height = 0;
    show('scan', false);
  }

  function clearPicker() {
    grant = undefined;
    choices = [];
    el('groups').replaceChildren();
    write('selection', '');
    show('picker', false);
    show('approve', true);
    el('approve').disabled = true;
  }

  function clearView() {
    clearQr();
    clearPicker();
    session = undefined;
    for (const id of ['phone', 'code', 'password']) el(id).value = '';
    for (const id of ['app', 'identity', 'error', 'status']) write(id, '');
    el('clients').replaceChildren();
    for (const id of ['ready', 'code-form', 'password-form', 'safety', 'verified', 'consent',
      'request', 'replace', 'replacement', 'retry', 'logout', 'cancel', 'manage']) show(id, false);
  }

  function leave(url) {
    controller?.abort();
    controller = null;
    clearView();
    if (url) location.assign(url);
  }

  async function api(path, method = 'GET', body) {
    const request = controller;
    const headers = {};
    if (method !== 'GET' || path === '/v1/account/groups' || path.startsWith('/v1/account/group-send-grants/')) {
      if (!session?.csrf_token) throw {status:401};
      headers['X-CSRF-Token'] = session.csrf_token;
    }
    if (method !== 'GET') headers['Content-Type'] = 'application/json';
    const timeout = setTimeout(() => request.abort(), 35000);
    try {
      // Fetch §3.2 would send Origin: null for a no-referrer POST in same-origin mode.
      // Paths are local, redirects are disabled and CSP restricts connections to self.
      const response = await fetch(path, {
        method, headers, signal: request.signal, credentials: 'same-origin', mode: 'cors',
        cache: 'no-store', redirect: 'error', referrerPolicy: 'no-referrer',
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      if (!response.ok) throw {status:response.status, wait:Number(response.headers.get('Retry-After'))};
      if (method === 'GET' && response.status !== 200) throw {status:503};
      const data = response.status === 204 ? null : await response.json();
      if (request.signal.aborted) throw {status:504};
      return data;
    } finally {
      clearTimeout(timeout);
    }
  }

  // Mutations are single-flight. Cancellation can supersede a pending QR status read.
  async function run(action, writing = false) {
    if (busy || !controller) return;
    controller.abort();
    const request = controller = new AbortController();
    busy = writing;
    el('content').inert = busy;
    write('error', '');
    show('retry', false);
    try {
      await action();
    } catch (error) {
      if (controller !== request) return;
      if (error?.status === 401) clearView();
      write('status', '');
      clearQr();
      clearPicker();
      const wait = Number.isSafeInteger(error?.wait) && error.wait > 0 ? error.wait + ' seconds' : 'a moment';
      write('error', ({
        400:'Check your input and try again.',
        401:'Your sign-in expired. Reopen the connector to start again.',
        403:session?.step === 'ready'
          ? 'Sign-in is unavailable. If phone delivery is unsupported, try a QR code.'
          : 'This request could not be approved. Check your account and start again.',
        409:'Your connection changed. Check the current account before continuing.',
        429:'Too many attempts. Please wait ' + wait + '.',
      })[error?.status] || 'Could not complete this request. Check your sign-in before trying again.');
      const ended = error?.status === 401;
      write('retry', ended ? 'Reopen connector' : 'Check sign-in again');
      el('retry').onclick = () => ended ? leave('/account') : refresh();
      show('retry', true);
    } finally {
      if (controller === request) {
        busy = false;
        el('content').inert = false;
      }
    }
  }

  function draw(rows, expires) {
    const ms = expires * 1000 - Date.now();
    if (!Array.isArray(rows) || rows.length < 21 || rows.length > 177 ||
        !rows.every(row => row.length === rows.length && /^[01]+$/.test(row)) ||
        !Number.isFinite(ms) || ms <= 0) throw {status:409};
    const canvas = el('qr');
    const scale = 8;
    canvas.width = canvas.height = (rows.length + 8) * scale;
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#fff';
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.fillStyle = '#000';
    rows.forEach((row, y) => {
      for (let x = 0; x < row.length; x++) {
        if (row[x] === '1') ctx.fillRect((x+4)*scale, (y+4)*scale, scale, scale);
      }
    });
    show('scan', true);
    expiry = setTimeout(() => {
      canvas.width = canvas.height = 0;
      show('scan', false);
      write('status', 'Refreshing QR code…');
    }, ms);
    poll = setTimeout(refresh, Math.max(600, Math.min(ms, 2000)));
  }

  function validGroupRefs(refs) {
    if (!Array.isArray(refs) || refs.length > 20 || new Set(refs).size !== refs.length) return false;
    return refs.every(ref => {
      const match = typeof ref === 'string' && /^supergroup:([1-9][0-9]{0,11})$/.exec(ref);
      return match && Number(match[1]) <= 997_852_516_352;
    });
  }

  async function currentGrant(id) {
    const current = await api(grantPath(id));
    if (typeof current?.generation !== 'string' || !current.generation.trim() ||
        !Number.isSafeInteger(current.revision) || current.revision < 0 ||
        !validGroupRefs(current.group_refs)) throw {status:503};
    if (current.generation !== session.generation) throw {status:409};
    return {generation:current.generation, expected_revision:current.revision};
  }

  function selected() {
    return choices.filter(box => box.checked).map(box => box.value);
  }

  function updateSelection() {
    if (!grant) return;
    const count = selected().length;
    el('approve').disabled = !count || count > 20;
    write('selection', russian ? 'Выбрано групп — ' + count + ' из ' + choices.length + '. Максимум 20.'
      : count + ' selected. Choose up to 20 groups.');
  }

  // Accept only the direct consent response, never the broader owner directory.
  function validGroups(data) {
    return Array.isArray(data?.groups) && Object.keys(data).length === 1 && data.groups.length <= 20 &&
      data.groups.every(group => typeof group?.name === 'string' && Object.keys(group).length === 2) &&
      validGroupRefs(data.groups.map(group => group.group_ref));
  }

  function addGroup(group) {
    const label = document.createElement('label');
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.value = group.group_ref;
    box.checked = false;
    box.onchange = updateSelection;
    label.append(box);
    if (group.name.trim()) {
      const name = document.createElement('span');
      name.dir = 'auto';
      name.textContent = group.name;
      label.append(name);
    }
    const ref = document.createElement('code');
    ref.textContent = group.group_ref;
    label.append(ref);
    el('groups').append(label);
    choices.push(box);
  }

  async function pickGroups() {
    const request = controller;
    clearPicker();
    show('picker', true);
    show('group-note', false);
    show('approve', false);
    el('check-groups').disabled = true;
    write('selection', russian ? 'Проверяем группы в Telegram…' : 'Checking your Telegram groups…');
    try {
      const current = await currentGrant(session.client_id);
      if (request !== controller) return;
      const data = await api('/v1/account/groups');
      if (request !== controller) return;
      if (data?.generation && data.generation !== current.generation) throw {status:409};
      if (!validGroups(data)) throw {status:503};
      if (!data.groups.length) {
        write('selection', russian
          ? 'Для этого аккаунта не найдено подходящих групп. Если вступите в такую группу в Telegram, проверьте список снова.'
          : 'No matching groups were found for this account. If you join a supported group in Telegram, check again here.');
        return;
      }
      data.groups.forEach(addGroup);
      grant = current;
      updateSelection();
      show('group-note', true);
      show('approve', true);
    } catch (error) {
      if (request !== controller) return;
      if ([401, 403, 409].includes(error?.status)) throw error;
      const wait = Number.isSafeInteger(error?.wait) && error.wait > 0 ? error.wait : 0;
      write('selection', russian
        ? 'Не удалось проверить группы в Telegram. ' + (wait ? 'Повторите через ' + wait + ' с.' : 'Попробуйте позже.')
        : 'We couldn’t check your Telegram groups. ' + (wait ? 'Please wait ' + wait + ' seconds.' : 'Try again in a moment.'));
    } finally {
      if (request === controller) el('check-groups').disabled = false;
    }
  }

  async function manageApps() {
    show('manage', true);
    const account = await api('/v1/account');
    if (account.generation !== session.generation) throw {status:409};
    for (const client of account.group_send_clients || []) {
      const button = document.createElement('button');
      const name = client.name ? client.name + ' (' + client.id + ')' : client.id;
      button.textContent = (russian ? 'Отозвать право на отправку · ' : 'Revoke sending for ') + name;
      button.onclick = () => run(async () => {
        const current = await currentGrant(client.id);
        await api(grantPath(client.id), 'PUT', {...current,group_refs:[]});
        button.textContent = (russian ? 'Право на отправку отозвано · ' : 'Sending revoked for ') + name;
        button.disabled = true;
      }, true);
      el('clients').append(button);
    }
    if (!account.group_send_clients?.length) write('clients', 'No registered apps.');
  }

  async function render(view) {
    const previous = session?.step;
    clearView();
    if (!view?.csrf_token || !Object.hasOwn(titles, view.step)) throw {status:401};
    const {qr, ...rest} = view;
    session = rest;
    const verified = view.step === 'verified';
    const writer = view.scope === 'identity telegram.group_send';
    const persistent = view.scope === 'identity' && view.persistent_session === true;
    const app = Boolean(view.app && view.client_id);
    write('title', titles[view.step]);
    if (previous && previous !== view.step) el('title').focus();
    show('request', app);
    if (app) {
      write('app', view.app + ' (' + view.client_id + ')');
      write('rights', writer ? 'Requests your Telegram ID and permission to send text to selected groups.'
        : 'Requests your Telegram ID only. This gives no messaging permission.');
    }
    if (russian && app && writer) {
      write('rights', 'Приложение запрашивает ваш Telegram ID и право отправлять текст в выбранные группы.');
    }
    if (app && persistent) {
      write('rights', russian
        ? 'Приложение получит ваш Telegram ID и сможет проверять, активен ли сеанс. Если для приложения включена отправка, оно также сможет узнать, в каких из поддерживаемых групп вы состоите. Для проверки коннектор может запросить список чатов, включая архив. Он отбрасывает содержимое сообщений и не передаёт приложению список чатов. Вход выполняется без права отправлять сообщения.'
        : 'The app will receive your Telegram ID and can check whether this session is active. If sending is enabled for the app, it can also check which supported groups you belong to. Connector may check your chat list, including archived chats. It discards message content and keeps the list private from the app. This grants no permission to send messages.');
    }
    show('ready', view.step === 'ready');
    show('code-form', view.step === 'code');
    show('password-form', view.step === 'password');
    show('safety', ['code','password'].includes(view.step));
    show('cancel', view.step !== 'ready' && (!verified || app || !view.retained));
    write('cancel', verified ? 'Use a different account' : 'Cancel sign-in');
    if (view.step === 'qr') draw(qr, view.expires_at);
    if (!verified) return;
    if (!view.telegram_user_id) throw {status:401};
    show('verified', true);
    write('identity', view.telegram_user_id);
    show('logout', !app);
    show('retention', !view.retained && (writer || persistent || !app));
    show('retain', true);
    if (!app) {
      if (view.retained) await manageApps();
      return;
    }
    show('consent', true);
    write('deny', writer ? (russian ? 'Отменить и вернуться в приложение' : 'Cancel and return to app')
      : (russian ? 'Отказать' : 'Deny request'));
    write('approve', writer ? 'Approve selected groups' : 'Share my Telegram ID');
    write('consent-note', writer ? 'You must keep a connection before choosing groups.'
      : view.retained ? 'Your existing connection will stay active.' : 'This temporary session will be retired after sign-in.');
    if (russian && writer) {
      write('approve', 'Разрешить отправку в выбранные группы');
      write('consent-note', 'Для выбора групп сначала сохраните подключение.');
    }
    if (persistent) {
      write('approve', russian ? 'Войти и оставаться в системе' : 'Sign in and stay signed in');
      const status = view.retained
        ? (russian ? 'Подключение сохранено.' : 'Connection saved.')
        : (russian ? 'Чтобы оставаться в системе, сохраните подключение.' : 'Keep the connection to stay signed in.');
      write('consent-note', status + (russian
        ? ' Завершить сеанс можно в Telegram в разделе «Настройки → Устройства».'
        : ' You can end this session in Telegram under Settings → Devices.'));
    }
    if (writer && view.retained) {
      write('consent-note', '');
      await pickGroups();
    } else if (view.scope === 'identity' && (!persistent || view.retained)) {
      el('approve').disabled = false;
    }
  }

  function refresh() { return run(async () => render(await api(login))); }

  function start(path, body) {
    return run(async () => {
      write('status', 'Checking with Telegram…');
      await render(await api(path, 'POST', body));
    }, true);
  }

  function keep(replace) {
    return run(async () => {
      let next;
      try {
        next = await api('/v1/telegram/retain', 'POST', {replace});
      } catch (error) {
        if (replace || error.status !== 409) throw error;
        show('retain', false);
        show('replacement', true);
        show('replace', true);
        return;
      }
      await render(next);
    }, true);
  }

  function decide(approve) {
    if (!session?.client_id || (approve && el('approve').disabled)) return;
    return run(async () => {
      const body = {approve};
      if (approve && session.scope === 'identity telegram.group_send') {
        const refs = selected();
        if (!grant || !refs.length || refs.length > 20) throw {status:409};
        body.grant = {...grant, group_refs:refs};
      }
      const answer = await api('/v1/telegram/decision', 'POST', body);
      const target = new URL(answer.redirect_uri);
      if (target.protocol !== 'https:' || target.username || target.password || target.hash) throw {status:400};
      leave(answer.redirect_uri);
    }, true);
  }

  function remove(path) {
    return run(async () => {
      clearQr();
      await api(path, 'DELETE', {});
      leave('/account');
    }, true);
  }

  for (const key of ['phone','code','password']) {
    el(key+'-form').onsubmit = event => {
      event.preventDefault();
      const value = el(key).value;
      el(key).value = '';
      if (key === 'phone') start(login, {method:'phone', phone:value.replace(/[ ()-]/g, '')});
      else start(login+'/'+key, {[key]:value});
    };
  }
  el('start-qr').onclick = () => start(login, {method:'qr'});
  el('retain').onclick = () => keep(false);
  el('replace').onclick = () => keep(true);
  el('check-groups').onclick = () => {
    if (!el('picker').hidden && !el('check-groups').disabled) return run(pickGroups);
  };
  el('approve').onclick = () => decide(true);
  el('deny').onclick = () => decide(false);
  el('cancel').onclick = () => remove(login);
  el('logout').onclick = () => remove('/v1/session');
  el('unlink').onclick = () => remove('/v1/account/link');
  window.addEventListener('pagehide', () => leave());
  window.addEventListener('pageshow', event => { if (event.persisted) leave('/account'); });
  refresh();
})();
