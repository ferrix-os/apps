'use strict';
// The page's figures: fg-status answers /metrics/now.json and
// /metrics/history.json, and every number in them is one a unit of this
// server counted itself.
const el = id => document.getElementById(id);
const show = (id, value) => { el(id).textContent = value; };
const whole = n => Number.isSafeInteger(n) && n >= 0;
const num = n => n.toLocaleString('en-US');
const sizes = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
function bytes(n) {
  let index = 0;
  while (n >= 1024 && index < sizes.length - 1) { n /= 1024; index++; }
  return n.toLocaleString('en-US', {maximumFractionDigits: 1}) + ' ' + sizes[index];
}
const flow = n => bytes(Math.round(n)) + '/s';
const percent = n => n.toFixed(n < 10 ? 2 : 1) + '%';
const millis = n => (n < 10 ? n.toFixed(1) : num(Math.round(n))) + ' ms';
const few = n => n.toLocaleString('en-US', {maximumFractionDigits: n < 10 ? 2 : 0});
function age(ms) {
  const t = Math.floor(ms / 1000);
  return t >= 86400 ? Math.floor(t / 86400) + 'd ' + Math.floor(t / 3600) % 24 + 'h' :
    [Math.floor(t / 3600), Math.floor(t / 60) % 60, t % 60].map(n => String(n).padStart(2, '0')).join(':');
}
const roles = {net: 'net · network', tls: 'tls · encryption', quic: 'quic · HTTP/3', http: 'http · requests', files: 'files · this page', keys: 'keys · vault', status: 'status · these figures'};

// A line over `points`, [x, y] each, y null where there is no value: from the
// first x to the last, from zero to the peak.
function draw(id, points, as, from) {
  const known = points.filter(([, y]) => y !== null);
  if (known.length < 2) return;
  const first = points[0][0], span = points.at(-1)[0] - first || 1;
  const peak = Math.max(...known.map(([, y]) => y));
  const place = ([x, y]) => [(720 * (x - first) / span).toFixed(1), (100 - 90 * y / (peak || 1)).toFixed(1)];
  const line = 'M' + known.map(place).join(' L');
  el(id + '-line').setAttribute('d', line);
  el(id + '-area').setAttribute('d', line + ' V100 H' + place(known[0])[0] + ' Z');
  show(id + '-now', as(known.at(-1)[1]));
  show(id + '-peak', 'Peak ' + as(peak));
  show(id + '-from', from);
}

const rtts = [];
let history, last, timer, pending, paused = false, polls = 0;

// What the history holds, as what happened between two of its moments.
function drawHistory() {
  if (el('tcpLatest') && Array.isArray(history?.tcpEvents)) {
    const events = history.tcpEvents;
    const [at, n] = events.at(-1) ?? [];
    show('tcpLatest', !events.length ? 'None recorded' : n ? num(n) + ' unaccounted' : 'Recovered');
    show('tcpAt', whole(at) ? age(at) : '—');
    show('tcpEventCounts', num(events.length) + ' / ' + num(history.tcpEventsOverwritten));
  }
  if (!history || history.rows.length < 3) return;
  const at = name => history.columns.indexOf(name);
  const from = age(history.rows.at(-1)[0] - history.rows[0][0]) + ' ago';
  const line = (id, as, value) => draw(id, history.rows.slice(1).map((row, i) => [row[0], value(row, history.rows[i])]), as, from);
  // A counter that went back is a unit that started again.
  const grown = (row, was, name) => row[at(name)] >= was[at(name)] ? row[at(name)] - was[at(name)] : null;
  const per = (name, ms) => (row, was) => {
    const more = grown(row, was, name);
    return more === null ? null : more * ms / (row[0] - was[0]);
  };
  line('h-memory', bytes, row => row[at('memory')]);
  for (const [id, key, format] of [['h-net-memory', 'netMemory', bytes], ['h-streams', 'tcpStreams', num], ['h-unaccounted', 'tcpUnaccounted', num]]) {
    const column = at(key);
    if (column < 0 || !el(id + '-line')) continue;
    line(id, format, row => whole(row[column]) ? row[column] : null);
    if (!whole(history.rows.at(-1)[column])) show(id + '-now', '—');
  }
  line('h-awake', percent, per('awakeMs', 100));
  line('h-out', flow, per('bytesOut', 1000));
  line('h-visits', n => few(n) + '/min', per('visits', 60000));
  line('h-replies', n => few(n) + '/min', per('replies', 60000));
  line('h-sign', millis, (row, was) => {
    const signed = grown(row, was, 'signed'), took = grown(row, was, 'signMs');
    return signed && took !== null ? took / signed : null;
  });
}
function render(m, ms) {
  if (!whole(m.uptimeMs) || !m.units) throw Error();
  const units = Object.entries(m.units);
  // A figure of a unit that has not been heard is a dash, never a zero.
  const say = (id, n, as = num) => show(id, whole(n) ? as(n) : '—');
  const pair = (id, a, b, as = num) => show(id, whole(a) && whole(b) ? as(a) + ' / ' + as(b) : '—');
  const {net = {}, tls = {}, quic = {}, http = {}, files = {}, keys = {}, status = {}} = m.units;
  const sum = (key, of = units) => of.reduce((all, [, u]) => all + (u[key] ?? 0), 0);
  // Since the sample before, where the same start of the service made both.
  const seconds = last && last.units.net?.start === net.start ? (m.uptimeMs - last.uptimeMs) / 1000 : 0;
  const rate = (unit, key) => {
    const more = seconds > 0 ? m.units[unit]?.[key] - last.units[unit]?.[key] : NaN;
    return more >= 0 ? more / seconds : NaN;
  };
  const maybe = (n, as) => Number.isNaN(n) ? '—' : as(n);
  show('up', age(m.uptimeMs));
  show('since', 'Since ' + new Date(Date.now() - m.uptimeMs).toLocaleString([], {dateStyle: 'medium', timeStyle: 'short'}));
  show('lat', Math.round(ms) + ' ms');
  say('mem', sum('memory'), bytes);
  show('limit', 'of ' + bytes(sum('limit')) + ' allowed');
  const awake = units.reduce((all, [name]) => all + (rate(name, 'awakeMs') || 0), 0) / 10;
  show('awake', seconds > 0 ? percent(awake) : percent(100 * sum('awakeMs') / Math.max(1, net.uptimeMs)));
  show('awake-sub', seconds > 0 ? 'Of one processor, last ' + Math.round(seconds) + ' s' : 'Of one processor, on average');
  say('visits', (tls.handshakes ?? 0) + (quic.connections ?? 0));
  say('limitedRequests', (http.limitedRequests ?? 0) + (quic.limitedRequests ?? 0));
  say('limitedConnections', (tls.limited ?? 0) + (quic.limited ?? 0));
  say('replies', (http.ok ?? 0) + (http.errors ?? 0) + (quic.ok ?? 0) + (quic.errors ?? 0));
  say('out', net.bytesOut, bytes);
  show('in', 'Received: ' + (whole(net.bytesIn) ? bytes(net.bytesIn) : '—'));
  say('millis', keys.signed ? keys.millis : undefined, millis);

  say('bytesIn', net.bytesIn, bytes);
  say('bytesOut', net.bytesOut, bytes);
  show('flow', maybe(rate('net', 'bytesIn'), flow) + ' / ' + maybe(rate('net', 'bytesOut'), flow));
  pair('frames', net.framesIn, net.framesOut);
  if (el('tcpOwners')) {
    const tcp = net.live ? net : {};
    const owners = [tcp.open, tcp.tcpPending, tcp.tcpClosing];
    show('tcpOwners', owners.every(whole) ? owners.map(num).join(' / ') : '—');
    say('tcpUnaccounted', tcp.tcpUnaccounted);
    say('tcpUnaccountedBytes', tcp.tcpUnaccountedBytes, bytes);
    pair('tcpQueues', tcp.tcpRxQueued, tcp.tcpTxQueued, bytes);
    el('tcpUnaccounted').classList.toggle('retained', tcp.tcpUnaccounted > 0);
  }
  if (el('logQueued')) {
    const lost = unit => unit.live ? unit.logLost : undefined;
    say('logQueued', keys.live ? keys.logQueuedBytes : undefined, bytes);
    pair('logSources', lost(http), lost(quic));
    pair('logDelivery', lost(status), lost(keys));
  }
  for (const key of ['open', 'accepted', 'refused', 'unmatchedTcp', 'backlogFull', 'unboundUdp', 'icmp', 'otherProtocols', 'malformed', 'notOurs']) say(key, net[key]);
  pair('cookies', net.cookies, net.cookiesTaken);
  for (const key of ['open', 'connections', 'ok', 'errors', 'repeated', 'broken', 'noPlace']) say('q-' + key, quic[key]);
  pair('q-datagrams', quic.datagramsIn, quic.datagramsOut);
  for (const key of ['ok', 'client', 'notFound', 'failed', 'unavailable']) say(key, http[key]);
  for (const key of ['sent', 'current', 'missing']) say(key, files[key]);
  say('fileBytes', files.bytes, bytes);
  say('answers', status.answers);
  say('handshakes', tls.handshakes);
  say('resumed', tls.resumed);
  say('tlsFailed', tls.failed);
  say('classical', tls.classical);
  say('unsigned', tls.unsigned);
  say('tlsOther', tls.failed - tls.classical - tls.unsigned);
  for (const key of ['signed', 'limited', 'logins', 'connections']) say(key, keys[key]);
  say('keysFailed', keys.failed);
  const day = s => new Date(s * 1000).toLocaleString([], {dateStyle: 'medium', timeStyle: 'short'});
  if (keys.until) show('until', day(keys.until));
  say('renewals', keys.renewals);
  if (whole(keys.published)) show('published', keys.published ? 'Published ' + day(keys.published) : 'As installed');
  show('signTimes', keys.signed ? [keys.millis, keys.totalMs / keys.signed, keys.slowest].map(n => num(Math.round(n))).join(' / ') + ' ms' : '—');

  const table = el('units');
  table.replaceChildren();
  for (const [name, u] of units) {
    const row = table.insertRow();
    const busy = rate(name, 'awakeMs') / 10;
    for (const text of [roles[name] ?? name, u.live ? 'Running' : 'Silent', age(u.uptimeMs), num(u.start + 1), bytes(u.memory), bytes(u.peak), bytes(u.limit),
      percent(Number.isNaN(busy) ? 100 * u.awakeMs / Math.max(1, u.uptimeMs) : busy), num(u.wakes), num(u.objects), num(u.quotaRefusals)]) {
      row.insertCell().textContent = text;
    }
  }
  last = m;
  rtts.push(ms);
  if (rtts.length > 60) rtts.shift();
  draw('rtt', rtts.map((y, x) => [x - rtts.length + 1, y]), millis, rtts.length + ' samples');
  el('state').className = 'live';
  show('state', 'Live');
  const seen = performance.getEntriesByType('resource').filter(entry => entry.name.endsWith('/metrics/now.json')).at(-1)?.nextHopProtocol;
  const wire = {h3: 'HTTP/3', h2: 'HTTP/2', 'http/1.1': 'HTTP/1.1'}[seen] ?? 'HTTPS';
  performance.clearResourceTimings();
  show('wire', wire);
  show('detail', 'Ferrix · ' + wire + ' · ' + new Date().toLocaleTimeString() + ' · 5 s interval');
}
function clear(status, message) {
  for (const node of document.querySelectorAll('strong, dd[id]')) node.textContent = '—';
  rtts.length = 0;
  last = undefined;
  el('units').replaceChildren();
  el('state').className = '';
  show('state', status);
  show('detail', message);
}
async function ask(name, signal) {
  const r = await fetch('/metrics/' + name, {cache: 'no-store', credentials: 'omit', signal});
  if (!r.ok) throw Error();
  return r.json();
}
async function refresh() {
  clearTimeout(timer);
  if (paused || document.hidden || pending) return;
  const controller = pending = new AbortController();
  const cancel = setTimeout(() => controller.abort(), 4000);
  try {
    const start = performance.now();
    const m = await ask('now.json', controller.signal);
    const ms = performance.now() - start;
    if (!paused && !document.hidden) render(m, ms);
    // The lines are over the whole uptime: once a minute is enough.
    if (polls++ % 12 === 0) {
      history = await ask('history.json', controller.signal);
      drawHistory();
    }
  } catch {
    polls = 0;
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
