'use strict';

const $ = (selector, root = document) => root.querySelector(selector);
const workspace = $('#workspace');
const modal = $('#modal');
const pageSize = 48;
const photoDeleteBatchSize = 800;
const routes = new Map([...document.querySelectorAll('.navigation a')].map(link => [link.hash.slice(1), link]));
const orientations = ['landscape', 'portrait'];
const wakeGrace = 5 * 60 * 1000;
const dateKinds = { once: 'One-off', annual: 'Every year', easter: 'Western Easter', carnival: 'Carnival Tuesday' };
let data;
let photoCatalog;
let photoGrid;
let activePhoto;
let updating;
let noticeTimer;
let wakeTimer;
let dialogTrigger;
let dialogHash;
let photoUpload;
let photoSelection;
let deletingPhotos = false;

function html(value) {
  return String(value ?? '').replace(/[&<>"']/g, char => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[char]);
}

const icon = name => `<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
const badge = text => `<span class="badge">${html(text)}</span>`;
const itemById = (list, id) => list.find(item => String(item.id) === String(id));
const field = (form, name) => form.elements.namedItem(name);
const value = (form, name) => field(form, name).value.trim();
const values = (form, name) => new FormData(form).getAll(name);
const thumbUrl = (id, enhance = false) => `/api/thumb/${encodeURIComponent(id)}${enhance ? '?smart_enhance=true' : ''}`;
const kindLabel = kind => kind === 'cat' ? 'Cat' : 'Person';

async function api(path, options) {
  const response = await fetch(`/api/${path}`, { credentials: 'omit', cache: 'no-store', ...options });
  const contentType = response.headers.get('content-type') || '';
  const result = contentType.includes('application/json') ? await response.json() : null;
  if (!response.ok || result?.error) {
    const error = new Error(result?.error || `The server returned HTTP ${response.status}.`);
    error.status = response.status;
    throw error;
  }
  return result;
}

const action = (op, fields = {}) => api('action', {
  method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ op, ...fields }),
});

async function fetchState() {
  const snapshot = await api('state');
  if (!snapshot?.settings || !['frames', 'photos', 'names', 'themes', 'rules'].every(key => Array.isArray(snapshot[key]))) {
    throw new Error('The server did not send the household workspace.');
  }
  return snapshot;
}

async function readState() {
  applyState(await fetchState());
}

function applyState(snapshot) {
  data = snapshot;
  resetPhotoCatalog(snapshot.photo_total ?? snapshot.photos.length, new Map([[0, snapshot.photos]]));
}

async function start() {
  const status = $('#startup-status');
  const skeleton = $('#startup-skeleton');
  const retry = $('[data-action="start"]', workspace);
  if (retry.getAttribute('aria-disabled') === 'true') return;
  retry.setAttribute('aria-disabled', 'true');
  retry.setAttribute('aria-busy', 'true');
  status.classList.remove('alert');
  status.textContent = 'Opening Stillroom…';
  skeleton.innerHTML = startupSkeleton();
  skeleton.hidden = false;
  try {
    await readState();
  } catch (error) {
    status.classList.add('alert');
    status.textContent = `Can’t open Stillroom: ${error.message}`;
    retry.hidden = false;
    return;
  } finally {
    skeleton.hidden = true;
    retry.removeAttribute('aria-disabled');
    retry.removeAttribute('aria-busy');
  }
  const focus = document.activeElement === retry;
  render();
  if (focus) workspace.focus();
  openLinkedDialog();
  watchUpdates();
}

function startupSkeleton() {
  const { main, subjectId } = route();
  if (main === 'frames') return `<div class="frame-grid">
    <article><div class="frame-screen"></div><div class="skeleton-copy"></div></article></div>`;
  if (main === 'calendar') return `<div class="calendar">${'<div class="rule-card"><div class="skeleton-copy"></div></div>'.repeat(3)}</div>`;
  if (main === 'subjects') return `<div class="subjects">${subjectsSkeleton(subjectId)}</div>`;
  return `<div class="photo-grid"><div class="photo-row">${'<div class="photo-placeholder"></div>'.repeat(8)}</div></div>`;
}

// A reconnect always supplies the current revisions, including work that finished
// between the initial state request and opening the stream.
function watchUpdates() {
  let stream, latest, retry;
  let syncing = false;
  const behind = () => latest && (latest.library > data.library_revision || latest.frames > data.frame_revision);
  const busy = () => updating || photoUpload?.busy || modal.open || $('.single-selection, .matches input:checked, .frame-picture canvas, .frame-help [role="tooltip"]:not([hidden])', workspace);

  async function sync() {
    clearTimeout(retry);
    if (syncing || document.hidden || !behind()) return;
    if (busy()) {
      retry = setTimeout(sync, 500);
      return;
    }
    syncing = true;
    const before = data;
    const hash = location.hash;
    try {
      const snapshot = await fetchState();
      const library = snapshot.library_revision !== before.library_revision;
      const root = library && $('.subjects', workspace);
      const subjects = root && await fetchSubjects();
      // A foreground edit, dialog or navigation always wins over a slow read.
      if (busy() || document.hidden || data !== before || location.hash !== hash || (root && !root.isConnected)) return;
      if (library) applyState(snapshot);
      else data = snapshot;
      refreshFrameWorkspace();
      const focused = document.activeElement;
      const { main } = route();
      if (library && main === 'photos') {
        updatePhotoDetail();
        photoGrid?.schedule();
      }
      if (root) showSubjects(root, subjects);
      if (main === 'calendar') refreshCalendarLists(before);
      if (focused && !focused.isConnected) (replacementControl(focused) || workspace).focus({ preventScroll: true });
    } catch (error) {
      if (error.status === 404 && location.hash === hash && !busy() && $('.subjects', workspace)) {
        location.hash = '#subjects';
        flash('This subject is no longer available.');
      } else {
        flash(`Could not load updates: ${error.message} Retrying…`, true);
      }
    } finally {
      syncing = false;
      if (behind()) retry = setTimeout(sync, 3000);
    }
  }

  function connect() {
    stream?.close();
    if (document.hidden) return;
    stream = new EventSource('/api/updates');
    stream.addEventListener('update', event => {
      latest = JSON.parse(event.data);
      if (latest.pending != null && !photoUpload?.busy && latest.library === data.library_revision) {
        data.analysis_pending = latest.pending;
        updatePhotoDetail();
      }
      sync();
    });
  }
  document.addEventListener('visibilitychange', connect);
  connect();
}

// Dialog parameters belong to the fragment, never to the server's request URL.
function pageHash(hash = location.hash) {
  return hash.split('?')[0] || '#frames';
}

function route() {
  const [main, detail] = pageHash().slice(1).split('/');
  if (main === 'subjects') return { main, subjectId: detail };
  if (main === 'frames') return { main, preview: detail === 'preview' };
  return { main: routes.has(main) ? main : 'frames' };
}

function render({ preservePhotos = true } = {}) {
  if (!data) return;
  const { main, subjectId, preview } = route();
  const position = preservePhotos && main === 'photos' ? photoGrid?.position() : null;
  photoGrid?.destroy();
  photoGrid = undefined;
  for (const [name, link] of routes) {
    if (name === main) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
  document.title = `${routes.get(main).textContent} · Stillroom`;
  $('#tools').innerHTML = tools(main);
  if (main === 'frames') {
    workspace.innerHTML = renderFrames(preview);
    bindFrameHelp(workspace);
  }
  if (main === 'photos') {
    workspace.innerHTML = page('Photos', photoDetail()) + renderPhotos();
    syncPhotoUpload();
    photoGrid = new PhotoGrid($('.photo-grid', workspace), position);
  }
  if (main === 'subjects') {
    workspace.innerHTML = `${subjectId ? '' : page('Subjects')}<div class="subjects">${subjectsSkeleton(subjectId)}</div>`;
    loadSubjects($('.subjects', workspace));
  }
  if (main === 'calendar') {
    const themesOpen = $('.themes', workspace)?.open;
    workspace.innerHTML = renderCalendar();
    if (themesOpen) $('.themes', workspace).open = true;
    const form = $('#settings-form');
    setupSchedule(form, data.settings);
    bindForm(form, () => save('settings', {
      timezone: value(form, 'timezone'), ...readSchedule(form),
    }, 'Household schedule saved.'));
  }
  updateWakeAlerts();
}

function refreshFrameWorkspace() {
  if (route().main !== 'frames') return;
  const focused = document.activeElement;
  render();
  if (focused && !focused.isConnected) (replacementControl(focused) || workspace).focus({ preventScroll: true });
}

function button(label, event, { icon: glyph, primary, compact, plain, danger, id, extra = '' } = {}) {
  const cls = [plain ? 'text-button' : 'button', primary && 'primary', compact && 'compact', danger && 'danger'].filter(Boolean).join(' ');
  return `<button type="button" class="${cls}" data-action="${event}"${id == null ? '' : ` data-id="${html(id)}"`} ${extra}>${glyph ? icon(glyph) : ''}${html(label)}</button>`;
}

function link(label, href, glyph) {
  return `<a class="button" href="${href}">${html(label)}${glyph ? icon(glyph) : ''}</a>`;
}

function tools(main) {
  if (main === 'frames' && data.frames.length) return button('Add frame', 'discover', { icon: 'plus', plain: true });
  return '';
}

function page(title, detail = '') {
  return `<header class="page-head">${detail ? `<p class="caption">${html(detail)}</p>` : ''}<h1>${title}</h1></header>`;
}

function photoCount(count = photoCatalog.total) {
  return `${count} ${count === 1 ? 'photo' : 'photos'}`;
}

function empty(title, description, buttons = '') {
  return `<div class="empty"><h2>${title}</h2><p>${description}</p>${buttons ? `<div class="actions">${buttons}</div>` : ''}</div>`;
}

function formatDate(raw, style = 'date') {
  if (!raw) return '—';
  const date = new Date(raw);
  if (Number.isNaN(date.valueOf())) return String(raw);
  const options = style === 'brief' ? { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }
    : style === 'timestamp' ? { dateStyle: 'medium', timeStyle: 'short' } : { dateStyle: 'long' };
  const dateOnly = typeof raw === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(raw);
  try {
    return new Intl.DateTimeFormat(undefined, {
      ...options, timeZone: dateOnly ? 'UTC' : data?.settings.timezone,
    }).format(date);
  } catch {
    return new Intl.DateTimeFormat(undefined, { ...options, ...(dateOnly && { timeZone: 'UTC' }) }).format(date);
  }
}

function media(id, className = '', delivery) {
  return imageMedia(id == null ? '' : picture(thumbUrl(id, delivery?.smart_enhance), delivery?.crop), className);
}

function imageMedia(image, className) {
  return `<span class="media ${className}">${icon('image')}${image}</span>`;
}

function picture(src, crop, attributes = '') {
  if (!src) return '';
  const { x, y, w, h } = crop || {};
  const cropped = [x, y, w, h].every(Number.isFinite) && x >= 0 && y >= 0 && w > 0 && h > 0
    && x + w <= 1.000001 && y + h <= 1.000001;
  // Scale the upright thumbnail so the normalized rectangle fills its clipping box.
  const clip = cropped ? ` class="cropped-picture" style="--crop-left:${-100 * x / w}%;--crop-top:${-100 * y / h}%;--crop-width:${100 / w}%;--crop-height:${100 / h}%"` : '';
  return `<img src="${html(src)}" alt="" loading="lazy"${clip}${attributes}>`;
}

function frameScreen(panel, image, help = '') {
  const portrait = panel.orientation === 'portrait';
  const canvas285 = Math.min(panel.width, panel.height) === 2160 && Math.max(panel.width, panel.height) === 3060;
  return `<div class="frame-image">
    <div class="frame-screen${portrait ? ' portrait' : ''}${canvas285 ? ' canvas-285' : ''}" style="--panel-aspect:${panelAspect(panel)}"><span class="mat">${imageMedia(image, 'frame-picture')}</span></div>
    ${help}</div>`;
}

function panelAspect({ width, height, orientation }) {
  const portrait = orientation === 'portrait';
  const short = Math.min(width, height), long = Math.max(width, height);
  if (short > 0 && Number.isFinite(long)) return portrait ? short / long : long / short;
  return portrait ? 3 / 4 : 4 / 3;
}

function deliveryPanel(frame, entry) {
  return { width: entry.width ?? frame.width, height: entry.height ?? frame.height, orientation: entry.orientation ?? frame.orientation };
}

function renderFrames(preview = false) {
  if (!data.frames.length) {
    const schedule = scheduleLabel(data.settings, ' · ');
    return `<section class="setup">
      <div class="frame-screen portrait"><div class="mat"><img src="/static/frame-study.svg" alt="" width="480" height="640"></div></div>
      <div><p class="caption">BLOOMIN8 Canvas</p><h1>Add your first frame</h1>
        <p>Wake your Canvas and connect it to the same network as Stillroom. Keep it awake while you pair it.</p>
        <div class="actions">${button('Add frame', 'discover', { icon: 'plus', primary: true })}</div>
        <a href="#photos">Photos <span>${photoCount()}</span>${icon('arrow')}</a>
        <a href="#calendar">Calendar <span>${html(schedule)}</span>${icon('arrow')}</a>
      </div></section>`;
  }
  const current = data.frames.map(currentPicture);
  const next = data.frames.map(nextPicture);
  const picks = data.frames.map(frame => frame.preview?.photo_id).filter(id => id != null);
  const cards = data.frames.map((frame, i) => {
    const shared = picks.filter(id => id === frame.preview?.photo_id).length > 1;
    return frameCard(frame, current[i], next[i], shared);
  });
  return `<section class="frame-gallery${preview ? ' previewing' : ''}">
    <header class="page-head">
      <p class="caption" aria-live="polite"><span>BLOOMIN8 Canvas</span><span>Next scheduled photos · ${html(data.settings.timezone)}</span></p>
      <h1>Frames</h1>
      <button type="button" class="frame-switch" data-action="frame-switch">
        <span aria-hidden="${preview}">${framePrints(next)}<span class="switch-label">Preview${icon('arrow')}</span></span>
        <span aria-hidden="${!preview}"><span class="switch-label">${icon('arrow')}Current</span>${framePrints(current)}</span>
      </button>
    </header>
    <div class="frame-grid">${cards.join('')}</div></section>`;
}

function frameCard(frame, current, next, shared) {
  const { panel, src, crop, label, missing } = current;
  const battery = frame.battery != null && frame.battery >= 0 && frame.battery <= 20
    ? frameHelp(frame, 'battery', icon('battery'), `Low battery · ${frame.battery}%`) : '';
  return `<article>
    <div class="frame-pair">
      ${frameScreen(panel, picture(src, crop, ` data-picture-unavailable="${missing}"`), battery)}
      ${previewImage(frame, next)}
    </div>
    <div>
      <p class="caption"><span>${html(panel.orientation)}<span data-picture-status>${src ? label : missing}</span></span>
        <span>${html(frame.orientation)}<span data-preview-status>${next.src ? '' : 'No new photo'}</span></span></p>
      ${frameTitle(frame)}
      <div class="spread preview-status">
        <p class="help" role="status">${frameWake(frame)}${shared ? '<span class="on-preview"> · Shared pick</span>' : ''}</p>
        ${next.src ? button('Show now', 'frame-show', { id: frame.id, plain: true, extra: `aria-label="Show now on ${html(frame.name)}"` }) : ''}
      </div>
    </div>
  </article>`;
}

function currentPicture(frame) {
  const last = frame.history?.find(item => item.confirmed === true);
  if (last) return {
    panel: deliveryPanel(frame, last), crop: last.crop,
    src: last.photo_id == null ? '' : thumbUrl(last.photo_id, last.smart_enhance),
    label: '', missing: 'Confirmed picture unavailable',
  };
  const src = frame.snapshot ? `/api/frames/${encodeURIComponent(frame.id)}/snapshot` : '';
  return { panel: frame, src, label: 'Last known picture', missing: 'No confirmed display' };
}

function nextPicture(frame) {
  const { photo_id, crop } = frame.preview || {};
  return { panel: frame, src: photo_id == null ? '' : thumbUrl(photo_id, frame.smart_enhance), crop };
}

function framePrints(pictures) {
  const prints = pictures.filter(view => view.src).slice(0, 3);
  if (!prints.length) return '';
  return `<span class="frame-prints" aria-hidden="true">${prints.map(({ panel, src, crop }) =>
    `<span style="--panel-aspect:${panelAspect(panel)}">${imageMedia(picture(src, crop), 'print-photo')}</span>`).join('')}</span>`;
}

function switchFrameView(gallery, preview = false) {
  if (gallery.classList.contains('previewing') === preview) return;
  const control = $('.frame-switch', gallery);
  if (document.activeElement?.matches('.frame-help button, [data-action="frame-show"]')) {
    control.focus({ preventScroll: true });
  }
  gallery.classList.toggle('previewing', preview);
  const [toPreview, toCurrent] = control.children;
  toPreview.setAttribute('aria-hidden', preview);
  toCurrent.setAttribute('aria-hidden', !preview);
  for (const tip of gallery.querySelectorAll('[role="tooltip"]')) tip.hidden = true;
  refreshFramePictures(gallery, preview);
}

function frameTitle(frame) {
  return `<h2><button class="frame-title" data-action="frame-open" data-id="${html(frame.id)}" aria-label="Open ${html(frame.name)} frame">${html(frame.name)}${icon('chevron')}</button></h2>`;
}

function frameWake(frame, full = false) {
  const due = Date.parse(frame.next_wake) + wakeGrace;
  if (!Number.isFinite(due)) return full ? '<div><dt>Next wake</dt><dd>Not scheduled</dd></div>' : 'No wake scheduled';
  const date = formatDate(frame.next_wake, full ? 'timestamp' : 'brief');
  if (full) return `<div data-wake-due="${due}"><dt data-wake-label>Next wake</dt><dd>${html(date)}</dd></div>`;
  return `<span data-wake-due="${due}"><span data-wake-label>Next wake</span><span class="brief-time"> ${html(date)}</span></span>`;
}

function updateWakeAlerts() {
  clearTimeout(wakeTimer);
  const now = Date.now();
  let next = Infinity;
  for (const wake of document.querySelectorAll('#workspace [data-wake-due], #modal[open] [data-wake-due]')) {
    const due = Number(wake.dataset.wakeDue);
    const overdue = now >= due;
    if (wake.classList.contains('frame-warning') !== overdue) {
      wake.classList.toggle('frame-warning', overdue);
      $('[data-wake-label]', wake).textContent = overdue ? 'Wake overdue' : 'Next wake';
    }
    if (!overdue) next = Math.min(next, due);
  }
  if (!document.hidden && Number.isFinite(next)) wakeTimer = setTimeout(updateWakeAlerts, Math.min(next - now, 60_000));
}

function frameFacts(frame) {
  return `<dl class="facts">
    <div><dt>Battery</dt><dd>${frame.battery != null ? `${html(frame.battery)}%` : 'Not reported'}</dd></div>
    <div><dt>Last contact</dt><dd>${frame.last_seen ? html(formatDate(frame.last_seen, 'timestamp')) : 'Not contacted yet'}</dd></div>
    ${frameWake(frame, true)}</dl>
    ${frameHistory(frame)}
    <details><summary>Device details</summary><dl class="facts">
    <div><dt>IP address</dt><dd>${html(frame.host)}</dd></div>
    <div><dt>Resolution</dt><dd>${html(frame.width)} × ${html(frame.height)} px</dd></div>
    <div><dt>Firmware</dt><dd>${html(frame.version || 'Not reported')}</dd></div></dl></details>
    <details><summary>Next photo</summary>${previewImage(frame, nextPicture(frame), 'detail')}</details>`;
}

function previewImage(frame, { src, crop }, context = 'preview') {
  const reason = frame.preview?.reason;
  if (!src) return `<div class="frame-screen"><p class="help">${html(reason || 'No photo is predicted yet.')}</p></div>`;
  const help = frameHelp(frame, `${context}-reason`, '<span aria-hidden="true">?</span>', 'Why this photo?', reason);
  return frameScreen(frame, picture(src, crop), help);
}

function frameHelp(frame, kind, symbol, label, description) {
  const id = `${kind}-${encodeURIComponent(frame.id)}`;
  const describedBy = description ? ` aria-describedby="tip-${id}"` : '';
  return `<div class="frame-help"><button type="button" id="${id}" aria-label="${html(label)}"${describedBy}>${symbol}</button>
    <p role="tooltip" id="tip-${id}" hidden>${html(description ?? label)}</p></div>`;
}

function bindFrameHelp(root) {
  for (const help of root.querySelectorAll('.frame-help')) {
    const trigger = $('button', help);
    const tip = $('[role="tooltip"]', help);
    // A view change can put the other help button under a stationary pointer.
    let hovering = false;
    help.onpointermove = event => {
      if (event.pointerType !== 'mouse' || hovering) return;
      hovering = true;
      tip.hidden = false;
    };
    help.onpointerleave = event => {
      hovering = false;
      if (event.pointerType === 'mouse' && !trigger.matches(':focus-visible')) tip.hidden = true;
    };
    trigger.onfocus = () => {
      if (trigger.matches(':focus-visible')) tip.hidden = false;
    };
    trigger.onblur = () => { tip.hidden = true; };
    trigger.onclick = () => {
      trigger.focus({ preventScroll: true });
      tip.hidden = !tip.hidden;
    };
  }
}

function frameHistory(frame) {
  const list = (frame.history || []).map(entry => {
    const confirmed = entry.confirmed === true;
    const status = confirmed ? 'Confirmed' : entry.confirmed === false ? 'Display failed' : entry.immediate ? 'Uploaded, unconfirmed' : 'Offered';
    const thumb = `<span class="history-image" style="--history-aspect:${panelAspect(deliveryPanel(frame, entry))}">${media(entry.photo_id, 'history-thumb', entry)}</span>`;
    return `<li><div class="history-entry">${thumb}<div>${html(status)}<p class="help">${html(formatDate(entry.offered_at, 'timestamp'))}</p></div></div></li>`;
  }).join('');
  return `<div><h3>Display history</h3>${list ? `<ul class="log">${list}</ul>` : '<p class="muted">No pictures have been offered yet.</p>'}</div>`;
}

function openFrame(frame) {
  linkDialog({ frame: frame.link_id });
  dialog(frame.name, `<div class="stack">
    <div><div class="spread frame-modal-tools"><p class="caption">${html(frame.orientation || 'Canvas')}${frame.smart_enhance ? ' · Smart Enhance' : ''}</p><div class="actions">${button('Sync now', 'frame-sync', { id: frame.id, plain: true })}${button('Edit frame', 'frame-edit', { id: frame.id, plain: true })}</div></div>
    <p class="frame-action-status help" data-frame-sync-status role="status"></p></div>
    <div class="stack" data-frame-facts>${frameFacts(frame)}</div></div>`);
  bindFrameHelp(modal);
  updateWakeAlerts();
}

function frameEditor(frame, candidate) {
  const existing = Boolean(frame);
  linkDialog(existing ? { 'edit-frame': frame.link_id } : 'add-by-ip');
  dialog(existing ? 'Edit frame' : 'Add frame', `<form class="stack">
    ${existing ? '' : '<p class="help">Keep the frame awake and on this network. Registration replaces its current schedule.</p>'}
    <label>IP address<input name="host" autocomplete="off" required placeholder="192.168.1.42" value="${html(frame?.host ?? candidate?.host)}"></label>
    <label>Label<input name="name" required maxlength="120" placeholder="Living room" value="${html(frame?.name ?? candidate?.name)}"></label>
    <fieldset class="orientation"><legend>Orientation</legend>
      ${orientations.map(option => `<label><input type="radio" name="orientation" value="${option}"${option === (frame?.orientation ?? orientations[0]) ? ' checked' : ''}>${option[0].toUpperCase() + option.slice(1)}</label>`).join('')}
    </fieldset>
    <label class="check enhance"><input type="checkbox" name="smart_enhance"${frame?.smart_enhance ? ' checked' : ''}>
      <span>Smart Enhance<br><span class="help">Lift shadows and boost color in darker photos.</span></span>
    </label>
    ${formEnd(existing ? 'Save' : 'Register frame')}
  </form>`);
  const form = $('.dialog-body form', modal);
  const enhance = field(form, 'smart_enhance');
  bindForm(form, () => save(existing ? 'frame_update' : 'frame_add', {
    name: value(form, 'name'), orientation: value(form, 'orientation'),
    id: frame?.id, host: value(form, 'host') === frame?.host ? undefined : value(form, 'host'),
    smart_enhance: enhance.checked === enhance.defaultChecked ? undefined : enhance.checked,
  }, existing ? 'Frame updated.' : 'Frame registered.', { close: true }));
}

function syncFrame(control, frame) {
  const body = control.closest('.dialog-body');
  return runFrameAction(control, 'frame_sync', { id: frame.id }, {
    pending: 'Contacting the frame…', success: 'Frame status synced.', failure: 'Could not sync the frame',
    report(text, failed) {
      if (!modal.open || !body.isConnected) return flash(text, failed);
      const status = $('[data-frame-sync-status]', body);
      status.classList.toggle('is-error', Boolean(failed));
      status.textContent = text;
    },
    refresh() {
      const current = itemById(data.frames, frame.id);
      if (current && modal.open && body.isConnected) {
        const facts = $('[data-frame-facts]', body);
        const sections = [...facts.querySelectorAll('details')].map(section => section.open);
        facts.innerHTML = frameFacts(current);
        facts.querySelectorAll('details').forEach((section, index) => { section.open = sections[index]; });
        bindFrameHelp(facts);
        updateWakeAlerts();
      }
    },
  });
}

function showFrameNow(control, frame) {
  if (frame.preview?.photo_id == null) return;
  return runFrameAction(control, 'frame_show', {
    id: frame.id, photo_id: frame.preview.photo_id, next_wake: frame.next_wake,
    orientation: frame.orientation, crop: frame.preview.crop, smart_enhance: frame.smart_enhance,
  }, {
    pending: 'Uploading to the frame…',
    success: 'Photo uploaded. Display isn’t confirmed. The wake schedule hasn’t changed.',
    failure: 'Could not show the photo now',
  });
}

async function runFrameAction(control, op, fields, { pending, success, failure, refresh, report = flash }) {
  if (updating) return report('Please wait for the current update to finish.', true);
  control.setAttribute('aria-disabled', 'true');
  control.setAttribute('aria-busy', 'true');
  report(pending);
  let status = { text: success };
  try {
    await updateWorkspace(async () => {
      try {
        await action(op, fields);
      } catch (error) {
        if (error.status !== 409) throw error;
        status = { text: error.message, failed: true };
      }
      try {
        // Refresh frame telemetry without replacing the editor or advancing the library's SSE revision.
        const { frames, frame_revision } = await fetchState();
        data = { ...data, frames, frame_revision };
        refreshFrameWorkspace();
        refresh?.();
      } catch (error) {
        status = { text: `${status.text} Could not reload frame status: ${error.message}`, failed: true };
      }
    });
  } catch (error) {
    status = { text: `${failure}: ${error.message}`, failed: true };
  } finally {
    control.removeAttribute('aria-disabled');
    control.removeAttribute('aria-busy');
  }
  report(status.text, status.failed);
}

async function discoverFrames(search = true) {
  linkDialog('add-frame');
  const manual = button('Add by IP', 'frame-add', { icon: 'plus' });
  // Following a shared link must not start a network search.
  if (!search) return dialog('Add frame', `<div class="actions">${button('Search for frames', 'discover')}${manual}</div>`);
  dialog('Add frame', `<div class="stack"><p role="status">Looking for awake frames on your network…</p><div class="actions">${manual}</div></div>`);
  const loadingBody = $('.dialog-body', modal);
  try {
    const response = await action('discover');
    if (!modal.open || !loadingBody.isConnected) return;
    const candidates = Array.isArray(response?.candidates) ? response.candidates : [];
    loadingBody.innerHTML = `<div class="stack">${candidates.length ? `<ul class="frame-candidates">${candidates.map(candidate => {
      const registered = data.frames.some(frame => frame.host === candidate.host);
      return `<li><div><h3>${html(candidate.name || 'Canvas')}</h3><p class="help">${html(candidate.host)}</p></div>${registered ? badge('Registered') : button('Select', 'frame-select', { id: candidate.host, extra: `data-name="${html(candidate.name)}"`, compact: true })}</li>`;
    }).join('')}</ul>` : '<p role="status">No frames found. Wake your frame and try again.</p>'}<div class="actions">${button('Search again', 'discover')}${manual}</div></div>`;
  } catch (error) {
    if (!modal.open || !loadingBody.isConnected) return;
    loadingBody.innerHTML = `<div class="stack"><p class="alert" role="alert">${html(error.message)}</p><div class="actions">${button('Try again', 'discover')}${manual}</div></div>`;
  }
}

function loadingSkeleton(message, layout, content) {
  return `<p class="help loading-status" role="status">${html(message)}</p>
    <div class="skeleton ${layout}" aria-hidden="true">${content}</div>`;
}

const skeletonPortrait = '<span class="portrait-crop"></span>';

function subjectsSkeleton(subjectId) {
  if (subjectId) return loadingSkeleton('Loading subject…', 'subject-detail', `
    <div class="subject-head"><div class="skeleton-copy"></div><div class="actions"><span class="skeleton-line"></span></div></div>
    <div class="section-head"><span class="skeleton-line"></span><span class="skeleton-line"></span></div>
    <div class="appearance-grid crops">${skeletonPortrait.repeat(12)}</div>`);
  const portrait = `<div class="subject">${skeletonPortrait}<span class="skeleton-copy"></span></div>`;
  return loadingSkeleton('Loading subjects…', 'subject-grid', portrait.repeat(12));
}

function photoDetail() {
  const pending = data.analysis_pending;
  return `${photoCatalog.total} total${pending ? ` · ${pending} pending analysis` : ''}`;
}

function updatePhotoDetail() {
  const detail = $('.page-head .caption', workspace);
  if (detail && route().main === 'photos') detail.textContent = photoDetail();
}

function renderPhotos() {
  const tools = photoSelection ? `<div class="photo-tools spread">
    <p id="photo-selection-status" role="status">${photoSelection.ids.size} selected</p>
    <div class="actions">
      ${button('Select all', 'photo-select-all', { plain: true })}
      ${button('Cancel', 'photo-select-cancel', { plain: true })}
      ${button('Delete', 'photo-delete', { plain: true, danger: true, extra: photoSelection.ids.size ? '' : 'disabled' })}
    </div>
  </div>` : `<div class="photo-tools spread">
    <div class="photo-upload">
      ${button('Upload photos', 'photo-upload', { icon: 'plus', plain: true, extra: 'aria-describedby="photo-upload-formats"' })}
      <p class="help" id="photo-upload-formats"><span class="photo-drop-hint">Drop photos here · </span>JPEG, PNG, HEIC, HEIF</p>
    </div>
    ${button('Select', 'photo-select', { plain: true, extra: photoCatalog.total ? '' : 'hidden' })}
  </div>`;
  const uploadFeedback = `<div class="photo-upload-feedback" hidden>
    <progress id="photo-upload-progress" aria-label="Photo upload progress" hidden></progress>
    <p id="photo-upload-status" role="status"></p>
    <details id="photo-upload-errors" hidden><summary>View failed files</summary><ul></ul></details>
  </div>`;
  return `<section id="photo-library" aria-label="Manage photos">
    <div class="photo-toolbar">${tools}<div class="photo-load-error alert" hidden>
      <p role="status">Some photos couldn’t load.</p>${button('Retry', 'photo-retry', { compact: true })}
    </div></div>${uploadFeedback}
    <div class="photo-grid" role="grid" aria-label="All photos"></div>
    <div class="empty photo-empty" hidden><h2>No photos yet</h2></div>
  </section>`;
}

function renderPhotoTile(photo, index) {
  const number = index + 1;
  const title = html(photoTitle(photo, `Photo ${number}`));
  const id = html(photo.id);
  const labels = photo.regions.filter(region => region.labelable && region.label).length;
  const themes = photo.themes.filter(theme => theme.enabled).length;
  const state = photo.excluded ? 'Excluded' : '';
  const counts = state || `${labels ? icon('person') + labels : ''}${themes ? icon('tag') + themes : ''}`;
  const status = state || `${labels} ${labels === 1 ? 'label' : 'labels'}, ${themes} ${themes === 1 ? 'theme' : 'themes'}`;
  const description = `${title}${photo.filename || photo.captured_at ? `, photo ${number}` : ''}. ${status}`;
  const content = `${media(photo.id)}<span class="photo-caption" aria-hidden="true">${title}</span>${counts ? `<span class="photo-status" aria-hidden="true">${counts}</span>` : ''}`;
  const control = `data-photo-index="${index}" tabindex="-1"`;
  if (photoSelection) {
    return `<div class="photo-tile photo-choice" title="${title} · ${status}">${content}
      <input type="checkbox" ${control} data-photo-select="${id}" aria-label="Select ${description}"${photoSelection.ids.has(String(photo.id)) ? ' checked' : ''}${photoSelection.positions.has(String(photo.id)) ? '' : ' disabled'}>
      <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`;
  }
  return `<button type="button" class="photo-tile" ${control} data-action="photo-open" data-id="${id}" aria-label="Open ${description}" title="${title} · ${status}">${content}</button>`;
}

function resetPhotoCatalog(total, pages = new Map()) {
  for (const controller of photoCatalog?.pending.values() || []) controller.abort();
  photoCatalog = { total, pages, pending: new Map(), failed: new Set() };
}

function photoPage(index) {
  return Math.floor(index / pageSize) * pageSize;
}

function requestPhotoPages(needed) {
  const catalog = photoCatalog;
  for (const [offset, controller] of catalog.pending) {
    if (needed.has(offset)) continue;
    catalog.pending.delete(offset);
    controller.abort();
  }
  for (const offset of needed) {
    if (catalog.pages.has(offset)) {
      const page = catalog.pages.get(offset);
      catalog.pages.delete(offset);
      catalog.pages.set(offset, page);
    } else if (!catalog.pending.has(offset) && !catalog.failed.has(offset)) {
      fetchPhotoPage(catalog, offset);
    }
  }
}

async function fetchPhotoPage(catalog, offset) {
  const controller = new AbortController();
  catalog.pending.set(offset, controller);
  try {
    const result = await api(`photos?offset=${offset}`, { signal: controller.signal });
    if (controller.signal.aborted) return;
    const { photos, photo_total: total } = result || {};
    if (!Number.isSafeInteger(total) || total < 0 || !Array.isArray(photos) || photos.length !== Math.max(0, Math.min(pageSize, total - offset))) {
      throw new Error('The server did not send a photo page.');
    }
    if (catalog.total !== total) {
      // Offset pages from different library sizes cannot be safely combined.
      catalog.pending.delete(offset);
      resetPhotoCatalog(total, new Map([[offset, photos]]));
      updatePhotoDetail();
    } else {
      catalog.pages.set(offset, photos);
      if (catalog.pages.size > 8) catalog.pages.delete(catalog.pages.keys().next().value);
    }
  } catch {
    if (controller.signal.aborted) return;
    catalog.failed.add(offset);
  } finally {
    if (!controller.signal.aborted) {
      catalog.pending.delete(offset);
      photoGrid?.schedule();
    }
  }
}

class PhotoGrid {
  constructor(element, position) {
    this.element = element;
    this.library = element.closest('#photo-library');
    this.toolbar = $('.photo-toolbar', this.library);
    this.rows = new Map();
    this.active = 0;
    this.observer = new ResizeObserver(() => this.schedule());
    this.observer.observe(element);
    this.observer.observe(this.toolbar);
    element.addEventListener('keydown', event => this.keydown(event));
    element.addEventListener('focusin', event => {
      if (event.target.dataset.photoIndex != null) this.active = Number(event.target.dataset.photoIndex);
      this.schedule();
    });
    element.addEventListener('focusout', event => {
      if (!element.contains(event.relatedTarget)) this.pendingFocus = undefined;
      this.schedule();
    });
    this.paint(position);
  }

  destroy() {
    this.observer.disconnect();
    cancelAnimationFrame(this.frame);
  }

  schedule() {
    if (!this.frame) this.frame = requestAnimationFrame(() => {
      this.frame = undefined;
      this.paint();
    });
  }

  position() {
    if (!this.total || !this.pitch) return;
    const row = (this.inset() - this.element.getBoundingClientRect().top) / this.pitch;
    if (row > 0) return { index: Math.floor(row) * this.columns, fraction: row % 1 };
  }

  focus(index, scroll = false) {
    if (!this.total) return this.library.querySelector('[data-action="photo-upload"]')?.focus();
    index = Math.max(0, Math.min(index, this.total - 1));
    if (scroll) {
      const top = this.element.getBoundingClientRect().top + Math.floor(index / this.columns) * this.pitch;
      const bottom = top + this.rowHeight;
      if (top < this.inset()) window.scrollBy(0, top - this.inset());
      else if (bottom > window.innerHeight) window.scrollBy(0, Math.min(top - this.inset(), bottom - window.innerHeight));
    }
    this.pendingFocus = index;
    this.paint();
  }

  paint(position) {
    const { element, library, rows } = this;
    const bounds = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    const columns = Number(style.getPropertyValue('--photo-columns'));
    const gap = parseFloat(style.columnGap);
    const rowHeight = (bounds.width - (columns - 1) * gap) / columns * .75;
    const pitch = rowHeight + gap;
    const total = photoCatalog.total;
    const count = Math.ceil(total / columns);
    const columnsChanged = this.columns !== columns;
    const focused = element.contains(document.activeElement) && document.activeElement.dataset.photoIndex;
    const focusedIndex = focused ? Number(focused) : undefined;
    const focus = this.pendingFocus ?? (columnsChanged ? focusedIndex : undefined);
    if (!position && (this.pitch !== pitch || this.total !== total || columnsChanged)) position = this.position();
    if (this.pitch !== pitch || this.total !== total || columnsChanged) {
      Object.assign(this, { columns, pitch, rowHeight, total });
      element.style.height = `${Math.max(0, count * pitch - gap)}px`;
      element.setAttribute('aria-rowcount', count);
      element.setAttribute('aria-colcount', columns);
      element.hidden = !total;
      library.classList.toggle('has-photos', Boolean(total));
      $('.photo-empty', library).hidden = Boolean(total);
      const select = $('[data-action="photo-select"]', library);
      if (select) select.hidden = !total;
    }
    if (!total) return;
    const inset = this.inset();
    if (position) {
      const row = Math.min(count - 1, Math.floor(position.index / columns));
      window.scrollBy(0, element.getBoundingClientRect().top + (row + position.fraction) * pitch - inset);
    }
    const top = element.getBoundingClientRect().top;
    const first = Math.max(0, Math.min(count - 1, Math.floor((inset - top) / pitch)));
    const last = Math.max(first + 1, Math.min(count, Math.ceil((window.innerHeight - top) / pitch)));
    const wanted = new Set();
    for (let row = Math.max(0, first - 2); row < Math.min(count, last + 2); row++) wanted.add(row);
    // Keep an actual keyboard focus target mounted even if wheel or touch moves the viewport away.
    for (const index of [focus, focusedIndex]) if (index != null && index < total) wanted.add(Math.floor(index / columns));
    const needed = new Set([...wanted].map(row => photoPage(row * columns)));
    requestPhotoPages(needed);
    const failed = [...needed].some(offset => photoCatalog.failed.has(offset));
    $('.photo-load-error', library).hidden = !failed;
    this.paintRows([...wanted].sort((a, b) => a - b));
    if (focus != null && focus < total) this.active = focus;
    else if (focusedIndex != null && focusedIndex < total) this.active = focusedIndex;
    else if (this.active < first * columns || this.active >= Math.min(last * columns, total)) this.active = first * columns;
    const controls = [...element.querySelectorAll('[data-photo-index]:not(:disabled)')];
    const entry = controls.find(node => Number(node.dataset.photoIndex) === this.active)
      || (focus == null && controls.find(node => Number(node.dataset.photoIndex) >= first * columns));
    for (const control of controls) control.tabIndex = control === entry ? 0 : -1;
    element.tabIndex = entry ? -1 : 0;
    if (focus != null || (focusedIndex != null && !element.contains(document.activeElement))) {
      this.pendingFocus = entry ? undefined : this.active;
      (entry || element).focus({ preventScroll: true });
    }
  }

  paintRows(wanted) {
    const { element, rows, columns, pitch, total } = this;
    const recycled = [];
    const keep = new Set(wanted);
    for (const [index, row] of rows) {
      if (keep.has(index)) continue;
      rows.delete(index);
      row.node.remove();
      recycled.push(row.node);
    }
    let next = element.firstElementChild;
    for (const index of wanted) {
      let row = rows.get(index);
      if (!row) {
        const node = recycled.pop() || document.createElement('div');
        node.className = 'photo-row';
        node.setAttribute('role', 'row');
        node.setAttribute('aria-rowindex', index + 1);
        element.insertBefore(node, next);
        rows.set(index, row = { node });
      }
      next = row.node.nextElementSibling;
      row.node.style.top = `${index * pitch}px`;
      const start = index * columns;
      const end = Math.min(total, start + columns);
      const offset = photoPage(start);
      const photos = photoCatalog.pages.get(offset);
      if (row.start === start && row.end === end && row.photos === photos) continue;
      Object.assign(row, { start, end, photos });
      // The page size is a multiple of each responsive column count, so a row never straddles pages.
      row.node.innerHTML = Array.from({ length: end - start }, (_, i) => {
        const photo = photos?.[start + i - offset];
        return `<div role="gridcell">${photo ? renderPhotoTile(photo, start + i) : '<div class="photo-placeholder" aria-hidden="true"></div>'}</div>`;
      }).join('');
    }
  }

  inset() {
    return parseFloat(getComputedStyle(this.toolbar).top) + this.toolbar.offsetHeight;
  }

  keydown(event) {
    const input = event.target.closest('[data-photo-select]');
    if (photoSelection && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') {
      event.preventDefault();
      return selectAllPhotos();
    }
    if (input && (event.key === 'Enter' || (event.shiftKey && event.key === ' '))) {
      event.preventDefault();
      return togglePhotoSelection(input, event.shiftKey, !input.checked);
    }
    const { columns, active, total } = this;
    const index = Number(event.target.dataset.photoIndex ?? active);
    const page = columns * Math.max(1, Math.floor((window.innerHeight - this.inset()) / this.pitch));
    const row = Math.floor(index / columns) * columns;
    const jump = event.ctrlKey || event.metaKey;
    const target = ({
      ArrowLeft: index - 1, ArrowRight: index + 1,
      ArrowUp: index - columns, ArrowDown: index + columns,
      Home: jump ? 0 : row, End: jump ? total - 1 : row + columns - 1,
      PageUp: index - page, PageDown: index + page,
    })[event.key];
    if (target == null) return;
    event.preventDefault();
    this.focus(target, true);
  }
}

function canUploadPhotos() {
  return route().main === 'photos' && !modal.open && !photoSelection && !photoUpload?.busy;
}

async function uploadPhotos(files) {
  if (!files.length || !canUploadPhotos()) return;
  const batch = photoUpload = { total: files.length, added: 0, duplicates: 0, failed: [], busy: true };
  syncPhotoUpload();
  for (const file of files) {
    try {
      const result = await api('photos', {
        method: 'POST', body: file,
        headers: { 'Content-Type': 'application/octet-stream', 'X-Photo-Name': encodeURIComponent(file.name) },
      });
      if (result?.status === 'added') batch.added++;
      else if (result?.status === 'duplicate') batch.duplicates++;
      else throw new Error('The server did not confirm the upload.');
    } catch (error) {
      batch.failed.push({ name: file.name, error: error.message });
    }
    syncPhotoUpload();
  }
  if (batch.added || batch.failed.length) {
    try {
      await updateWorkspace(reloadPhotoWorkspace, { wait: true });
    } catch (error) {
      batch.reloadError = `Could not reload the library: ${error.message} Reload the page to try again.`;
    }
  }
  batch.busy = false;
  syncPhotoUpload();
}

function syncPhotoUpload() {
  const feedback = $('.photo-upload-feedback', workspace);
  if (!feedback || !photoUpload) return;
  const { busy, total, added, duplicates, failed, reloadError } = photoUpload;
  const processed = added + duplicates + failed.length;
  for (const control of workspace.querySelectorAll('[data-action="photo-upload"], [data-action="photo-select"]')) {
    control.setAttribute('aria-disabled', String(busy));
  }
  feedback.hidden = false;
  const progress = $('#photo-upload-progress', feedback);
  progress.max = total;
  progress.value = processed;
  progress.hidden = !busy;
  const status = busy ? `Uploading ${processed} of ${total} · ` : '';
  $('#photo-upload-status', feedback).textContent = `${status}${added} added · ${duplicates} ${duplicates === 1 ? 'duplicate' : 'duplicates'} · ${failed.length} failed${reloadError ? `. ${reloadError}` : ''}`;
  const details = $('#photo-upload-errors', feedback);
  details.hidden = busy || !failed.length;
  if (!details.hidden) $('ul', details).innerHTML = failed.map(file => `<li>${html(file.name)} — ${html(file.error)}</li>`).join('');
}

function setPhotoSelection(selection) {
  photoSelection = selection;
  render();
  const focus = selection ? 'photo-select-all' : 'photo-select';
  ($(`[data-action="${focus}"]`, workspace) || workspace).focus({ preventScroll: true });
}

function syncPhotoSelection() {
  const { ids } = photoSelection;
  $('#photo-selection-status').textContent = `${ids.size} selected`;
  $('[data-action="photo-delete"]').disabled = !ids.size;
  for (const input of workspace.querySelectorAll('[data-photo-select]')) input.checked = ids.has(input.dataset.photoSelect);
}

function selectAllPhotos() {
  photoSelection.ids = new Set(photoSelection.order);
  photoSelection.anchor = undefined;
  syncPhotoSelection();
}

function togglePhotoSelection(input, extend, checked = input.checked) {
  const { order, ids, anchor, positions } = photoSelection;
  const end = positions.get(input.dataset.photoSelect);
  if (end == null) return;
  const start = extend && anchor != null ? anchor : end;
  if (!extend || anchor == null) photoSelection.anchor = end;
  for (let index = Math.min(start, end); index <= Math.max(start, end); index++) {
    if (checked) ids.add(order[index]);
    else ids.delete(order[index]);
  }
  syncPhotoSelection();
}

function confirmPhotoDeletion() {
  const selection = photoSelection;
  if (!selection?.ids.size || deletingPhotos) return;
  const ids = [...selection.ids];
  const label = `Delete ${photoCount(ids.length)}`;
  dialog(`${label}?`, `<form class="stack"><p id="photo-delete-description">This permanently removes Stillroom’s copies and their annotations. The original files on your device are not affected.</p>
    <p id="photo-delete-progress" class="help" role="status" hidden></p>${formErrorMarkup()}<div class="form-footer">${button('Cancel', 'modal-close')}<button type="submit" class="button danger">${label}</button></div></form>`);
  modal.setAttribute('aria-describedby', 'photo-delete-description');
  const form = $('.dialog-body form', modal);
  $('[data-action="modal-close"]', form).focus({ preventScroll: true });
  bindForm(form, () => deletePhotos(ids, form));
}

function deletePhotos(ids, form) {
  return updateWorkspace(async () => {
    deletingPhotos = true;
    const controls = [$('[data-action="modal-close"]', form), $('.dialog-head button', modal)];
    for (const control of controls) control.disabled = true;
    const progress = $('#photo-delete-progress', form);
    let confirmed = 0;
    let failure = '';
    try {
      // Keep requests within the dashboard's JSON limit, even for a whole library.
      while (confirmed < ids.length) {
        const chunk = ids.slice(confirmed, confirmed + photoDeleteBatchSize);
        progress.hidden = false;
        progress.textContent = `Deleting photos · ${confirmed} of ${ids.length}`;
        try {
          const result = await action('photo_delete', { ids: chunk });
          if (!result?.ok) throw new Error('The server did not confirm the deletion.');
          confirmed += chunk.length;
        } catch (error) {
          failure = `Deletion stopped after ${confirmed} of ${ids.length} confirmed. ${error.message}`;
          break;
        }
      }
      photoSelection = photoUpload = undefined;
      let reloadError = '';
      try {
        await reloadPhotoWorkspace();
      } catch (error) {
        if (route().main === 'photos') render();
        reloadError = `Could not reload the library: ${error.message} Reload the page to try again.`;
      }
      if (modal.open && form.isConnected) modal.close();
      flash([failure || `Deleted ${photoCount(confirmed)}.`, reloadError].join(' ').trim(), Boolean(failure || reloadError));
    } finally {
      deletingPhotos = false;
      for (const control of controls) control.disabled = false;
    }
  });
}

async function reloadPhotoWorkspace() {
  await readState();
  // An upload can finish while a different page has unsaved edits.
  if (route().main !== 'photos') return;
  const focused = document.activeElement?.closest('[data-action]');
  render();
  if (focused && !focused.isConnected && !modal.open) (replacementControl(focused) || workspace).focus({ preventScroll: true });
}

function photoTitle(photo, fallback) {
  return photo.filename || (photo.captured_at ? captureDate(photo) : fallback);
}

function captureDate(photo) {
  // EXIF dates describe the day at the camera, not at the dashboard.
  return formatDate(photo.captured_at?.slice(0, 10));
}

async function openPhotoById(id, index, regionId) {
  if (id == null) return;
  linkDialog(regionId ? { photo: id, region: regionId } : { photo: id });
  function show(photo) {
    if (regionId) {
      const region = itemById(photo.regions, regionId);
      if (region || regionId === 'new') return regionEditor(photo, region);
      flash('This region is no longer available.');
    }
    openPhoto(photo);
  }
  if (modal.open && String(activePhoto?.id) === id) return show(activePhoto);
  const offset = photoPage(index);
  const tile = photoCatalog.pages.get(offset)?.[index - offset];
  if (String(tile?.id) === id) return show(tile);
  dialog('Photo details', loadingSkeleton('Opening photo…', 'stack', `
    <div class="region-stage"></div>
    <div class="skeleton-copy"></div><div class="skeleton-copy"></div>`), true);
  const body = $('.dialog-body', modal);
  try {
    const photo = await readPhoto(id);
    if (modal.open && body.isConnected) show(photo);
  } catch (error) {
    if (modal.open && body.isConnected) {
      body.innerHTML = `<div class="stack"><p class="alert" role="alert">${html(error.message)}</p><div>${button('Try again', 'retry-photo-details')}</div></div>`;
      $('button', body).onclick = () => openPhotoById(id, index, regionId);
    }
  }
}

async function readPhoto(id) {
  const photo = await api(`photos/${encodeURIComponent(id)}`);
  if (!photo || String(photo.id) !== String(id)) throw new Error('The server did not send the photo.');
  return photo;
}

function openPhoto(photo, { focusAction, focusId, backgroundId } = {}) {
  linkDialog(backgroundId == null ? { photo: photo.id } : { photo: photo.id, region: backgroundId });
  const regions = (photo.regions || []).filter(region => region.labelable);
  const background = (photo.regions || []).filter(region => !region.labelable);
  const hasBodies = background.some(region => region.body_only);
  const samePhoto = activePhoto?.id === photo.id && backgroundId == null;
  const backgroundOpen = backgroundId != null || (samePhoto && $('.background-regions', modal)?.open);
  const boxesHidden = samePhoto && $('.region-board', modal)?.classList.contains('boxes-hidden');
  activePhoto = photo;
  const themes = data.themes || [];
  const assignedThemes = photo.themes || [];
  const title = photoTitle(photo, 'Photo details');
  dialog(title, `<div class="stack photo-detail" data-photo="${html(photo.id)}">
    <div class="spread"><p class="help">${[photo.filename && photo.captured_at && html(captureDate(photo)), photo.excluded && 'Excluded', photo.analyzed === false && 'Analysis pending'].filter(Boolean).join(' · ')}</p>${button(photo.excluded ? 'Restore to rotation' : 'Exclude from frames', 'photo-exclude', { id: photo.id, plain: true })}</div>
    <div class="region-stage"><div class="region-board"><img src="${thumbUrl(photo.id)}" alt="Photo being annotated"></div></div>
    <p class="alert image-unavailable" role="status" hidden>The photo preview is unavailable. Existing labels and themes can still be edited.</p>
    ${background.length ? `<details class="background-regions"${backgroundOpen ? ' open' : ''}>
      <summary>${hasBodies ? 'Other detections' : 'Background'} (${background.length})</summary>
      <p class="help">${hasBodies ? 'No face was detected or the person is too small to label.' : 'These people are too small to count as subjects and can’t be named.'}</p>
    </details>` : ''}
    <section><div class="section-head"><h3>People & cats</h3>${button('Draw a region', 'region-draw', { id: photo.id, plain: true, icon: 'plus' })}</div>
    ${regions.length ? `<ol class="item-list">${regions.map((region, i) => renderRegion(region, i, photo.excluded)).join('')}</ol>` : '<p class="help">No people or cats to label.</p>'}</section>
    <section><div class="section-head"><h3>Themes</h3></div>
    ${themes.length ? `<ul class="item-list">${themes.map(theme => {
      const assignment = assignedThemes.find(item => item.name === theme.name);
      const suggested = assignment?.enabled && !assignment.manual;
      return `<li><label class="check"><input type="checkbox" data-photo-theme="${html(theme.name)}"${assignment?.enabled ? ' checked' : ''}> ${html(theme.name)} ${suggested ? badge('Suggested') : ''}</label>${suggested ? button('Confirm', 'theme-confirm', { plain: true, id: theme.name }) : ''}</li>`;
    }).join('')}</ul>` : '<p class="help">No themes yet. Create one in Calendar → Themes.</p>'}</section>
    ${formErrorMarkup()}</div>`, true);
  const board = $('.region-board', modal);
  const image = $('img', board);
  drawExistingRegions(board, background, backgroundId);
  drawExistingRegions(board, regions);
  if ($('.region-box', board)) setupRegionVisibility(board, image, !boxesHidden);
  const broken = () => {
    if (!board.isConnected) return;
    board.closest('.region-stage').hidden = true;
    $('.region-visibility', modal)?.remove();
    $('.image-unavailable', modal).hidden = false;
    $('[data-action="region-draw"]', modal).disabled = true;
  };
  image.addEventListener('error', broken, { once: true });
  if (image.complete && !image.naturalWidth) broken();
  if (focusAction) [...modal.querySelectorAll('[data-action]:not(.region-box)')].find(control => control.dataset.action === focusAction && (focusId == null || control.dataset.id === String(focusId)))?.focus();
  for (const checkbox of modal.querySelectorAll('[data-photo-theme]')) {
    checkbox.addEventListener('change', () => {
      formError($('.photo-detail', modal));
      run(checkbox, () => savePhotoTheme(photo.id, checkbox.dataset.photoTheme, checkbox.checked, 'Photo themes updated.'), error => {
        checkbox.checked = !checkbox.checked;
        photoError(error);
      });
    });
  }
}

function recognitionHint(region, excluded) {
  if (excluded) return 'Excluded photos don’t count toward name suggestions.';
  if (region.manual) return 'Drawn regions don’t count toward name suggestions.';
  if (region.recognizable) return '';
  if (region.body_only) return 'No face was detected for this person.';
  return region.kind === 'cat'
    ? 'Stillroom couldn’t use this cat crop for matching.'
    : 'Stillroom couldn’t use this face for matching.';
}

function renderRegion(region, index, excluded) {
  const { id, kind, label, suggested_name: suggestion, manual } = region;
  let status = suggestion ? `Suggested: ${html(suggestion)}` : 'No label yet';
  if (label) {
    const examples = data.examples.find(e => e.kind === kind && sameName(e.name, label))?.count || 0;
    const hint = recognitionHint(region, excluded) || exampleHint(kind, examples);
    status = `Confirmed · <a class="subject-link" href="${subjectUrl(id)}">View subject</a>${hint ? `<br>${hint}` : ''}`;
  }
  const remove = manual ? `Remove region ${index + 1}` : `Remove label ${html(label)} from region ${index + 1}`;
  return `<li><div><h3>${index + 1}. ${html(kindLabel(kind))}${label ? ` · ${html(label)}` : ''}</h3>
    <p class="help">${status}</p></div>
    <div class="actions">${!label && suggestion ? button('Confirm', 'suggestion-confirm', { id, compact: true, primary: true }) + button('Reject', 'suggestion-reject', { id, plain: true }) : ''}
    ${button(label ? 'Rename' : 'Label', 'region-label', { id, plain: true })}
    ${manual || label ? button(manual ? 'Remove region' : 'Remove label', 'region-unlabel', { id, plain: true, extra: `aria-label="${remove}"` }) : ''}</div></li>`;
}

function savePhotoTheme(photoId, name, enabled, success) {
  return save('photo_theme', { photo_id: photoId, name, enabled }, success, { photoId, themeFocus: name });
}

function photoError(error) {
  formError($('.photo-detail', modal), error.message);
}

function regionEditor(photo, region) {
  if (region && !region.labelable) return openPhoto(photo, { backgroundId: region.id });
  linkDialog({ photo: photo.id, region: region?.id ?? 'new' });
  activePhoto = photo;
  if (region) {
    const hint = recognitionHint(region, photo.excluded);
    const portrait = portraitImage({ ...region, photo_id: photo.id }, '', 'Region being labeled');
    dialog('Label this region', `<form class="stack"><p class="help">${hint ? `${hint} The name will apply to this photo only.` : 'Confirm the same name in two different photos to get suggestions in Subjects.'}</p><div class="label-crop">${portrait}</div>${nameInput(region.label || region.suggested_name)}${formEnd('Save label', photo.id)}</form>`);
    const form = $('.dialog-body form', modal);
    field(form, 'name').focus();
    field(form, 'name').select();
    bindForm(form, () => save('label', { region_id: region.id, name: value(form, 'name') }, 'Label saved.', { photoId: photo.id }));
    return;
  }
  dialog('Label a new region', `<form class="stack"><p class="help" id="region-help">Drag a box around one subject. For a face-only shot, select just the visible face. You can also enter the box dimensions below.</p>
    <div class="region-stage"><div class="region-board drawing"><img src="${thumbUrl(photo.id)}" alt="Photo for drawing a region" aria-describedby="region-help"><span class="region-box draft" hidden></span></div></div>
    <p id="region-status" class="help" role="status">No region selected yet.</p>
    <div class="form-grid"><label>Subject<select name="kind"><option value="person">Person</option><option value="cat">Cat</option></select></label>${nameInput()}</div>
    <details><summary>Enter box dimensions</summary><p class="help">Use percentages measured from the top-left corner of the photo.</p><div class="region-index">${[['x', 'Left'], ['y', 'Top'], ['w', 'Width'], ['h', 'Height']].map(([key, label]) => `<label>${label} (%)<input type="number" name="${key}" min="${key === 'w' || key === 'h' ? '0.1' : '0'}" max="100" step="0.1" inputmode="decimal"></label>`).join('')}</div></details>
    ${formEnd('Save region', photo.id)}</form>`, true);
  const form = $('.dialog-body form', modal);
  setupDrawing(form);
  bindForm(form, () => {
    const coords = readBox(form);
    if (!coords) throw new Error('Draw a box inside the photo, or enter valid box dimensions.');
    const [x, y, w, h] = coords;
    return save('region_add', { photo_id: photo.id, kind: value(form, 'kind'), x, y, w, h, name: value(form, 'name') }, 'Region saved.', { photoId: photo.id });
  });
}

function nameInput(name = '', names = data.names) {
  return `<label>Name<input name="name" required maxlength="120" list="subject-names" value="${html(name)}" placeholder="Choose or enter a name"></label><datalist id="subject-names">${names.map(item => `<option value="${html(item)}"></option>`).join('')}</datalist>`;
}

function normalizedRegion(region) {
  if (!region) return null;
  const result = ['x', 'y', 'w', 'h'].map(key => region[key]);
  const [x, y, w, h] = result;
  if (result.some(n => !Number.isFinite(n)) || x < 0 || y < 0 || w <= 0 || h <= 0 || x + w > 1.00001 || y + h > 1.00001) return null;
  return result;
}

function setupRegionVisibility(board, image, visible) {
  // Keep the toggle reachable even when a box covers the entire photo.
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'icon-button region-visibility';
  $('.dialog-head form', modal).prepend(toggle);
  const background = $('.background-regions', modal);
  const hasSubjects = !!$('button.region-box', board);
  function showBoxes(show) {
    toggle.title = show ? 'Hide boxes' : 'Show boxes';
    toggle.setAttribute('aria-label', toggle.title);
    toggle.innerHTML = icon(show ? 'eye' : 'eye-off');
    board.classList.toggle('boxes-hidden', !show);
  }
  function toggleBoxes() {
    if (!toggle.hidden) showBoxes(board.classList.contains('boxes-hidden'));
  }
  toggle.addEventListener('click', toggleBoxes);
  image.addEventListener('click', toggleBoxes);
  if (background) {
    let expanded = background.open;
    toggle.hidden = !hasSubjects && !expanded;
    background.addEventListener('toggle', () => {
      if (background.open && !expanded) showBoxes(true);
      expanded = background.open;
      toggle.hidden = !hasSubjects && !expanded;
    });
  }
  showBoxes(visible);
}

function drawExistingRegions(board, regions, backgroundId) {
  regions.forEach((region, i) => {
    const coords = normalizedRegion(region);
    if (!coords) return;
    const box = document.createElement(region.labelable ? 'button' : 'span');
    box.className = 'region-box';
    if (!region.labelable) {
      box.classList.add('background');
      box.setAttribute('aria-hidden', 'true');
      if (region.id === backgroundId) box.classList.add('linked');
    } else {
      box.type = 'button';
      box.dataset.action = 'region-label';
      box.dataset.id = region.id;
      box.title = `${region.label ? 'Rename' : 'Label'} ${kindLabel(region.kind).toLowerCase()} ${i + 1}`;
      box.setAttribute('aria-label', box.title);
      if (!region.label) box.classList.add('pending');
      box.innerHTML = `<span class="region-number">${i + 1}</span>`;
    }
    position(box, coords);
    board.append(box);
  });
}

function position(box, coords) {
  ['left', 'top', 'width', 'height'].forEach((key, index) => { box.style[key] = `${coords[index] * 100}%`; });
}

function readBox(form) {
  const region = {};
  for (const key of ['x', 'y', 'w', 'h']) {
    if (!value(form, key)) return null;
    region[key] = Number(value(form, key)) / 100;
  }
  return normalizedRegion(region);
}

function setupDrawing(form) {
  const board = $('.region-board', form);
  const box = $('.region-box', board);
  const img = $('img', board);
  const status = $('#region-status', form);
  const keys = ['x', 'y', 'w', 'h'];
  let start;
  let pointer;
  const show = (coords, updateStatus = false) => {
    box.hidden = !coords;
    if (coords) position(box, coords);
    if (updateStatus) status.textContent = coords ? 'Region selected. Add a name and save it.' : 'Enter a box that fits inside the photo.';
  };
  function point(event) {
    const bounds = board.getBoundingClientRect();
    const limit = n => Math.max(0, Math.min(1, n));
    return [limit((event.clientX - bounds.left) / bounds.width), limit((event.clientY - bounds.top) / bounds.height)];
  }
  function rectangle(end) {
    const x = Math.min(start[0], end[0]);
    const y = Math.min(start[1], end[1]);
    return [x, y, Math.abs(end[0] - start[0]), Math.abs(end[1] - start[1])];
  }
  board.addEventListener('pointerdown', event => {
    if (event.button !== 0 || pointer != null || !img.naturalWidth) return;
    event.preventDefault();
    pointer = event.pointerId;
    start = point(event);
    board.setPointerCapture(pointer);
  });
  board.addEventListener('pointermove', event => {
    if (pointer === event.pointerId) show(rectangle(point(event)));
  });
  board.addEventListener('pointerup', event => {
    if (pointer !== event.pointerId) return;
    const coords = rectangle(point(event));
    pointer = undefined;
    if (coords[2] >= .001 && coords[3] >= .001) {
      const [x1, y1, x2, y2] = [coords[0], coords[1], coords[0] + coords[2], coords[1] + coords[3]].map(n => Math.round(n * 1000));
      [x1, y1, x2 - x1, y2 - y1].forEach((n, i) => { field(form, keys[i]).value = (n / 10).toFixed(1); });
    }
    show(readBox(form), true);
  });
  board.addEventListener('lostpointercapture', event => {
    if (pointer === event.pointerId) {
      pointer = undefined;
      show(readBox(form), true);
    }
  });
  keys.forEach(key => field(form, key).addEventListener('input', () => show(readBox(form), true)));
  form.addEventListener('invalid', event => {
    const details = event.target.closest('details');
    if (details) details.open = true;
  }, true);
}

function renderCalendar() {
  const { settings } = data;
  const zones = [...new Set([settings.timezone, Intl.DateTimeFormat().resolvedOptions().timeZone, 'UTC', ...(Intl.supportedValuesOf?.('timeZone') || ['Europe/Lisbon'])])];
  const summary = scheduleLabel(settings);
  return `${page('Calendar')}<div class="calendar"><section aria-labelledby="schedule-title"><details class="schedule"><summary><div><h2 id="schedule-title">Default schedule</h2><p class="help">${html(summary)} · ${html(settings.timezone)}</p></div>${icon('chevron')}</summary>
    <form class="settings-form" id="settings-form">
      <label>Timezone<input name="timezone" list="timezones" value="${html(settings.timezone)}" required maxlength="120" autocomplete="off" spellcheck="false" placeholder="Europe/Lisbon"><datalist id="timezones">${zones.map(zone => `<option value="${html(zone)}"></option>`).join('')}</datalist></label>
      ${scheduleFields(settings)}${formErrorMarkup()}<div class="form-footer"><button type="submit" class="button primary">Save schedule</button></div>
    </form></details></section>
    <section id="special-dates" aria-labelledby="rule-list-title">${renderRules()}</section>
    <section aria-labelledby="themes-title"><details class="themes">
      <summary><h2 id="themes-title">Themes</h2>${icon('chevron')}</summary>
      <div id="theme-list">${renderThemes()}</div>
    </details></section></div>`;
}

// A theme rename can affect dates. Update both lists without replacing a schedule draft.
function refreshCalendarLists(before) {
  if (JSON.stringify(before.rules) !== JSON.stringify(data.rules)) $('#special-dates').innerHTML = renderRules();
  if (JSON.stringify(before.themes) !== JSON.stringify(data.themes)) $('#theme-list').innerHTML = renderThemes();
}

function renderRules() {
  return `<div class="section-head"><h2 id="rule-list-title">Special dates</h2>${button('Add date', 'rule-add', { icon: 'plus', plain: true })}</div>${data.rules.length ? '' : '<p class="help">Choose different photos or times for a birthday or holiday.</p>'}
    ${data.rules.map(renderRule).join('')}`;
}

function renderRule(rule) {
  const target = rule.frame_ids.length ? rule.frame_ids.map(id => itemById(data.frames, id)?.name || 'Unknown frame').join(', ') : 'All frames';
  const schedule = rule.cadence_unit === 'hours'
    ? scheduleLabel(rule)
    : [rule.cadence ? cadenceLabel(rule.cadence) : '', ...(rule.times || [])].filter(Boolean).join(' · ');
  const date = describeDates(rule);
  const filter = [rule.names.length ? `Photos of ${rule.names.join(' or ')}` : '', rule.themes.length ? `Theme: ${rule.themes.join(' or ')}` : ''].filter(Boolean).join(' · ');
  return `<article class="rule-card"><div><h3>${html(rule.title)}</h3><p class="help">${html(date)} · ${html(target)}</p>
    <p class="help">${html([filter, schedule].filter(Boolean).join(' · '))}</p></div>
    <button class="icon-button" data-action="rule-edit" data-id="${html(rule.id)}" aria-label="Edit ${html(rule.title)}">${icon('chevron')}</button></article>`;
}

function renderThemes() {
  const add = button('Add theme', 'theme-add', { icon: 'plus', plain: true });
  if (!data.themes.length) return empty('No themes yet', 'Describe a theme to find matching photos.', add);
  return `<div class="actions">${add}</div><ul>${data.themes.map(theme => `<li>
    <div><h3>${html(theme.name)}</h3><p class="help">${html(theme.description || 'No description')}</p></div>
    <button type="button" class="icon-button" data-action="theme-edit" data-id="${html(theme.id)}" aria-label="Edit ${html(theme.name)}">${icon('chevron')}</button>
  </li>`).join('')}</ul>`;
}

function themeEditor(theme) {
  linkDialog({ theme: theme?.id ?? 'new' });
  dialog(theme ? 'Edit theme' : 'New theme', `<form class="stack">
    <label>Name<input name="name" required maxlength="120" value="${html(theme?.name)}" placeholder="São João do Porto"></label>
    <label>Description<textarea name="description" rows="3" required maxlength="1000" placeholder="Glowing paper balloons over Porto at night, street parties and martelinhos">${html(theme?.description)}</textarea></label>
    ${formEnd('Save')}</form>`);
  const form = $('.dialog-body form', modal);
  bindForm(form, () => save('theme_save', { ...(theme && { id: theme.id }), name: value(form, 'name'), description: value(form, 'description') }, 'Theme saved.', { close: true }));
}

function scheduleLabel({ cadence, cadence_unit: unit, times }, daySeparator = ' at ') {
  return `${cadenceLabel(cadence, unit)}${unit === 'hours' ? ' from ' : daySeparator}${times.join(', ')}`;
}

function cadenceLabel(cadence, unit) {
  if (unit === 'hours') return cadence === 1 ? 'Every hour' : `Every ${cadence} hours`;
  return cadence === 1 ? 'Daily' : `Every ${cadence} days`;
}

function describeDates(rule) {
  if (rule.kind === 'easter' || rule.kind === 'carnival') return dateKinds[rule.kind];
  const describe = day => rule.kind === 'annual' ? new Intl.DateTimeFormat(undefined, { month: 'long', day: 'numeric', timeZone: 'UTC' }).format(new Date(`2000-${day.slice(-5)}T00:00:00Z`)) : formatDate(day);
  const dates = rule.end && rule.end !== rule.start ? `${describe(rule.start)} – ${describe(rule.end)}` : describe(rule.start);
  return rule.kind === 'annual' ? `${dates} every year` : dates;
}

function ruleEditor(rule) {
  linkDialog({ date: rule?.id ?? 'new' });
  const ruleKind = rule?.kind || 'once';
  const subjectNames = new Set([...data.names, ...(rule?.names || [])]);
  const themeNames = new Set([...data.themes.map(theme => theme.name), ...(rule?.themes || [])]);
  dialog(rule ? 'Edit special date' : 'New special date', `<form class="stack">
    <div class="form-grid paired-fields"><label class="full">Name<input required maxlength="120" name="title" placeholder="São João in the kitchen" value="${html(rule?.title)}"></label>
      <label>Date type<select name="kind">${Object.entries(dateKinds).map(([kind, label]) => `<option value="${kind}"${ruleKind === kind ? ' selected' : ''}>${label}</option>`).join('')}</select></label>
      <label>Priority (highest wins)<input type="number" required name="priority" min="-2147483648" max="2147483647" step="1" value="${html(rule?.priority ?? 10)}"></label>
      <div class="form-grid full" data-date="once"><label>Start date<input type="date" name="once_start" required value="${ruleKind === 'once' ? html(rule?.start) : ''}"></label><label>End date (optional)<input type="date" name="once_end" value="${ruleKind === 'once' ? html(rule?.end) : ''}"></label></div>
      <div class="form-grid full paired-fields" data-date="annual"><label>Start (MM-DD)<input name="annual_start" required maxlength="5" pattern="[0-9]{2}-[0-9]{2}" placeholder="06-23" value="${ruleKind === 'annual' ? html(rule?.start?.slice(-5)) : ''}"></label><label>End (MM-DD, optional)<input name="annual_end" maxlength="5" pattern="[0-9]{2}-[0-9]{2}" placeholder="06-24" value="${ruleKind === 'annual' ? html(rule?.end?.slice(-5)) : ''}"></label></div>
      <p class="full help" data-date="easter">Uses the date of Western Easter Sunday each year.</p><p class="full help" data-date="carnival">Uses Carnival Tuesday, 47 days before Western Easter Sunday.</p></div>
    ${checkField('Frames', 'frame_ids', data.frames.map(frame => [frame.id, frame.name]), rule?.frame_ids, 'Leave unchecked to use all frames, including new ones.')}
    ${checkField('People & cats', 'names', [...subjectNames].map(name => [name, name]), rule?.names, subjectNames.size ? 'Optional. At least one selected name must match.' : 'No names yet. Name people or cats in Subjects.')}
    ${checkField('Themes', 'themes', [...themeNames].map(name => [name, name]), rule?.themes, themeNames.size ? 'Optional. When you select both names and themes, the photo must match both groups.' : 'No themes yet. Create one in Calendar → Themes.')}
    <p class="help">If nothing matches, the frame keeps its picture.</p>
    <details class="schedule-override"${rule?.cadence || rule?.times?.length ? ' open' : ''}><summary>Change refresh schedule</summary>
      <div class="form-grid">${scheduleFields(rule, data.settings)}</div>
      <button type="button" class="text-button" name="reset_schedule">Use household schedule</button>
    </details>
    ${formErrorMarkup()}<div class="form-footer">${rule ? button('Delete rule', 'rule-delete', { danger: true, id: rule.id }) : ''}<button type="submit" class="button primary">Save</button></div>
  </form>`, true);
  const form = $('.dialog-body form', modal);
  const kind = field(form, 'kind');
  function updateDates() {
    for (const group of form.querySelectorAll('[data-date]')) {
      group.hidden = group.dataset.date !== kind.value;
      for (const input of group.querySelectorAll('input')) input.disabled = group.hidden;
    }
  }
  kind.addEventListener('change', updateDates);
  updateDates();
  setupSchedule(form, rule, data.settings);
  bindForm(form, () => {
    const dated = ['once', 'annual'].includes(kind.value);
    const start = dated ? value(form, `${kind.value}_start`) : null;
    const end = dated ? value(form, `${kind.value}_end`) || null : null;
    if (kind.value === 'once' && end && end < start) throw new Error('End date must be on or after the start date.');
    return save('rule_save', {
      ...(rule && { id: rule.id }), title: value(form, 'title'), kind: kind.value, start, end,
      frame_ids: values(form, 'frame_ids'), names: values(form, 'names'), themes: values(form, 'themes'),
      priority: Number(value(form, 'priority')), ...readSchedule(form),
    }, 'Special date saved.', { close: true });
  });
}

function checkField(title, name, options, selected = [], help) {
  return `<fieldset><legend>${title}</legend><p class="help">${help}</p>${options.length ? `<div class="check-list">${options.map(([id, label]) => `<label class="check"><input type="checkbox" name="${name}" value="${html(id)}"${selected?.includes(id) ? ' checked' : ''}> ${html(label)}</label>`).join('')}</div>` : ''}</fieldset>`;
}

function confirmDelete(rule) {
  dialog('Delete special date?', `<form class="stack"><p>“${html(rule.title)}” will no longer affect your frames. Your photos and themes are not changed.</p>${formErrorMarkup()}<div class="form-footer">${button('Keep rule', 'rule-edit', { id: rule.id })}<button type="submit" class="button danger">Delete rule</button></div></form>`);
  bindForm($('.dialog-body form', modal), () => save('rule_delete', { id: rule.id }, 'Special date deleted.', { close: true }));
}

function scheduleFields(schedule, household) {
  const hourly = schedule?.cadence_unit === 'hours';
  const days = hourly ? (household ? '' : 1) : schedule?.cadence;
  const hours = hourly ? schedule.cadence : '';
  const start = (hourly ? schedule : household ?? schedule)?.times?.[0];
  return `<fieldset class="refresh-interval"><legend>Refresh every</legend><div class="refresh-fields">
      <input type="number" name="cadence_days" aria-label="Refresh interval in days" min="1" max="365" step="1" value="${html(days)}"${household ? ' placeholder="Household"' : ' required'}${hourly ? ' hidden disabled' : ''}>
      <input type="number" name="cadence_hours" aria-label="Refresh interval in hours" min="1" max="24" step="1" value="${html(hours)}" required${hourly ? '' : ' hidden disabled'}>
      <select name="cadence_unit" aria-label="Refresh interval unit"><option value="days">Days</option><option value="hours"${hourly ? ' selected' : ''}>Hours</option></select>
    </div></fieldset>
    <div data-day-times${hourly ? ' hidden' : ''}>
      ${household ? `<label class="check"><input type="checkbox" name="custom_times"${!hourly && schedule?.times?.length ? ' checked' : ''}>Use different local times</label>` : '<p class="field-title">Local refresh times</p>'}
      <div class="time-list"></div>
      ${household?.cadence_unit === 'hours' ? '<p class="help" data-day-times-note hidden>With no day interval, these times repeat daily.</p>' : ''}
    </div>
    <label${hourly ? '' : ' hidden'}>Local start time<input type="time" name="start_time" value="${html(start)}" required${hourly ? '' : ' disabled'}></label>`;
}

function setupSchedule(form, schedule, household) {
  const unit = field(form, 'cadence_unit');
  const days = field(form, 'cadence_days');
  const hours = field(form, 'cadence_hours');
  const custom = field(form, 'custom_times');
  const daily = $('[data-day-times]', form);
  const times = $('.time-list', daily);
  const note = $('[data-day-times-note]', daily);
  const start = field(form, 'start_time');
  const savedTimes = household && schedule?.cadence_unit === 'hours' ? null : schedule?.times;
  setupTimes(times, savedTimes?.length ? savedTimes : household?.times);
  function update() {
    const hourly = unit.value === 'hours';
    days.hidden = days.disabled = hourly;
    hours.hidden = hours.disabled = !hourly;
    daily.hidden = hourly;
    start.parentElement.hidden = start.disabled = !hourly;
    if (custom) custom.disabled = hourly;
    times.hidden = hourly || custom?.checked === false;
    for (const control of times.querySelectorAll('input, button')) control.disabled = times.hidden;
    if (note) note.hidden = times.hidden;
  }
  unit.addEventListener('change', update);
  custom?.addEventListener('change', update);
  field(form, 'reset_schedule')?.addEventListener('click', () => {
    unit.value = 'days';
    days.value = '';
    custom.checked = false;
    update();
  });
  form.addEventListener('invalid', event => {
    const details = event.target.closest('details');
    if (details) details.open = true;
  }, true);
  update();
}

function readSchedule(form) {
  const unit = value(form, 'cadence_unit');
  const amount = value(form, `cadence_${unit}`);
  return {
    cadence: amount ? Number(amount) : null,
    cadence_unit: unit,
    times: unit === 'hours' ? [value(form, 'start_time')]
      : field(form, 'custom_times')?.checked === false ? null : readTimes(form),
  };
}

function setupTimes(container, times) {
  const list = document.createElement('div');
  list.className = 'time-list';
  const add = document.createElement('button');
  add.className = 'text-button';
  add.type = 'button';
  add.innerHTML = `${icon('plus')} Add time`;
  container.replaceChildren(list, add);
  function renumber() {
    const rows = [...list.children];
    rows.forEach((row, i) => {
      $('input', row).setAttribute('aria-label', `Local refresh time ${i + 1}`);
      $('button', row).setAttribute('aria-label', `Remove local refresh time ${i + 1}`);
      $('button', row).hidden = rows.length <= 1;
    });
  }
  function appendTime(time, focus = false) {
    const row = document.createElement('div');
    row.className = 'time-row';
    row.innerHTML = `<input type="time" required name="times" value="${html(time)}"><button type="button" class="icon-button">${icon('close')}</button>`;
    $('button', row).addEventListener('click', () => {
      const next = row.nextElementSibling || row.previousElementSibling;
      row.remove();
      renumber();
      (next ? $('input', next) : add).focus();
    });
    list.append(row);
    renumber();
    if (focus) $('input', row).focus();
  }
  for (const time of times?.length ? times : ['05:00']) appendTime(time);
  add.addEventListener('click', () => appendTime('', true));
}

function readTimes(form) {
  return [...new Set(values(form, 'times'))].sort();
}

// One history entry per dialog, even when moving between its nested editors.
// A pasted link has no parent entry, so dismiss it in place instead of leaving Stillroom.
function linkDialog(params) {
  const query = typeof params === 'string' ? params : new URLSearchParams(params);
  dialogHash = `${pageHash()}?${query}`;
  if (location.hash === dialogHash) return;
  if (location.hash.includes('?')) history.replaceState(history.state, '', dialogHash);
  else history.pushState({ dialog: true }, '', dialogHash);
}

function openLinkedDialog() {
  const query = location.hash.split('?')[1];
  if (!query || !data || modal.open) return;
  const params = new URLSearchParams(query);
  const { main } = route();
  if (main === 'frames') {
    if (params.has('add-frame')) return discoverFrames(false);
    if (params.has('add-by-ip')) return frameEditor();
    const id = params.get('frame') ?? params.get('edit-frame');
    const frame = data.frames.find(f => String(f.link_id) === id);
    if (frame) return params.has('frame') ? openFrame(frame) : frameEditor(frame);
  } else if (main === 'calendar' && params.has('theme')) {
    const id = params.get('theme');
    const theme = itemById(data.themes, id);
    if (theme || id === 'new') {
      const themes = $('.themes', workspace);
      themes.open = true;
      $('summary', themes).focus();
      return themeEditor(theme);
    }
  } else if (main === 'calendar') {
    const id = params.get('date');
    const rule = itemById(data.rules, id);
    if (rule || id === 'new') return ruleEditor(rule);
  } else if (/^[a-f0-9]{64}$/.test(params.get('photo'))) {
    return openPhotoById(params.get('photo'), undefined, params.get('region'));
  } else if (main === 'subjects' && openLinkedSubject(params)) return;
  history.replaceState(null, '', pageHash());
  flash('This link is no longer available.');
}

function dialog(title, content, wide = false) {
  const alreadyOpen = modal.open;
  if (!alreadyOpen) dialogTrigger = document.activeElement;
  modal.classList.toggle('wide', wide);
  modal.removeAttribute('aria-describedby');
  const head = $('#dialog-head').content.cloneNode(true);
  const heading = $('h2', head);
  heading.textContent = title;
  heading.tabIndex = -1;
  const body = document.createElement('div');
  body.className = 'dialog-body';
  body.innerHTML = content;
  modal.replaceChildren(head, body);
  if (!alreadyOpen) modal.showModal();
  modal.scrollTop = 0;
  heading.focus({ preventScroll: true });
}

function formErrorMarkup() {
  return '<p class="form-error" role="alert" hidden></p>';
}

function formEnd(label, photoId) {
  return `${formErrorMarkup()}<div class="form-footer">${photoId == null ? button('Cancel', 'modal-close') : button('Back to photo', 'photo-open', { id: photoId })}<button type="submit" class="button primary">${html(label)}</button></div>`;
}

function formError(form, error) {
  const message = form && $('.form-error', form);
  if (!message) return;
  message.hidden = !error;
  message.textContent = error || '';
  if (error) message.scrollIntoView({ block: 'nearest' });
}

function bindForm(form, submit) {
  form.addEventListener('submit', event => {
    event.preventDefault();
    formError(form);
    const control = event.submitter || $('button[type="submit"], button:not([type])', form);
    run(control, submit, error => formError(form, error.message));
  });
}

function flash(message, failed = false) {
  const notice = $('#notice');
  window.clearTimeout(noticeTimer);
  notice.classList.toggle('is-error', failed);
  notice.hidden = false;
  notice.textContent = message;
  noticeTimer = window.setTimeout(() => { notice.hidden = true; }, failed ? 8500 : 4500);
}

async function run(control, operation, onError = error => flash(error.message, true)) {
  if (control?.disabled) return;
  if (control) {
    control.disabled = true;
    control.setAttribute('aria-busy', 'true');
  }
  try {
    await operation();
  } catch (error) {
    onError(error);
  } finally {
    if (control) {
      control.disabled = false;
      control.removeAttribute('aria-busy');
    }
  }
}

async function updateWorkspace(operation, { wait = false } = {}) {
  while (updating) {
    if (!wait) throw new Error('Please wait for the current update to finish.');
    await updating.catch(() => {});
  }
  updating = Promise.resolve().then(operation);
  try {
    await updating;
  } finally {
    updating = undefined;
  }
}

function save(op, fields, success, { close, photoId, themeFocus, focusAction, focusId } = {}) {
  return updateWorkspace(async () => {
    const body = $('.dialog-body', modal);
    await action(op, fields);
    const before = data;
    try {
      await readState();
    } catch (error) {
      if (modal.open && body?.isConnected) modal.close();
      flash(`${success} Could not reload the workspace: ${error.message}`, true);
      return;
    }
    if (route().main === 'calendar' && op !== 'settings') refreshCalendarLists(before);
    else render();
    if (modal.open && body?.isConnected) {
      if (close) modal.close();
      if (photoId != null) {
        try {
          const photo = itemById(data.photos, photoId) || await readPhoto(photoId);
          if (modal.open && body.isConnected) {
            openPhoto(photo, { focusAction, focusId });
            if (themeFocus) [...modal.querySelectorAll('[data-photo-theme]')].find(input => input.dataset.photoTheme === themeFocus)?.focus();
          }
        } catch (error) {
          if (modal.open && body.isConnected) modal.close();
          flash(`${success} Could not reload the photo: ${error.message}`, true);
          return;
        }
      }
    }
    if (op === 'settings') $('.schedule summary')?.focus({ preventScroll: true });
    flash(success);
  });
}

function regionData(id) {
  const photo = modal.open ? activePhoto : undefined;
  const region = itemById(photo?.regions || [], id);
  return { photo, region: region?.labelable ? region : undefined };
}

function replacementControl(trigger) {
  if (trigger?.href) return [...workspace.querySelectorAll('a')].find(link => link.href === trigger.href);
  if (trigger?.matches('.frame-help button')) return document.getElementById(trigger.id);
  return [...document.querySelectorAll('#tools [data-action], main [data-action]')]
    .find(control => control.dataset.action === trigger?.dataset.action && control.dataset.id === trigger?.dataset.id);
}

function dispatch(control) {
  const id = control.dataset.id;
  const event = control.dataset.action;
  const photo = modal.open && id === String(activePhoto?.id) ? activePhoto : undefined;
  const frame = id == null ? null : itemById(data?.frames || [], id);
  const rule = id == null ? null : itemById(data?.rules || [], id);
  const theme = id == null ? null : itemById(data?.themes || [], id);
  switch (event) {
    case 'start': return start();
    case 'modal-close': return modal.close();
    case 'frame-switch': location.hash = route().preview ? '#frames' : '#frames/preview'; return;
    case 'frame-add': return frameEditor();
    case 'frame-select': return frameEditor(null, { host: id, name: control.dataset.name });
    case 'frame-edit': return frame && frameEditor(frame);
    case 'frame-open': return frame && openFrame(frame);
    case 'frame-sync': return frame && syncFrame(control, frame);
    case 'frame-show': return frame && showFrameNow(control, frame);
    case 'discover': return discoverFrames();
    case 'photo-upload': return canUploadPhotos() && $('#photo-files').click();
    case 'photo-select': return run(control, async () => {
      // Freeze the selection order so Select all and ranges never pick up later uploads.
      const result = await api('photo-ids');
      if (!Array.isArray(result)) throw new Error('The server did not send the photo order.');
      const order = result.map(String);
      const positions = new Map(order.map((photoId, index) => [photoId, index]));
      if (control.isConnected && canUploadPhotos()) setPhotoSelection({ ids: new Set(), order, positions });
    });
    case 'photo-select-cancel': return setPhotoSelection(undefined);
    case 'photo-select-all': return selectAllPhotos();
    case 'photo-delete': return confirmPhotoDeletion();
    case 'subjects-retry': return run(control, () => loadSubjects($('.subjects', workspace)));
    case 'photo-retry':
      photoCatalog.failed.clear();
      $('.photo-grid', workspace)?.focus({ preventScroll: true });
      return photoGrid?.schedule();
    case 'photo-open': return openPhotoById(id, Number(control.dataset.photoIndex));
    case 'photo-exclude': return photo && run(control, () => save('exclude', { photo_id: photo.id, excluded: !photo.excluded }, photo.excluded ? 'Photo restored to rotation.' : 'Photo excluded from all frames.', { photoId: photo.id, focusAction: event }), photoError);
    case 'theme-add': return themeEditor();
    case 'theme-edit': return theme && themeEditor(theme);
    case 'theme-confirm': {
      const photoId = $('.photo-detail', modal)?.dataset.photo;
      return photoId && run(control, () => savePhotoTheme(photoId, id, true, 'Theme confirmed.'), photoError);
    }
    case 'region-draw': return photo && regionEditor(photo);
    case 'region-label': {
      const found = regionData(id);
      return found.region && regionEditor(found.photo, found.region);
    }
    case 'region-unlabel': {
      const { photo: owner, region } = regionData(id);
      if (!region || (!region.label && !region.manual)) return;
      const disappears = region.manual || region.body_only;
      return run(control, () => save('unlabel', { region_id: id }, region.manual ? 'Region removed.' : 'Name removed from region.', {
        photoId: owner.id, focusAction: disappears ? 'region-draw' : 'region-label', focusId: disappears ? owner.id : id,
      }), photoError);
    }
    case 'suggestion-confirm':
    case 'suggestion-reject': {
      const found = regionData(id);
      const name = found.region?.suggested_name;
      if (!name) return;
      const confirm = event === 'suggestion-confirm';
      return run(control, () => save(confirm ? 'confirm' : 'reject', { region_id: id, name },
        confirm ? 'Suggestion confirmed.' : 'Suggestion rejected.', { photoId: found.photo.id }), photoError);
    }
    case 'rule-add': return ruleEditor();
    case 'rule-edit': return rule && ruleEditor(rule);
    case 'rule-delete': return rule && confirmDelete(rule);
  }
}

$('.skip-link').addEventListener('click', event => {
  event.preventDefault();
  workspace.focus();
});

document.addEventListener('keydown', event => {
  if (event.key !== 'Escape') return;
  const tip = $('.frame-help [role="tooltip"]:not([hidden])', modal.open ? modal : workspace);
  if (tip) {
    event.preventDefault();
    tip.hidden = true;
  }
});

document.addEventListener('click', event => {
  if (event.target.closest('.subject-link') && modal.open) modal.close();
  const checkbox = event.target.closest('[data-photo-select]');
  if (checkbox && photoSelection) {
    checkbox.focus({ preventScroll: true });
    return togglePhotoSelection(checkbox, event.shiftKey);
  }
  const control = event.target.closest('[data-action]');
  if (!control || control.disabled || control.getAttribute('aria-disabled') === 'true') return;
  if (!modal.open) control.focus({ preventScroll: true });
  dispatch(control);
});
$('#photo-files').addEventListener('change', event => {
  const input = event.currentTarget;
  const files = [...input.files];
  input.value = '';
  uploadPhotos(files);
});
document.addEventListener('dragover', event => {
  const library = $('#photo-library', workspace);
  if (!library || !event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  const accept = library.contains(event.target) && canUploadPhotos();
  event.dataTransfer.dropEffect = accept ? 'copy' : 'none';
  library.classList.toggle('is-drop-target', accept);
});
document.addEventListener('dragleave', event => {
  const library = $('#photo-library.is-drop-target', workspace);
  if (library && !library.contains(event.relatedTarget)) library.classList.remove('is-drop-target');
});
document.addEventListener('drop', event => {
  const library = $('#photo-library', workspace);
  if (!library || !event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  library.classList.remove('is-drop-target');
  if (library.contains(event.target)) uploadPhotos([...event.dataTransfer.files]);
});
document.addEventListener('error', event => {
  const img = event.target;
  if (!(img instanceof HTMLImageElement) || !img.closest('.media')) return;
  if (img.dataset.pictureUnavailable) $('[data-picture-status]', img.closest('article')).textContent = img.dataset.pictureUnavailable;
  else if (img.closest('.frame-pair')) $('[data-preview-status]', img.closest('article')).textContent = 'Preview unavailable';
  const prints = img.closest('.frame-prints');
  if (prints) {
    img.closest('.frame-prints > span').remove();
    if (!prints.childElementCount) prints.remove();
  }
  img.hidden = true;
}, true);
document.addEventListener('visibilitychange', updateWakeAlerts);
// Only dismiss clicks that both start and end on the backdrop, not drags
// out of a field or the region drawing canvas.
function onBackdrop(event) {
  if (event.target !== modal) return false;
  const rect = modal.getBoundingClientRect();
  return event.clientX < rect.left || event.clientX >= rect.right || event.clientY < rect.top || event.clientY >= rect.bottom;
}
let pressedBackdrop = false;
modal.addEventListener('pointerdown', event => { pressedBackdrop = onBackdrop(event); });
modal.addEventListener('click', event => {
  if (pressedBackdrop && onBackdrop(event) && !deletingPhotos) modal.close();
  pressedBackdrop = false;
});
modal.addEventListener('cancel', event => {
  if (deletingPhotos && $('#photo-delete-progress', modal)) event.preventDefault();
});
modal.addEventListener('close', () => {
  if (modal.open) return;
  if (dialogHash === location.hash) {
    if (history.state?.dialog) history.back();
    else history.replaceState(null, '', pageHash());
  }
  dialogHash = undefined;
  const trigger = dialogTrigger?.isConnected ? dialogTrigger : replacementControl(dialogTrigger);
  if (!trigger && dialogTrigger?.dataset.photoIndex != null && photoGrid) {
    photoGrid.focus(Number(dialogTrigger.dataset.photoIndex));
  } else {
    (trigger || workspace).focus({ preventScroll: true });
  }
  dialogTrigger = activePhoto = undefined;
  updateWakeAlerts();
});
window.addEventListener('scroll', () => photoGrid?.schedule(), { passive: true });
window.addEventListener('resize', () => photoGrid?.schedule());
window.addEventListener('hashchange', event => {
  if (!data || event.newURL !== location.href) return;
  if (modal.open) modal.close();
  if (pageHash(new URL(event.oldURL).hash) !== pageHash()) {
    const { main, preview } = route();
    const gallery = $('.frame-gallery', workspace);
    if (gallery && main === 'frames') {
      switchFrameView(gallery, preview);
    } else {
      if (main !== 'photos') photoSelection = undefined;
      window.scrollTo(0, 0);
      render({ preservePhotos: false });
      workspace.focus({ preventScroll: true });
    }
  }
  openLinkedDialog();
});

start();
