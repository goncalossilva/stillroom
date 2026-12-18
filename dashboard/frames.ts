import { action, ApiError, discover, getState, type Action, type Save } from './api.js';
import { isRecord, orientation, type Crop, type Frame, type Orientation, type State } from './contracts.js';
import {
  bindForm,
  dialog,
  flash,
  formEnd,
  isUpdating,
  linkDialog,
  modal,
  pushDialog,
  updateWorkspace,
  workspace,
} from './dialogs.js';
import {
  $,
  asError,
  badge,
  button,
  find,
  formatDate,
  html,
  icon,
  itemById,
  photoCount,
  required,
  value,
} from './dom.js';
import { refreshFramePictures } from './ink.js';
import { imageMedia, media, picture, thumbUrl } from './portraits.js';
import { dialogHref, frameDialogHash } from './routing.js';
import { scheduleLabel } from './schedule.js';

const orientations: readonly Orientation[] = ['landscape', 'portrait'];
const wakeGrace = 5 * 60 * 1000;
let wakeTimer: number | undefined;

type Panel = Pick<Frame, 'width' | 'height' | 'orientation'>;
type FramePicture = { panel: Panel; src: string; photoId: string | null; crop?: Crop | null };
type CurrentPicture = FramePicture & { label: string; missing: string };
type FrameActionOptions = {
  pending: string;
  success: string;
  failure: string;
  refresh?: () => void;
  report?: (text: string, failed?: boolean) => void;
};

export function createFrames({
  state,
  save,
  replaceFrames,
  refreshFrameWorkspace,
}: {
  state: () => State;
  save: Save;
  replaceFrames: (snapshot: State) => void;
  refreshFrameWorkspace: () => void;
}) {
  document.addEventListener('keydown', closeFrameHelp);
  document.addEventListener('error', hideFailedMedia, true);
  document.addEventListener('visibilitychange', updateWakeAlerts);

  return { mount, dispatch, openLinked, pushPhotoDialog };

  function mount(preview: boolean): void {
    workspace.innerHTML = renderFrames(state(), preview);
    bindFrameHelp(workspace);
  }

  function dispatch(control: HTMLButtonElement): void {
    const id = control.dataset['id'];
    const event = control.dataset['action'];
    switch (event) {
      case 'frame-select':
        frameEditor(undefined, { host: id, name: control.dataset['name'] });
        return;
      case 'discover':
        void discoverFrames();
        return;
      case 'frame-sync':
      case 'frame-show': {
        const frame = itemById(state().frames, id);
        if (!frame) return;
        if (event === 'frame-sync') void syncFrame(control, frame);
        else void showFrameNow(control, frame);
        return;
      }
    }
  }

  function pushPhotoDialog(link: HTMLAnchorElement) {
    const frameHash = frameDialogHash();
    const source = link.dataset['photoSource'];
    if (!frameHash || !source || !modal.contains(link)) return;
    const framePhotoOrigin = {
      frameHash,
      source,
      scroll: modal.scrollTop,
      sections: Array.from(modal.querySelectorAll('details'), section => section.open),
    };
    // Save on the parent entry before pushing the photo, even if another entry has the same URL.
    const entry: unknown = history.state;
    history.replaceState({ ...(isRecord(entry) ? entry : {}), framePhotoOrigin }, '');
    pushDialog(link.hash);
  }

  function openLinked(params: URLSearchParams, restore = false, trigger?: HTMLAnchorElement): boolean {
    if (params.has('add-frame')) {
      void discoverFrames(trigger != null);
      return true;
    }
    if (params.has('add-by-ip')) {
      frameEditor();
      return true;
    }
    const id = params.get('frame') ?? params.get('edit-frame');
    const { frames, settings } = state();
    const frame = frames.find(item => String(item.link_id) === id);
    if (!frame) return false;
    if (params.has('frame')) {
      openFrame(frame, settings.timezone);
      if (restore) restorePhotoOrigin();
    } else frameEditor(frame);
    return true;
  }

  function restorePhotoOrigin() {
    const entry: unknown = history.state;
    if (!isRecord(entry) || !isRecord(entry['framePhotoOrigin'])) return;
    const { frameHash, source, scroll, sections } = entry['framePhotoOrigin'];
    if (
      frameHash !== frameDialogHash() ||
      typeof source !== 'string' ||
      typeof scroll !== 'number' ||
      !Array.isArray(sections)
    )
      return;
    modal.querySelectorAll('details').forEach((section, index) => {
      section.open = sections[index] === true;
    });
    find(`.frame-photo[href][data-photo-source="${CSS.escape(source)}"]`, modal)?.focus({
      preventScroll: true,
    });
    modal.scrollTop = scroll;
  }

  function frameEditor(frame?: Frame, candidate?: { host: string | undefined; name: string | undefined }) {
    linkDialog(frame ? { 'edit-frame': String(frame.link_id) } : 'add-by-ip');
    dialog(
      frame ? 'Edit frame' : 'Add frame',
      `<form class="stack">
    ${frame ? '' : '<p class="help">Keep the frame awake and on this network. Registration replaces its current schedule.</p>'}
    <label>IP address<input name="host" autocomplete="off" required placeholder="192.168.1.42" value="${html(frame?.host ?? candidate?.host)}"></label>
    <label>Label<input name="name" required maxlength="120" placeholder="Living room" value="${html(frame?.name ?? candidate?.name)}"></label>
    <fieldset class="orientation"><legend>Orientation</legend>
      ${orientations.map(option => `<label><input type="radio" name="orientation" value="${option}"${option === (frame?.orientation ?? 'landscape') ? ' checked' : ''}>${option.charAt(0).toUpperCase() + option.slice(1)}</label>`).join('')}
    </fieldset>
    <label class="check enhance"><input type="checkbox" name="smart_enhance"${frame?.smart_enhance ? ' checked' : ''}>
      <span>Smart Enhance<br><span class="help">Lift shadows and boost color in darker photos.</span></span>
    </label>
    ${formEnd(frame ? 'Save' : 'Register frame')}
  </form>`,
    );
    const form = required('.dialog-body form', HTMLFormElement, modal);
    const enhance = required('[name="smart_enhance"]', HTMLInputElement, form);
    bindForm(form, () => {
      const name = value(form, 'name');
      const host = value(form, 'host');
      const selected = required('[name="orientation"]:checked', HTMLInputElement, form);
      const fields = {
        name,
        orientation: orientation(selected.value),
        ...(enhance.checked === enhance.defaultChecked ? {} : { smart_enhance: enhance.checked }),
      };
      return frame
        ? save(
            {
              op: 'frame_update',
              id: frame.id,
              ...fields,
              ...(host === frame.host ? {} : { host }),
            },
            'Frame updated.',
            { close: true },
          )
        : save({ op: 'frame_add', host, ...fields }, 'Frame registered.', {
            close: true,
          });
    });
  }

  async function discoverFrames(search = true) {
    linkDialog('add-frame');
    const manual = button('Add by IP', 'frame-add', { href: dialogHref('add-by-ip'), icon: 'plus' });
    // Following a shared link must not start a network search.
    if (!search) {
      dialog('Add frame', `<div class="actions">${button('Search for frames', 'discover')}${manual}</div>`);
      return;
    }
    dialog(
      'Add frame',
      `<div class="stack"><p role="status">Looking for awake frames on your network…</p><div class="actions">${manual}</div></div>`,
    );
    const loadingBody = $('.dialog-body', modal);
    try {
      const { candidates } = await discover();
      if (!modal.open || !loadingBody.isConnected) return;
      loadingBody.innerHTML = `<div class="stack">${
        candidates.length
          ? `<ul class="frame-candidates">${candidates
              .map(candidate => {
                const registered = state().frames.some(frame => frame.host === candidate.host);
                return `<li><div><h3>${html(candidate.name || 'Canvas')}</h3><p class="help">${html(candidate.host)}</p></div>${registered ? badge('Registered') : button('Select', 'frame-select', { id: candidate.host, extra: `data-name="${html(candidate.name)}"`, compact: true })}</li>`;
              })
              .join('')}</ul>`
          : '<p role="status">No frames found. Wake your frame and try again.</p>'
      }<div class="actions">${button('Search again', 'discover')}${manual}</div></div>`;
    } catch (error) {
      if (!modal.open || !loadingBody.isConnected) return;
      loadingBody.innerHTML = `<div class="stack"><p class="alert" role="alert">${html(asError(error).message)}</p><div class="actions">${button('Try again', 'discover')}${manual}</div></div>`;
    }
  }

  function syncFrame(control: HTMLButtonElement, frame: Frame) {
    const body = control.closest('.dialog-body');
    return runFrameAction(
      control,
      { op: 'frame_sync', id: frame.id },
      {
        pending: 'Contacting the frame…',
        success: 'Frame status synced.',
        failure: 'Could not sync the frame',
        report(text, failed) {
          if (!modal.open || !body?.isConnected) {
            flash(text, failed);
            return;
          }
          const status = $('[data-frame-sync-status]', body);
          status.classList.toggle('is-error', Boolean(failed));
          status.textContent = text;
        },
        refresh() {
          const { frames, settings } = state();
          const current = itemById(frames, frame.id);
          if (current && modal.open && body?.isConnected) {
            const facts = $('[data-frame-facts]', body);
            const sections = Array.from(facts.querySelectorAll('details'), section => section.open);
            facts.innerHTML = frameFacts(current, settings.timezone);
            facts.querySelectorAll('details').forEach((section, index) => {
              section.open = sections[index] ?? false;
            });
            bindFrameHelp(facts);
            updateWakeAlerts();
          }
        },
      },
    );
  }

  function showFrameNow(control: HTMLButtonElement, frame: Frame) {
    const { photo_id, crop } = frame.preview;
    if (photo_id == null) return;
    return runFrameAction(
      control,
      {
        op: 'frame_show',
        id: frame.id,
        photo_id,
        next_wake: frame.next_wake,
        orientation: frame.orientation,
        crop,
        smart_enhance: frame.smart_enhance,
      },
      {
        pending: 'Uploading to the frame…',
        success: 'Photo uploaded. Display isn’t confirmed. The wake schedule hasn’t changed.',
        failure: 'Could not show the photo now',
      },
    );
  }

  async function runFrameAction(
    control: HTMLButtonElement,
    command: Extract<Action, { op: 'frame_sync' | 'frame_show' }>,
    { pending, success, failure, refresh, report = flash }: FrameActionOptions,
  ) {
    if (isUpdating()) {
      report('Please wait for the current update to finish.', true);
      return;
    }
    control.setAttribute('aria-disabled', 'true');
    control.setAttribute('aria-busy', 'true');
    report(pending);
    let status = { text: success, failed: false };
    try {
      await updateWorkspace(async () => {
        try {
          await action(command);
        } catch (error) {
          if (!(error instanceof ApiError) || error.status !== 409) throw asError(error);
          status = { text: error.message, failed: true };
        }
        try {
          // Refresh frame telemetry without replacing the editor or advancing the library's SSE revision.
          replaceFrames(await getState());
          refreshFrameWorkspace();
          refresh?.();
        } catch (error) {
          status = {
            text: `${status.text} Could not reload frame status: ${asError(error).message}`,
            failed: true,
          };
        }
      });
    } catch (error) {
      status = { text: `${failure}: ${asError(error).message}`, failed: true };
    } finally {
      control.removeAttribute('aria-disabled');
      control.removeAttribute('aria-busy');
    }
    report(status.text, status.failed);
  }
}

export function switchFrameView(gallery: HTMLElement, preview: boolean): void {
  if (gallery.classList.contains('previewing') === preview) return;
  const control = required('.frame-switch', HTMLAnchorElement, gallery);
  if (
    document.activeElement?.matches(
      '.frame-help button, .frame-pair .frame-photo, .frame-occasion, [data-action="frame-show"]',
    )
  ) {
    control.focus({ preventScroll: true });
  }
  gallery.classList.toggle('previewing', preview);
  control.href = preview ? '#frames' : '#frames/preview';
  // The cards stay mounted, but opening their settings in a new tab must keep the active view.
  for (const link of document.querySelectorAll<HTMLAnchorElement>(
    '#tools a[data-action="discover"], .frame-title',
  )) {
    link.href = dialogHref(link.hash.split('?')[1] ?? '');
  }
  const [toPreview, toCurrent] = control.children;
  toPreview?.setAttribute('aria-hidden', String(preview));
  toCurrent?.setAttribute('aria-hidden', String(!preview));
  for (const tip of gallery.querySelectorAll('[role="tooltip"]')) {
    if (tip instanceof HTMLElement) tip.hidden = true;
  }
  refreshFramePictures(gallery, preview);
}

export function updateWakeAlerts(): void {
  window.clearTimeout(wakeTimer);
  const now = Date.now();
  let next = Infinity;
  for (const wake of document.querySelectorAll('#workspace [data-wake-due], #modal[open] [data-wake-due]')) {
    if (!(wake instanceof HTMLElement)) continue;
    const due = Number(wake.dataset['wakeDue']);
    const overdue = now >= due;
    if (wake.classList.contains('frame-warning') !== overdue) {
      wake.classList.toggle('frame-warning', overdue);
      $('[data-wake-label]', wake).textContent = overdue ? 'Wake overdue' : 'Next wake';
    }
    if (!overdue) next = Math.min(next, due);
  }
  if (!document.hidden && Number.isFinite(next))
    wakeTimer = window.setTimeout(updateWakeAlerts, Math.min(next - now, 60_000));
}

function renderFrames(state: State, preview: boolean) {
  if (!state.frames.length) {
    const schedule = scheduleLabel(state.settings, ' · ');
    return `<section class="setup">
      <div class="frame-screen portrait"><div class="mat"><img src="/static/frame-study.svg" alt="" width="480" height="640"></div></div>
      <div><p class="caption">BLOOMIN8 Canvas</p><h1>Add your first frame</h1>
        <p>Wake your Canvas and connect it to the same network as Stillroom. Keep it awake while you pair it.</p>
        <div class="actions">${button('Add frame', 'discover', { href: dialogHref('add-frame'), icon: 'plus', primary: true })}</div>
        <a href="#photos">Photos <span>${photoCount(state.photo_total)}</span>${icon('arrow')}</a>
        <a href="#calendar">Calendar <span>${html(schedule)}</span>${icon('arrow')}</a>
      </div></section>`;
  }
  const views = state.frames.map(frame => ({
    frame,
    current: currentPicture(frame),
    next: nextPicture(frame),
  }));
  const picks = state.frames.map(frame => frame.preview.photo_id).filter(id => id != null);
  const cards = views.map(({ frame, current, next }) => {
    const shared = picks.filter(id => id === frame.preview.photo_id).length > 1;
    const occasion = state.rules.find(rule => rule.id === frame.preview.rule_id);
    return frameCard(frame, current, next, shared, state.settings.timezone, occasion);
  });
  const timezone = html(state.settings.timezone);
  return `<section class="frame-gallery${preview ? ' previewing' : ''}">
    <header class="page-head">
      <p class="caption" aria-live="polite"><span>Current photos · ${timezone}</span><span>Next photos · ${timezone}</span></p>
      <h1>Frames</h1>
      <a class="frame-switch" data-action="frame-switch" href="${preview ? '#frames' : '#frames/preview'}">
        <span aria-hidden="${preview}">${framePrints(views.map(({ next }) => next))}<span class="switch-label">Preview${icon('arrow')}</span></span>
        <span aria-hidden="${!preview}"><span class="switch-label">${icon('arrow')}Current</span>${framePrints(views.map(({ current }) => current))}</span>
      </a>
    </header>
    <div class="frame-grid">${cards.join('')}</div></section>`;
}

function frameCard(
  frame: Frame,
  current: CurrentPicture,
  next: FramePicture,
  shared: boolean,
  timezone: string,
  occasion?: State['rules'][number],
) {
  const { panel, src, crop, label, missing } = current;
  const battery =
    frame.battery != null && frame.battery >= 0 && frame.battery <= 20
      ? frameHelp(frame, 'battery', icon('battery'), `Low battery · ${frame.battery}%`)
      : '';
  const link = photoLink(
    current.photoId,
    `Photo details: current photo on ${frame.name}`,
    `current-${frame.id}`,
    '#frames',
  );
  return `<article>
    <div class="frame-pair">
      ${frameScreen(panel, picture(src, crop, ` data-picture-unavailable="${missing}"`), battery, link)}
      ${previewImage(frame, next)}
    </div>
    <div>
      <p class="caption"><span>${html(panel.orientation)}<span data-picture-status>${src ? label : missing}</span></span>
        <span>${html(frame.orientation)}<span data-preview-status>${next.src ? '' : 'No new photo'}</span></span></p>
      ${frameTitle(frame)}
      <div class="spread preview-status">
        <p class="help" role="status">${frameWake(frame, timezone)}${shared ? '<span class="on-preview"> · Shared pick</span>' : ''}</p>
        ${next.src ? button('Show now', 'frame-show', { id: frame.id, plain: true, extra: `aria-label="Show now on ${html(frame.name)}"` }) : ''}
      </div>
      ${occasion ? `<a class="on-preview frame-occasion" href="${html(dialogHref({ date: occasion.id }, '#calendar'))}" aria-label="Special date: ${html(occasion.title)}">${icon('calendar')}${html(occasion.title)}</a>` : ''}
    </div>
  </article>`;
}

function currentPicture(frame: Frame): CurrentPicture {
  const last = frame.history.find(item => item.confirmed === true);
  if (last)
    return {
      panel: last,
      photoId: last.photo_id,
      crop: last.crop,
      src: last.photo_id == null ? '' : thumbUrl(last.photo_id, last.smart_enhance),
      label: '',
      missing: 'Confirmed picture unavailable',
    };
  const src = frame.snapshot ? `/api/frames/${encodeURIComponent(frame.id)}/snapshot` : '';
  return { panel: frame, src, photoId: null, label: 'Last known picture', missing: 'No confirmed display' };
}

function nextPicture(frame: Frame): FramePicture {
  const { photo_id, crop } = frame.preview;
  return {
    panel: frame,
    photoId: photo_id,
    src: photo_id == null ? '' : thumbUrl(photo_id, frame.smart_enhance),
    crop,
  };
}

function framePrints(pictures: FramePicture[]) {
  const prints = pictures.filter(view => view.src).slice(0, 3);
  if (!prints.length) return '';
  return `<span class="frame-prints" aria-hidden="true">${prints
    .map(
      ({ panel, src, crop }) =>
        `<span style="--panel-aspect:${panelAspect(panel)}">${imageMedia(picture(src, crop), 'print-photo')}</span>`,
    )
    .join('')}</span>`;
}

function frameScreen(panel: Panel, image: string, help = '', link?: PhotoLink) {
  const portrait = panel.orientation === 'portrait';
  const canvas285 =
    Math.min(panel.width, panel.height) === 2160 && Math.max(panel.width, panel.height) === 3060;
  const classes = `frame-screen${portrait ? ' portrait' : ''}${canvas285 ? ' canvas-285' : ''}`;
  const content = `<span class="mat">${imageMedia(image, 'frame-picture')}</span>`;
  return `<div class="frame-image">${photoSurface('div', classes, `--panel-aspect:${panelAspect(panel)}`, content, link)}${help}</div>`;
}

function panelAspect({ width, height, orientation }: Panel) {
  const portrait = orientation === 'portrait';
  const short = Math.min(width, height),
    long = Math.max(width, height);
  if (short > 0 && Number.isFinite(long)) return portrait ? short / long : long / short;
  return portrait ? 3 / 4 : 4 / 3;
}

function frameTitle(frame: Frame) {
  return `<h2><a class="frame-title" href="${html(dialogHref({ frame: frame.link_id }))}" data-action="frame-open" data-id="${html(frame.id)}" aria-label="Open ${html(frame.name)} frame">${html(frame.name)}${icon('chevron')}</a></h2>`;
}

function frameWake(frame: Frame, timezone: string, full = false) {
  const due = Date.parse(frame.next_wake) + wakeGrace;
  if (!Number.isFinite(due))
    return full ? '<div><dt>Next wake</dt><dd>Not scheduled</dd></div>' : 'No wake scheduled';
  const date = formatDate(frame.next_wake, full ? 'timestamp' : 'brief', timezone);
  if (full)
    return `<div data-wake-due="${due}"><dt data-wake-label>Next wake</dt><dd>${html(date)}</dd></div>`;
  return `<span data-wake-due="${due}"><span data-wake-label>Next wake</span><span class="brief-time"> ${html(date)}</span></span>`;
}

function openFrame(frame: Frame, timezone: string) {
  linkDialog({ frame: String(frame.link_id) });
  dialog(
    frame.name,
    `<div class="stack">
    <div><div class="spread frame-modal-tools"><p class="caption">${html(frame.orientation || 'Canvas')}${frame.smart_enhance ? ' · Smart Enhance' : ''}</p><div class="actions">${button('Sync now', 'frame-sync', { id: frame.id, plain: true })}${button('Edit frame', 'frame-edit', { href: dialogHref({ 'edit-frame': frame.link_id }), plain: true })}</div></div>
    <p class="frame-action-status help" data-frame-sync-status role="status"></p></div>
    <div class="stack" data-frame-facts>${frameFacts(frame, timezone)}</div></div>`,
  );
  bindFrameHelp(modal);
  updateWakeAlerts();
}

function frameFacts(frame: Frame, timezone: string) {
  return `<dl class="facts">
    <div><dt>Battery</dt><dd>${frame.battery != null ? `${html(frame.battery)}%` : 'Not reported'}</dd></div>
    <div><dt>Last contact</dt><dd>${frame.last_seen ? html(formatDate(frame.last_seen, 'timestamp', timezone)) : 'Not contacted yet'}</dd></div>
    ${frameWake(frame, timezone, true)}</dl>
    ${frameHistory(frame, timezone)}
    <details><summary>Device details</summary><dl class="facts">
    <div><dt>IP address</dt><dd>${html(frame.host)}</dd></div>
    <div><dt>Resolution</dt><dd>${html(frame.width)} × ${html(frame.height)} px</dd></div>
    <div><dt>Model</dt><dd>BLOOMIN8 Canvas</dd></div>
    <div><dt>Firmware</dt><dd>${html(frame.version || 'Not reported')}</dd></div></dl></details>
    <details><summary>Next photo</summary>${previewImage(frame, nextPicture(frame), 'detail')}</details>`;
}

function frameHistory(frame: Frame, timezone: string) {
  const list = frame.history
    .map(entry => {
      const confirmed = entry.confirmed === true;
      const status = confirmed
        ? 'Confirmed'
        : entry.confirmed === false
          ? 'Display failed'
          : entry.immediate
            ? 'Uploaded, unconfirmed'
            : 'Offered';
      const date = formatDate(entry.offered_at, 'timestamp', timezone);
      const link = photoLink(
        entry.photo_id,
        `Open photo from ${date} · ${status}`,
        `history-${entry.offered_at}`,
        frame,
      );
      const thumb = photoSurface(
        'span',
        'history-image',
        `--history-aspect:${panelAspect(entry)}`,
        media(entry.photo_id, 'history-thumb', entry),
        link,
      );
      return `<li><div class="history-entry">${thumb}<div>${html(status)}<p class="help">${html(date)}<span data-history-unavailable${link ? ' hidden' : ''}> · Photo unavailable</span></p></div></div></li>`;
    })
    .join('');
  return `<div><h3>Display history</h3>${list ? `<ul class="log">${list}</ul>` : '<p class="muted">No pictures have been offered yet.</p>'}</div>`;
}

function previewImage(frame: Frame, { src, crop, photoId }: FramePicture, context = 'preview') {
  const { reason } = frame.preview;
  if (!src)
    return `<div class="frame-screen"><p class="help">${html(reason || 'No photo is predicted yet.')}</p></div>`;
  const help = frameHelp(
    frame,
    `${context}-reason`,
    '<span aria-hidden="true">?</span>',
    'Why this photo?',
    reason,
  );
  const link = photoLink(
    photoId,
    `Photo details: next photo for ${frame.name}`,
    `${context}-${frame.id}`,
    context === 'detail' ? frame : '#frames/preview',
  );
  return frameScreen(frame, picture(src, crop), help, link);
}

type PhotoLink = { href: string; label: string; source: string };

function photoLink(
  photo: string | null,
  label: string,
  source: string,
  parent: '#frames' | '#frames/preview' | Frame,
): PhotoLink | undefined {
  if (photo == null) return;
  // Both gallery views stay mounted. Only modal links inherit the current view.
  const href =
    typeof parent === 'string' ? dialogHref({ photo }, parent) : dialogHref({ frame: parent.link_id, photo });
  return { href, label, source };
}

function photoSurface(
  tag: 'div' | 'span',
  classes: string,
  style: string,
  content: string,
  link?: PhotoLink,
) {
  if (!link) return `<${tag} class="${classes}" style="${style}">${content}</${tag}>`;
  return `<a class="${classes} frame-photo" style="${style}" href="${html(link.href)}" aria-label="${html(link.label)}" data-photo-source="${html(link.source)}">${content}</a>`;
}

function frameHelp(frame: Frame, kind: string, symbol: string, label: string, description?: string) {
  const id = `${kind}-${encodeURIComponent(frame.id)}`;
  const describedBy = description ? ` aria-describedby="tip-${id}"` : '';
  return `<div class="frame-help"><button type="button" id="${id}" aria-label="${html(label)}"${describedBy}>${symbol}</button>
    <p role="tooltip" id="tip-${id}" hidden>${html(description ?? label)}</p></div>`;
}

function bindFrameHelp(root: HTMLElement) {
  for (const help of root.querySelectorAll('.frame-help')) {
    if (!(help instanceof HTMLElement)) continue;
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
    trigger.onblur = () => {
      tip.hidden = true;
    };
    trigger.onclick = () => {
      trigger.focus({ preventScroll: true });
      tip.hidden = !tip.hidden;
    };
  }
}

function closeFrameHelp(event: KeyboardEvent) {
  if (event.key !== 'Escape') return;
  const tip = find('.frame-help [role="tooltip"]:not([hidden])', modal.open ? modal : workspace);
  if (tip) {
    event.preventDefault();
    tip.hidden = true;
  }
}

function hideFailedMedia(event: Event) {
  const img = event.target;
  if (!(img instanceof HTMLImageElement) || !img.closest('.media')) return;
  const article = img.closest('article');
  const unavailable = img.dataset['pictureUnavailable'];
  if (article && unavailable) $('[data-picture-status]', article).textContent = unavailable;
  else if (article && img.closest('.frame-pair'))
    $('[data-preview-status]', article).textContent = 'Preview unavailable';
  const prints = img.closest('.frame-prints');
  if (prints) {
    img.closest('.frame-prints > span')?.remove();
    if (!prints.childElementCount) prints.remove();
  }
  const historyEntry = img.closest('.history-entry');
  if (historyEntry) $('[data-history-unavailable]', historyEntry).hidden = false;
  const link = img.closest('.frame-photo[href]');
  if (link) {
    if (document.activeElement === link)
      (find('.frame-title', article ?? modal) ?? $('#modal-title', modal)).focus({ preventScroll: true });
    link.removeAttribute('href');
    link.removeAttribute('aria-label');
  }
  img.hidden = true;
}
