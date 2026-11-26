function createAccountReader(api) {
  const root = document.getElementById('reader');
  const el = id => root.querySelector('#' + id);
  const sourceList = el('source-list');
  const moreSources = el('more-sources');
  const older = el('older');
  const channelLimit = 50;
  const messageLimit = 20;
  const concurrency = 3;
  const dateLabel = new Intl.DateTimeFormat('en-GB', { dateStyle: 'long', timeZone: 'UTC' });
  const timeLabel = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', timeZone: 'UTC' });
  const channels = new Map();
  const selected = new Map();
  let channelOffset = 0;
  let channelTotal;
  let listRequest;
  let readVersion;
  // Only filter IDs survive switching tabs. Freshly authorized pages supply all content.
  let filter;

  function node(tag, className = '', text = '') {
    const item = document.createElement(tag);
    item.className = className;
    item.textContent = text;
    return item;
  }

  function status(id, text) {
    const item = el(id);
    item.textContent = text;
    item.hidden = !text;
  }

  function monogram(name, channelId) {
    const letters = Array.from(name.trim());
    const initials = letters.length <= 2 ? name.trim() : name.trim().split(/\s+/, 2).map(word => Array.from(word)[0]).join('');
    const mark = node('span', /[02468]$/.test(channelId) ? 'monogram teal' : 'monogram', initials.toUpperCase());
    mark.setAttribute('aria-hidden', 'true');
    return mark;
  }

  function postElement(post, name, date) {
    const entry = node('article', 'post');
    entry.dataset.key = `${post.channel_id}/${post.id}`;
    const info = node('div', 'post-info');
    const time = node('time', '', timeLabel.format(date));
    time.dateTime = post.timestamp;
    info.append(node('strong', '', name), time);
    const content = node('div');
    content.append(info);
    if (post.text) content.append(node('p', '', post.text));
    if (post.has_media) {
      const kind = post.media_type.replaceAll('_', ' ');
      const label = kind === 'none' ? 'Media' : kind.charAt(0).toUpperCase() + kind.slice(1);
      content.append(node('small', '', label));
    }
    entry.append(monogram(name, post.channel_id), content);
    return entry;
  }

  function renderFeed() {
    const active = Array.from(selected.values());
    const loading = active.some(source => source.request || source.queued);
    const issues = active.filter(source => source.issue).map(source => `${source.name} ${source.issue}`);
    status('feed-status', issues.join(' '));
    const count = active.length;
    let summary = count === 1 ? '1 channel' : `${count} channels`;
    summary = count ? `${summary} · Newest first · UTC` : 'No channels selected';
    el('feed-summary').textContent = loading ? `${summary} · Loading…` : summary;

    const rows = active.flatMap(source => Array.from(source.messages.values()));
    rows.sort((a, b) => Date.parse(b.timestamp) - Date.parse(a.timestamp)
      || a.channel_id.localeCompare(b.channel_id) || b.id - a.id);
    const list = el('posts');
    list.replaceChildren();
    let day;
    for (const post of rows) {
      const date = new Date(post.timestamp);
      const utcDay = dateLabel.format(date);
      if (utcDay !== day) list.append(node('h3', 'feed-day', utcDay));
      day = utcDay;
      list.append(postElement(post, selected.get(post.channel_id).name, date));
    }
    if (!rows.length) {
      let empty = 'No messages in the selected channels.';
      if (!count) empty = 'Select a channel to see its messages.';
      else if (loading) empty = 'Loading messages…';
      else if (issues.length) empty = 'Messages could not finish loading.';
      if (count || channels.size) list.append(node('p', 'empty', empty));
    }
    older.hidden = !active.some(source => source.more);
    el('feed-foot').hidden = older.hidden;
    older.disabled = loading;
    older.textContent = issues.length ? 'Continue loading messages' : 'Load older messages';
  }

  function close() {
    listRequest?.abort();
    listRequest = undefined;
    for (const source of selected.values()) source.request?.abort();
    channels.clear();
    selected.clear();
    channelOffset = 0;
    channelTotal = undefined;
    readVersion = undefined;
    sourceList.replaceChildren();
    el('posts').replaceChildren();
    el('feed-summary').textContent = '';
    status('source-status', '');
    status('feed-status', '');
    older.hidden = true;
    el('feed-foot').hidden = true;
    moreSources.hidden = true;
    root.hidden = true;
  }

  function reset() {
    filter = undefined;
    close();
  }

  function restartChannelList(message, canReload) {
    reset();
    root.hidden = false;
    status('source-status', message);
    moreSources.textContent = 'Reload channels';
    moreSources.disabled = false;
    moreSources.hidden = !canReload;
  }

  function matchesAccess(page) {
    if (!page.readVersion || (readVersion !== undefined && readVersion !== page.readVersion)) {
      restartChannelList('Reload channels to check the current account and permissions.', true);
      return false;
    }
    readVersion = page.readVersion;
    if (filter?.version !== readVersion) filter = { version: readVersion, ids: new Set() };
    return true;
  }

  function handleAccessChange(error) {
    if (error.status === 401) reset();
    else if (error.status === 403 || error.status === 404) {
      restartChannelList('Channel access is unavailable. Reload the channel list to check your current access.', true);
    } else return false;
    return true;
  }

  async function loadHistory(source) {
    source.queued = false;
    source.request = new AbortController();
    const cursor = source.before ? `&before_id=${source.before}` : '';
    const path = `/v1/channels/${encodeURIComponent(source.id)}/messages?limit=${messageLimit}${cursor}`;
    try {
      const page = await api(path, 'GET', undefined, source.request.signal);
      if (selected.get(source.id) !== source || !matchesAccess(page)) return;
      for (const post of page.messages) {
        if (post.channel_id === source.id) source.messages.set(post.id, post);
      }
      source.issue = '';
      if (page.timed_out) source.issue = 'timed out while loading messages.';
      else if (page.partial) source.issue = 'returned a partial page.';
      // An incomplete page without a continuation can be retried at the same cursor.
      source.more = Boolean(page.next_before_id || source.issue);
      if (page.next_before_id) source.before = page.next_before_id;
    } catch (error) {
      if (selected.get(source.id) !== source || handleAccessChange(error)) return;
      source.issue = error.status === 504 ? 'timed out while loading messages.' : 'could not load messages.';
    } finally {
      source.request = undefined;
      if (selected.get(source.id) === source) pump();
    }
  }

  function pump() {
    const active = Array.from(selected.values());
    let slots = concurrency - active.filter(source => source.request).length;
    for (const source of active) {
      if (slots <= 0) break;
      if (source.queued) {
        slots--;
        void loadHistory(source);
      }
    }
    renderFeed();
  }

  older.onclick = () => {
    if (older.disabled || older.hidden) return;
    for (const source of selected.values()) source.queued = source.more;
    pump();
  };

  function addChannel(channel) {
    const id = channel.channel_id;
    if (channels.has(id)) return;
    const name = channel.name || id;
    channels.set(id, channel);
    const input = node('input');
    input.type = 'checkbox';
    input.value = id;
    function updateSelection() {
      if (channels.get(id) !== channel) return;
      if (input.checked) {
        filter.ids.add(id);
        selected.set(id, { id, name, messages: new Map(), before: null, more: true, queued: true });
      } else {
        filter.ids.delete(id);
        selected.get(id)?.request?.abort();
        selected.delete(id);
      }
    }
    input.checked = filter.ids.has(id);
    if (input.checked) updateSelection();
    input.onchange = () => {
      updateSelection();
      pump();
    };
    const label = node('label', 'source');
    label.append(monogram(name, id), node('span', '', name), input);
    sourceList.append(label);
  }

  async function loadChannels() {
    if (listRequest) return;
    const request = new AbortController();
    listRequest = request;
    moreSources.disabled = true;
    status('source-status', 'Loading channels…');
    try {
      const page = await api(`/v1/channels?offset=${channelOffset}&limit=${channelLimit}`, 'GET', undefined, request.signal);
      if (listRequest !== request || !matchesAccess(page)) return;
      if (channelOffset > 0 && page.total !== channelTotal) {
        const message = page.total ? 'The channel list changed. Reload it to see the current channels.'
          : 'No readable channels are available to your browser client.';
        restartChannelList(message, page.total > 0);
        return;
      }
      channelTotal = page.total;
      for (const channel of page.channels) addChannel(channel);
      channelOffset += page.channels.length;
      moreSources.textContent = 'Load more channels';
      moreSources.hidden = !page.channels.length || channelOffset >= page.total;
      status('source-status', channels.size ? '' : 'No readable channels are available to your browser client.');
      pump();
    } catch (error) {
      if (listRequest !== request || handleAccessChange(error)) return;
      status('source-status', 'Could not load channels.');
      moreSources.textContent = 'Retry loading channels';
      moreSources.hidden = false;
    } finally {
      if (listRequest === request) {
        listRequest = undefined;
        moreSources.disabled = false;
      }
    }
  }

  moreSources.onclick = loadChannels;
  function open() {
    close();
    root.hidden = false;
    return loadChannels();
  }
  return { open, close, reset };
}
