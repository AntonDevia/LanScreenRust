'use strict';

const $ = (id) => document.getElementById(id);
const params = new URLSearchParams(location.search);
const target = params.get('url');
const embedded = params.has('surface') && typeof window.ipc?.postMessage === 'function';
if (embedded) document.body.classList.add('media-surface');
const screen = $('screen');
const video = $('video');
const elements = { video, system: $('system-audio'), mic: $('mic-audio') };
const running = new Map();
let session;
let active = false;
let finishedSession;
let retryLoop = false;
let resumeOnLive = false;
let needsAnchor = true;
let buffering = true;
let hasPlayed = false;
let desiredBuffer = 1200;
let lastFrames = 0;
let lastDropped = 0;
let lastSample = 0;
let joinedAt = 0;
const resumeMargin = 0.035;

const infoPath = target ? `/proxy/info?url=${encodeURIComponent(target)}` : '/api/info';
const mediaPath = (name) => target ? `/proxy/media/${name}?url=${encodeURIComponent(target)}` : `/media/${name}`;
const local = location.hostname === '127.0.0.1' || location.hostname === 'localhost';
$('back-client').hidden = !local;
$('test-view').hidden = Boolean(target) || local;
const remote = createRemoteControl();

function show(text, revealPlay = false) {
  $('screen-overlay').hidden = false;
  $('screen-message').textContent = text;
  $('play').hidden = !revealPlay;
}

function state(code, text) {
  $('viewer-state').dataset.state = code;
  $('viewer-state').querySelector('span').textContent = text;
}

function stopTrack(name) {
  const track = running.get(name);
  if (!track) return;
  running.delete(name);
  track.abort.abort();
  track.element.pause();
  track.element.removeAttribute('src');
  track.element.load();
  URL.revokeObjectURL(track.url);
}

function startTrack(name) {
  if (running.has(name)) return;
  const element = elements[name];
  const source = new MediaSource();
  const track = { element, source, abort: new AbortController(), url: URL.createObjectURL(source), ready: false };
  running.set(name, track);
  if (name === 'video') {
    needsAnchor = true;
    buffering = true;
    lastSample = 0;
    lastFrames = 0;
    lastDropped = 0;
    $('actual-fps').textContent = '';
  } else {
    element.muted = true;
  }
  element.src = track.url;
  receive(track, name).catch((error) => {
    if (track.abort.signal.aborted || running.get(name) !== track) return;
    stopTrack(name);
    if (name === 'video') {
      holdPlayback('Восстанавливаем соединение…', true);
      if (error.unsupported) {
        stopPlayback();
        show(error.message);
        state('error', 'Кодек недоступен');
      } else {
        show(error.message || 'Восстанавливаем соединение…');
        state('starting', 'Переподключение');
      }
    }
  });
}

function waitEvent(element, success, signal) {
  return new Promise((resolve, reject) => {
    if (signal.aborted) { reject(signal.reason); return; }
    const cleanup = () => {
      element.removeEventListener(success, onSuccess);
      element.removeEventListener('error', onError);
      signal.removeEventListener('abort', onAbort);
    };
    const onSuccess = () => { cleanup(); resolve(); };
    const onError = () => { cleanup(); reject(new Error('Браузер не смог обработать медиаданные.')); };
    const onAbort = () => { cleanup(); reject(signal.reason); };
    element.addEventListener(success, onSuccess, { once: true });
    element.addEventListener('error', onError, { once: true });
    signal.addEventListener('abort', onAbort, { once: true });
  });
}

// A large fMP4 record can span many HTTP reads. Copy each partial payload only once.
class Records {
  header = new Uint8Array(5);
  headerBytes = 0;
  payload = null;
  payloadBytes = 0;

  *read(chunk) {
    let position = 0;
    while (position < chunk.length) {
      if (this.headerBytes < 5) {
        const count = Math.min(5 - this.headerBytes, chunk.length - position);
        this.header.set(chunk.subarray(position, position + count), this.headerBytes);
        this.headerBytes += count;
        position += count;
        if (this.headerBytes < 5) return;
      }
      const size = new DataView(this.header.buffer).getUint32(1);
      if (size > 34 * 1024 * 1024) throw new Error('Некорректный медиапакет.');
      let payload;
      if (!this.payload && chunk.length - position >= size) {
        payload = chunk.subarray(position, position + size);
        position += size;
      } else {
        this.payload ??= new Uint8Array(size);
        const count = Math.min(size - this.payloadBytes, chunk.length - position);
        this.payload.set(chunk.subarray(position, position + count), this.payloadBytes);
        this.payloadBytes += count;
        position += count;
        if (this.payloadBytes < size) return;
        payload = this.payload;
      }
      const type = this.header[0];
      this.headerBytes = 0;
      this.payload = null;
      this.payloadBytes = 0;
      yield { type, payload };
    }
  }
}

async function receive(track, name) {
  const signal = track.abort.signal;
  const opened = track.source.readyState === 'open' ? Promise.resolve() : waitEvent(track.source, 'sourceopen', signal);
  // The media source can be removed while fetch is still waiting for the host.
  opened.catch(() => undefined);
  const response = await fetch(mediaPath(name), { signal, cache: 'no-store' });
  if (!response.ok || !response.body) throw new Error('Ожидаем данные от ведущего…');
  await opened;
  const reader = response.body.getReader();
  try {
    const records = new Records();
    let buffer;
    let blockCounter = 0;
    while (!signal.aborted) {
      const { value, done } = await reader.read();
      if (done) throw new Error('Поток прервался. Ожидаем новое подключение…');
      for (const { type, payload } of records.read(value)) {
        if (type === 0 && !buffer) {
          const header = JSON.parse(new TextDecoder().decode(payload));
          if (!MediaSource.isTypeSupported(header.mime)) {
            const error = new Error(`Браузер не поддерживает кодек ${header.mime}. Проверьте воспроизведение в Edge или Chrome.`);
            error.unsupported = true;
            throw error;
          }
          buffer = track.source.addSourceBuffer(header.mime);
          buffer.timestampOffset = header.offset;
        } else if (type === 1 && buffer) {
          buffer.appendBuffer(payload);
          await waitEvent(buffer, 'updateend', signal);
          track.ready = buffer.buffered.length > 0;
          blockCounter += 1;
          if (blockCounter % 25 === 0 && buffer.buffered.length) {
            const cutoff = track.element.currentTime - 6;
            if (cutoff > buffer.buffered.start(0) + 1) {
              buffer.remove(0, cutoff);
              await waitEvent(buffer, 'updateend', signal);
            }
          }
        } else {
          throw new Error('Неизвестный формат потока.');
        }
      }
    }
  } finally { reader.cancel().catch(() => undefined); }
}

function wantedTracks() {
  if (Array.isArray(session?.audio_tracks)) return ['video', ...session.audio_tracks];
  const names = ['video'];
  if (session?.settings?.system) names.push('system');
  if (session?.settings?.mic) names.push('mic');
  return names;
}

function stopPlayback() {
  remote.release();
  active = false;
  needsAnchor = true;
  buffering = true;
  hasPlayed = false;
  for (const name of running.keys()) stopTrack(name);
  $('disconnect').hidden = true;
  $('enable-audio').hidden = true;
  $('metrics').hidden = true;
  $('latency').textContent = '';
}

function playback() {
  if (typeof MediaSource === 'undefined') {
    show('В этом браузере нет поддержки Media Source. Откройте ссылку в Edge или Chrome.');
    return;
  }
  active = true;
  resumeOnLive = false;
  needsAnchor = true;
  buffering = true;
  hasPlayed = false;
  joinedAt = performance.now();
  $('disconnect').hidden = false;
  state('starting', 'Буферизация');
  show('Заполняем буфер…');
  for (const name of wantedTracks()) startTrack(name);
}

$('play').addEventListener('click', playback);
$('disconnect').addEventListener('click', () => {
  resumeOnLive = false;
  finishedSession = session?.id;
  stopPlayback();
  show('Эфир доступен.', true);
});

function buffered(element) {
  const ranges = element.buffered;
  return Array.from({ length: ranges.length }, (_, i) => ({ start: ranges.start(i), end: ranges.end(i) }));
}

function intersect(left, right) {
  const common = [];
  for (const a of left) {
    for (const b of right) {
      const start = Math.max(a.start, b.start);
      const end = Math.min(a.end, b.end);
      if (end > start) common.push({ start, end });
    }
  }
  return common;
}

function rangeAt(ranges, time) {
  return ranges.find(({ start, end }) => start - .01 <= time && time < end);
}

function holdPlayback(text, showOverlay = false) {
  buffering = true;
  for (const element of Object.values(elements)) element.pause();
  state('starting', 'Буферизация');
  if (!hasPlayed || showOverlay) show(text);
}

function bufferStatus(reserve) {
  const status = buffering ? 'Пополнение буфера' : 'Запас';
  $('latency').textContent = `${status} · ${Math.round(reserve * 1000)} / ${desiredBuffer} мс`;
}

function sharedRanges() {
  let ranges = buffered(video);
  for (const name of wantedTracks().slice(1)) {
    const audio = running.get(name);
    if (!audio?.ready && !session.audio_tracks && performance.now() - joinedAt > 1500) continue;
    if (!audio?.ready) return [];
    ranges = intersect(ranges, buffered(audio.element));
  }
  return ranges;
}

function seek(element, time) {
  if (!element.seeking && Math.abs(element.currentTime - time) > 0.015) element.currentTime = time;
}

function keepSynced() {
  if (!active) return;
  const now = performance.now();
  const ranges = sharedRanges();
  const delay = desiredBuffer / 1000;
  const point = video.currentTime;
  const current = rangeAt(ranges, point);
  const reserve = current ? current.end - point : 0;
  const floor = Math.min(delay * .7, Math.max(.07, Math.min(.25, delay * .25)));
  if (!buffering && (reserve <= floor || video.readyState < 2)) {
    holdPlayback('Пополняем буфер…');
  }
  if (buffering) {
    bufferStatus(needsAnchor ? Math.min(delay, (ranges.at(-1)?.end ?? 0) - (ranges.at(-1)?.start ?? 0)) : reserve);
    if (video.seeking) return;
    if (needsAnchor) {
      const latest = ranges.findLast(({ start, end }) => end - start >= delay + resumeMargin + .02);
      if (!latest) return;
      needsAnchor = false;
      seek(video, latest.end - delay - resumeMargin);
      return;
    }
    if (reserve < delay + resumeMargin - .015) {
      // Only move the playhead if the received timeline has a real gap.
      const next = ranges.find(({ start, end }) => start > point + .015 && end - start >= delay + resumeMargin + .02);
      if ((!current || reserve <= floor) && next) seek(video, next.start + .01);
      return;
    }
    if (video.readyState < 2) return;
    buffering = false;
    video.play().catch(() => undefined);
  }
  for (const name of ['system', 'mic']) {
    const audio = elements[name];
    const track = running.get(name);
    if (!track?.ready) continue;
    const targetTime = video.currentTime;
    const range = rangeAt(buffered(audio), targetTime);
    if (!range || video.paused || video.seeking || targetTime > range.end - .016) {
      audio.pause();
      track.drift = 0;
      continue;
    }
    const difference = audio.currentTime - targetTime;
    track.drift = (track.drift ?? 0) * .85 + difference * .15;
    const justStarted = !audio.paused && track.alignAt && now >= track.alignAt && !audio.seeking;
    if (justStarted) track.alignAt = 0;
    if (audio.paused || (justStarted && Math.abs(difference) > .065) || Math.abs(track.drift) > .17) {
      seek(audio, targetTime);
      if (audio.paused) track.alignAt = now + 200;
      track.drift = 0;
      audio.playbackRate = 1;
    } else {
      // Isolated clock samples can jump under load. Correct sustained drift gradually.
      audio.playbackRate = Math.abs(track.drift) < .045 ? 1 : 1 - Math.max(-.01, Math.min(.01, track.drift * .07));
    }
    audio.muted = false;
    if (audio.paused && $('enable-audio').hidden) {
      audio.play().catch((error) => {
        if (error.name === 'NotAllowedError') $('enable-audio').hidden = false;
      });
    }
  }
  bufferStatus(reserve);
  if (!video.paused && !video.seeking && video.readyState >= 2) {
    hasPlayed = true;
    $('screen-overlay').hidden = true;
    state('live', 'В эфире');
    $('metrics').hidden = false;
    $('resolution').textContent = `${video.videoWidth} × ${video.videoHeight}`;
    const quality = video.getVideoPlaybackQuality?.();
    if (quality && now - lastSample > 1000) {
      const frames = quality.totalVideoFrames - quality.droppedVideoFrames;
      const fps = Math.round((frames - lastFrames) * 1000 / (now - lastSample));
      const dropped = quality.droppedVideoFrames - lastDropped;
      $('actual-fps').textContent = lastSample && (fps > 0 || dropped > 0)
        ? `${Math.max(0, fps)} FPS${dropped > 0 ? ` · пропусков ${dropped}` : ''}` : '';
      lastSample = now;
      lastFrames = frames;
      lastDropped = quality.droppedVideoFrames;
    }
  }
}

async function updateInfo() {
  if (retryLoop) return;
  retryLoop = true;
  try {
    const response = await fetch(infoPath, { signal: AbortSignal.timeout(5700), cache: 'no-store' });
    const info = await response.json();
    if (!response.ok) throw new Error(info.error || 'Устройство не ответило.');
    $('viewer-host').textContent = info.name;
    const previous = session?.id;
    session = info.session;
    const nextBuffer = session?.settings?.buffer_ms ?? 1200;
    $('buffer-value').value = session ? `${nextBuffer} мс` : '—';
    if (previous !== session?.id) {
      resumeOnLive = Boolean(session) && (resumeOnLive || active);
      stopPlayback();
    }
    if (active && nextBuffer !== desiredBuffer) {
      if (nextBuffer < desiredBuffer) needsAnchor = true;
      holdPlayback('Обновляем буфер…');
    }
    desiredBuffer = nextBuffer;
    if (resumeOnLive && session?.state === 'live') playback();
    if (!session) {
      state('idle', 'Ожидание эфира');
      show('Ведущий ещё не запустил трансляцию.');
    } else if (session.state === 'error') {
      stopPlayback();
      state('error', 'Ошибка у ведущего');
      show(session.error || 'Не удалось запустить трансляцию.');
    } else if (session.state === 'starting') {
      state('starting', 'Подготовка эфира');
      show('Ведущий запускает трансляцию…');
    } else if (!active) {
      state('live', 'Эфир доступен');
      if (embedded) playback();
      else show(finishedSession === session.id ? 'Подключение завершено.' : 'Трансляция готова к просмотру.', true);
    }
    if (active && session?.state === 'live') {
      const tracks = wantedTracks();
      for (const name of running.keys()) if (!tracks.includes(name)) stopTrack(name);
      for (const name of tracks) startTrack(name);
    }
    remote.refresh();
  } catch (error) {
    if (!active || !running.get('video')?.ready) {
      state('error', 'Нет соединения');
      show(error.message || 'Не удалось подключиться к ведущему.');
    }
  } finally { retryLoop = false; }
}

function volume(name, id) {
  const slider = $(id);
  const output = $(`${name}-value`);
  const key = `lanplay-volume-${name}`;
  const preview = local && !target;
  if (preview) slider.value = 0;
  else try { slider.value = localStorage.getItem(key) ?? slider.value; } catch {}
  const change = () => {
    const value = Number(slider.value);
    elements[name].volume = value / 100;
    output.value = `${value}%`;
    if (!preview) try { localStorage.setItem(key, slider.value); } catch {}
  };
  slider.addEventListener('input', change);
  change();
}

volume('system', 'volume-system');
volume('mic', 'volume-mic');

$('enable-audio').addEventListener('click', () => {
  $('enable-audio').hidden = true;
  for (const name of ['system', 'mic']) {
    if (running.has(name)) {
      elements[name].muted = false;
      elements[name].play().catch(() => undefined);
    }
  }
});

async function toggleFullscreen() {
  if (embedded) {
    window.ipc.postMessage(JSON.stringify({ action: 'toggle_fullscreen' }));
    return;
  }
  try {
    if (document.fullscreenElement === screen) await document.exitFullscreen();
    else {
      await screen.requestFullscreen();
      screen.focus({ preventScroll: true });
    }
  } catch (error) { $('latency').textContent = error.message; }
}

$('fullscreen').addEventListener('click', toggleFullscreen);
video.addEventListener('dblclick', () => { if (!remote.controlling()) toggleFullscreen(); });
document.addEventListener('keydown', (event) => {
  if (event.repeat || event.altKey || event.ctrlKey || event.metaKey) return;
  if (embedded && event.key === 'Escape' && document.body.classList.contains('video-fullscreen')) {
    event.preventDefault();
    window.ipc.postMessage(JSON.stringify({ action: 'exit_fullscreen' }));
  } else if (!remote.controlling() && event.code === 'KeyF' && (event.target === screen || event.target === video)) {
    event.preventDefault();
    toggleFullscreen();
  }
});

async function outputs() {
  if (!('setSinkId' in elements.system) || !navigator.mediaDevices?.enumerateDevices) return;
  const devices = await navigator.mediaDevices.enumerateDevices();
  const sink = $('sink');
  const selected = sink.value;
  const options = [new Option('По умолчанию', '')];
  for (const device of devices) {
    if (device.kind === 'audiooutput' && device.deviceId && device.deviceId !== 'default') {
      options.push(new Option(device.label || `Аудиовыход ${options.length}`, device.deviceId));
    }
  }
  if (navigator.mediaDevices.selectAudioOutput) options.push(new Option('Выбрать устройство…', 'choose'));
  sink.replaceChildren(...options);
  if (options.some((option) => option.value === selected)) sink.value = selected;
  $('sink-label').hidden = false;
}

$('sink').addEventListener('change', async () => {
  const sink = $('sink');
  try {
    let id = sink.value;
    if (id === 'choose') {
      const device = await navigator.mediaDevices.selectAudioOutput();
      id = device.deviceId;
      await outputs();
      if (![...sink.options].some((option) => option.value === id)) sink.add(new Option(device.label, id));
      sink.value = id;
    }
    await Promise.all(['system', 'mic'].map((name) => elements[name].setSinkId(id)));
  } catch (error) { $('test-result').textContent = error.message; }
});

outputs().catch(() => undefined);
navigator.mediaDevices?.addEventListener('devicechange', () => outputs().catch(() => undefined));

if (embedded) {
  window.nativeFullscreen = (enabled) => {
    document.body.classList.toggle('video-fullscreen', enabled);
    if (enabled) screen.focus({ preventScroll: true });
  };
  window.nativePlayback = (system, mic, sink) => {
    for (const [id, value] of [['volume-system', system], ['volume-mic', mic]]) {
      if ($(id).value !== String(value)) {
        $(id).value = String(value);
        $(id).dispatchEvent(new Event('input'));
      }
    }
    if ($('sink').value !== sink && [...$('sink').options].some((option) => option.value === sink)) {
      $('sink').value = sink;
      $('sink').dispatchEvent(new Event('change'));
    }
  };
  const sendState = () => window.ipc.postMessage(JSON.stringify({
    name: $('viewer-host').textContent,
    state: $('viewer-state').querySelector('span').textContent,
    reserve: $('latency').textContent,
    can_control: remote.available(),
    control: remote.status(),
    requesting: remote.requesting(),
    controlling: remote.controlling(),
    outputs: [...$('sink').options].filter((option) => option.value !== 'choose')
      .map((option) => [option.value, option.textContent]),
  }));
  setInterval(sendState, 250);
}

$('test-view').addEventListener('click', async () => {
  $('test-view').disabled = true;
  $('test-result').textContent = 'Идёт замер скорости…';
  await new Promise((resolve) => setTimeout(resolve, 0));
  const test = async (path, options) => {
    const response = await fetch(path, { ...options, signal: AbortSignal.timeout(10000), cache: 'no-store' });
    if (!response.ok) throw new Error('Замер не завершён. Возможно, ведущий сейчас замеряет другое устройство.');
    return response;
  };
  try {
    let mark = performance.now();
    await (await test('/test/ping')).text();
    const rtt_ms = performance.now() - mark;
    const minBytes = 128 * 1024;
    const size = (speed) => Math.min(16 * 1024 * 1024, Math.max(minBytes, Math.floor(speed * 1e6 / 32)));
    const mbps = (bytes, start) => Math.min(100000, (bytes * 8 / 1000) / Math.max(.1, performance.now() - start));
    const down = async (count) => {
      const start = performance.now();
      const data = await (await test(`/test/download?bytes=${count}`)).arrayBuffer();
      if (data.byteLength !== count) throw new Error('Ведущий вернул неполный тестовый поток.');
      return mbps(data.byteLength, start);
    };
    const up = async (count) => {
      const data = new Uint8Array(count);
      const start = performance.now();
      await test(`/test/upload?bytes=${count}`, { method: 'POST', body: data });
      return mbps(count, start);
    };
    const firstDown = await down(minBytes);
    const download_mbps = size(firstDown) === minBytes ? firstDown : await down(size(firstDown));
    const firstUp = await up(minBytes);
    const upload_mbps = size(firstUp) === minBytes ? firstUp : await up(size(firstUp));
    await test('/test/report', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ upload_mbps, download_mbps, rtt_ms, override_mbps: null }),
    });
    $('test-result').textContent = `От ведущего · ${download_mbps.toFixed(1)} Мбит/с. Результат отправлен ведущему.`;
  } catch (error) { $('test-result').textContent = error.message; }
  finally { $('test-view').disabled = false; }
});

updateInfo();
setInterval(updateInfo, 750);
setInterval(keepSynced, 50);
