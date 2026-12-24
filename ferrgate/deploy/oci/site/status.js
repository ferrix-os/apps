'use strict';
// The page's figures: /metrics.json is fg-status's answer, every number in it
// one a unit of this server counted itself.
const el = id => document.getElementById(id);
const show = (id, value) => { el(id).textContent = value; };
const num = n => n.toLocaleString('en-US');
const sizes = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
function bytes(n) {
  let index = 0;
  while (n >= 1024 && index < sizes.length - 1) { n /= 1024; index++; }
  return n.toLocaleString('en-US', {maximumFractionDigits: 1}) + ' ' + sizes[index];
}
function age(ms) {
  const t = Math.floor(ms / 1000);
  return t >= 86400 ? Math.floor(t / 86400) + 'd ' + Math.floor(t / 3600) % 24 + 'h' :
    [Math.floor(t / 3600), Math.floor(t / 60) % 60, t % 60].map(n => String(n).padStart(2, '0')).join(':');
}
const roles = {net: 'net · network', tls: 'tls · encryption', http: 'http · requests', files: 'files · this page', keys: 'keys · vault'};

const samples = [];
let timer, pending, paused = false;
function plot(ms) {
  samples.push(ms);
  if (samples.length > 60) samples.shift();
  const max = Math.max(...samples, 1);
  const points = samples.map((v, i) => [720 - (samples.length - i - 1) * 12, 100 - 90 * v / max]);
  if (points.length === 1) points.unshift([708, points[0][1]]);
  const line = 'M' + points.join(' L');
  el('area').setAttribute('d', line + ' V110 H' + points[0][0] + ' Z');
  el('line').setAttribute('d', line);
  show('period', samples.length + ' of 60 samples');
  show('peak', 'Peak ' + Math.round(max) + ' ms');
}
function render(m, ms) {
  const whole = n => Number.isSafeInteger(n) && n >= 0;
  if (!whole(m.uptimeMs) || !m.units) throw Error();
  const units = Object.entries(m.units);
  // A figure of a unit that has not been heard is a dash, never a zero.
  const say = (id, n, as = num) => show(id, whole(n) ? as(n) : '—');
  const {net = {}, tls = {}, http = {}, keys = {}} = m.units;
  show('up', age(m.uptimeMs));
  show('lat', Math.round(ms) + ' ms');
  const sum = key => units.length ? units.reduce((all, [, u]) => all + u[key], 0) : undefined;
  say('mem', sum('memory'), bytes);
  say('millis', keys.signed ? keys.millis : undefined, n => num(n) + ' ms');
  say('bytesIn', net.bytesIn, bytes);
  say('bytesOut', net.bytesOut, bytes);
  show('frames', whole(net.framesIn) && whole(net.framesOut) ? num(net.framesIn) + ' / ' + num(net.framesOut) : '—');
  say('open', net.open);
  say('refused', net.refused);
  say('ok', http.ok);
  say('errors', http.errors);
  say('handshakes', tls.handshakes);
  say('tlsFailed', tls.failed);
  say('signed', keys.signed);
  say('keysFailed', keys.failed);
  const table = el('units');
  table.replaceChildren();
  for (const [name, u] of units) {
    const row = table.insertRow();
    for (const text of [roles[name] ?? name, u.live ? 'Running' : 'Silent', age(u.uptimeMs), bytes(u.memory), bytes(u.limit)]) {
      row.insertCell().textContent = text;
    }
  }
  plot(ms);
  el('state').className = 'live';
  show('state', 'Live');
  const wire = {h2: 'HTTP/2', 'http/1.1': 'HTTP/1.1'}[performance.getEntriesByName(new URL('/metrics.json', location.href).href).at(-1)?.nextHopProtocol] ?? 'HTTPS';
  performance.clearResourceTimings();
  show('detail', 'Ferrix · ' + wire + ' · ' + new Date().toLocaleTimeString() + ' · 5 s interval');
}
function clear(status, message) {
  for (const node of document.querySelectorAll('strong, dd')) node.textContent = '—';
  samples.length = 0;
  el('units').replaceChildren();
  for (const id of ['line', 'area']) el(id).removeAttribute('d');
  el('state').className = '';
  show('peak', '—');
  show('period', 'No live samples');
  show('state', status);
  show('detail', message);
}
async function refresh() {
  clearTimeout(timer);
  if (paused || document.hidden || pending) return;
  const start = performance.now();
  const controller = pending = new AbortController();
  const cancel = setTimeout(() => controller.abort(), 4000);
  try {
    const r = await fetch('/metrics.json', {cache: 'no-store', credentials: 'omit', signal: controller.signal});
    if (!r.ok) throw Error();
    const m = await r.json();
    if (!paused && !document.hidden) render(m, performance.now() - start);
  } catch {
    if (!paused && !document.hidden) clear('Unavailable', 'No fresh figures. Retrying in five seconds.');
  } finally {
    pending = null;
    clearTimeout(cancel);
    if (!paused && !document.hidden) timer = setTimeout(refresh, 5000);
  }
}
function resume() {
  if (paused || document.hidden) { pending?.abort(); clearTimeout(timer); clear('Paused', 'Sampling paused'); } else refresh();
}
el('toggle').onclick = () => { paused = !paused; show('toggle', paused ? 'Resume' : 'Pause'); resume(); };
document.addEventListener('visibilitychange', resume);
refresh();
