'use strict';

function createRemoteControl() {
  const endpoint = target ? '/proxy/control?url=' + encodeURIComponent(target) : '/api/control';
  const button = $('control');
  const status = $('control-status');
  let lease = null;
  let queue = [];
  let busy = false;
  let timer;
  const available = () => Boolean((target || !local) && active && session?.state === 'live' && session.settings.source.type !== 'test');
  const controlling = () => lease?.granted === true;

  function refresh() {
    button.hidden = !available();
    button.textContent = lease ? 'Завершить управление' : 'Управление';
    button.setAttribute('aria-pressed', String(controlling()));
    screen.classList.toggle('controlling', controlling());
  }

  function release(reason = '') {
    if (lease) {
      const { token, id } = lease;
      lease = null;
      clearTimeout(timer);
      queue = [];
      fetch(endpoint, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, keepalive: true,
        body: JSON.stringify({ session: id, token, op: 'release' }),
      }).catch(() => {});
    }
    status.textContent = reason;
    refresh();
  }

  async function send(op) {
    if (!lease || busy) return;
    const current = lease;
    busy = true;
    clearTimeout(timer);
    const events = queue.splice(0, 64);
    try {
      const response = await fetch(endpoint, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        signal: AbortSignal.timeout(2500),
        body: JSON.stringify({ session: current.id, token: current.token, op, events }),
      });
      if (!response.ok) throw new Error();
      const result = await response.json();
      if (current !== lease) return;
      if (result === 'active') {
        if (!current.granted) screen.focus({ preventScroll: true });
        current.granted = true;
        status.textContent = 'Управление · Ctrl+Shift+F12 для выхода';
      } else if (result === 'pending') {
        status.textContent = 'Ожидаем разрешения · ' + current.token.slice(0, 4).toUpperCase();
      } else {
        release(result === 'busy' ? 'Управление занято' : 'Управление завершено');
      }
      refresh();
    } catch {
      if (current === lease) release('Связь с ведущим потеряна');
    } finally {
      busy = false;
      if (lease) {
        const delay = queue.length ? 0 : controlling() ? 1000 : 500;
        timer = setTimeout(() => send(queue.length ? 'input' : 'poll'), delay);
      }
    }
  }

  function toggle() {
    if (lease) return release();
    if (!available() || busy) return;
    const token = Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('');
    lease = { id: session.id, token, granted: false };
    status.textContent = 'Запрашиваем управление…';
    refresh();
    send('request');
  }
  button.addEventListener('click', toggle);
  window.nativeControl = toggle;
  window.releaseControl = () => release();

  function enqueue(event) {
    if (!controlling()) return;
    if (event.type === 'move' && queue.at(-1)?.type === 'move') queue.pop();
    if (queue.length >= 128) return release('Слишком медленное соединение');
    queue.push(event);
    if (!busy) send('input');
  }

  function position(event) {
    const rect = video.getBoundingClientRect();
    const w = video.videoWidth, h = video.videoHeight;
    if (!w || !h) return null;
    const scale = (getComputedStyle(video).objectFit === 'cover' ? Math.max : Math.min)(rect.width / w, rect.height / h);
    return {
      x: (event.clientX - rect.left - rect.width / 2) / (scale * w) + 0.5,
      y: (event.clientY - rect.top - rect.height / 2) / (scale * h) + 0.5,
    };
  }

  for (const type of ['pointermove', 'pointerdown', 'pointerup', 'wheel']) {
    screen.addEventListener(type, event => {
      if (!controlling()) return;
      const pos = position(event);
      if (!pos) return;
      event.preventDefault();
      if (type === 'pointerdown') {
        screen.focus({ preventScroll: true });
        screen.setPointerCapture(event.pointerId);
      }
      if (type === 'wheel') {
        enqueue({ type, ...pos, delta: -Math.sign(event.deltaY) * 120 });
      } else if (type === 'pointermove') {
        enqueue({ type: 'move', ...pos });
      } else {
        enqueue({ type: 'button', ...pos, button: event.button, down: type === 'pointerdown' });
      }
    }, { passive: false });
  }
  screen.addEventListener('contextmenu', event => { if (controlling()) event.preventDefault(); });
  screen.addEventListener('pointercancel', () => enqueue({ type: 'reset' }));
  screen.addEventListener('blur', () => enqueue({ type: 'reset' }));
  window.addEventListener('blur', () => enqueue({ type: 'reset' }));
  window.addEventListener('pagehide', () => release());
  document.addEventListener('visibilitychange', () => { if (document.hidden) release(); });
  for (const type of ['keydown', 'keyup']) {
    window.addEventListener(type, event => {
      if (!controlling() || document.activeElement !== screen) return;
      if (event.code === 'F12' && event.ctrlKey && event.shiftKey) {
        event.preventDefault();
        release();
        return;
      }
      if (event.key === 'Escape' && (document.fullscreenElement || document.body.classList.contains('video-fullscreen'))) {
        release();
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      enqueue({ type: 'key', code: event.code, down: type === 'keydown' });
    }, true);
  }
  return { available, controlling, refresh, release, requesting: () => Boolean(lease), status: () => status.textContent };
}
