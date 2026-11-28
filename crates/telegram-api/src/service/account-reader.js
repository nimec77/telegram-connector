function createAccountReader(api, account, recheckAccount, onSaving) {
  const root = document.getElementById('reader');
  const el = id => root.querySelector('#' + id);
  const peers = new Map();
  const datetime = new Intl.DateTimeFormat('en-GB', {
    dateStyle: 'medium', timeStyle: 'short', timeZone: 'UTC',
  });
  let clients = [], selected, lastPeer, preferredApp, pendingNotice, listRequest, readRequest, pollTimer;
  let offset = 0, total, query = '';

  function node(tag, text = '', className = '') {
    const item = document.createElement(tag);
    item.textContent = text;
    item.className = className;
    return item;
  }

  function status(id, text = '') {
    el(id).textContent = text;
    el(id).hidden = !text;
  }

  function clearMessages() {
    clearTimeout(pollTimer);
    readRequest?.abort();
    readRequest = undefined;
    if (selected) {
      selected.posts.clear();
      selected.before = undefined;
      selected.gap = false;
    }
    el('posts').replaceChildren();
    el('older').hidden = true;
    status('feed-summary');
  }

  function clearSelection() {
    clearMessages();
    selected?.request.abort();
    selected = undefined;
    el('feed-title').textContent = 'Messages';
    status('feed-status', 'Choose a conversation to read its messages.');
    for (const id of ['technical', 'refresh-messages', 'access-panel', 'review']) el(id).hidden = true;
    for (const id of ['peer-detail', 'browser-detail', 'application-detail', 'browser-name']) el(id).textContent = '';
    el('application').replaceChildren();
    el('review-list').replaceChildren();
    status('save-status');
    status('access-note');
  }

  function close() {
    if (selected?.saving) {
      clearMessages();
      root.hidden = true;
      return;
    }
    listRequest?.abort();
    listRequest = undefined;
    clearSelection();
    peers.clear();
    clients = [];
    offset = 0;
    total = undefined;
    el('search').value = '';
    el('source-list').replaceChildren();
    el('more-sources').hidden = root.hidden = true;
    status('source-status');
  }

  function reset() {
    lastPeer = preferredApp = pendingNotice = undefined;
    query = '';
    if (selected?.saving) lockSave(selected, false);
    close();
  }

  function invalidateDirectory(reason) {
    reset();
    root.hidden = false;
    status('source-status', reason);
    el('more-sources').textContent = 'Reload conversations';
    el('more-sources').hidden = el('more-sources').disabled = false;
  }

  function generationMatches(snapshot) {
    if (snapshot.generation === account().generation && snapshot.generation) return true;
    invalidateDirectory('The linked account changed. Reload conversations.');
    recheckAccount?.();
    return false;
  }

  async function loadDirectory() {
    if (listRequest || selected?.saving) return;
    const request = listRequest = new AbortController();
    el('more-sources').disabled = true;
    status('source-status', 'Loading conversations…');
    try {
      const path = '/v1/account/conversations?offset=' + offset + '&limit=50&q=' + encodeURIComponent(query);
      const page = await api(path, 'GET', undefined, request.signal);
      if (request !== listRequest || !generationMatches(page)) return;
      if (offset && page.total !== total) {
        invalidateDirectory('Your conversations changed. Reload the list.');
        return;
      }
      clients = page.clients;
      total = page.total;
      for (const peer of page.conversations) {
        if (peers.has(peer.peer_ref)) continue;
        peers.set(peer.peer_ref, peer);
        const button = node('button', peer.name);
        button.type = 'button';
        button.setAttribute('aria-pressed', 'false');
        button.onclick = () => {
          if (selected?.saving || peers.get(peer.peer_ref) !== peer) return;
          select(peer);
          el('feed-title').focus?.();
        };
        el('source-list').append(button);
      }
      offset += page.conversations.length;
      el('more-sources').hidden = offset >= total || !page.conversations.length;
      el('more-sources').textContent = 'Load more conversations';
      status('source-status', peers.size ? '' : query ? 'No conversations match your search.' : 'No joined conversations.');
      if (!selected && lastPeer && peers.has(lastPeer)) select(peers.get(lastPeer));
    } catch (error) {
      if (request !== listRequest) return;
      if ([401, 403, 404].includes(error.status)) {
        invalidateDirectory('Conversation discovery is unavailable. Check your linked account.');
      } else {
        status('source-status', 'Could not load conversations. Try again.');
        el('more-sources').textContent = 'Retry';
        el('more-sources').hidden = false;
      }
    } finally {
      if (listRequest === request) {
        listRequest = undefined;
        el('more-sources').disabled = false;
      }
    }
  }

  el('search-form').onsubmit = event => {
    event.preventDefault();
    if (selected?.saving) return;
    const search = el('search').value.trim();
    reset();
    root.hidden = false;
    query = el('search').value = search;
    loadDirectory();
  };
  el('more-sources').onclick = loadDirectory;

  function isSupergroup(peer) {
    return peer.peer_ref.startsWith('supergroup:');
  }

  function explicitHistory(peer, grant) {
    return !peer.peer_ref.startsWith('chat:') && Boolean(grant.read.channel_ids?.includes(peer.peer_ref.split(':')[1]));
  }

  function historyGranted(peer, grant) {
    return peer.history_eligible && (grant.read.kind === 'all_joined'
      || grant.read.channel_ids?.includes(peer.peer_ref.split(':')[1]));
  }

  function isGranted(peer, grant) {
    return Boolean(historyGranted(peer, grant) || (peer.recording_eligible && grant.group_refs.includes(peer.peer_ref)));
  }

  function clientName(id) {
    return clients.find(client => client.id === id)?.name || id;
  }

  function changeIds(ids, id, enabled) {
    const result = new Set(ids);
    if (enabled) result.add(id);
    else result.delete(id);
    return [...result];
  }

  function storedBrowserRead(peer, grant) {
    return isGranted(peer, grant) || explicitHistory(peer, grant) || grant.group_refs.includes(peer.peer_ref);
  }

  function applicationRead(peer, grant) {
    return peer.peer_ref.startsWith('chat:') ? grant.group_refs.includes(peer.peer_ref) : explicitHistory(peer, grant);
  }

  function grantStep(s, browser) {
    const grant = browser ? s.browser : s.app;
    if (!grant) return;
    const { peer } = s;
    const id = browser ? account().client_id : s.appId;
    const control = el(browser ? 'browser-read' : 'app-read');
    const current = browser ? isGranted(peer, grant) : applicationRead(peer, grant);
    const removeRestricted = browser && !el('restricted-choice').hidden && el('remove-restricted').checked;
    const readChanged = removeRestricted || (!control.disabled && control.checked !== current);
    let read = grant.read, groups = grant.group_refs;
    const journal = el('app-journal');
    const journalChanged = !browser && isSupergroup(peer) && !journal.disabled
      && journal.checked !== groups.includes(peer.peer_ref);
    if (!readChanged && !journalChanged) return;
    const target = browser ? 'this browser (' + clientName(id) + ')' : clientName(id);
    const labels = [];
    if (readChanged) {
      const enabled = !removeRestricted && control.checked;
      if (!peer.peer_ref.startsWith('chat:') && read.kind !== 'all_joined' && (!enabled || peer.history_eligible)) {
        const ids = changeIds(read.channel_ids || [], peer.peer_ref.split(':')[1], enabled);
        read = ids.length ? { kind: 'channels', channel_ids: ids } : { kind: 'none' };
      }
      if (peer.peer_ref.startsWith('chat:') || (browser && (!enabled || !peer.history_eligible))) {
        groups = changeIds(groups, peer.peer_ref, enabled);
      }
      const source = !browser && isSupergroup(peer) ? 'Telegram history in ' : '';
      labels.push(enabled ? 'Allow ' + target + ' to read ' + source + peer.name
        : 'Remove ' + target + ' read access to ' + source + peer.name);
    }
    if (journalChanged) {
      groups = changeIds(groups, peer.peer_ref, journal.checked);
      labels.push((journal.checked ? 'Allow ' : 'Remove permission for ') + target + ' to read recorded changes in ' + peer.name);
    }
    return { label: labels.join('. '), url: grantUrl(id), body: { generation: grant.generation,
      expected_revision: grant.revision, read, send_enabled: grant.send_enabled, group_refs: groups } };
  }

  function changes(s) {
    if (!s.browser || (s.peer.recording_eligible && !s.recordings)) return [];
    const steps = [grantStep(s, true), grantStep(s, false)].filter(Boolean);
    const name = s.peer.name;
    if (s.recordings && el('record-peer').checked !== s.recordings.group_refs.includes(s.peer.peer_ref)) {
      const start = el('record-peer').checked;
      steps.push({ label: (start ? 'Start recording new messages in ' : 'Stop recording new messages in ') + name,
        url: '/v1/account/recordings', body: { generation: s.recordings.generation,
          expected_revision: s.recordings.revision, group_refs: changeIds(s.recordings.group_refs, s.peer.peer_ref, start) } });
    }
    return steps;
  }

  function editChoices() {
    const s = selected;
    if (!s || s.saving) return;
    s.review = undefined;
    el('review').hidden = true;
    el('choices').hidden = false;
    el('review-changes').disabled = !changes(s).length;
  }

  function updateBrowser(s) {
    const control = el('browser-read');
    control.checked = isGranted(s.peer, s.browser);
    control.disabled = (!account().scopes.includes('telegram.read') && !control.checked)
      || (!s.peer.history_eligible && !s.peer.recording_eligible)
      || (s.peer.history_eligible && s.browser.read.kind === 'all_joined');
    el('remove-restricted').checked = false;
    el('restricted-choice').hidden = control.checked || !storedBrowserRead(s.peer, s.browser);
  }

  function updateApplication(s) {
    const history = el('app-read'), journal = el('app-journal');
    const grant = s.app;
    history.checked = Boolean(grant && applicationRead(s.peer, grant));
    const directOnly = grant?.read.kind === 'all_joined' && !s.peer.peer_ref.startsWith('chat:');
    history.indeterminate = Boolean(directOnly && s.peer.history_eligible);
    const allowed = s.peer.peer_ref.startsWith('chat:') ? s.peer.recording_eligible : s.peer.history_eligible;
    history.disabled = !grant || directOnly || (!allowed && !history.checked);
    journal.checked = Boolean(grant?.group_refs.includes(s.peer.peer_ref));
    journal.disabled = !grant || (!s.peer.recording_eligible && !journal.checked);
    el('app-source').textContent = isSupergroup(s.peer) ? 'Telegram history' : '';
  }

  function grantUrl(id) {
    return '/v1/account/grants/' + encodeURIComponent(id);
  }

  async function loadGrant(s, id) {
    const grant = await api(grantUrl(id), 'GET', undefined, s.request.signal);
    if (selected !== s || !generationMatches(grant)) return;
    grant.group_refs ??= [];
    if (!Number.isSafeInteger(grant.revision) || grant.revision < 0 || !grant.read || !Array.isArray(grant.group_refs)) {
      throw new Error('Invalid grant');
    }
    return grant;
  }

  async function loadApplication(s) {
    const id = s.appId = preferredApp = el('application').value;
    const appRequest = s.appRequest = Symbol();
    s.app = undefined;
    s.appFailed = false;
    updateApplication(s);
    el('application-detail').textContent = id;
    editChoices();
    if (!id) return;
    try {
      const grant = await loadGrant(s, id);
      if (!grant || selected !== s || s.appRequest !== appRequest) return;
      s.app = grant;
      updateApplication(s);
      accessNote(s);
      editChoices();
    } catch {
      if (selected === s && s.appRequest === appRequest) {
        s.appFailed = true;
        accessNote(s);
      }
    }
  }

  function accessNote(s) {
    const notes = [];
    if (s.appFailed) notes.push('Could not load permissions for ' + clientName(s.appId) + '. Refresh to try again.');
    if (!s.peer.history_eligible && !s.peer.recording_eligible) {
      notes.push('Only the service operator can enable reading for this conversation.');
    } else if (isSupergroup(s.peer)) {
      if (!s.peer.history_eligible) notes.push('The service operator restricts Telegram history for this group. Recorded changes are available.');
      if (!s.peer.recording_eligible) notes.push('The service operator restricts recording for this group.');
    }
    if (s.browser && storedBrowserRead(s.peer, s.browser) && !isGranted(s.peer, s.browser)) {
      notes.push('This browser retains a permission restricted by the service operator. You can remove that saved permission.');
    }
    if (s.peer.history_eligible && [s.browser, s.app].some(grant => grant?.read.kind === 'all_joined')) {
      notes.push('The all-channels grant covers direct API access. To select specific channels for MCP access, change this grant in Account settings.');
    }
    if (s.peer.recording_eligible && s.recordings && el('record-peer').disabled && !el('record-peer').checked) {
      notes.push('The recording limit is 20 groups. Remove a group in Account settings to start another recording.');
    }
    status('access-note', notes.join(' '));
  }

  function select(peer, notice = '') {
    clearSelection();
    const s = selected = { peer, request: new AbortController(), posts: new Map() };
    lastPeer = peer.peer_ref;
    for (const [i, id] of [...peers.keys()].entries()) {
      el('source-list').children[i].setAttribute('aria-pressed', String(id === peer.peer_ref));
    }
    el('feed-title').textContent = peer.name;
    const kind = { chat: 'Basic group', supergroup: 'Supergroup', channel: 'Broadcast channel' }[peer.peer_ref.split(':')[0]];
    el('peer-detail').textContent = kind + ' · ' + peer.peer_ref;
    const browser = account().client_id;
    el('browser-detail').textContent = browser;
    el('browser-name').textContent = clientName(browser);
    const apps = clients.filter(client => client.id !== browser);
    for (const id of ['application', 'application-label', 'app-choice', 'application-detail-row']) el(id).hidden = !apps.length;
    for (const app of apps) {
      const option = node('option', app.name || app.id);
      option.value = app.id;
      el('application').append(option);
    }
    el('app-journal-choice').hidden = !apps.length || !isSupergroup(peer);
    el('application').value = apps.find(app => app.id === preferredApp)?.id || apps[0]?.id || '';
    el('technical').hidden = false;
    el('choices').disabled = false;
    el('record-choice').hidden = !peer.recording_eligible;
    el('record-peer').checked = false;
    status('save-status', notice || (pendingNotice?.peer === peer.peer_ref ? pendingNotice.text : ''));
    pendingNotice = undefined;
    el('refresh-messages').hidden = false;
    status('feed-status', !peer.history_eligible && !peer.recording_eligible
      ? 'This conversation is excluded by the service operator. Ask the operator to allow access.' : 'Checking access…');
    loadApplication(s);
    loadAccess(s);
  }

  async function loadAccess(s) {
    try {
      const [browser, recordings] = await Promise.all([
        loadGrant(s, account().client_id),
        !s.peer.peer_ref.startsWith('channel:') ? api('/v1/account/recordings', 'GET', undefined, s.request.signal) : undefined,
      ]);
      if (selected !== s || !browser || (recordings && !generationMatches(recordings))) return;
      if (!s.peer.peer_ref.startsWith('channel:') && (!Number.isSafeInteger(recordings?.revision) || recordings.revision < 0 || !Array.isArray(recordings.group_refs))) {
        throw new Error('Invalid recording selection');
      }
      Object.assign(s, { browser, recordings });
      const recording = recordings?.group_refs.includes(s.peer.peer_ref);
      el('record-peer').checked = Boolean(recording);
      el('record-choice').hidden = !s.peer.recording_eligible && !recording;
      el('record-peer').disabled = !recordings || (!recording && (!s.peer.recording_eligible || recordings.group_refs.length >= 20));
      updateBrowser(s);
      const scope = account().scopes.includes('telegram.read');
      el('access-panel').hidden = false;
      accessNote(s);
      editChoices();
      const history = historyGranted(s.peer, browser);
      if (scope && history) s.source = 'history';
      else if (scope && recording && isGranted(s.peer, browser)) s.source = 'journal';
      el('access-panel').open = !s.source;
      if (s.source) return loadMessages(s);
      if (!s.peer.history_eligible && !s.peer.recording_eligible) {
        el('access-panel').open = false;
        status('feed-status', 'This conversation is excluded by the service operator. Ask the operator to allow access.');
        return;
      }
      const actions = [];
      if (!scope) actions.push('Ask the service operator to enable telegram.read for the browser client, then sign in again.');
      if (!history && s.peer.recording_eligible && !recording) actions.push('Choose Start recording new messages to capture future posts.');
      if (scope && !isGranted(s.peer, browser)) actions.push('Enable Read in this browser and save the change to open messages here.');
      status('feed-status', actions.join(' '));
    } catch {
      if (selected === s) status('feed-status', 'Could not check permissions. Refresh to check your account and access again.');
    }
  }

  function messagePath(s, cursor, limit) {
    if (s.source === 'journal') {
      return '/v1/account/groups/' + encodeURIComponent(s.peer.peer_ref) + '/messages?limit=' + limit
        + (cursor ? '&before=' + encodeURIComponent(cursor) : '');
    }
    return '/v1/channels/' + s.peer.peer_ref.split(':')[1] + '/messages?limit=' + limit
      + (cursor ? '&before_id=' + encodeURIComponent(cursor) : '');
  }

  function senderName(s, author) {
    if (author?.display_name) return author.display_name;
    if (author?.username) return '@' + author.username;
    if (s.source === 'history') return s.peer.name;
    if (author?.kind === 'chat') return 'Chat sender';
    if (author?.user_id) return (author.kind === 'bot' ? 'Bot ' : 'User ') + author.user_id;
    return 'Unknown sender';
  }

  function showPosts(s) {
    const posts = [];
    for (const post of s.posts.values()) {
      const entry = node('article', '', 'post');
      const info = node('div', '', 'post-info');
      const name = senderName(s, post.author);
      const monogram = node('span', [...name][0].toUpperCase(), 'monogram');
      monogram.setAttribute('aria-hidden', 'true');
      info.append(node('strong', name));
      const timestamp = post.posted_at || post.timestamp || post.edited_at;
      if (timestamp) {
        const time = node('time', datetime.format(new Date(timestamp)) + ' UTC');
        time.dateTime = timestamp;
        info.append(time);
      }
      const content = node('div');
      content.append(info);
      if (post.text) content.append(node('p', post.text));
      if (post.has_media) content.append(node('small', (post.media_type || 'Media').replaceAll('_', ' ')));
      if (post.edited_at) content.append(node('small', 'Edited'));
      entry.append(monogram, content);
      posts.push(entry);
    }
    el('posts').replaceChildren(...posts);
  }

  function rangeText(page, s) {
    if (s.source === 'history') return 'Telegram history · Newest first';
    const parts = ['Recorded messages.'];
    if (page.recording_started_at) parts.push('Recording started ' + datetime.format(new Date(page.recording_started_at)) + ' UTC.');
    else parts.push('The original recording start time is unavailable.');
    if (page.retained_from) parts.push('Retained changes from ' + datetime.format(new Date(page.retained_from)) + ' UTC.');
    if (s.gap) parts.push('There is a gap in the recorded changes.');
    return parts.join(' ');
  }

  function accessLost(s, text) {
    clearMessages();
    s.source = undefined;
    s.browser = undefined;
    s.review = undefined;
    s.denied = true;
    el('access-panel').hidden = el('review').hidden = true;
    status('feed-status', text);
  }

  function schedulePoll(s) {
    clearTimeout(pollTimer);
    pollTimer = setTimeout(() => { if (selected === s && s.source) loadMessages(s, 'check'); }, 30000);
  }

  async function loadMessages(s, mode = 'refresh') {
    clearTimeout(pollTimer);
    readRequest?.abort();
    const request = readRequest = new AbortController();
    const append = mode === 'older';
    const checking = mode === 'check';
    const probe = checking && s.source === 'history' && s.posts.size > 0;
    const attemptedCursor = append ? s.before : undefined;
    el('older').disabled = true;
    if (!checking) status('feed-status', 'Loading messages…');
    try {
      const page = await api(messagePath(s, attemptedCursor, probe ? 1 : 20), 'GET', undefined, request.signal);
      if (request !== readRequest || s !== selected) return;
      if (page.readVersion !== s.browser.generation + ':' + s.browser.revision) {
        invalidateDirectory('The account or browser permissions changed. Reload conversations to check access.');
        return;
      }
      if (probe || (checking && page.projection_version && page.projection_version === s.projectionVersion)) return;
      if (append && page.projection_version && s.projectionVersion !== page.projection_version) {
        return loadMessages(s);
      }
      if (!append) {
        s.projectionVersion = page.projection_version;
        s.posts.clear();
        s.gap = false;
      }
      for (const post of page.messages) {
        if (s.source === 'journal') s.posts.set(post.message_id, post);
        else if (post.channel_id === s.peer.peer_ref.split(':')[1]) s.posts.set(post.id, post);
      }
      s.gap ||= page.has_gap;
      const incomplete = page.timed_out || page.partial;
      s.before = page.next_cursor || page.next_before_id || (incomplete ? attemptedCursor : undefined);
      el('older').textContent = incomplete && s.before ? 'Retry loading older messages' : 'Load older messages';
      status('feed-summary', rangeText(page, s));
      let note = '';
      if (incomplete) note = 'Telegram returned an incomplete page. Refresh or continue loading messages.';
      else if (!s.posts.size) note = s.source === 'journal' && !page.has_changes && !s.gap
        ? 'Waiting for the first new message' : 'No messages in the available range.';
      status('feed-status', note);
      showPosts(s);
      el('older').hidden = !s.before;
    } catch (error) {
      if (request !== readRequest || selected !== s) return;
      if ([401, 403, 404].includes(error.status)) {
        accessLost(s, 'Access changed. Refresh to check the browser permission, recording selection and Telegram membership.');
      } else if (error.status === 410) {
        clearMessages();
        status('feed-status', 'The retained recording range changed. Refresh to load the latest messages.');
      } else {
        if (!append) clearMessages();
        status('feed-status', error.status === 504 ? 'Telegram timed out. Refresh to try again.' : 'Could not load messages. Try again.');
      }
    } finally {
      if (readRequest === request) {
        readRequest = undefined;
        el('older').disabled = false;
        if (selected === s && s.source) schedulePoll(s);
      }
    }
  }

  el('older').onclick = () => { if (selected?.before && !el('older').disabled) loadMessages(selected, 'older'); };
  el('refresh-messages').onclick = () => {
    if (!selected || selected.saving) return;
    if (selected.source) {
      if (selected.appFailed) loadApplication(selected);
      loadMessages(selected);
    }
    else if (selected.denied) open();
    else select(selected.peer);
  };
  el('record-peer').onchange = editChoices;
  el('remove-restricted').onchange = () => {
    if (el('remove-restricted').checked) el('browser-read').checked = false;
    editChoices();
  };
  el('app-journal').onchange = () => {
    if (el('app-journal').checked && !el('record-peer').disabled) el('record-peer').checked = true;
    editChoices();
  };
  for (const id of ['browser-read', 'app-read']) {
    el(id).onchange = () => {
      if (id === 'browser-read' && el(id).checked) el('remove-restricted').checked = false;
      if (el(id).checked && selected?.peer.recording_eligible && !selected.peer.history_eligible && !el('record-peer').disabled) {
        el('record-peer').checked = true;
      }
      editChoices();
    };
  }
  el('application').onchange = () => { if (selected && !selected.saving) loadApplication(selected); };

  el('review-changes').onclick = () => {
    const s = selected;
    if (!s || s.saving || el('review-changes').disabled) return;
    s.review = changes(s);
    if (!s.review.length) return;
    el('review-list').replaceChildren(...s.review.map(step => node('li', step.label)));
    el('choices').hidden = true;
    el('review').hidden = false;
    el('confirm-changes').disabled = el('cancel-changes').disabled = false;
    el('confirm-changes').focus?.();
  };
  el('cancel-changes').onclick = editChoices;
  function lockSave(s, busy) {
    s.saving = busy;
    el('source-list').inert = el('search-form').inert = busy;
    el('more-sources').disabled = el('refresh-messages').disabled = busy;
    el('confirm-changes').disabled = el('cancel-changes').disabled = busy;
    onSaving?.(busy);
  }

  el('confirm-changes').onclick = async () => {
    const s = selected;
    if (!s?.review?.length || s.saving) return;
    // A directory page requested before confirmation cannot supersede an approved save.
    listRequest?.abort();
    listRequest = undefined;
    lockSave(s, true);
    clearMessages();
    status('feed-status', 'Saving changes…');
    const saved = [];
    try {
      for (const step of s.review) {
        await api(step.url, 'PUT', step.body, s.request.signal);
        if (s !== selected) return;
        saved.push(step.label);
      }
      lockSave(s, false);
      finishSave(s, 'Changes saved.');
    } catch {
      if (s !== selected) return;
      lockSave(s, false);
      const report = saved.length ? 'Already saved — ' + saved.join('. ') + '. ' : '';
      finishSave(s, report + 'Could not confirm every change. Review the latest settings before saving again.');
    }
  };

  function finishSave(s, text) {
    if (root.hidden) {
      pendingNotice = { peer: s.peer.peer_ref, text };
      close();
    } else select(s.peer, text);
  }

  function open() {
    if (selected?.saving) {
      root.hidden = false;
      return;
    }
    close();
    root.hidden = false;
    el('search').value = query;
    return loadDirectory();
  }
  return { open, close, reset, get saving() { return Boolean(selected?.saving); } };
}
