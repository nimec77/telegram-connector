(() => {
  'use strict';
  const el = id => document.getElementById(id);
  const show = (id, visible) => { el(id).hidden = !visible; };
  const write = (id, value) => { el(id).textContent = value; };
  const reader = createAccountReader(api);
  const pageSize = 100;
  let session, expiryTimer, sessionEpoch = 0;
  let linked = false, linkStep = 'phone', challenge, linkBusy = false;
  let accountGeneration, accountState, returnCheck, loadedGrant, draft, grantRequest;
  let joinedRequest, joinedOffset = 0, joinedPage;
  let activeSection = 'settings';

  function message(error) {
    return {
      invalid_request: 'Check the values and try again.',
      forbidden: 'Your account does not have permission for this action.',
      unavailable_resource: 'This resource is unavailable. Check your account and client ID.',
      rate_limited: 'Too many requests. Wait a moment and try again.',
      timeout: 'The request timed out. Try again.',
      conflict: 'The account changed. Reload and review the current settings.',
    }[error.code] || 'The request could not be completed. Try again.';
  }

  async function api(path, method = 'GET', body, signal) {
    const epoch = sessionEpoch;
    const headers = {};
    if (method !== 'GET') headers['X-CSRF-Token'] = session?.csrf_token;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    const response = await fetch(path, {
      method, headers, signal, mode: 'same-origin', credentials: 'same-origin', cache: 'no-store',
      redirect: 'error', body: body === undefined ? undefined : JSON.stringify(body),
    });
    const data = response.status === 204 ? null : await response.json().catch(() => null);
    if (epoch !== sessionEpoch || signal?.aborted) throw new DOMException('Request superseded', 'AbortError');
    if (!response.ok || (data === null && response.status !== 204)) {
      const error = new Error('Account request failed');
      error.status = response.status;
      error.code = data?.error?.code || 'unavailable';
      if (response.status === 401) signIn(Boolean(session));
      throw error;
    }
    const readVersion = response.headers?.get('X-Telegram-Read-Version');
    if (readVersion && data) data.readVersion = readVersion;
    return data;
  }

  function grantView(view) {
    show('client-form', view === 'client');
    show('client-line', view !== 'client');
    show('change', view === 'summary');
    show('summary', view === 'summary');
    show('grant', view === 'edit');
    write('grant-title', view === 'edit' ? 'Edit permissions' : 'Client permissions');
  }

  function clearGrant() {
    grantRequest = loadedGrant = draft = undefined;
    el('grant').inert = false;
    el('load').disabled = false;
    el('save').disabled = true;
    el('access').value = 'none';
    el('send').checked = false;
    for (const id of ['group-input', 'channel-input']) el(id).value = '';
    for (const id of ['pick', 'chips', 'channel-chips']) el(id).replaceChildren();
    for (const id of ['client-label','read-value','group-value','send-value','saved','problem','client-error']) write(id, '');
    grantView('client');
  }

  function clearDirectory() {
    joinedRequest = joinedPage = undefined;
    joinedOffset = 0;
    el('joined').replaceChildren();
    for (const id of ['previous-channels','next-channels']) show(id, false);
    el('list-channels').disabled = false;
    write('channel-count', 'Channels not loaded');
    write('refresh-label', 'Load channels');
    write('directory-error', '');
  }

  function closeConnection() {
    show('connection', false);
    el('manage').setAttribute('aria-expanded', 'false');
  }

  function clearAccount() {
    linked = linkBusy = false;
    accountGeneration = accountState = returnCheck = undefined;
    challenge = undefined;
    linkStep = 'phone';
    el('secret').value = el('client').value = '';
    el('link-next').disabled = el('restart').disabled = el('unlink').disabled = false;
    clearGrant();
    clearDirectory();
    reader.reset();
    activeSection = 'settings';
    closeConnection();
    for (const id of ['sections','manage','linked','retire','signin','link','retry','link-panel']) show(id, false);
    write('retire', '');
    write('link-error', '');
  }

  function clearSession() {
    sessionEpoch++;
    clearTimeout(expiryTimer);
    session = undefined;
    clearAccount();
  }

  function header(badge, intro, connected = false) {
    write('status', badge);
    el('status').toggleAttribute('data-off', !connected);
    write('intro', intro);
  }

  function signIn(expired) {
    clearSession();
    header(expired ? 'Session expired' : 'Signed out', 'Sign in to manage your Telegram connection.');
    write('link-title', expired ? 'Your owner session expired' : 'Sign in to your account');
    write('link-hint', 'Continue with your identity provider.');
    write('signin', expired ? 'Sign in again' : 'Sign in');
    show('signin', true);
    show('link-panel', true);
  }

  function connectionFailure(error) {
    clearSession();
    header('Connection unavailable', 'Check the current account connection.');
    write('link-title', 'Could not load your account');
    write('link-hint', message(error));
    show('link-panel', true);
    show('retry', true);
  }

  function switchSection(next) {
    if (!linked) return;
    activeSection = next;
    const settings = next === 'settings';
    el('settings-tab').setAttribute('aria-pressed', String(settings));
    el('messages-tab').setAttribute('aria-pressed', String(!settings));
    show('linked', settings);
    if (settings) reader.close();
    else return reader.open();
  }

  function renderLink() {
    const fields = {
      phone: ['Phone number', 'tel', 'tel', 'Link your Telegram account', 'Use your Telegram phone number, including the country code (for example, +12025550142).', 'Send code'],
      code: ['Telegram login code', 'text', 'one-time-code', 'Enter your Telegram code', 'Use the code Telegram sent for this sign-in.', 'Verify code'],
      password: ['Telegram password', 'password', 'current-password', 'Enter your two-step password', 'This Telegram account has two-step verification enabled.', 'Link account'],
    };
    const [label, type, autocomplete, title, hint, button] = fields[linkStep];
    const field = el('secret');
    field.type = type;
    field.autocomplete = autocomplete;
    field.inputMode = { phone: 'tel', code: 'numeric', password: 'text' }[linkStep];
    field.maxLength = { phone: 17, code: 16, password: 1024 }[linkStep];
    field.removeAttribute('pattern');
    if (linkStep === 'phone') field.pattern = '\\+[0-9]{3,16}';
    if (linkStep === 'code') field.pattern = '[0-9]{1,16}';
    write('prompt', label);
    write('link-title', title);
    write('link-hint', hint);
    write('link-next', button);
    show('restart', linkStep !== 'phone');
    show('link-panel', true);
    show('link', true);
  }

  function displayAccount(data) {
    clearAccount();
    const state = data.state;
    accountState = state;
    accountGeneration = data.generation;
    linked = ['linked', 'linked_with_manual_revocation', 'linked_with_revocation_pending'].includes(state);
    if (state.endsWith('manual_revocation') || state.endsWith('revocation_pending')) {
      write('retire', state.endsWith('manual_revocation')
        ? 'End the previous session in Telegram under Settings → Devices.'
        : 'Ending the previous Telegram session is pending. The service will retry automatically.');
      show('retire', true);
    }
    if (linked) {
      header('Connected', 'Read channel posts and manage client access.', true);
      el('client').value = session.client_id;
      show('manage', true);
      show('sections', true);
      switchSection('settings');
    } else {
      header(state === 'linking' ? 'Linking' : 'Disconnected', 'Link Telegram to set up client permissions.');
      renderLink();
      if (state === 'linking') write('link-hint', 'Enter your phone number to start a fresh Telegram sign-in.');
    }
  }

  function isOwner(data) {
    return data.kind === 'browser_owner' && data.scopes?.includes('telegram.link') && data.csrf_token;
  }

  async function openSession(data) {
    if (!isOwner(data)) { signIn(false); return; }
    const lifetime = data.expires_at_unix * 1000 - Date.now();
    if (!Number.isFinite(lifetime) || lifetime <= 0) { signIn(true); return; }
    session = data;
    expiryTimer = setTimeout(() => signIn(true), lifetime);
    displayAccount(await api('/v1/account'));
  }

  async function bootstrap() {
    clearSession();
    const epoch = sessionEpoch;
    header('Checking connection', 'Checking your owner session…');
    try {
      await openSession(await api('/v1/session'));
    } catch (error) {
      if (epoch === sessionEpoch) connectionFailure(error);
    }
  }

  async function checkOnReturn() {
    if (!session) return;
    const request = returnCheck = Symbol();
    if (document.hidden) {
      closeConnection();
      if (activeSection === 'messages') reader.close();
      return;
    }
    let epoch = sessionEpoch;
    try {
      const current = await api('/v1/session');
      if (returnCheck !== request) return;
      if (!isOwner(current) || current.csrf_token !== session.csrf_token || current.client_id !== session.client_id) {
        clearSession();
        returnCheck = request;
        epoch = sessionEpoch;
        await openSession(current);
      } else if (linked) {
        const account = await api('/v1/account');
        if (returnCheck !== request) return;
        if (account.generation !== accountGeneration || account.state !== accountState) {
          displayAccount(account);
        } else if (activeSection === 'messages') {
          await reader.open();
        }
      }
    } catch (error) {
      if (epoch === sessionEpoch && returnCheck === request) connectionFailure(error);
    }
  }

  el('retry').onclick = bootstrap;
  el('settings-tab').onclick = () => switchSection('settings');
  el('messages-tab').onclick = () => {
    if (activeSection !== 'messages') return switchSection('messages');
  };
  el('manage').onclick = () => {
    const open = el('connection').hidden;
    show('connection', open);
    el('manage').setAttribute('aria-expanded', String(open));
    if (open) el('cancel-unlink').focus();
  };
  el('cancel-unlink').onclick = () => { closeConnection(); el('manage').focus(); };
  el('restart').onclick = () => {
    challenge = undefined;
    linkStep = 'phone';
    el('secret').value = '';
    write('link-error', '');
    renderLink();
    el('secret').focus();
  };

  el('link').onsubmit = async event => {
    event.preventDefault();
    if (!session || linked || linkBusy) return;
    const epoch = sessionEpoch;
    const value = el('secret').value;
    el('secret').value = '';
    if (linkStep === 'password' && new TextEncoder().encode(value).length > 1024) {
      write('link-error', 'The Telegram password must fit within 1,024 UTF-8 bytes. Enter it again.');
      el('secret').focus();
      return;
    }
    linkBusy = el('link-next').disabled = el('restart').disabled = true;
    write('link-error', '');
    const route = linkStep === 'phone' ? '/v1/account/link'
      : '/v1/account/link/' + encodeURIComponent(challenge) + '/' + linkStep;
    try {
      const result = await api(route, 'POST', { [linkStep === 'phone' ? 'phone_number' : linkStep]: value });
      if (result.step === 'linked') {
        try {
          displayAccount(await api('/v1/account'));
          if (linked) el('manage').focus();
        } catch (error) {
          if (epoch === sessionEpoch) connectionFailure(error);
        }
      } else {
        challenge = result.challenge;
        linkStep = result.step;
        header('Linking', 'Finish linking your Telegram account.');
        renderLink();
        el('secret').focus();
      }
    } catch (error) {
      if (epoch !== sessionEpoch) return;
      const wasVerifying = linkStep !== 'phone';
      linkStep = 'phone';
      challenge = undefined;
      renderLink();
      write('link-error', wasVerifying
        ? 'Could not finish this sign-in. Enter your phone number to request a new code.'
        : message(error));
      el('secret').focus();
    } finally {
      if (epoch === sessionEpoch) linkBusy = el('link-next').disabled = el('restart').disabled = false;
    }
  };

  el('unlink').onclick = async () => {
    if (!linked || el('connection').hidden) return;
    const epoch = sessionEpoch;
    clearAccount();
    header('Disconnecting', 'Removing access to this Telegram account…');
    try {
      displayAccount(await api('/v1/account/link', 'DELETE'));
      el('secret').focus();
    } catch (error) {
      if (epoch === sessionEpoch) connectionFailure(error);
    }
  };

  function node(tag, className, text) {
    const item = document.createElement(tag);
    item.className = className;
    item.textContent = text;
    return item;
  }

  function renderSummary() {
    const { client, snapshot } = loadedGrant;
    const names = new Map(joinedPage?.channels.map(row => [row.channel_id, row.name]));
    const ids = snapshot.read.channel_ids ?? [];
    const refs = snapshot.group_refs ?? [];
    write('client-label', client);
    write('read-value', snapshot.read.kind === 'all_joined' ? 'All eligible joined channels'
      : snapshot.read.kind === 'channels' && ids.length ? ids.map(id => names.get(id) || id).join(', ') : 'No channels');
    write('group-value', refs.length === 1 ? (refs[0].startsWith('chat:') ? '1 basic group' : '1 supergroup')
      : refs.length ? refs.length + ' groups' : 'No groups');
    write('send-value', snapshot.send_enabled ? 'Allowed' : 'Off');
    grantView('summary');
  }

  function selectClient() {
    reader.reset();
    clearGrant();
  }

  el('change').onclick = () => { selectClient(); el('client').focus(); };
  el('client').oninput = selectClient;
  el('client-form').onsubmit = async event => {
    event.preventDefault();
    if (!linked) return;
    const client = el('client').value.trim();
    if (!client) { el('client').focus(); return; }
    selectClient();
    el('client').value = client;
    const request = grantRequest = Symbol();
    el('load').disabled = true;
    try {
      const snapshot = await api('/v1/account/grants/' + encodeURIComponent(client));
      if (request !== grantRequest) return;
      if (accountGeneration && accountGeneration !== snapshot.generation) {
        clearDirectory();
        switchSection('settings');
      }
      accountGeneration = snapshot.generation;
      loadedGrant = { client, snapshot };
      renderSummary();
      if (activeSection === 'settings') el('edit').focus();
    } catch (error) {
      if (request === grantRequest) write('client-error', message(error));
    } finally {
      if (request === grantRequest) el('load').disabled = false;
    }
  };

  function updateEditor() {
    if (!draft) return;
    const { snapshot } = loadedGrant;
    const kind = el('access').value;
    show('channel-editor', kind === 'channels');
    show('read-hint', kind === 'all_joined');
    const changed = (set, original = []) => set.size !== original.length || original.some(id => !set.has(id));
    const dirty = kind !== snapshot.read.kind || el('send').checked !== snapshot.send_enabled
      || changed(draft.groups, snapshot.group_refs) || el('group-input').value.trim()
      || (kind === 'channels' && (changed(draft.channels, snapshot.read.channel_ids) || el('channel-input').value.trim()));
    el('save').disabled = !dirty || draft.saving;
    write('problem', '');
  }

  function renderSelection() {
    if (!draft) return;
    for (const [target, values, inputId] of [
      ['channel-chips', draft.channels, 'channel-input'], ['chips', draft.groups, 'group-input'],
    ]) {
      const chips = Array.from(values, value => {
        const chip = node('button', '', value + ' ×');
        chip.type = 'button';
        chip.setAttribute('aria-label', 'Remove ' + value);
        chip.onclick = () => {
          values.delete(value);
          renderSelection();
          el(inputId).focus();
        };
        return chip;
      });
      el(target).replaceChildren(...chips);
    }
    const choices = (joinedPage?.channels ?? []).map(channel => {
      const label = node('label', 'check', '');
      const checkbox = document.createElement('input');
      checkbox.type = 'checkbox';
      checkbox.value = channel.channel_id;
      checkbox.checked = draft.channels.has(channel.channel_id);
      checkbox.onchange = () => {
        if (checkbox.checked) draft.channels.add(channel.channel_id);
        else draft.channels.delete(channel.channel_id);
        renderSelection();
        // The row was replaced. Keep keyboard focus on the same channel.
        for (const row of el('pick').children) {
          if (row.children[0].value === channel.channel_id) row.children[0].focus();
        }
      };
      label.append(checkbox, node('span', '', channel.name), node('code', '', channel.channel_id));
      return label;
    });
    el('pick').replaceChildren(...choices);
    updateEditor();
  }

  function editGrant() {
    if (!loadedGrant) return;
    const { snapshot } = loadedGrant;
    draft = { channels: new Set(snapshot.read.channel_ids), groups: new Set(snapshot.group_refs), saving: false };
    el('access').value = snapshot.read.kind;
    el('send').checked = snapshot.send_enabled;
    el('group-input').value = el('channel-input').value = '';
    write('saved', '');
    grantView('edit');
    renderSelection();
    el('access').focus();
  }

  el('edit').onclick = editGrant;
  el('discard').onclick = () => {
    draft = undefined;
    renderSummary();
    el('save').disabled = true;
    el('edit').focus();
  };
  el('access').onchange = el('send').onchange = updateEditor;

  function addReference(group) {
    const field = el(group ? 'group-input' : 'channel-input');
    const value = field.value.trim();
    const ref = /^(chat|supergroup):([1-9][0-9]{0,11})$/.exec(value);
    // Match the API's GroupRef namespace limits and positive i64 channel IDs.
    const valid = group
      ? ref && Number(ref[2]) <= (ref[1] === 'chat' ? 999_999_999_999 : 997_852_516_352)
      : /^[1-9][0-9]{0,18}$/.test(value) && BigInt(value) <= 9_223_372_036_854_775_807n;
    const values = group ? draft.groups : draft.channels;
    if (!valid || values.has(value)) {
      write('problem', values.has(value) ? 'This item is already selected.'
        : group ? 'Enter a group reference such as chat:42 or supergroup:73.' : 'Enter a positive Telegram channel ID.');
      field.focus();
      return false;
    }
    values.add(value);
    field.value = '';
    renderSelection();
    field.focus();
    return true;
  }

  for (const [input, button, group] of [['group-input', 'group-add', true], ['channel-input', 'channel-add', false]]) {
    el(button).onclick = () => addReference(group);
    el(input).oninput = updateEditor;
    el(input).onkeydown = event => {
      if (event.key === 'Enter') { event.preventDefault(); addReference(group); }
    };
  }

  el('grant').onsubmit = async event => {
    event.preventDefault();
    if (!draft || draft.saving || !loadedGrant) return;
    const kind = el('access').value;
    if (kind === 'channels' && el('channel-input').value.trim() && !addReference(false)) return;
    if (el('group-input').value.trim() && !addReference(true)) return;
    if (kind === 'channels' && !draft.channels.size) {
      write('problem', 'Select a channel, enter its ID or choose No channels.');
      el('channel-input').focus();
      return;
    }
    if (el('save').disabled) return;
    const current = loadedGrant;
    const { client, snapshot } = current;
    const read = kind === 'channels' ? { kind, channel_ids: [...draft.channels] } : { kind };
    const body = { generation: snapshot.generation, expected_revision: snapshot.revision,
      read, send_enabled: el('send').checked, group_refs: [...draft.groups] };
    draft.saving = el('grant').inert = el('save').disabled = true;
    reader.reset();
    try {
      const updated = await api('/v1/account/grants/' + encodeURIComponent(client), 'PUT', body);
      if (loadedGrant !== current) return;
      switchSection('settings');
      current.snapshot = updated;
      draft = undefined;
      renderSummary();
      write('saved', 'Permissions saved');
      el('edit').focus();
    } catch (error) {
      if (loadedGrant !== current) return;
      switchSection('settings');
      clearGrant();
      if ([403, 404, 409].includes(error.status)) clearDirectory();
      write('client-error', error.status === 409
        ? 'The account or permissions changed. Load the latest settings and review them before saving.'
        : message(error) + ' Load the current permissions before saving again.');
      el('client').focus();
    } finally {
      if (loadedGrant === current) el('grant').inert = false;
    }
  };

  async function loadJoined(offset) {
    if (!linked) return;
    const request = joinedRequest = Symbol();
    const buttons = ['list-channels','previous-channels','next-channels'].map(el);
    for (const button of buttons) button.disabled = true;
    write('directory-error', '');
    write('channel-count', 'Loading channels…');
    try {
      const data = await api('/v1/account/channels?offset=' + offset + '&limit=' + pageSize);
      if (request !== joinedRequest) return;
      joinedPage = data;
      joinedOffset = offset;
      const rows = data.channels.map(channel => {
        const row = node('div', 'channel', '');
        const monogram = node('span', 'monogram', Array.from(channel.name)[0]?.toUpperCase() || '#');
        monogram.setAttribute('aria-hidden', 'true');
        const detail = document.createElement('div');
        detail.append(node('strong', '', channel.name), node('code', '', channel.channel_id));
        row.append(monogram, detail);
        return row;
      });
      el('joined').replaceChildren(...rows);
      write('refresh-label', 'Refresh');
      show('previous-channels', offset > 0);
      show('next-channels', offset + pageSize < data.total);
      if (draft) renderSelection();
      else if (loadedGrant) renderSummary();
    } catch (error) {
      if (request !== joinedRequest) return;
      if (error.status === 403 || error.status === 404) {
        const epoch = sessionEpoch;
        clearAccount();
        header('Checking connection', 'Checking the current account…');
        try {
          displayAccount(await api('/v1/account'));
        } catch (statusError) {
          if (epoch === sessionEpoch) connectionFailure(statusError);
        }
      }
      if (linked) write('directory-error', message(error));
    } finally {
      if (request === joinedRequest) {
        write('channel-count', joinedPage ? joinedPage.total + ' joined channel' + (joinedPage.total === 1 ? '' : 's') : 'Channels not loaded');
        for (const button of buttons) button.disabled = false;
      }
    }
  }

  el('list-channels').onclick = () => loadJoined(0);
  el('next-channels').onclick = () => loadJoined(joinedOffset + pageSize);
  el('previous-channels').onclick = () => loadJoined(Math.max(0, joinedOffset - pageSize));
  document.addEventListener('visibilitychange', checkOnReturn);
  window.addEventListener('pagehide', clearSession);
  window.addEventListener('pageshow', event => { if (event.persisted) bootstrap(); });
  bootstrap();
})();
