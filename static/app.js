'use strict';

const $ = (selector, root = document) => root.querySelector(selector);
const workspace = $('#workspace');
const modal = $('#modal');
const pageSize = 48;
const routes = new Set(['frames', 'library', 'calendar', 'preview']);
const orientations = ['landscape', 'portrait'];
const dateKinds = { once: 'One-off', annual: 'Every year', easter: 'Western Easter', carnival: 'Carnival Tuesday' };
let data;
let offset = 0;
let updating = false;
let noticeTimer;
let dialogTrigger;

function html(value) {
  return String(value ?? '').replace(/[&<>"']/g, char => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[char]);
}

const icon = name => `<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
const badge = (text, tone = '') => `<span class="badge ${tone}">${html(text)}</span>`;
const itemById = (list, id) => list.find(item => String(item.id) === String(id));
const field = (form, name) => form.elements.namedItem(name);
const value = (form, name) => field(form, name).value.trim();
const values = (form, name) => new FormData(form).getAll(name);
const thumbUrl = id => `/api/thumb/${encodeURIComponent(id)}`;
const kindLabel = kind => kind === 'cat' ? 'Cat' : 'Person';

async function api(path, payload) {
  const response = await fetch(`/api/${path}`, {
    credentials: 'omit', cache: 'no-store',
    ...(payload !== undefined && {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload),
    }),
  });
  const contentType = response.headers.get('content-type') || '';
  const result = contentType.includes('application/json') ? await response.json() : null;
  if (!response.ok || result?.error) {
    throw new Error(result?.error || `The server returned HTTP ${response.status}.`);
  }
  return result;
}

const action = (op, fields = {}) => api('action', { op, ...fields });

async function readState(requestedOffset = offset) {
  let snapshot = await api(`state?offset=${requestedOffset}`);
  if (!snapshot?.settings || !['frames', 'photos', 'names', 'themes', 'rules'].every(key => Array.isArray(snapshot[key]))) {
    throw new Error('The server did not send the household workspace.');
  }
  if (requestedOffset && !snapshot.photos.length) {
    requestedOffset = Math.max(0, Math.floor(((snapshot.photo_total || 1) - 1) / pageSize) * pageSize);
    snapshot = await api(`state?offset=${requestedOffset}`);
  }
  data = snapshot;
  offset = requestedOffset;
}

async function start() {
  const status = $('#startup-status');
  const retry = $('[data-action="start"]', workspace);
  if (retry.getAttribute('aria-disabled') === 'true') return;
  retry.setAttribute('aria-disabled', 'true');
  retry.setAttribute('aria-busy', 'true');
  status.classList.remove('alert');
  status.textContent = 'Opening Stillroom…';
  try {
    await readState(0);
  } catch (error) {
    status.classList.add('alert');
    status.textContent = `Can’t open Stillroom: ${error.message}`;
    retry.hidden = false;
    return;
  } finally {
    retry.removeAttribute('aria-disabled');
    retry.removeAttribute('aria-busy');
  }
  const focus = document.activeElement === retry;
  render();
  if (focus) workspace.focus();
}

function route() {
  const [main, sub] = location.hash.slice(1).split('/');
  return routes.has(main) ? { main, sub } : { main: 'frames' };
}

function render() {
  if (!data) return;
  const { main, sub } = route();
  for (const link of document.querySelectorAll('[data-route]')) {
    if (link.dataset.route === main) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
  document.title = `${({ frames: 'Frames', library: 'Library', calendar: 'Calendar', preview: 'Preview' })[main]} · Stillroom`;
  if (main === 'frames') workspace.innerHTML = renderFrames();
  if (main === 'library') {
    workspace.innerHTML = renderLibrary(sub);
    for (const canvas of workspace.querySelectorAll('canvas[data-region]')) {
      const photo = itemById(data.photos, canvas.dataset.photo);
      if (photo) showCrop(canvas, photo.id, itemById(photo.regions || [], canvas.dataset.region));
    }
  }
  if (main === 'calendar') {
    workspace.innerHTML = renderCalendar();
    const form = $('#settings-form');
    setupTimes($('.time-list', form), data.settings.times);
    bindForm(form, () => save('settings', {
      timezone: value(form, 'timezone'), cadence: Number(value(form, 'cadence')), times: readTimes(form),
    }, 'Household schedule saved.'));
  }
  if (main === 'preview') workspace.innerHTML = renderPreview();
}

function button(label, event, { icon: glyph, primary, compact, danger, id, extra = '' } = {}) {
  const cls = ['button', primary && 'primary', compact && 'compact', danger && 'danger'].filter(Boolean).join(' ');
  return `<button type="button" class="${cls}" data-action="${event}"${id == null ? '' : ` data-id="${html(id)}"`} ${extra}>${glyph ? icon(glyph) : ''}${html(label)}</button>`;
}

function link(label, href, glyph) {
  return `<a class="button" href="${href}">${html(label)}${glyph ? icon(glyph) : ''}</a>`;
}

function page(number, label, title, lead, actions = '') {
  return `<header class="page-head"><div><p class="eyebrow">${number} / ${label}</p><h1>${title}</h1><p class="lede">${lead}</p></div>${actions ? `<div class="actions">${actions}</div>` : ''}</header>`;
}

function empty(title, description, buttons = '') {
  return `<div class="empty"><h2>${title}</h2><p>${description}</p>${buttons ? `<div class="actions">${buttons}</div>` : ''}</div>`;
}

function formatDate(raw, withTime = false) {
  if (!raw) return '—';
  const date = new Date(raw);
  if (Number.isNaN(date.valueOf())) return String(raw);
  const options = { dateStyle: withTime ? 'medium' : 'long' };
  if (withTime) options.timeStyle = 'short';
  const dateOnly = typeof raw === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(raw);
  try {
    return new Intl.DateTimeFormat(undefined, {
      ...options, timeZone: dateOnly ? 'UTC' : data?.settings.timezone,
    }).format(date);
  } catch {
    return new Intl.DateTimeFormat(undefined, { ...options, ...(dateOnly && { timeZone: 'UTC' }) }).format(date);
  }
}

function media(id, className = '') {
  return `<span class="media ${className}">${icon('image')}${id != null ? `<img src="${thumbUrl(id)}" alt="" loading="lazy">` : ''}</span>`;
}

function frameScreen(frame, photoId) {
  return `<div class="frame-screen${frame.orientation === 'portrait' ? ' portrait' : ''}">${media(photoId, 'mat')}</div>`;
}

function renderFrames() {
  const discover = button('Discover', 'discover', { icon: 'radio' });
  const add = button('Add frame', 'frame-add', { icon: 'plus', primary: true });
  const count = data.frames.length;
  const heading = page('01', 'YOUR HOME', 'Frames', 'See what’s on the walls and when each frame is due to change.', count ? discover + add : discover);
  if (!count) {
    return `${heading}<div class="column">
      <section class="empty frame-empty"><div><p class="eyebrow">SET UP YOUR FIRST FRAME</p><h2>A place for your photos.</h2><p>Wake a BLOOMIN8 Canvas on your local network. Discover it automatically or add it by its IP address.</p><div class="actions">${add}</div></div><img src="/static/frame-study.svg" width="360" height="286" alt=""></section>
      <div class="quicklinks">
        <a class="panel quicklink" href="#library"><span class="icon-tile">${icon('library')}</span><div><h3>Open the library</h3><p class="help">Label faces and pets, and group photos by theme.</p></div>${icon('chevron')}</a>
        <a class="panel quicklink" href="#calendar"><span class="icon-tile peach">${icon('calendar')}</span><div><h3>Set your schedule</h3><p class="help">Choose refresh times and plan for special dates.</p></div>${icon('chevron')}</a>
      </div></div>`;
  }
  return `${heading}<section aria-labelledby="frame-list-title"><div class="section-head"><div><h2 id="frame-list-title">Your frames</h2><p class="help">A sleeping frame may not be reachable between wakes.</p></div><div class="cluster">${badge(`${count} ${count === 1 ? 'frame' : 'frames'}`)}${button('Refresh', 'refresh', { compact: true })}</div></div><div class="frame-grid">${data.frames.map(frame => {
    const last = frame.history?.find(item => item.confirmed);
    return `<article class="panel frame-card"><div class="spread"><div><p class="smallcaps">${html(frame.orientation || 'Canvas')}</p><h3>${html(frame.name)}</h3></div>${badge(last ? 'Display confirmed' : 'No confirmed display', last ? '' : 'quiet')}</div>
      ${frameScreen(frame, last?.photo_id)}${frameFacts(frame)}${button('Open frame', 'frame-open', { id: frame.id, icon: 'frames' })}</article>`;
  }).join('')}</div></section>`;
}

function frameFacts(frame) {
  return `<dl class="facts">
    <div><dt>Last contact</dt><dd>${frame.last_seen ? html(formatDate(frame.last_seen, true)) : 'Not contacted yet'}</dd></div>
    <div><dt>Next expected wake</dt><dd>${frame.next_wake ? html(formatDate(frame.next_wake, true)) : 'Not scheduled'}</dd></div>
    ${frame.battery != null ? `<div><dt>Battery</dt><dd>${html(frame.battery)}%</dd></div>` : ''}</dl>`;
}

function renderPreview() {
  const heading = page('04', 'NEXT UP', 'Preview', 'Compare the next picks across frames without changing what’s on display.', button('Refresh preview', 'refresh', { icon: 'preview' }));
  if (!data.frames.length) return heading + empty('Nothing to preview yet', 'Add a frame to see what the schedule would choose for it.', link('Go to frames', '#frames', 'arrow'));
  const picks = data.frames.map(frame => frame.preview?.photo_id).filter(id => id != null);
  const unique = new Set(picks).size;
  const summary = !picks.length ? 'No photos predicted' : picks.length === 1 ? '1 predicted photo' : `${unique} distinct ${unique === 1 ? 'photo' : 'photos'} across ${picks.length} picks`;
  return `${heading}<div class="column"><div class="panel spread preview-summary"><div><h2>Next scheduled picks</h2><p class="help">Based on each frame’s next expected wake. Picks may change if the library or schedule changes.</p></div>${badge(summary)}</div>
    <div class="preview-grid">${data.frames.map(frame => `<article class="panel"><div class="spread"><h3>${html(frame.name)}</h3>${picks.filter(id => id === frame.preview?.photo_id).length > 1 ? badge('Shared pick', 'peach') : ''}</div>${previewDetails(frame)}${button('Frame & history', 'frame-open', { compact: true, id: frame.id })}</article>`).join('')}</div></div>`;
}

function previewDetails(frame) {
  const { photo_id: photoId, reason } = frame.preview || {};
  const photo = photoId == null ? null : itemById(data.photos, photoId);
  const image = photoId == null
    ? '<div class="frame-screen"><span class="badge quiet">No new picture</span></div>'
    : frameScreen(frame, photoId);
  return `${image}
    ${photo ? `<p class="help">${html(photoTitle(photo, 'Predicted photo'))}</p>` : ''}
    <p class="help wake-time">${frame.next_wake ? `${icon('clock')} <span>${html(formatDate(frame.next_wake, true))} · ${html(data.settings.timezone)}</span>` : 'No wake time reported yet'}</p>
    <div class="reason"><p class="smallcaps">WHY THIS PICK?</p><p>${html(reason || (photoId == null ? 'No photo is predicted yet.' : 'No explanation was provided.'))}</p></div>`;
}

function openFrame(frame) {
  const list = (frame.history || []).map(entry => `<li><div class="cluster">${media(entry.photo_id, 'history-image')}<span>${html(formatDate(entry.offered_at, true))}</span></div>${badge(entry.confirmed ? 'Confirmed' : 'Offered', entry.confirmed ? '' : 'quiet')}</li>`).join('');
  dialog(frame.name, `<div class="stack">
    <div class="spread"><div><p class="eyebrow">${html(frame.orientation || 'Canvas')}</p><p class="help">${html(frame.host)}${frame.width && frame.height ? ` · ${html(frame.width)} × ${html(frame.height)} px` : ''}</p></div>${button('Edit frame', 'frame-edit', { id: frame.id })}</div>
    ${frameFacts(frame)}
    <section class="stack"><h3>Next pick</h3>${previewDetails(frame)}</section>
    <section class="stack"><div><h3>Display history</h3><p class="help">An offer is not proof the display changed.</p></div>${list ? `<ul class="log">${list}</ul>` : '<p class="muted">No pictures have been offered yet.</p>'}</section></div>`);
}

function frameEditor(frame, candidate) {
  const existing = Boolean(frame);
  dialog(existing ? 'Edit frame' : 'Add frame', `<form class="stack">
    ${existing ? `<p class="help">LAN address: ${html(frame.host)}</p>` : '<p class="help">Keep the frame awake and on the same local network. Adding it can replace its current upstream schedule.</p><label>Frame IP address<input name="host" autocomplete="off" required placeholder="192.168.1.42" value="' + html(candidate?.host) + '"></label>'}
    <label>Frame label<input name="name" required maxlength="120" placeholder="Living room" value="${html(frame?.name ?? candidate?.name)}"></label>
    <label>Physical orientation<select name="orientation">${orientations.map(option => `<option value="${option}"${option === frame?.orientation ? ' selected' : ''}>${option[0].toUpperCase() + option.slice(1)}</option>`).join('')}</select></label>
    ${formEnd(existing ? 'Save frame' : 'Register frame')}
  </form>`);
  const form = $('.dialog-body form', modal);
  bindForm(form, () => save(existing ? 'frame_update' : 'frame_add', {
    name: value(form, 'name'), orientation: value(form, 'orientation'),
    ...(existing ? { id: frame.id } : { host: value(form, 'host') }),
  }, existing ? 'Frame updated.' : 'Frame registered.', { close: true }));
}

async function discoverFrames() {
  const manual = button('Add by IP', 'frame-add', { icon: 'plus' });
  dialog('Discover frames', `<div class="stack"><p role="status">Looking for awake frames on your local network…</p><p class="help">A sleeping frame or blocked LAN discovery won’t show up here.</p><div class="actions">${manual}</div></div>`);
  const loadingBody = $('.dialog-body', modal);
  try {
    const response = await action('discover');
    if (!modal.open || !loadingBody.isConnected) return;
    const candidates = Array.isArray(response?.candidates) ? response.candidates : [];
    loadingBody.innerHTML = `<div class="stack">${candidates.length ? `<ul class="item-list">${candidates.map(candidate => {
      const registered = data.frames.some(frame => frame.host === candidate.host);
      return `<li><div><h3>${html(candidate.name || 'Canvas')}</h3><p class="help">${html(candidate.host)}</p></div>${registered ? badge('Registered') : button('Select', 'frame-select', { id: candidate.host, extra: `data-name="${html(candidate.name)}"`, compact: true })}</li>`;
    }).join('')}</ul>` : '<p role="status">No awake frames were found. Wake the frame and try again, or enter its IP address.</p>'}<div class="actions">${button('Search again', 'discover')}${manual}</div></div>`;
  } catch (error) {
    if (!modal.open || !loadingBody.isConnected) return;
    loadingBody.innerHTML = `<div class="stack"><p class="alert" role="alert">${html(error.message)}</p><div class="actions">${button('Try again', 'discover')}${manual}</div></div>`;
  }
}

function renderLibrary(sub) {
  const view = sub === 'review' || sub === 'themes' ? sub : 'photos';
  const nav = ['photos', 'review', 'themes'].map(name => `<a href="#library${name === 'photos' ? '' : `/${name}`}"${name === view ? ' aria-current="page"' : ''}>${({ photos: 'All photos', review: 'Review suggestions', themes: 'Themes' })[name]}</a>`).join('');
  const heading = page('02', 'YOUR COLLECTION', 'Library', 'Review suggestions, name people and cats, and organize photos for the calendar.', button('Refresh', 'refresh') + button('Scan library', 'scan', { icon: 'radio', primary: true }));
  return `${heading}<div class="column"><nav class="subnav" aria-label="Library sections">${nav}</nav>${({ photos: renderPhotos, review: renderReview, themes: renderThemes })[view]()}</div>`;
}

function renderPhotos() {
  if (!data.photos.length) return empty('No photos in the library yet', 'Add photos to the mounted folder, then ask Stillroom to scan it.', button('Scan library', 'scan', { primary: true }));
  return `<section aria-labelledby="photo-list-title"><div class="section-head"><div><h2 id="photo-list-title">All photos</h2><p class="help">Open a photo to label a region, assign themes, or exclude it from your frames.</p></div>${badge(`${data.photo_total ?? data.photos.length} photos`)}</div>
    <div class="photo-grid">${data.photos.map((photo, index) => {
      const title = photoTitle(photo, `Photo ${offset + index + 1}`);
      const regions = photo.regions?.filter(region => region.label).length;
      const themeCount = photo.themes?.filter(theme => theme.enabled).length || 0;
      return `<button type="button" class="photo-tile" data-action="photo-open" data-id="${html(photo.id)}" aria-label="Open ${html(title)}, photo ${offset + index + 1}${photo.excluded ? ', excluded' : ''}">${media(photo.id)}<span class="photo-caption"><strong>${html(title)}</strong>${photo.excluded ? badge('Excluded', 'peach') : `<span>${regions || 0} labels · ${themeCount} ${themeCount === 1 ? 'theme' : 'themes'}</span>`}</span></button>`;
    }).join('')}</div></section>${pagination()}`;
}

function renderReview() {
  const suggestions = data.photos.flatMap(photo => (photo.regions || []).filter(region => !region.label && region.suggested_name).map(region => ({ photo, region })));
  return `<section aria-labelledby="review-list-title"><div class="section-head"><div><h2 id="review-list-title">Review suggestions</h2><p class="help">Suggestions shown here come from this page of the photo library.</p></div>${badge(`${suggestions.length} on this page`)}</div>
    ${suggestions.length ? `<div class="review-list">${suggestions.map(({ photo, region }) => `<article class="panel review-item"><div class="media"><canvas width="144" height="144" role="img" aria-label="Suggested ${html(kindLabel(region.kind).toLowerCase())} region" data-photo="${html(photo.id)}" data-region="${html(region.id)}"></canvas></div><div><h3>${html(region.suggested_name)}</h3><p class="help">${html(kindLabel(region.kind))}${photo.excluded ? ' · Photo excluded' : ''}</p></div><div class="actions">${button('Confirm', 'suggestion-confirm', { compact: true, primary: true, id: region.id, icon: 'check' })}${button('Reject', 'suggestion-reject', { compact: true, id: region.id })}${button('Open photo', 'photo-open', { compact: true, id: photo.id })}</div></article>`).join('')}</div>` : empty('No suggestions on this page', 'Try another page or open any photo to add a label yourself.', link('Go to photos', '#library', 'arrow'))}</section>${pagination()}`;
}

function renderThemes() {
  return `<section aria-labelledby="theme-list-title"><div class="section-head"><div><h2 id="theme-list-title">Themes</h2><p class="help">Group related photos without tying them to a particular date.</p></div>${data.themes.length ? button('New theme', 'theme-add', { icon: 'plus', primary: true }) : ''}</div>
    ${data.themes.length ? `<ul class="item-list panel">${data.themes.map(theme => `<li><div><h3>${html(theme.name)}</h3><p class="help">${html(theme.description || 'No description')}</p></div>${button('Edit', 'theme-edit', { id: theme.id, compact: true })}</li>`).join('')}</ul>` : empty('Give your photos a theme', 'Try “São João do Porto”, “Beach days”, or a phrase that means something to your household.', button('New theme', 'theme-add', { icon: 'plus', primary: true }))}</section>`;
}

function pagination() {
  const total = data.photo_total ?? data.photos.length;
  if (total <= pageSize) return '';
  return `<nav class="panel spread" aria-label="Photo pages"><p class="help">Photos ${offset + 1}–${Math.min(total, offset + data.photos.length)} of ${total}</p><div class="actions">${button('Previous', 'photo-page', { compact: true, id: offset - pageSize, extra: offset ? '' : 'disabled' })}${button('Next', 'photo-page', { compact: true, id: offset + pageSize, extra: offset + pageSize < total ? '' : 'disabled' })}</div></nav>`;
}

function showCrop(canvas, photoId, region) {
  const img = new Image();
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  img.addEventListener('load', () => {
    const coords = normalizedRegion(region);
    if (!coords) return;
    const [x, y, w, h] = coords;
    const sw = w * img.naturalWidth;
    const sh = h * img.naturalHeight;
    const scale = Math.min(canvas.width / sw, canvas.height / sh);
    ctx.drawImage(img, x * img.naturalWidth, y * img.naturalHeight, sw, sh,
      (canvas.width - sw * scale) / 2, (canvas.height - sh * scale) / 2, sw * scale, sh * scale);
  });
  img.src = thumbUrl(photoId);
}

function themeEditor(theme) {
  dialog(theme ? 'Edit theme' : 'New theme', `<form class="stack"><p class="help">Use a name you’ll remember and describe what belongs in the theme.</p>
    <label>Name<input name="name" required maxlength="120" value="${html(theme?.name)}" placeholder="São João do Porto"></label>
    <label>Description<input name="description" required maxlength="1000" value="${html(theme?.description)}" placeholder="Glowing paper balloons over Porto at night, street parties and martelinhos"></label>
    ${formEnd('Save theme')}</form>`);
  const form = $('.dialog-body form', modal);
  bindForm(form, () => save('theme_save', { ...(theme && { id: theme.id }), name: value(form, 'name'), description: value(form, 'description') }, 'Theme saved.', { close: true }));
}

function photoFilename(photo) {
  return photo.source?.split('/').pop();
}

function photoTitle(photo, fallback) {
  return photoFilename(photo) || (photo.captured_at ? captureDate(photo) : fallback);
}

function captureDate(photo) {
  // EXIF dates describe the day at the camera, not at the dashboard.
  return formatDate(photo.captured_at?.slice(0, 10));
}

function openPhoto(photo, focusAction, focusId) {
  const regions = photo.regions || [];
  const themes = data.themes || [];
  const assignedThemes = photo.themes || [];
  const title = photoTitle(photo, 'Photo details');
  dialog(title, `<div class="stack photo-detail" data-photo="${html(photo.id)}">
    <div class="spread"><p class="help">${photo.excluded ? 'Excluded from all frames.' : 'Eligible for frame rotation.'}${photoFilename(photo) && photo.captured_at ? ` · ${html(captureDate(photo))}` : ''}</p>${button(photo.excluded ? 'Restore to rotation' : 'Exclude from frames', 'photo-exclude', { id: photo.id, compact: true, danger: !photo.excluded })}</div>
    <div class="region-stage"><div class="region-board"><img src="${thumbUrl(photo.id)}" alt="Photo being annotated"></div></div>
    <p class="alert image-unavailable" role="status" hidden>The photo preview is unavailable. Existing labels and themes can still be edited.</p>
    <section><div class="section-head"><div><h3>People & cats</h3><p class="help">Each label applies to one region, not the whole photo.</p></div>${button('Draw a region', 'region-draw', { id: photo.id, compact: true, icon: 'plus' })}</div>
    ${regions.length ? `<ol class="item-list">${regions.map((region, index) => `<li><div><h3>${index + 1}. ${html(kindLabel(region.kind))}${region.label ? ` · ${html(region.label)}` : ''}</h3><p class="help">${region.label ? 'Confirmed label' : region.suggested_name ? `Suggested: ${html(region.suggested_name)}` : 'No label yet'}</p></div><div class="actions">${!region.label && region.suggested_name ? button('Confirm', 'suggestion-confirm', { id: region.id, compact: true, primary: true }) + button('Reject', 'suggestion-reject', { id: region.id, compact: true }) : ''}${button(region.label ? 'Rename' : 'Label', 'region-label', { id: region.id, compact: true })}${region.label ? button('Remove label', 'region-unlabel', { id: region.id, compact: true, extra: `aria-label="Remove label ${html(region.label)} from region ${index + 1}"` }) : ''}</div></li>`).join('')}</ol>` : '<p class="help">No regions have been labeled or detected yet.</p>'}</section>
    <section><div class="section-head"><div><h3>Photo themes</h3><p class="help">Check a theme to assign it. Uncheck a suggested theme to reject it.</p></div></div>
    ${themes.length ? `<ul class="item-list">${themes.map(theme => {
      const assignment = assignedThemes.find(item => item.name === theme.name);
      const suggested = assignment?.enabled && !assignment.manual;
      return `<li><label class="check"><input type="checkbox" data-photo-theme="${html(theme.name)}"${assignment?.enabled ? ' checked' : ''}> ${html(theme.name)} ${suggested ? badge('Suggested', 'peach') : ''}</label>${suggested ? button('Confirm', 'theme-confirm', { compact: true, id: theme.name }) : ''}</li>`;
    }).join('')}</ul>` : '<p class="help">No themes yet. Create one in Library → Themes.</p>'}</section>
    ${formErrorMarkup()}</div>`, true);
  const board = $('.region-board', modal);
  const image = $('img', board);
  const broken = () => {
    board.closest('.region-stage').hidden = true;
    $('.image-unavailable', modal).hidden = false;
    $('[data-action="region-draw"]', modal).disabled = true;
  };
  image.addEventListener('error', broken, { once: true });
  if (image.complete && !image.naturalWidth) broken();
  drawExistingRegions(board, regions);
  if (focusAction) [...modal.querySelectorAll('[data-action]')].find(control => control.dataset.action === focusAction && (focusId == null || control.dataset.id === String(focusId)))?.focus();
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

function savePhotoTheme(photoId, name, enabled, success) {
  return save('photo_theme', { photo_id: photoId, name, enabled }, success, { photoId, themeFocus: name });
}

function photoError(error) {
  formError($('.photo-detail', modal), error.message);
}

function regionEditor(photo, region) {
  if (region) {
    dialog('Label this region', `<form class="stack"><p class="help">${html(kindLabel(region.kind))} · Set a confirmed name for this region.</p><canvas class="label-crop" width="240" height="180" role="img" aria-label="Region being labeled"></canvas>${nameInput(region.label || region.suggested_name)}${formEnd('Save label', photo.id)}</form>`);
    showCrop($('canvas', modal), photo.id, region);
    const form = $('.dialog-body form', modal);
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

function nameInput(name = '') {
  return `<label>Name<input name="name" required maxlength="120" list="subject-names" value="${html(name)}" placeholder="Choose or enter a name"></label><datalist id="subject-names">${data.names.map(item => `<option value="${html(item)}"></option>`).join('')}</datalist>`;
}

function normalizedRegion(region) {
  if (!region) return null;
  const result = ['x', 'y', 'w', 'h'].map(key => region[key]);
  const [x, y, w, h] = result;
  if (result.some(n => !Number.isFinite(n)) || x < 0 || y < 0 || w <= 0 || h <= 0 || x + w > 1.00001 || y + h > 1.00001) return null;
  return result;
}

function drawExistingRegions(board, regions) {
  regions.forEach((region, i) => {
    const coords = normalizedRegion(region);
    if (!coords) return;
    const box = document.createElement('span');
    box.className = `region-box${region.label ? '' : ' pending'}`;
    box.setAttribute('aria-hidden', 'true');
    box.innerHTML = `<span class="region-number">${i + 1}</span>`;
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
  const { settings, rules } = data;
  const zones = [...new Set([settings.timezone, Intl.DateTimeFormat().resolvedOptions().timeZone, 'UTC', ...(Intl.supportedValuesOf?.('timeZone') || ['Europe/Lisbon'])])];
  return `${page('03', 'HOUSEHOLD RHYTHM', 'Calendar', 'Set a default rhythm for your frames and make room for special dates.', link('Open preview', '#preview', 'arrow'))}
    <div class="column"><section class="panel" aria-labelledby="schedule-title"><div class="section-head"><div><h2 id="schedule-title">Household schedule</h2><p class="help">Used whenever there’s no active rule overriding it.</p></div></div>
    <form class="settings-form" id="settings-form">
      <label>Timezone<input name="timezone" list="timezones" value="${html(settings.timezone)}" required maxlength="120" autocomplete="off" spellcheck="false" placeholder="Europe/Lisbon"><datalist id="timezones">${zones.map(zone => `<option value="${html(zone)}"></option>`).join('')}</datalist></label>
      <label>Refresh every (days)<input name="cadence" type="number" min="1" max="365" step="1" value="${html(settings.cadence)}" required></label>
      <div><p class="field-title">Local refresh times</p><div class="time-list"></div></div>${formErrorMarkup()}<div class="form-footer"><button type="submit" class="button primary">Save schedule</button></div>
    </form></section>
    <section aria-labelledby="rule-list-title"><div class="section-head"><div><h2 id="rule-list-title">Special dates</h2><p class="help">If rules overlap, the higher priority wins. A rule can change the photo selection, refresh times, or both.</p></div>${rules.length ? button('New rule', 'rule-add', { icon: 'plus', primary: true }) : ''}</div>
    ${rules.length ? `<div class="rule-list">${rules.map(renderRule).join('')}</div>` : empty('No special dates yet', 'Set up a birthday, a weekend, or a holiday. You can choose which frames and photos it applies to.', button('New rule', 'rule-add', { icon: 'plus', primary: true }))}</section></div>`;
}

function renderRule(rule) {
  const target = rule.frame_ids.length ? rule.frame_ids.map(id => itemById(data.frames, id)?.name || 'Unknown frame').join(', ') : 'All frames';
  const schedule = [rule.cadence ? cadenceLabel(rule.cadence) : '', ...(rule.times || [])].filter(Boolean).join(' · ');
  return `<article class="panel rule-card"><div><div class="cluster">${badge(dateKinds[rule.kind] || rule.kind)}${badge(`Priority ${rule.priority}`, 'quiet')}</div><h3>${html(rule.title)}</h3><p class="help">${html(describeDates(rule))} · ${html(target)}</p></div>
    <div><p class="help">${html(schedule || 'Household refresh schedule')}</p><p class="help">${html([rule.names.join(', '), rule.themes.join(', ')].filter(Boolean).join(' + ') || 'Any eligible photo')}</p></div>
    ${button('Edit', 'rule-edit', { id: rule.id, compact: true })}</article>`;
}

function cadenceLabel(cadence) {
  return cadence === 1 ? 'Daily' : `Every ${cadence} days`;
}

function describeDates(rule) {
  if (rule.kind === 'easter' || rule.kind === 'carnival') return 'Date calculated each year';
  const describe = day => rule.kind === 'annual' ? new Intl.DateTimeFormat(undefined, { month: 'long', day: 'numeric', timeZone: 'UTC' }).format(new Date(`2000-${day.slice(-5)}T00:00:00Z`)) : formatDate(day);
  return rule.end && rule.end !== rule.start ? `${describe(rule.start)} – ${describe(rule.end)}` : describe(rule.start);
}

function ruleEditor(rule) {
  const ruleKind = rule?.kind || 'once';
  const subjectNames = new Set([...data.names, ...(rule?.names || [])]);
  const themeNames = new Set([...data.themes.map(theme => theme.name), ...(rule?.themes || [])]);
  dialog(rule ? 'Edit special date' : 'New special date', `<form class="stack">
    <div class="form-grid"><label class="full">Rule name<input required maxlength="120" name="title" placeholder="São João in the kitchen" value="${html(rule?.title)}"></label>
      <label>Date type<select name="kind">${Object.entries(dateKinds).map(([kind, label]) => `<option value="${kind}"${ruleKind === kind ? ' selected' : ''}>${label}</option>`).join('')}</select></label>
      <label>Priority<input type="number" required name="priority" min="-2147483648" max="2147483647" step="1" value="${html(rule?.priority ?? 10)}"></label>
      <div class="form-grid full" data-date="once"><label>Start date<input type="date" name="once_start" required value="${ruleKind === 'once' ? html(rule?.start) : ''}"></label><label>End date (optional)<input type="date" name="once_end" value="${ruleKind === 'once' ? html(rule?.end) : ''}"></label></div>
      <div class="form-grid full" data-date="annual"><label>Start (MM-DD)<input name="annual_start" required maxlength="5" pattern="[0-9]{2}-[0-9]{2}" placeholder="06-23" value="${ruleKind === 'annual' ? html(rule?.start?.slice(-5)) : ''}"></label><label>End (MM-DD, optional)<input name="annual_end" maxlength="5" pattern="[0-9]{2}-[0-9]{2}" placeholder="06-24" value="${ruleKind === 'annual' ? html(rule?.end?.slice(-5)) : ''}"></label></div>
      <p class="full help" data-date="easter">Uses the date of Western Easter Sunday each year.</p><p class="full help" data-date="carnival">Uses Carnival Tuesday, 47 days before Western Easter Sunday.</p></div>
    ${checkField('Frames', 'frame_ids', data.frames.map(frame => [frame.id, frame.name]), rule?.frame_ids, 'Leave unchecked to use all frames, including new ones.')}
    ${checkField('People & cats', 'names', [...subjectNames].map(name => [name, name]), rule?.names, subjectNames.size ? 'Optional. At least one selected name must match.' : 'No names yet. Add labels in the library to choose subjects here.')}
    ${checkField('Themes', 'themes', [...themeNames].map(name => [name, name]), rule?.themes, themeNames.size ? 'Optional. When you select both names and themes, the photo must match both groups.' : 'No themes yet. Create one in Library → Themes.')}
    <p class="help">A frame keeps its current picture if this rule has no eligible match.</p>
    <fieldset class="stack"><legend>Refresh overrides</legend>
      <div class="form-grid"><label>Refresh every (days)<input type="number" name="cadence" min="1" max="365" step="1" placeholder="Use household cadence" value="${html(rule?.cadence)}"></label>
      <div><label class="check"><input type="checkbox" name="custom_times" ${rule?.times?.length ? 'checked' : ''}>Use different local times</label><div class="time-list"></div></div></div>
    </fieldset>
    ${formErrorMarkup()}<div class="form-footer">${rule ? button('Delete rule', 'rule-delete', { danger: true, id: rule.id }) : ''}<button type="submit" class="button primary">Save rule</button></div>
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
  const timeList = $('.time-list', form);
  const custom = field(form, 'custom_times');
  setupTimes(timeList, rule?.times?.length ? rule.times : data.settings.times);
  function updateTimes() {
    timeList.hidden = !custom.checked;
    for (const input of timeList.querySelectorAll('input')) input.disabled = !custom.checked;
  }
  custom.addEventListener('change', updateTimes);
  updateTimes();
  bindForm(form, () => {
    const dated = ['once', 'annual'].includes(kind.value);
    const start = dated ? value(form, `${kind.value}_start`) : null;
    const end = dated ? value(form, `${kind.value}_end`) || null : null;
    if (kind.value === 'once' && end && end < start) throw new Error('End date must be on or after the start date.');
    return save('rule_save', {
      ...(rule && { id: rule.id }), title: value(form, 'title'), kind: kind.value, start, end,
      frame_ids: values(form, 'frame_ids'), names: values(form, 'names'), themes: values(form, 'themes'),
      priority: Number(value(form, 'priority')), cadence: value(form, 'cadence') ? Number(value(form, 'cadence')) : null,
      times: custom.checked ? readTimes(form) : null,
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

function setupTimes(container, times) {
  const list = document.createElement('div');
  list.className = 'time-list';
  const add = document.createElement('button');
  add.className = 'button compact';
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
  for (const time of times?.length ? times : ['09:00']) appendTime(time);
  add.addEventListener('click', () => appendTime('', true));
}

function readTimes(form) {
  return [...new Set(values(form, 'times'))].sort();
}

function dialog(title, content, wide = false) {
  const alreadyOpen = modal.open;
  if (!alreadyOpen) dialogTrigger = document.activeElement;
  modal.classList.toggle('wide', wide);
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

async function updateWorkspace(operation) {
  if (updating) throw new Error('Please wait for the current update to finish.');
  updating = true;
  try {
    await operation();
  } finally {
    updating = false;
  }
}

function loadPage(nextOffset, focusPage = false) {
  return updateWorkspace(async () => {
    await readState(nextOffset);
    render();
    if (focusPage) {
      const heading = $('section h2', workspace);
      if (heading) {
        heading.tabIndex = -1;
        heading.focus();
      }
    } else {
      $('[data-action="refresh"]', workspace)?.focus({ preventScroll: true });
    }
  });
}

function save(op, fields, success, { close, photoId, themeFocus, focusAction, focusId } = {}) {
  return updateWorkspace(async () => {
    const body = $('.dialog-body', modal);
    await action(op, fields);
    try {
      await readState();
    } catch (error) {
      if (modal.open && body?.isConnected) modal.close();
      flash(`${success} Could not reload the workspace: ${error.message}`, true);
      return;
    }
    render();
    if (modal.open && body?.isConnected) {
      if (close) modal.close();
      if (photoId != null) {
        const photo = itemById(data.photos, photoId);
        if (photo) {
          openPhoto(photo, focusAction, focusId);
          if (themeFocus) [...modal.querySelectorAll('[data-photo-theme]')].find(input => input.dataset.photoTheme === themeFocus)?.focus();
        } else {
          modal.close();
        }
      }
    }
    if (op === 'settings') $('#settings-form button[type="submit"]')?.focus({ preventScroll: true });
    flash(success);
  });
}

function regionData(id) {
  for (const photo of data.photos) {
    const region = itemById(photo.regions || [], id);
    if (region) return { photo, region };
  }
  return {};
}

function dispatch(control) {
  const id = control.dataset.id;
  const event = control.dataset.action;
  const photo = id == null ? null : itemById(data?.photos || [], id);
  const frame = id == null ? null : itemById(data?.frames || [], id);
  const rule = id == null ? null : itemById(data?.rules || [], id);
  const theme = id == null ? null : itemById(data?.themes || [], id);
  switch (event) {
    case 'start': return start();
    case 'modal-close': return modal.close();
    case 'frame-add': return frameEditor();
    case 'frame-select': return frameEditor(null, { host: id, name: control.dataset.name });
    case 'frame-edit': return frame && frameEditor(frame);
    case 'frame-open': return frame && openFrame(frame);
    case 'discover': return discoverFrames();
    case 'scan': return run(control, async () => {
      await action('scan');
      flash('Library scan queued. Refresh this page after the scan has had time to run.');
    });
    case 'refresh': return run(control, () => loadPage(offset));
    case 'photo-page': return run(control, () => loadPage(Number(id), true));
    case 'photo-open': return photo && openPhoto(photo);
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
      return region?.label && run(control, () => save('unlabel', { region_id: region.id }, 'Name removed from region.', {
        photoId: owner.id, focusAction: 'region-label', focusId: region.id,
      }), photoError);
    }
    case 'suggestion-confirm':
    case 'suggestion-reject': {
      const found = regionData(id);
      const name = found.region?.suggested_name;
      if (!name) return;
      const confirm = event === 'suggestion-confirm';
      const photoId = modal.contains(control) ? found.photo.id : null;
      return run(control, async () => {
        await save(confirm ? 'label' : 'reject', { region_id: id, name }, confirm ? 'Suggestion confirmed.' : 'Suggestion rejected.', { photoId });
        if (photoId == null) {
          const next = $('[data-action="suggestion-confirm"]', workspace) || $('.subnav [aria-current]', workspace);
          next?.focus({ preventScroll: true });
        }
      }, photoId == null ? undefined : photoError);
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

document.addEventListener('click', event => {
  const control = event.target.closest('[data-action]');
  if (!control || control.disabled) return;
  if (!modal.open) control.focus({ preventScroll: true });
  dispatch(control);
});
document.addEventListener('error', event => {
  const img = event.target;
  if (img instanceof HTMLImageElement && img.closest('.media')) img.hidden = true;
}, true);
modal.addEventListener('close', () => {
  if (modal.open) return;
  if (dialogTrigger?.isConnected) {
    dialogTrigger.focus();
  } else {
    const replacement = [...workspace.querySelectorAll('[data-action]')].find(control => control.dataset.action === dialogTrigger?.dataset.action && control.dataset.id === dialogTrigger?.dataset.id);
    (replacement || workspace).focus({ preventScroll: true });
  }
  dialogTrigger = undefined;
});
window.addEventListener('hashchange', () => {
  if (modal.open) modal.close();
  render();
  workspace.focus();
});

start();
