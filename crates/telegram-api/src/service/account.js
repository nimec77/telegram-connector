(() => {
  'use strict';
  const el = id => document.getElementById(id);
  const show = (id, visible) => { el(id).hidden = !visible; };
  const write = (id, value) => { el(id).textContent = value; };
  const reader = createAccountReader(api,
    () => ({ client_id: session.client_id, scopes: session.scopes, generation: accountGeneration }),
    recheckAccount,
    busy => { for (const id of ['settings-tab', 'manage', 'unlink']) el(id).disabled = busy; });
  const pageSize = 100;
  const maxRecordedGroups = 20;
  let session, expiryTimer, sessionEpoch = 0;
  let linked = false, linkStep = 'phone', challenge, linkBusy = false;
  let accountGeneration, accountState, accountCheck, returnCheck, loadedGrant, draft, grantRequest;
  const known = { channels: new Map(), groups: new Map() };
  const channelPage = { kind: 'channels' }, groupPage = { kind: 'groups' }, recordPage = { kind: 'groups' };
  let directorySequence = 0, recording, recordRequest;
  const writerPage = { kind: 'groups' };
  let writers = [], writer;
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
    for (const id of ['pick', 'group-pick', 'chips', 'channel-chips', 'channel-pager', 'group-pager']) el(id).replaceChildren();
    for (const id of ['client-label','read-value','group-value','send-value','saved','problem','client-error','channel-status','group-status']) write(id, '');
    grantView('client');
  }

  function resetPage(page) {
    Object.assign(page, { request: undefined, rows: [], offset: 0, total: undefined, error: '' });
  }

  function clearDirectory() {
    for (const page of [channelPage, groupPage, recordPage, writerPage]) resetPage(page);
    known.channels.clear();
    known.groups.clear();
  }

  function clearRecording() {
    recordRequest = recording = undefined;
    resetPage(recordPage);
    el('record-form').inert = false;
    el('load-recording').disabled = false;
    el('record-save').disabled = true;
    show('record-form', false);
    show('load-recording', true);
    for (const id of ['record-chips','record-pick','record-pager']) el(id).replaceChildren();
    for (const id of ['record-status','record-error','record-page-status']) write(id, '');
  }

  function closeConnection() {
    show('connection', false);
    el('manage').setAttribute('aria-expanded', 'false');
  }

  function clearAccount() {
    linked = linkBusy = false;
    accountGeneration = accountState = accountCheck = returnCheck = undefined;
    challenge = undefined;
    linkStep = 'phone';
    el('secret').value = el('client').value = '';
    el('link-next').disabled = el('restart').disabled = el('unlink').disabled = false;
    clearGrant();
    clearRecording();
    setWriters([]);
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
    if (!linked || reader.saving) return;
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
      setWriters(data.group_send_clients ?? []);
      header('Connected', 'Read conversation messages and manage client access.', true);
      el('client').value = session.client_id;
      show('manage', true);
      show('sections', true);
      switchSection('messages');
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
    const ids = snapshot.read.channel_ids ?? [];
    const refs = snapshot.group_refs ?? [];
    write('client-label', client);
    write('read-value', snapshot.read.kind === 'all_joined' ? 'All eligible joined channels'
      : snapshot.read.kind === 'channels' && ids.length ? ids.map(id => known.channels.get(id)?.name || id).join(', ') : 'No channels');
    write('group-value', refs.length ? refs.map(ref => known.groups.get(ref)?.name || ref).join(', ') : 'No groups');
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
        clearRecording();
        setWriters([]);
        clearDirectory();
        reader.reset();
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

  function chips(target, kind, values, onRemove, focusId) {
    const buttons = Array.from(values, value => {
      const peer = known[kind].get(value);
      const label = peer?.name ? peer.name + ' (' + value + ')' : value;
      const chip = node('button', '', label + (peer?.eligible === false ? ' · Operator excluded' : '') + ' ×');
      chip.type = 'button';
      chip.setAttribute('aria-label', 'Remove ' + label);
      chip.onclick = () => {
        values.delete(value);
        onRemove();
        (el(target).children[0] || el(focusId)).focus();
      };
      return chip;
    });
    el(target).replaceChildren(...buttons);
  }

  function renderSelection() {
    if (!draft) return;
    chips('channel-chips', 'channels', draft.channels, renderSelection, 'access');
    chips('chips', 'groups', draft.groups, renderSelection, 'access');
    renderPage(channelPage, 'pick', 'channel-pager', 'channel-status', draft.channels, renderSelection);
    renderPage(groupPage, 'group-pick', 'group-pager', 'group-status', draft.groups, renderSelection);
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
    if (known[group ? 'groups' : 'channels'].get(value)?.eligible === false) {
      write('problem', 'The service operator excludes this conversation.');
      field.focus();
      return false;
    }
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
      current.snapshot = updated;
      draft = undefined;
      renderSummary();
      write('saved', 'Permissions saved');
      if (activeSection === 'settings') el('edit').focus();
      else if (client === session.client_id) reader.open();
    } catch (error) {
      if (loadedGrant !== current) return;
      if (activeSection === 'messages' && client === session.client_id) reader.open();
      clearGrant();
      const reason = error.status === 404 ? 'A selected channel, group or client is unavailable.' : message(error);
      write('client-error', error.status === 409
        ? 'The account or permissions changed. Load the latest settings and review them before saving.'
        : reason + ' Load the current permissions before saving again.');
      if (activeSection === 'settings') el('client').focus();
      await reconcileWriteError(error);
    } finally {
      if (loadedGrant === current) el('grant').inert = false;
    }
  };

  function renderPage(page, listId, pagerId, statusId, values, change, limit = Infinity, allowed) {
    const { kind, offset, rows, total, request, error } = page;
    const items = rows.filter(ref => !allowed || allowed.includes(ref)).map(ref => {
      const peer = known[kind].get(ref);
      const details = node('span', '', '');
      details.append(node('span', '', peer.name || ref),
        node('small', '', ref + (peer.eligible ? '' : ' · Excluded by the service operator')));
      const row = node('label', 'check', '');
      const box = document.createElement('input');
      box.type = 'checkbox';
      box.value = ref;
      box.checked = values.has(ref);
      box.disabled = !peer.eligible || Boolean(request) || (!box.checked && values.size >= limit);
      box.onchange = () => {
        if (box.disabled) return;
        if (box.checked) values.add(ref);
        else values.delete(ref);
        change();
        for (const item of el(listId).children) {
          if (item.children[0].value === ref) item.children[0].focus();
        }
      };
      row.append(box, details);
      return row;
    });
    el(listId).replaceChildren(...items);
    const buttons = [];
    function button(title, nextOffset) {
      const action = node('button', '', title);
      action.type = 'button';
      action.disabled = Boolean(request);
      action.onclick = () => loadPage(page, nextOffset, pagerId);
      buttons.push(action);
    }
    button(total === undefined ? 'Browse ' + kind : 'Refresh', 0);
    if (offset > 0) button('Previous', Math.max(0, offset - pageSize));
    if (offset + pageSize < total) button('Next', offset + pageSize);
    el(pagerId).replaceChildren(...buttons);
    const count = total + ' joined ' + (total === 1 ? kind.slice(0, -1) : kind);
    const range = rows.length ? (rows.length === total ? count : (offset + 1) + '–' + (offset + rows.length) + ' of ' + count)
      : total ? 'This page is empty. Refresh to start again.' : 'No joined ' + kind + '.';
    const note = allowed && !items.length ? ' No permitted groups on this page.' : '';
    write(statusId, request ? 'Loading ' + kind + '…' : error || (total === undefined ? '' : range + note));
  }

  function clearWriter() {
    writer = undefined;
    resetPage(writerPage);
    el('writer').disabled = el('writer-form').inert = false;
    el('writer-save').disabled = true;
    show('writer-form', false);
    for (const id of ['writer-chips', 'writer-pick', 'writer-pager']) el(id).replaceChildren();
    for (const id of ['writer-status', 'writer-error', 'writer-page-status']) write(id, '');
  }

  function setWriters(clients) {
    clearWriter();
    writers = clients;
    const options = writers.map(client => {
      const option = node('option', '', client.name ? client.name + ' (' + client.id + ')' : client.id);
      option.value = client.id;
      return option;
    });
    if (options.length) {
      const prompt = node('option', '', 'Choose an app');
      prompt.value = '';
      options.unshift(prompt);
    }
    el('writer').replaceChildren(...options);
    el('writer').value = '';
    show('group-send-panel', options.length > 0);
  }

  function renderWriter() {
    if (!writer?.snapshot) return;
    const { groups, snapshot, client, saving } = writer;
    chips('writer-chips', 'groups', groups, renderWriter, 'writer');
    if (client.group_refs.length) {
      renderPage(writerPage, 'writer-pick', 'writer-pager', 'writer-page-status', groups,
        renderWriter, 20, client.group_refs);
    } else write('writer-page-status', 'Sending is paused. You can still remove permissions.');
    el('writer-save').disabled = saving || (groups.size === snapshot.group_refs.length
      && snapshot.group_refs.every(ref => groups.has(ref)));
  }

  function writerFailure(error) {
    clearWriter();
    el('writer').value = '';
    write('writer-error', message(error) + ' Choose the app again to reload permissions.');
    return reconcileWriteError(error);
  }

  el('writer').onchange = async () => {
    if (!linked || writer?.saving || activeSection !== 'settings') return;
    clearWriter();
    const client = writers.find(item => item.id === el('writer').value);
    if (!client) return;
    const path = '/v1/account/group-send-grants/' + encodeURIComponent(client.id);
    const current = writer = { client, path, saving: false };
    write('writer-status', 'Loading sending permissions…');
    try {
      const snapshot = await api(path);
      if (writer !== current) return;
      if (snapshot.generation !== accountGeneration) return recheckAccount();
      if (!Number.isSafeInteger(snapshot.revision) || snapshot.revision < 0 || !Array.isArray(snapshot.group_refs)) {
        throw new Error('Invalid sending permissions');
      }
      Object.assign(current, { snapshot, groups: new Set(snapshot.group_refs) });
      write('writer-status', '');
      show('writer-form', true);
      renderWriter();
      if (client.group_refs.length) await loadPage(writerPage, 0, 'writer-pager');
    } catch (error) {
      if (writer === current) await writerFailure(error);
    }
  };

  el('writer-form').onsubmit = async event => {
    event.preventDefault();
    if (!writer?.snapshot || writer.saving || el('writer-save').disabled || activeSection !== 'settings') return;
    const current = writer;
    const { snapshot, groups, path } = current;
    if (snapshot.generation !== accountGeneration) return recheckAccount();
    current.saving = el('writer').disabled = el('writer-form').inert = el('writer-save').disabled = true;
    write('writer-status', 'Saving sending permissions…');
    try {
      const updated = await api(path, 'PUT', { generation: snapshot.generation,
        expected_revision: snapshot.revision, group_refs: [...groups] });
      if (writer !== current) return;
      if (updated.generation !== accountGeneration) return recheckAccount();
      current.snapshot = updated;
      current.groups = new Set(updated.group_refs);
      current.saving = el('writer').disabled = el('writer-form').inert = false;
      renderWriter();
      write('writer-status', 'Sending permissions saved.');
    } catch (error) {
      if (writer === current) await writerFailure(error);
    }
  };

  function renderRecording() {
    if (!recording) return;
    const { groups, snapshot, saving } = recording;
    chips('record-chips', 'groups', groups, renderRecording, 'record-cancel');
    renderPage(recordPage, 'record-pick', 'record-pager', 'record-page-status', groups, renderRecording, maxRecordedGroups);
    el('record-save').disabled = saving || (groups.size === snapshot.group_refs.length
      && snapshot.group_refs.every(ref => groups.has(ref)));
    write('record-status', groups.size + ' of ' + maxRecordedGroups + ' groups selected for recording.');
  }

  function renderPages() {
    if (draft) renderSelection();
    else if (loadedGrant) renderSummary();
    renderRecording();
    renderWriter();
  }

  async function recheckAccount(keepEdits = false) {
    if (keepEdits) {
      clearDirectory();
      renderPages();
    } else {
      clearAccount();
      header('Checking connection', 'Checking the current account…');
    }
    const request = accountCheck = Symbol();
    try {
      const current = await api('/v1/account');
      if (accountCheck !== request) return;
      if (!keepEdits || current.generation !== accountGeneration || current.state !== accountState) displayAccount(current);
    } catch (error) {
      if (accountCheck === request) connectionFailure(error);
    }
  }

  function reconcileWriteError(error) {
    if ([403, 404, 409].includes(error.status)) return recheckAccount(true);
  }

  async function loadPage(page, offset, pagerId) {
    if (!linked || activeSection !== 'settings') return;
    const request = page.request = ++directorySequence;
    const { kind } = page;
    page.error = '';
    const pager = el(pagerId);
    if (pager.contains(document.activeElement)) {
      // Keep focus on a stable element while its buttons are replaced.
      pager.tabIndex = -1;
      pager.focus();
    }
    renderPages();
    try {
      const data = await api('/v1/account/' + kind + '?offset=' + offset + '&limit=' + pageSize);
      if (request !== page.request) return;
      if (data.generation !== accountGeneration) { await recheckAccount(); return; }
      const rows = data[kind];
      // A changed count invalidates page boundaries. Keep explicit selections, restart browsing.
      if (offset > 0 && page.total !== data.total) {
        Object.assign(page, { rows: [], offset: 0, total: undefined });
        page.error = 'The directory changed. Browse ' + kind + ' again.';
        return;
      }
      const refs = rows.map(peer => {
        const ref = peer.channel_id ?? peer.group_ref;
        if ((known[kind].get(ref)?.sequence ?? 0) < request) {
          known[kind].set(ref, { ...peer, sequence: request });
        }
        return ref;
      });
      Object.assign(page, { rows: refs, offset, total: data.total });
    } catch (error) {
      if (request !== page.request) return;
      if ([403, 404, 409].includes(error.status)) {
        // A missing directory must not prevent removing grants on the same link.
        const current = writer;
        await recheckAccount(page === writerPage);
        if (page === writerPage && current && current === writer) {
          write('writer-error', 'Groups unavailable. You can still remove permissions.');
        }
        return;
      }
      page.error = message(error);
    } finally {
      if (request === page.request) {
        page.request = undefined;
        renderPages();
        if (document.activeElement === pager && activeSection === 'settings') pager.children[0]?.focus();
      }
    }
  }

  el('load-recording').onclick = async () => {
    if (!linked || activeSection !== 'settings' || recordRequest) return;
    clearRecording();
    const wasFocused = document.activeElement === el('load-recording');
    const request = recordRequest = Symbol();
    el('load-recording').disabled = true;
    write('record-status', 'Loading recording choices…');
    try {
      const snapshot = await api('/v1/account/recordings');
      if (recordRequest !== request) return;
      if (snapshot.generation !== accountGeneration) { await recheckAccount(); return; }
      if (!Number.isSafeInteger(snapshot.revision) || snapshot.revision < 0 || !Array.isArray(snapshot.group_refs)) {
        throw new Error('Invalid recording snapshot');
      }
      recording = { groups: new Set(snapshot.group_refs), snapshot, saving: false };
      show('load-recording', false);
      show('record-form', true);
      renderRecording();
      if (wasFocused && activeSection === 'settings'
          && (document.activeElement === document.body || document.activeElement === el('load-recording'))) {
        el('record-form').focus();
      }
      await loadPage(recordPage, 0, 'record-pager');
    } catch (error) {
      if (recordRequest !== request) return;
      if ([403, 404, 409].includes(error.status)) { await recheckAccount(); return; }
      clearRecording();
      write('record-error', message(error));
    } finally {
      if (recordRequest === request) {
        recordRequest = undefined;
        el('load-recording').disabled = false;
      }
    }
  };

  el('record-cancel').onclick = () => {
    clearRecording();
    el('load-recording').focus();
  };

  el('record-form').onsubmit = async event => {
    event.preventDefault();
    if (!recording || recording.saving || el('record-save').disabled || activeSection !== 'settings') return;
    const current = recording;
    const { snapshot, groups } = recording;
    if (snapshot.generation !== accountGeneration) { await recheckAccount(); return; }
    recording.saving = el('record-form').inert = el('record-save').disabled = true;
    try {
      await api('/v1/account/recordings', 'PUT', { generation: snapshot.generation,
        expected_revision: snapshot.revision, group_refs: [...groups] });
      if (current !== recording) return;
      clearRecording();
      write('record-status', 'Recording choices saved.');
    } catch (error) {
      if (current !== recording) return;
      clearRecording();
      const reason = error.status === 404 ? 'A selected group is no longer joined or permitted.' : message(error);
      write('record-error', reason + ' Load the current recording choices before saving again.');
      await reconcileWriteError(error);
    }
    if (linked && activeSection === 'settings') el('load-recording').focus();
  };

  document.addEventListener('visibilitychange', checkOnReturn);
  window.addEventListener('pagehide', clearSession);
  window.addEventListener('pageshow', event => { if (event.persisted) bootstrap(); });
  bootstrap();
})();
