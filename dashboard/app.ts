import { action, ApiError, getPhoto, getState, type Save } from './api.js';
import { createCalendar } from './calendar.js';
import { parseUpdate, type State, type Update } from './contracts.js';
import { bindDialogs, flash, isUpdating, modal, run, updateWorkspace, workspace } from './dialogs.js';
import { $, asError, button, find, itemById, page, replacementControl } from './dom.js';
import { createFrames, switchFrameView, updateWakeAlerts } from './frames.js';
import { createPhotos } from './photos.js';
import { bindPortraits } from './portraits.js';
import { dialogHref, dialogParams, frameDialogHash, pageHash, route } from './routing.js';
import { createSubjects, subjectsSkeleton } from './subjects.js';
import { createThemes, themesSkeleton } from './themes.js';

$('.skip-link').addEventListener('click', event => {
  event.preventDefault();
  workspace.focus();
});
const retry = $('[data-action="start"]', workspace);
retry.addEventListener('click', () => {
  void start();
});
void start();

async function start() {
  const status = $('#startup-status');
  const skeleton = $('#startup-skeleton');
  if (retry.getAttribute('aria-disabled') === 'true') return;
  retry.setAttribute('aria-disabled', 'true');
  retry.setAttribute('aria-busy', 'true');
  status.classList.remove('alert');
  status.textContent = 'Opening Stillroom…';
  skeleton.innerHTML = startupSkeleton();
  skeleton.hidden = false;
  let snapshot: State;
  try {
    snapshot = await getState();
  } catch (error) {
    status.classList.add('alert');
    status.textContent = `Can’t open Stillroom: ${asError(error).message}`;
    retry.hidden = false;
    return;
  } finally {
    skeleton.hidden = true;
    retry.removeAttribute('aria-disabled');
    retry.removeAttribute('aria-busy');
  }
  openDashboard(snapshot);
}

function startupSkeleton() {
  const { main, subjectId, themeId } = route();
  if (main === 'themes') return themesSkeleton(themeId);
  if (main === 'frames')
    return `<div class="frame-grid">
    <article><div class="frame-screen"></div><div class="skeleton-copy"></div></article></div>`;
  if (main === 'calendar')
    return `<div class="calendar">${'<div class="rule-card"><div class="skeleton-copy"></div></div>'.repeat(3)}</div>`;
  if (main === 'subjects') return `<div class="subjects">${subjectsSkeleton(subjectId)}</div>`;
  return `<div class="photo-grid"><div class="photo-row">${'<div class="photo-placeholder"></div>'.repeat(8)}</div></div>`;
}

function openDashboard(initial: State) {
  let data = initial;
  const state = () => data;
  const save: Save = (command, success, options = {}) =>
    updateWorkspace(async () => {
      const body = find('.dialog-body', modal);
      await action(command);
      const before = data;
      try {
        await readState();
      } catch (error) {
        if (modal.open && body?.isConnected) modal.close();
        flash(`${success} Could not reload the workspace: ${asError(error).message}`, true);
        return;
      }
      if (route().main === 'calendar' && command.op !== 'settings') calendar.refreshRules(before);
      else if (route().main === 'themes' || route().main === 'subjects') await refreshGallery();
      else render();
      if (modal.open && body?.isConnected) {
        const { photoId, themeFocus, focusAction } = options;
        if (options.close) modal.close();
        if (photoId != null) {
          try {
            const photo = itemById(data.photos, photoId) ?? (await getPhoto(photoId));
            if (modal.open && body.isConnected) {
              photos.openPhoto(photo, focusAction ? { focusAction } : {});
              if (themeFocus) {
                for (const input of modal.querySelectorAll('input')) {
                  if (input.dataset['photoTheme'] === themeFocus) input.focus();
                }
              }
            }
          } catch (error) {
            if (modal.open && body.isConnected) modal.close();
            flash(`${success} Could not reload the photo: ${asError(error).message}`, true);
            return;
          }
        }
      }
      if (command.op === 'settings') find('.schedule summary')?.focus({ preventScroll: true });
      flash(success);
    });
  const frames = createFrames({
    state,
    save,
    refreshFrameWorkspace,
    replaceFrames({ frames, frame_revision }) {
      data = { ...data, frames, frame_revision };
    },
  });
  const themes = createThemes(save);
  const subjects = createSubjects({ render, openLinkedDialog, readState });
  const photos = createPhotos({
    state,
    save,
    render,
    readState,
    refreshGallery,
    sectionPhotos: section =>
      section === 'members' || section === 'suggestions'
        ? subjects.photoOrder(section)
        : themes.photoOrder(section),
  });
  const calendar = createCalendar({ state, save });

  bindPortraits();
  bindDialogs({
    deleting: photos.deleting,
    restoreFocus: photos.restoreFocus,
    onClose() {
      photos.closePhoto();
      updateWakeAlerts();
    },
  });
  // Native restoration runs before the virtual grid and async subject list are ready.
  history.scrollRestoration = 'manual';
  const positions = new Map<string, number>();
  const framesLink = $('.navigation [href="#frames"]');
  let mounted: string | undefined;
  document.addEventListener('click', dispatch);
  // Keep Space activation on button-style links and gallery tiles.
  document.addEventListener('keydown', event => {
    if (event.key !== ' ' || event.defaultPrevented || modified(event)) return;
    if (event.target instanceof HTMLAnchorElement && event.target.matches('[data-action], [data-merge]')) {
      event.preventDefault();
      if (!event.repeat) event.target.click();
    }
  });
  window.addEventListener('hashchange', navigate);
  const focus = document.activeElement === retry;
  applyState(initial);
  render();
  if (focus) workspace.focus();
  openLinkedDialog();
  watchUpdates();

  async function readState() {
    applyState(await getState());
  }

  function applyState(snapshot: State) {
    data = snapshot;
    photos.resetPhotoCatalog(snapshot.photo_total, snapshot.photo_days, new Map([[0, snapshot.photos]]));
  }

  function render() {
    const { main, subjectId, themeId, preview } = route();
    const key = main === 'frames' ? '#frames' : pageHash();
    if (mounted) positions.set(mounted, window.scrollY);
    if (main !== 'photos') photos.unmount();
    if (mounted !== key) window.scrollTo(0, 0);
    mounted = key;
    const top = positions.get(key) ?? 0;
    for (const link of $('.navigation').querySelectorAll('a')) {
      if (link.hash.split('/')[0] === `#${main}`) {
        link.setAttribute('aria-current', 'page');
        document.title = `${link.textContent} · Stillroom`;
      } else link.removeAttribute('aria-current');
    }
    $('#tools').innerHTML =
      main === 'frames' && data.frames.length
        ? button('Add frame', 'discover', { href: dialogHref('add-frame'), icon: 'plus', plain: true })
        : main === 'photos'
          ? photos.uploadButton()
          : main === 'themes' && !themeId
            ? button('Add theme', 'theme-add', { href: dialogHref('new'), icon: 'plus', plain: true })
            : '';
    switch (main) {
      case 'frames':
        framesLink.setAttribute('href', preview ? '#frames/preview' : '#frames');
        frames.mount(preview);
        break;
      case 'photos':
        photos.mount(top);
        break;
      case 'subjects': {
        workspace.innerHTML = `${subjectId ? '' : page('Subjects')}<div class="subjects">${subjectsSkeleton(subjectId)}</div>`;
        const root = $('.subjects', workspace);
        mounted = undefined;
        void subjects.loadSubjects(root).then(() => {
          if (!root.isConnected) return;
          mounted = key;
          window.scrollTo(0, top);
        });
        break;
      }
      case 'themes':
        mounted = undefined;
        void themes.mount(data.themes, themeId).then(() => {
          if (pageHash() !== key) return;
          mounted = key;
          window.scrollTo(0, top);
        });
        break;
      case 'calendar':
        calendar.mount();
        break;
    }
    if (main === 'frames' || main === 'calendar') window.scrollTo(0, top);
    updateWakeAlerts();
  }

  async function refreshGallery() {
    const focused = document.activeElement;
    const { main, themeId } = route();
    if (main === 'themes') await themes.mount(data.themes, themeId);
    else if (main === 'subjects') await subjects.loadSubjects($('.subjects', workspace));
    restoreFocus(focused);
  }

  function refreshFrameWorkspace() {
    if (route().main !== 'frames') return;
    const focused = document.activeElement;
    render();
    restoreFocus(focused);
  }

  function restoreFocus(focused: Element | null) {
    if (focused && !focused.isConnected)
      (replacementControl(focused) ?? workspace).focus({ preventScroll: true });
  }

  function modified(event: MouseEvent | KeyboardEvent) {
    return event.metaKey || event.ctrlKey || event.shiftKey || event.altKey;
  }

  function dispatch(event: MouseEvent) {
    if (!(event.target instanceof Element)) return;
    // Only handle plain clicks on dialogs in this view. Leave other navigation to the browser.
    const link = event.target.closest('a[href^="#"]');
    if (link instanceof HTMLAnchorElement) {
      if (event.defaultPrevented || event.button || modified(event)) return;
      if (!link.hash.includes('?') || pageHash(link.hash) !== pageHash()) return;
      event.preventDefault();
      link.focus({ preventScroll: true });
      if (link.matches('.frame-photo')) frames.pushPhotoDialog(link);
      openLinkedDialog({ trigger: link });
      return;
    }
    const control = event.target.closest('[data-action]');
    if (
      !(control instanceof HTMLButtonElement) ||
      control.disabled ||
      control.getAttribute('aria-disabled') === 'true'
    )
      return;
    if (!modal.open) control.focus({ preventScroll: true });
    switch (control.dataset['action']) {
      case 'modal-close':
        modal.close();
        return;
      case 'subjects-retry':
        void run(control, () => subjects.loadSubjects($('.subjects', workspace)));
        return;
    }
    const { main } = route();
    if (main === 'frames' && !(modal.contains(control) && dialogParams().has('photo')))
      frames.dispatch(control);
    else if (main === 'calendar') calendar.dispatch(control);
    else if (main !== 'themes' || modal.contains(control)) photos.dispatch(control);
  }

  function navigate(event: HashChangeEvent) {
    if (event.newURL !== location.href) return;
    const previous = new URL(event.oldURL).hash;
    const frameDialog = frameDialogHash();
    // Back/Forward between a frame and one of its photos reuses the dialog.
    const sameFrame = frameDialog != null && frameDialog === frameDialogHash(previous);
    if (modal.open && !sameFrame) modal.close();
    if (pageHash(previous) !== pageHash()) {
      const { main, preview } = route();
      const gallery = find('.frame-gallery', workspace);
      if (gallery && main === 'frames') {
        framesLink.setAttribute('href', preview ? '#frames/preview' : '#frames');
        switchFrameView(gallery, preview);
      } else {
        render();
        workspace.focus({ preventScroll: true });
      }
    }
    subjects.syncSplitRoute();
    const restoreFrame = sameFrame && dialogParams(previous).has('photo') && !dialogParams().has('photo');
    if (restoreFrame) photos.closePhoto();
    openLinkedDialog({ replace: sameFrame, restoreFrame });
  }

  function openLinkedDialog({
    replace = false,
    restoreFrame = false,
    trigger,
  }: {
    replace?: boolean;
    restoreFrame?: boolean;
    trigger?: HTMLAnchorElement;
  } = {}) {
    const hash = trigger?.hash ?? location.hash;
    if (!hash.includes('?') || (modal.open && !replace && !trigger)) return;
    const params = dialogParams(hash);
    const { main } = route();
    const photoId = params.get('photo');
    if (main !== 'calendar' && photoId && /^[a-f0-9]{64}$/.test(photoId)) {
      void photos.openPhotoById(photoId, params.get('region'), trigger);
      return;
    }
    if (main === 'frames' && frames.openLinked(params, restoreFrame, trigger)) return;
    if (main === 'themes' && themes.openLinked(params, itemById(data.themes, route().themeId))) return;
    if (main === 'calendar' && calendar.openLinked(params)) return;
    if (main === 'subjects' && subjects.openLinkedSubject(params)) return;
    if (!trigger) history.replaceState(null, '', pageHash());
    flash('This link is no longer available.');
  }

  // Reconnects supply a baseline, including work that finished between the
  // initial state request and opening the stream.
  function watchUpdates() {
    let stream: EventSource | undefined;
    let latest: Update | undefined;
    let timer: number | undefined;
    let syncing = false;
    const behind = () =>
      latest && (latest.library > data.library_revision || latest.frames > data.frame_revision);
    const busy = () =>
      isUpdating() ||
      photos.busy() ||
      modal.open ||
      find(
        '[data-action="subject-select"][aria-busy="true"], .subject-selection, .split-selection, .matches input:checked, .theme-selection, .frame-picture canvas, .frame-help [role="tooltip"]:not([hidden])',
        workspace,
      );
    const retrySync = (delay: number) =>
      window.setTimeout(() => {
        void sync();
      }, delay);

    async function sync() {
      clearTimeout(timer);
      if (syncing || document.hidden || !behind()) return;
      if (busy()) {
        timer = retrySync(500);
        return;
      }
      syncing = true;
      const before = data;
      const hash = location.hash;
      try {
        const snapshot = await getState();
        const library = snapshot.library_revision !== before.library_revision;
        const root = library && find('.subjects', workspace);
        const view = root && (await subjects.fetchSubjects());
        // A foreground edit, dialog or navigation always wins over a slow read.
        if (
          busy() ||
          document.hidden ||
          data !== before ||
          location.hash !== hash ||
          (root && !root.isConnected)
        )
          return;
        if (library) applyState(snapshot);
        else data = snapshot;
        refreshFrameWorkspace();
        const focused = document.activeElement;
        const { main } = route();
        if (library && main === 'photos') {
          photos.updatePhotoDetail();
          photos.schedule();
        }
        if (root && view) subjects.showSubjects(root, view);
        if (library && main === 'themes') await refreshGallery();
        if (main === 'calendar') calendar.refreshRules(before);
        restoreFocus(focused);
      } catch (error) {
        if (
          error instanceof ApiError &&
          error.status === 404 &&
          location.hash === hash &&
          !busy() &&
          find('.subjects', workspace)
        ) {
          location.hash = '#subjects';
          flash('This subject is no longer available.');
        } else {
          flash(`Could not load updates: ${asError(error).message} Retrying…`, true);
        }
      } finally {
        syncing = false;
        if (behind()) timer = retrySync(3000);
      }
    }

    function connect() {
      stream?.close();
      if (document.hidden) return;
      stream = new EventSource('/api/updates');
      stream.addEventListener('update', event => {
        if (!(event instanceof MessageEvent)) return;
        const update = parseUpdate(event.data);
        if (!update) return;
        latest = update;
        if (update.pending !== null && !photos.busy() && update.library === data.library_revision) {
          data.analysis_pending = update.pending;
          photos.updatePhotoDetail();
        }
        void sync();
      });
    }
    document.addEventListener('visibilitychange', connect);
    connect();
  }
}
