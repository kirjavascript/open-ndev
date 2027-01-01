'use strict';

const $ = id => document.getElementById(id);
const one = selector => document.querySelector(selector);
const api = '/api/v1/';
const platforms = { wii: 'Wii', gc: 'GameCube' };
const catalog = { library: [], uploads: [] };
let device, job, stream, reconnectTimer, toastTimer;
let online = false, pending = false, uploading = false;
let tab = 'library';

function node(tag, text, cls) {
  const el = document.createElement(tag);
  if (text != null) el.textContent = text;
  if (cls) el.className = cls;
  return el;
}

function icon(id, cls = '') {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS(svg.namespaceURI, 'use');
  use.setAttribute('href', '#' + id);
  svg.setAttribute('class', 'icon ' + cls);
  svg.setAttribute('aria-hidden', 'true');
  svg.append(use);
  return svg;
}

function notice(message, error = false) {
  clearTimeout(toastTimer);
  one('#notice span').textContent = message;
  $('notice').classList.toggle('bad', error);
  $('notice').hidden = false;
  if (!error) toastTimer = setTimeout(() => $('notice').hidden = true, 3600);
}
one('#notice button').onclick = () => $('notice').hidden = true;

async function request(path, body, token) {
  const headers = {};
  if (body !== undefined) {
    headers['X-Ndev'] = '1';
    if (!(body instanceof FormData)) {
      headers['Content-Type'] = 'application/json';
      body = JSON.stringify(body);
    }
  }
  if (token) headers.Authorization = 'Bearer ' + token;
  const response = await fetch(api + path, {
    method: body === undefined ? 'GET' : 'POST', headers, body, cache: 'no-store', redirect: 'error'
  });
  if (response.status === 401) {
    stream?.close();
    clearTimeout(reconnectTimer);
    setOnline(false);
    $('prompt').close();
    if (!$('login').open) $('login').showModal();
  }
  const data = await response.json().catch(() => null);
  if (!response.ok) throw new Error(data?.message || 'HTTP ' + response.status);
  return data;
}

$('login').oncancel = event => event.preventDefault();
one('#login form').onsubmit = async event => {
  event.preventDefault();
  const button = one('#login button');
  button.disabled = true;
  $('login-error').textContent = '';
  try {
    await request('session', {}, $('token').value.trim());
    $('login').close();
    connect();
  } catch (error) {
    $('login-error').textContent = error.message;
    $('token').focus();
  } finally {
    $('token').value = '';
    button.disabled = false;
  }
};

for (const id of ['ios', 'details']) {
  const toggle = $(id + '-toggle');
  toggle.onclick = () => {
    $(id).hidden = !$(id).hidden;
    toggle.setAttribute('aria-expanded', !$(id).hidden);
  };
}

function size(bytes) {
  const n = Math.min(4, Math.floor(Math.log2(Math.max(1, bytes)) / 10));
  return (bytes / 1024 ** n).toFixed(n ? 1 : 0) + ' ' + ['B', 'KiB', 'MiB', 'GiB', 'TiB'][n];
}

function clock() {
  if (device?.started_ms == null) {
    $('elapsed').textContent = '';
    return;
  }
  const seconds = Math.max(0, Math.floor((Date.now() - device.started_ms) / 1000));
  $('elapsed').textContent = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map(value => String(value).padStart(2, '0')).join(':');
}
setInterval(clock, 1000);

const titles = {
  disconnected: 'NDEV disconnected', starting: 'Starting launcher', launcher: 'Ready to launch',
  preparing: 'Preparing build', awaiting_confirmation: 'Confirmation required', switching: 'Switching disc',
  serving: 'Running build', returning: 'Returning to launcher'
};

function renderStatus(data) {
  device = data;
  const { state, hardware, run_id, target, timeline, target_metrics } = data;
  $('state').textContent = state.replaceAll('_', ' ');
  $('state').className = 'badge ' + (['launcher', 'serving'].includes(state) ? 'good' : state === 'disconnected' ? 'bad' : 'busy');
  $('run').textContent = run_id == null ? '' : 'Run #' + run_id;
  $('title').textContent = data.title || titles[state];
  $('target').textContent = platforms[target] || (state === 'disconnected' ? 'Check USB and power' : 'NDEV');
  clock();
  $('bridges').textContent = hardware.bridges.join(' · ') || 'None';
  $('menu').textContent = hardware.menu_connected ? 'Connected' : 'Offline';
  const battery = hardware.battery;
  const lastSeen = hardware.menu_connected ? '' : ' (last seen)';
  $('remote').textContent = battery ? 'P' + battery[0] + ' · ' + battery[1] + '/4' + lastSeen : '—';
  $('slots').textContent = hardware.ios.length + ' slots' + lastSeen;
  $('ios').textContent = hardware.ios.length ? hardware.ios.map(slot => 'IOS' + slot).join(' · ') : 'No IOS slots reported';
  $('last-error').textContent = data.last_error;
  $('timeline').replaceChildren(...timeline.map(step => {
    const li = node('li', step.label);
    li.append(node('span', step.ms + ' ms'));
    return li;
  }));
  if (!timeline.length) $('timeline').textContent = 'No milestones yet';
  $('metrics').replaceChildren(...Object.entries(target_metrics).map(([key, value]) => {
    if (key === 'heartbeat_ms') { key = 'heartbeat'; value = time(value); }
    const row = node('div');
    row.append(node('dt', key.replaceAll('_', ' ')), node('dd', typeof value === 'object' ? JSON.stringify(value) : value));
    return row;
  }));
  if (!$('metrics').childElementCount) $('metrics').textContent = 'No telemetry received';
  renderJob(data.job);
}

function active() {
  return job && !job.done;
}

function controls() {
  const busy = !online || pending || uploading || active();
  const serving = device?.state === 'serving' && device.run_id != null;
  $('launcher').disabled = busy || !serving;
  $('reconnect').disabled = busy || device?.state !== 'disconnected';
  $('drop').disabled = !online || uploading || pending;
  one('fieldset').disabled = uploading;
  $('confirm').disabled = $('cancel').disabled = !online || pending;
  for (const button of $('items').querySelectorAll('button')) {
    button.disabled = busy || !(serving || device?.state === 'launcher');
  }
}

function renderJob(next) {
  job = next;
  $('job').hidden = !job || (job.done && !job.error);
  if (!$('job').hidden) {
    $('phase').textContent = 'Job #' + job.id + ' · ' + job.phase.replaceAll('_', ' ');
    $('percent').textContent = job.progress == null ? '' : job.progress + '%';
    $('warning').textContent = job.warning;
    $('failure').textContent = job.error && !device.last_error ? job.error : '';
    const confirm = job.phase === 'awaiting_confirmation' || device.state === 'awaiting_confirmation';
    const reveal = confirm && !job.done && $('confirm').hidden;
    $('confirm').hidden = job.done || !confirm;
    $('cancel').hidden = job.done || !['preparing', 'awaiting_confirmation'].includes(device.state);
    const progress = one('progress');
    progress.hidden = job.done || confirm;
    if (job.progress == null) progress.removeAttribute('value');
    else progress.value = job.progress;
    if (reveal) $('job').scrollIntoView({ block: 'nearest' });
  }
  controls();
}

let watchTimer;
async function watch(id) {
  clearTimeout(watchTimer);
  try {
    const result = await request('jobs/' + id);
    if (job?.id > id) return;
    renderJob(result);
    if (result.done) {
      if (result.error) notice(result.error, true);
      renderStatus(await request('status'));
      return;
    }
    watchTimer = setTimeout(() => watch(id), 1000);
  } catch (error) {
    if (!$('login').open) notice(error.message, true);
  }
}

async function action(path, body = {}) {
  if (pending || !online) return;
  pending = true;
  controls();
  $('notice').hidden = true;
  try {
    const { id } = await request(path, body);
    await watch(id);
  } catch (error) {
    if (!$('login').open) notice(error.message, true);
  } finally {
    pending = false;
    controls();
  }
}

function interrupt(label, summary, proceed) {
  const id = device.run_id;
  $('question').textContent = label + '?';
  $('summary').textContent = summary;
  $('proceed').textContent = label;
  $('proceed').onclick = () => {
    $('prompt').close();
    if (!online || active() || device.run_id !== id || device.state !== 'serving') {
      notice('Run changed. Check device status and try again.', true);
      return;
    }
    proceed(id);
  };
  $('prompt').showModal();
}
$('keep').onclick = () => $('prompt').close();
$('launcher').onclick = () => interrupt('Return to launcher', 'End run #' + device.run_id + (device.title ? ' · ' + device.title : ''), () => action('launcher'));
$('reconnect').onclick = () => action('reconnect');
for (const choice of ['confirm', 'cancel']) {
  $(choice).onclick = () => action('jobs/' + job.id + '/' + choice);
}

function run(item, telemetry = $('telemetry').checked) {
  const body = item.target ? { upload_id: item.id } : { library_id: item.id };
  if (telemetry && (item.target === 'wii' || /^wii (dol|elf)$/i.test(item.kind))) body.telemetry = true;
  if (device.state === 'launcher' && !active()) {
    action('runs', body);
  } else if (device.state === 'serving' && !active() && device.run_id != null) {
    interrupt('Replace run #' + device.run_id, 'Stop ' + (device.title || 'the current build') + ' and launch ' + item.name + '.',
      id => action('runs', { ...body, replace_run_id: id }));
  }
}

function showItems() {
  const query = $('find').value.trim().toLowerCase();
  const rows = catalog[tab].filter(item => item.name.toLowerCase().includes(query)).map(item => {
    const row = node('div', null, 'entry');
    const info = node('div');
    const name = node('b', item.name);
    name.title = item.name;
    const kind = item.kind || platforms[item.target];
    const meta = node('div', kind, 'meta');
    if (item.target) meta.append(node('span', size(item.size)));
    if (item.ios != null || item.missing) {
      meta.append(node('span', 'IOS' + (item.ios ?? '') + (item.missing ? ' missing' : ''), item.missing ? 'bad' : ''));
    }
    if (item.verification) {
      const labels = { verified: 'Verified', failed: 'Failed', unchecked: 'Unchecked' };
      const colors = { verified: 'good', failed: 'bad' };
      meta.append(node('span', labels[item.verification], colors[item.verification]));
    }
    info.append(name, meta);
    const button = node('button');
    button.title = 'Launch ' + item.name;
    button.setAttribute('aria-label', button.title);
    button.append(icon('play'));
    button.onclick = () => run(item);
    const build = item.target || /dol|elf|hbc/i.test(kind);
    const color = /^g/i.test(kind) ? 'gc' : build ? 'build' : '';
    row.append(icon(build ? 'code' : 'disc', 'tile ' + color), info);
    if (item.verification) {
      const verify = node('button', 'Verify');
      verify.setAttribute('aria-label', 'Verify ' + item.name);
      verify.title = kind === 'GC' ? 'Check disc layout and file bounds' : 'Check image integrity';
      verify.onclick = () => action('library/' + encodeURIComponent(item.id) + '/verify');
      row.append(verify);
    }
    row.append(button);
    return row;
  });
  if (!rows.length) rows.push(node('p', query ? 'No matching titles' : tab === 'library' ? 'Library is empty' : 'No uploads yet', 'empty'));
  $('items').replaceChildren(...rows);
  controls();
}

function setItems(key, data) {
  catalog[key] = data;
  $(key).querySelector('span').textContent = data.length;
  if (tab === key) showItems();
}

for (const key of Object.keys(catalog)) {
  $(key).onclick = () => {
    $(tab).setAttribute('aria-pressed', false);
    tab = key;
    $(tab).setAttribute('aria-pressed', true);
    $('find').value = '';
    $('find').placeholder = 'Search ' + tab;
    $('items').scrollTop = 0;
    showItems();
  };
}
$('find').oninput = showItems;

async function upload(files) {
  if ($('drop').disabled || $('prompt').open) return;
  if (files.length !== 1 || !/\.(dol|elf)$/i.test(files[0].name)) {
    notice('Choose one .dol or .elf file.', true);
    return;
  }
  const { state, run_id } = device;
  const launch = !active() && ['launcher', 'serving'].includes(state);
  const target = /\.elf$/i.test(files[0].name) ? 'wii' : /\.gc\.dol$/i.test(files[0].name) ? 'gc' : one('input[name=platform]:checked').value;
  one('input[name=platform][value="' + target + '"]').checked = true;
  const telemetry = $('telemetry').checked;
  const form = new FormData();
  form.append('file', files[0]);
  uploading = true;
  controls();
  $('drop-text').textContent = 'Uploading ' + files[0].name + '…';
  $('browse').hidden = true;
  try {
    const item = await request('uploads?target=' + target, form);
    if (!catalog.uploads.some(upload => upload.id === item.id)) setItems('uploads', [item, ...catalog.uploads]);
    $('uploads').click();
    if (launch && online && !active() && device.state === state && device.run_id === run_id) run(item, telemetry);
    else notice('Uploaded. Launch from Recent uploads when ready.');
  } catch (error) {
    if (!$('login').open) notice(error.message, true);
  } finally {
    uploading = false;
    controls();
    $('drop-text').textContent = 'Drop a .dol or .elf here';
    $('browse').hidden = false;
  }
}
$('drop').onclick = () => $('file').click();
$('file').onchange = () => {
  upload($('file').files);
  $('file').value = '';
};
window.ondragover = event => {
  if (!event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  document.body.classList.add('drag');
};
window.ondragleave = event => {
  if (!event.relatedTarget) document.body.classList.remove('drag');
};
window.ondrop = event => {
  event.preventDefault();
  document.body.classList.remove('drag');
  upload(event.dataTransfer.files);
};

const output = $('output');
let logs = [], frozen = null, following = true, scrollFrame;

function time(at) {
  const date = new Date(at);
  return date.toTimeString().slice(0, 8) + '.' + String(date.getMilliseconds()).padStart(3, '0');
}

function sources(log) {
  for (const key of ['source', 'level']) {
    if (![...$(key).options].some(option => option.value === log[key])) {
      $(key).add(new Option(log[key], log[key]));
    }
  }
}

function matches(log) {
  return (!$('source').value || $('source').value === log.source) && (!$('level').value || $('level').value === log.level)
    && log.message.toLowerCase().includes($('query').value.toLowerCase());
}

function logRow(log) {
  const row = node('div', null, 'line');
  const level = /error|fatal/i.test(log.level) ? 'bad' : /warn/i.test(log.level) ? 'warn' : '';
  const stamp = node('time', time(log.at));
  stamp.title = new Date(log.at).toLocaleString();
  const message = node('div', log.message);
  if (log.run_id != null) message.prepend(node('span', '#' + log.run_id + ' '));
  row.append(stamp, node('b', log.source), node('span', log.level, level), message);
  return row;
}

function drawLogs() {
  const rows = (frozen || logs).filter(matches).map(logRow);
  if (!rows.length) rows.push(node('p', logs.length ? 'No matching logs' : 'Waiting for logs…', 'empty'));
  output.replaceChildren(...rows);
  if (following) output.scrollTop = output.scrollHeight;
}

function appendLog(log) {
  logs.push(log);
  const expired = logs.length > 2000 ? logs.shift() : null;
  if (frozen) return;
  sources(log);
  if (expired && matches(expired)) output.firstElementChild?.remove();
  if (matches(log)) {
    output.querySelector('.empty')?.remove();
    output.append(logRow(log));
    if (following && !scrollFrame) scrollFrame = requestAnimationFrame(() => {
      scrollFrame = null;
      if (following) output.scrollTop = output.scrollHeight;
    });
  } else if (!output.firstElementChild) drawLogs();
}

output.onscroll = () => {
  following = output.scrollHeight - output.clientHeight - output.scrollTop < 10;
  $('follow').hidden = following;
};
$('follow').onclick = () => output.scrollTop = output.scrollHeight;
for (const key of ['source', 'level', 'query']) $(key).oninput = drawLogs;
$('freeze').onclick = () => {
  frozen = frozen ? null : logs.slice();
  $('freeze').title = frozen ? 'Resume logs' : 'Pause logs';
  $('freeze').setAttribute('aria-label', $('freeze').title);
  $('freeze').setAttribute('aria-pressed', !!frozen);
  $('freeze').replaceChildren(icon(frozen ? 'play' : 'pause'));
  if (!frozen) {
    logs.forEach(sources);
    following = true;
    drawLogs();
  }
};

function logText() {
  return (frozen || logs).filter(matches).map(log => [new Date(log.at).toISOString(), log.source, log.level,
    log.run_id == null ? '-' : '#' + log.run_id, log.message].join('\t')).join('\n');
}
$('clipboard').onclick = async () => {
  try {
    if (navigator.clipboard) {
      await navigator.clipboard.writeText(logText());
    } else {
      // The Clipboard API is unavailable over plain HTTP on a LAN.
      const field = node('textarea', logText());
      document.body.append(field);
      try {
        field.select();
        if (!document.execCommand('copy')) throw new Error();
      } finally {
        field.remove();
        $('clipboard').focus();
      }
    }
    notice('Logs copied');
  } catch {
    notice('Clipboard unavailable. Export logs instead.', true);
  }
};
$('export').onclick = () => {
  const link = node('a');
  link.download = 'ndev-' + Date.now() + '.log';
  link.href = URL.createObjectURL(new Blob([logText()], { type: 'text/plain' }));
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
};

let metrics = [];
const charts = document.querySelectorAll('canvas');

function plot(canvas) {
  const ctx = canvas.getContext('2d');
  const w = canvas.clientWidth, h = canvas.clientHeight;
  canvas.width = w * devicePixelRatio;
  canvas.height = h * devicePixelRatio;
  ctx.scale(devicePixelRatio, devicePixelRatio);
  ctx.strokeStyle = '#dce6ed';
  ctx.beginPath();
  for (let y = .5; y < h; y += (h - 1) / 3) {
    ctx.moveTo(0, y);
    ctx.lineTo(w, y);
  }
  ctx.setLineDash([3, 3]);
  ctx.stroke();
  const values = metrics.map(sample => sample[canvas.dataset.key]);
  const last = values.at(-1);
  canvas.parentNode.querySelector('strong').textContent = last == null ? '—' : last.toLocaleString(undefined, { maximumFractionDigits: 2 });
  if (!values.length) return;
  const color = getComputedStyle(canvas).getPropertyValue('--plot').trim();
  const fill = ctx.createLinearGradient(0, 0, 0, h);
  fill.addColorStop(0, color + '40');
  fill.addColorStop(1, color + '05');
  const max = Math.max(.001, ...values);
  const start = metrics[0].at, duration = metrics.at(-1).at - start;
  ctx.setLineDash([]);
  ctx.strokeStyle = color;
  ctx.lineWidth = 2;
  ctx.lineJoin = 'round';
  ctx.beginPath();
  let x, y;
  values.forEach((value, i) => {
    x = duration ? (metrics[i].at - start) / duration * (w - 3) : w - 3;
    y = h - 3 - value / max * (h - 7);
    ctx.lineTo(x, y);
  });
  ctx.stroke();
  if (duration) {
    ctx.lineTo(w - 3, h);
    ctx.lineTo(0, h);
    ctx.fillStyle = fill;
    ctx.fill();
  }
  ctx.beginPath();
  ctx.arc(x, y, 3, 0, 2 * Math.PI);
  ctx.fillStyle = color;
  ctx.fill();
}

function drawMetrics(samples) {
  metrics = samples.slice(-480);
  const latest = metrics.at(-1);
  for (const el of document.querySelectorAll('#totals dd')) {
    const value = latest?.[el.id];
    el.textContent = value == null ? '—' : el.id === 'bytes' ? size(value) : value.toLocaleString();
    el.classList.toggle('bad', el.id === 'errors' && value > 0);
  }
  charts.forEach(plot);
}
new ResizeObserver(() => charts.forEach(plot)).observe($('charts'));
for (const canvas of charts) {
  canvas.onmousemove = event => {
    if (!metrics.length) return;
    const at = metrics[0].at + event.offsetX / canvas.clientWidth * (metrics.at(-1).at - metrics[0].at);
    const sample = metrics.reduce((a, b) => Math.abs(b.at - at) < Math.abs(a.at - at) ? b : a);
    canvas.title = time(sample.at) + ' · ' + sample[canvas.dataset.key];
  };
}

function setOnline(value) {
  online = value;
  $('feed').textContent = online ? 'Live' : 'Offline';
  $('feed').className = online ? 'badge good' : 'badge bad';
  controls();
}

function retry() {
  stream?.close();
  setOnline(false);
  clearTimeout(reconnectTimer);
  if (!$('login').open) reconnectTimer = setTimeout(connect, 2500);
}

function apply(type, data) {
  switch (type) {
    case 'status': renderStatus(data); break;
    case 'library': case 'uploads': setItems(type, data); break;
    case 'log': appendLog(data); break;
    case 'metric': drawMetrics([...metrics, data]); break;
  }
}

async function connect() {
  try {
    renderStatus(await request('status'));
    const events = stream = new EventSource(api + 'events');
    let queue;
    async function sync() {
      // Keep events that arrive between the snapshot reads and their responses.
      setOnline(false);
      const buffer = queue = [];
      try {
        const [state, library, uploads, history, samples] = await Promise.all(
          ['status', 'library', 'uploads', 'logs', 'metrics'].map(path => request(path))
        );
        if (events !== stream || events.readyState === EventSource.CLOSED || queue !== buffer) return;
        renderStatus(state);
        setItems('library', library);
        setItems('uploads', uploads);
        logs = history.slice(-2000);
        if (!frozen) {
          logs.forEach(sources);
          drawLogs();
        }
        drawMetrics(samples);
        queue = null;
        for (const { type, data } of buffer) {
          if (type === 'log' && history.some(row => row.at === data.at && row.source === data.source
            && row.message === data.message && row.level === data.level && row.run_id === data.run_id)) continue;
          if (type === 'metric' && data.at <= samples.at(-1)?.at) continue;
          apply(type, data);
        }
        setOnline(true);
      } catch {
        if (events === stream) retry();
      }
    }
    events.onerror = retry;
    events.onopen = () => setTimeout(() => {
      if (queue === undefined && events.readyState === EventSource.OPEN) sync();
    }, 500);
    events.onmessage = event => {
      const { type, data } = JSON.parse(event.data);
      if (type === 'gap' || type === 'snapshot') sync();
      else if (queue) queue.push({ type, data });
      else apply(type, data);
    };
  } catch (error) {
    if (!$('login').open) {
      if (!device) $('title').textContent = error.message;
      retry();
    }
  }
}
connect();
