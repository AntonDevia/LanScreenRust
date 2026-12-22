'use strict';

const $ = (id) => document.getElementById(id);
let config;
let sources = { monitors: [], windows: [], outputs: [], microphones: [] };
let sourceType = 'monitor';
let peers = [];
let measurements = {};
let session;
let editing = false;
let testing = false;
let lastStatusError = '';
const presetKey = 'lanplay-broadcast-v1';

const number = (id) => Number($(id).value);
const measurementText = (value) => Number(value).toLocaleString('ru', { maximumFractionDigits: 1 });

function message(id, text, error = false) {
  const element = $(id);
  element.textContent = text;
  element.classList.toggle('message-error', error);
}

async function api(url, data) {
  const options = data === undefined ? {} : {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(data),
  };
  const response = await fetch(url, { ...options, signal: AbortSignal.timeout(10500) });
  if (response.status === 204) return null;
  const result = await response.json();
  if (!response.ok) throw new Error(result.error || 'Запрос не выполнен.');
  return result;
}

document.querySelectorAll('[data-panel]').forEach((tab) => tab.addEventListener('click', () => {
  document.querySelectorAll('[data-panel]').forEach((other) => {
    const active = tab === other;
    other.classList.toggle('selected', active);
    other.setAttribute('aria-pressed', String(active));
    $(other.dataset.panel).hidden = !active;
  });
  if (tab.dataset.panel !== 'broadcast') {
    refreshConfig().then(refreshPeers).catch((error) => message('network-message', error.message, true));
  }
}));

function setOptions(select, items, previous) {
  select.replaceChildren(...items.map(([value, name]) => new Option(name, String(value))));
  if ([...select.options].some((option) => option.value === String(previous))) select.value = String(previous);
}

function renderSources(selected = $('source-id').value, monitorIds) {
  const multiple = $('multiple-monitors');
  const previouslyChecked = monitorIds || [...multiple.querySelectorAll('input:checked')].map((checkbox) => Number(checkbox.value));
  const single = sourceType === 'monitor' || sourceType === 'window';
  $('source-choice').hidden = !single;
  multiple.hidden = sourceType !== 'monitors';
  const available = sourceType === 'window' ? sources.windows : sources.monitors;
  setOptions($('source-id'), available.length ? available.map(({ id, name }) => [id, name]) : [['', 'Источники не найдены']], selected);
  $('source-choice').firstChild.textContent = sourceType === 'window' ? 'Выбранное окно' : 'Выбранный монитор';
  multiple.replaceChildren(...sources.monitors.map(({ id, name }) => {
    const label = document.createElement('label');
    const check = document.createElement('input');
    check.type = 'checkbox';
    check.value = id;
    check.checked = previouslyChecked.length === 0 || previouslyChecked.includes(id);
    label.append(check, name);
    return label;
  }));
  const notes = {
    cursor: 'Источник переключается, когда курсор переходит на другой монитор.',
    monitors: 'Выбранные мониторы будут размещены рядом в одном потоке.',
    window: 'Если игры нет в списке, откройте её в оконном или безрамочном режиме.',
    test: 'Тестовое изображение и звуковые тоны для проверки передачи.',
  };
  $('source-note').hidden = !notes[sourceType];
  $('source-note').textContent = notes[sourceType] || '';
}

function selectSource(type, selected, monitorIds) {
  sourceType = type;
  document.querySelectorAll('[data-source]').forEach((choice) => {
    const active = choice.dataset.source === type;
    choice.classList.toggle('selected', active);
    choice.setAttribute('aria-pressed', String(active));
  });
  renderSources(selected, monitorIds);
}

document.querySelectorAll('[data-source]').forEach((choice) => choice.addEventListener('click', () => selectSource(choice.dataset.source)));

async function reloadSources() {
  $('reload').disabled = true;
  try {
    sources = await api('/api/sources');
    renderSources();
    const options = (devices, defaultName) => [['', 'Выключен'], ['default', defaultName], ...devices.map(({ id, name }) => [id, name])];
    setOptions($('output'), options(sources.outputs, 'Основной выход Windows'), $('output').value);
    setOptions($('microphone'), options(sources.microphones, 'Основной микрофон Windows'), $('microphone').value);
    $('audio-note').hidden = !sources.audio_error;
    $('audio-note').textContent = sources.audio_error ? `WASAPI · ${sources.audio_error}` : '';
  } catch (error) {
    message('broadcast-message', error.message, true);
  } finally { $('reload').disabled = false; }
}

$('reload').addEventListener('click', reloadSources);

function readSettings() {
  const source = { type: sourceType };
  if (['window', 'monitor'].includes(sourceType)) {
    source.id = number('source-id');
    if (!source.id) throw new Error('Выберите источник.');
  }
  if (sourceType === 'monitors') {
    source.ids = [...$('multiple-monitors').querySelectorAll('input:checked')].map((check) => Number(check.value));
    if (source.ids.length === 0) throw new Error('Отметьте хотя бы один монитор.');
  }
  return {
    source, height: number('height'), fps: number('fps'), video_mbps: number('video-rate'),
    system_kbps: number('system-rate'), mic_kbps: number('mic-rate'),
    system: $('output').value || null, mic: $('microphone').value || null,
    encoder: $('encoder').value, auto: $('automatic').checked, buffer_ms: number('stream-buffer'),
  };
}

function restoreSettings() {
  try {
    const settings = JSON.parse(localStorage.getItem(presetKey));
    if (!settings) return;
    const fields = {
      height: settings.height, fps: settings.fps, 'video-rate': settings.video_mbps, 'system-rate': settings.system_kbps,
      'mic-rate': settings.mic_kbps, output: settings.system || '', microphone: settings.mic || '', encoder: settings.encoder,
      'stream-buffer': settings.buffer_ms ?? 1200,
    };
    for (const [id, value] of Object.entries(fields)) {
      const field = $(id);
      if (field.tagName !== 'SELECT' || [...field.options].some((option) => option.value === String(value))) field.value = value;
    }
    $('automatic').checked = settings.auto;
    const source = settings.source;
    if (source.type !== 'test' || config?.diagnostics) selectSource(source.type, source.id, source.ids);
  } catch { /* Ignore settings saved by an older build. */ }
}

function budgetNote() {
  const speeds = Object.values(measurements).map((value) => value.override_mbps ?? value.upload_mbps);
  $('budget-note').textContent = !$('automatic').checked ? 'Битрейт и профиль задаются вручную.'
    : speeds.length ? `Самый медленный замер до зрителя · ${measurementText(Math.min(...speeds))} Мбит/с.`
    : 'Результаты появятся после замера в разделе «Сеть».';
}

$('automatic').addEventListener('change', budgetNote);
$('stream-buffer').addEventListener('change', async () => {
  if (session?.state !== 'live' || !$('stream-buffer').reportValidity()) return;
  try { await api('/api/buffer', { buffer_ms: number('stream-buffer') }); }
  catch (error) { message('broadcast-message', error.message, true); }
});

async function refreshConfig() {
  config = await api('/api/config');
  measurements = config.measurements || {};
  const values = config.addresses.map((address) => [address, address]);
  setOptions($('share-url'), values.length ? values : [['', 'Локальный IPv4 не найден']], $('share-url').value);
  $('copy').disabled = values.length === 0;
  document.querySelector('[data-source="test"]').hidden = !config.diagnostics;
  budgetNote();
  renderPeers();
}

$('copy').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText($('share-url').value);
    message('broadcast-message', 'Ссылка скопирована.');
  } catch {
    message('broadcast-message', $('share-url').value);
  }
});

function renderStatus(info) {
  session = info.session;
  const state = session?.state ?? 'idle';
  const status = $('broadcast-state');
  status.dataset.state = state;
  status.querySelector('span').textContent = {
    idle: 'Готов к настройке', starting: 'Запуск захвата', live: 'В эфире', error: 'Ошибка захвата',
  }[state];
  $('stop').hidden = state === 'idle';
  $('start').querySelector('span').textContent = state === 'live' || state === 'starting' ? 'Применить настройки' : 'Начать трансляцию';
  if (editing) return;
  if (state === 'live') {
    const { height, fps, video_mbps } = session.settings;
    const warnings = session.warnings.join(' · ');
    const output = session.encoded_fps == null ? '' : ` · ${session.capture} / ${session.encoder}, на выходе ${Math.round(session.encoded_fps)} FPS`;
    message('broadcast-message', `${height}p · ${fps} FPS · до ${video_mbps} Мбит/с · зрителей: ${session.viewers}${output}${warnings ? ` · ${warnings}` : ''}`, Boolean(warnings));
  } else if (session?.error) {
    lastStatusError = session.error;
    message('broadcast-message', session.error, true);
  } else if (lastStatusError && state === 'starting') {
    lastStatusError = '';
    message('broadcast-message', 'Запуск захвата…');
  }
}

async function updateStatus() {
  try { renderStatus(await api('/api/info')); }
  catch { /* Keep the last known state while the local process is unavailable. */ }
}

$('broadcast-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  $('start').disabled = true;
  editing = true;
  try {
    const settings = readSettings();
    if (!config?.ffmpeg) throw new Error('FFmpeg не найден. Положите ffmpeg.exe рядом с LanScreenRust и перезапустите приложение.');
    if (settings.auto && !testing && !session) {
      try {
        message('broadcast-message', 'Поиск зрителей в локальной сети…');
        await refreshPeers();
        const untested = peers.filter(({ url }) => !measurements[url]);
        for (const peer of untested) {
          message('broadcast-message', `Замер скорости · ${peer.name}`);
          try { await measure(peer.url); }
          catch (error) { message('network-message', `${peer.name} · ${error.message}`, true); }
        }
      } catch (error) { message('network-message', error.message, true); }
    }
    try { localStorage.setItem(presetKey, JSON.stringify(settings)); } catch {}
    const result = await api('/api/start', settings);
    message('broadcast-message', 'Запуск захвата…');
    renderStatus({ session: result });
  } catch (error) {
    message('broadcast-message', error.message, true);
  } finally {
    editing = false;
    $('start').disabled = false;
  }
});

$('stop').addEventListener('click', async () => {
  if (editing) return;
  try {
    await api('/api/stop', {});
    renderStatus({ session: null });
    message('broadcast-message', 'Трансляция завершена.');
  } catch (error) { message('broadcast-message', error.message, true); }
});

function peerCard(peer, watch) {
  const card = document.createElement('article');
  card.className = 'card peer';
  const title = document.createElement('strong');
  title.textContent = peer.name;
  const address = document.createElement('p');
  address.textContent = peer.url;
  const actions = document.createElement('div');
  actions.className = 'peer-actions';
  const button = document.createElement('button');
  button.className = 'button small';
  if (watch) {
    button.textContent = peer.live ? 'Смотреть эфир' : 'Подключиться';
    button.addEventListener('click', () => location.assign(`/watch?url=${encodeURIComponent(peer.url)}`));
  } else {
    button.textContent = 'Замерить';
    button.disabled = testing || !peer.url.startsWith('http://');
    button.addEventListener('click', () => runTests([peer]));
    const value = measurements[peer.url];
    if (value) {
      address.textContent = `${peer.url} · К зрителю ${measurementText(value.upload_mbps)} Мбит/с · обратно ${measurementText(value.download_mbps)} Мбит/с · RTT ${measurementText(value.rtt_ms)} мс`;
      const label = document.createElement('label');
      label.textContent = 'Учесть, Мбит/с';
      const custom = document.createElement('input');
      custom.type = 'number';
      custom.min = '1';
      custom.max = '100000';
      custom.step = 'any';
      custom.placeholder = measurementText(value.upload_mbps);
      custom.value = value.override_mbps ?? '';
      custom.addEventListener('change', async () => {
        if (!custom.reportValidity()) return;
        try {
          measurements[peer.url] = await api('/api/override', { url: peer.url, mbps: custom.value === '' ? null : Number(custom.value) });
          budgetNote();
          message('network-message', 'Результат сохранён.');
        } catch (error) { message('network-message', error.message, true); }
      });
      label.append(custom);
      actions.append(label);
    }
  }
  actions.prepend(button);
  card.append(title, address, actions);
  return card;
}

function renderPeers() {
  const known = new Map(peers.map((peer) => [peer.url, peer]));
  for (const url of Object.keys(measurements)) {
    if (!known.has(url)) known.set(url, { url, name: url.startsWith('http://') ? new URL(url).host : url });
  }
  $('view-peers').replaceChildren(...peers.map((peer) => peerCard(peer, true)));
  $('network-peers').replaceChildren(...[...known.values()].map((peer) => peerCard(peer, false)));
}

async function refreshPeers() {
  $('find-view').disabled = $('find-network').disabled = true;
  try {
    peers = await api('/api/peers');
    renderPeers();
    message('network-message', peers.length ? `Найдено устройств: ${peers.length}.` : 'Устройства с запущенным LanScreenRust пока не найдены. Можно ввести адрес вручную.');
    message('connect-message', peers.length ? '' : 'Устройства с запущенным LanScreenRust пока не найдены.');
  } finally { $('find-view').disabled = $('find-network').disabled = false; }
}

for (const id of ['find-view', 'find-network']) {
  $(id).addEventListener('click', () => refreshConfig().then(refreshPeers).catch((error) => {
    message(id === 'find-view' ? 'connect-message' : 'network-message', error.message, true);
  }));
}

function address(value) {
  const trimmed = value.trim().replace(/^http:\/\//, '').replace(/\/$/, '');
  if (!/^(\d{1,3}\.){3}\d{1,3}:\d{1,5}$/.test(trimmed)) throw new Error('Введите локальный IPv4 и порт.');
  return `http://${trimmed}`;
}

$('connect-form').addEventListener('submit', (event) => {
  event.preventDefault();
  try { location.assign(`/watch?url=${encodeURIComponent(address($('connect-address').value))}`); }
  catch (error) { message('connect-message', error.message, true); }
});

async function measure(url) {
  measurements[url] = await api('/api/measure', { url });
  budgetNote();
  renderPeers();
}

async function runTests(list) {
  if (testing) return;
  if (!list.length) {
    message('network-message', 'Сначала найдите устройства или введите адрес.');
    return;
  }
  testing = true;
  $('measure-all').disabled = true;
  renderPeers();
  const errors = [];
  try {
    for (const { url, name } of list) {
      message('network-message', `Замер скорости · ${name}…`);
      try { await measure(url); }
      catch (error) { errors.push(`${name} · ${error.message}`); }
    }
    message('network-message', errors.length ? errors.join(' / ') : `Замер завершён. Устройств: ${list.length}.`, Boolean(errors.length));
  } finally {
    testing = false;
    $('measure-all').disabled = false;
    renderPeers();
  }
}

$('measure-all').addEventListener('click', async () => {
  try {
    if (!peers.length) await refreshPeers();
    await runTests(peers);
  } catch (error) { message('network-message', error.message, true); }
});

$('measure-form').addEventListener('submit', (event) => {
  event.preventDefault();
  try {
    const url = address($('measure-address').value);
    runTests([{ url, name: url }]);
  } catch (error) { message('network-message', error.message, true); }
});

Promise.all([refreshConfig(), reloadSources()]).then(restoreSettings).catch((error) => message('broadcast-message', error.message, true));
updateStatus();
setInterval(updateStatus, 1000);
