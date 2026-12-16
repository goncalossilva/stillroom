import {
  action,
  ApiError,
  getPhoto,
  getPhotoIds,
  getPhotos,
  uploadPhoto,
  type Save,
  type ThemeFocus,
} from './api.js';
import {
  kind,
  normalizedRegion,
  type Crop,
  type Photo,
  type PhotoDay,
  type Region,
  type State,
} from './contracts.js';
import {
  bindForm,
  closeDialogTo,
  dialog,
  flash,
  formEnd,
  formError,
  formErrorMarkup,
  linkDialog,
  modal,
  run,
  updateWorkspace,
  workspace,
} from './dialogs.js';
import {
  $,
  asError,
  badge,
  button,
  field,
  find,
  formatDate,
  html,
  icon,
  itemById,
  kindLabel,
  loadingSkeleton,
  page,
  photoCount,
  replacementControl,
  required,
  value,
} from './dom.js';
import { PhotoGrid, PhotoSelection, photoPage, photoTile, selectionKey, type GridPosition } from './grid.js';
import { createPhotoBrowser, type SectionPhotos } from './photo-browser.js';
import { exampleHint, media, nameInput, portraitImage, sameName, subjectUrl, thumbUrl } from './portraits.js';
import { pageHash, photoDialogParams, photoHref, route } from './routing.js';

const photoDeleteBatchSize = 800;
const groupingKey = 'stillroom.groupByDate';
const dimensions: readonly [keyof Crop, string][] = [
  ['x', 'Left'],
  ['y', 'Top'],
  ['w', 'Width'],
  ['h', 'Height'],
];

type Catalog = {
  total: number;
  revision: number;
  days: readonly PhotoDay[];
  pages: Map<number, readonly Photo[]>;
  pending: Map<number, AbortController>;
  failed: Set<number>;
};

type UploadBatch = {
  controller: AbortController;
  total: number;
  added: number;
  duplicates: number;
  failed: { name: string; error: string }[];
  busy: boolean;
  reloadError?: string;
};

type OpenPhotoOptions = { focusAction?: string; themeFocus?: ThemeFocus; backgroundId?: string };
type Box = [number, number, number, number];
type Point = [number, number];

export function createPhotos({
  render,
  readState,
  state,
  save,
  refreshGallery,
  sectionPhotos,
}: {
  refreshGallery: () => Promise<void>;
  sectionPhotos: SectionPhotos;
  render: () => void;
  readState: () => Promise<void>;
  state: () => State;
  save: Save;
}) {
  let photoCatalog: Catalog = {
    total: 0,
    revision: state().library_revision,
    days: [],
    pages: new Map(),
    pending: new Map(),
    failed: new Set(),
  };
  let photoGrid: PhotoGrid | undefined;
  let lastPosition: GridPosition | undefined;
  let groupByDate = true;
  try {
    groupByDate = localStorage.getItem(groupingKey) !== 'false';
  } catch {
    // Storage can be disabled. Keep the preference for this visit instead.
  }
  let activePhoto: Photo | undefined;
  let dateEditor: { photoId: string; form: HTMLFormElement } | undefined;
  let editorReturn:
    | { top: number; selector: string; backgroundOpen: boolean; boxesHidden: boolean; themesOpen: boolean }
    | undefined;
  let photoSelection: PhotoSelection | undefined;
  let photoUpload: UploadBatch | undefined;
  let deletingPhotos = false;
  const browser = createPhotoBrowser(() => photoCatalog, openPhoto, loadPhotoPage, sectionPhotos);
  const fileInput = required('#photo-files', HTMLInputElement);
  const regionLabels = new ResizeObserver(entries => {
    for (const { target } of entries) {
      const box = target.closest('.region-box');
      if (!box) continue;
      const name = $('.region-name', box);
      box.classList.toggle(
        'show-name',
        name.offsetWidth <= box.clientWidth && name.offsetHeight * 2 <= box.clientHeight,
      );
    }
  });

  fileInput.addEventListener('change', () => {
    const files = Array.from(fileInput.files ?? []);
    fileInput.value = '';
    void uploadPhotos(files);
  });
  workspace.addEventListener('click', event => {
    const checkbox = event.target instanceof Element ? event.target.closest('[data-photo-select]') : null;
    if (!(checkbox instanceof HTMLInputElement) || !photoSelection) return;
    checkbox.focus({ preventScroll: true });
    togglePhotoSelection(checkbox, event.shiftKey, checkbox.checked);
  });
  document.addEventListener('dragover', event => {
    const library = find('#photo-library', workspace);
    if (!library || !event.dataTransfer?.types.includes('Files')) return;
    event.preventDefault();
    const accept = isPhotoDropTarget(event.target) && canUploadPhotos();
    event.dataTransfer.dropEffect = accept ? 'copy' : 'none';
    library.classList.toggle('is-drop-target', accept);
  });
  document.addEventListener('dragleave', event => {
    const library = find('#photo-library.is-drop-target', workspace);
    if (library && !isPhotoDropTarget(event.relatedTarget)) library.classList.remove('is-drop-target');
  });
  document.addEventListener('drop', event => {
    const library = find('#photo-library', workspace);
    if (!library || !event.dataTransfer?.types.includes('Files')) return;
    event.preventDefault();
    library.classList.remove('is-drop-target');
    if (isPhotoDropTarget(event.target)) void uploadPhotos([...event.dataTransfer.files]);
  });
  window.addEventListener('scroll', schedule, { passive: true });
  window.addEventListener('resize', schedule);

  return {
    resetPhotoCatalog,
    uploadButton,
    mount,
    unmount,
    updatePhotoDetail,
    schedule,
    busy: () => Boolean(photoUpload?.busy),
    deleting: () => deletingPhotos,
    closePhoto: () => {
      regionLabels.disconnect();
      browser.stop();
      activePhoto = undefined;
      dateEditor = undefined;
      editorReturn = undefined;
    },
    restoreFocus,
    openPhotoById,
    openPhoto,
    dispatch,
  };

  function resetPhotoCatalog(
    total: number,
    days: readonly PhotoDay[],
    pages = new Map<number, readonly Photo[]>(),
    revision = state().library_revision,
  ): void {
    for (const controller of photoCatalog.pending.values()) controller.abort();
    photoCatalog = { total, revision, days, pages, pending: new Map(), failed: new Set() };
  }

  function uploadButton(): string {
    return photoSelection
      ? ''
      : button('Upload photos', 'photo-upload', {
          icon: 'plus',
          plain: true,
          extra: 'aria-describedby="photo-upload-formats"',
        });
  }

  function mount(top: number): void {
    const position = photoGrid ? photoGrid.position() : lastPosition;
    photoGrid?.destroy();
    workspace.innerHTML = page('Photos') + renderPhotos();
    syncPhotoUpload();
    const library = $('#photo-library', workspace);
    if (photoSelection) {
      library.onkeydown = event => {
        if (event.key === 'Escape') setPhotoSelection(undefined);
        else selectionKey(event, { selectAll: selectAllPhotos, toggleSelection: togglePhotoSelection });
      };
    }
    photoGrid = new PhotoGrid(
      $('.photo-grid', library),
      library,
      {
        catalog: () => photoCatalog,
        groupByDate: () => groupByDate,
        requestPages: requestPhotoPages,
        renderTile: (photo, index) => photoTile(photo, index, photoSelection),
      },
      position,
    );
    if (!position) window.scrollTo(0, top);
  }

  function unmount(): void {
    if (!photoGrid) return;
    lastPosition = photoGrid.position();
    photoGrid.destroy();
    photoGrid = undefined;
    photoSelection = undefined;
  }

  function updatePhotoDetail(): void {
    if (route().main !== 'photos') return;
    const detail = find('.photo-tools .caption', workspace);
    if (detail) detail.textContent = photoDetail();
  }

  function schedule(): void {
    photoGrid?.schedule();
  }

  function restoreFocus(): boolean {
    const origin = browser.origin;
    if (!origin) return false;
    if (origin.section) {
      // A review can move the opener elsewhere, or remove the whole section.
      const tiles = [
        ...workspace.querySelectorAll<HTMLAnchorElement>(`[data-section="${origin.section}"] a.photo-tile`),
      ];
      const target =
        tiles.find(tile => tile.dataset['id'] === origin.id && tile.dataset['region'] === origin.region) ??
        tiles[Math.min(origin.index, tiles.length - 1)] ??
        find('.members a.photo-tile, [data-action="theme-edit"]', workspace);
      target?.focus({ preventScroll: true });
      return !!target;
    }
    if (!photoGrid) return false;
    photoGrid.focus(origin.index, false, origin.id);
    return true;
  }

  function dispatch(control: HTMLButtonElement): void {
    const id = control.dataset['id'];
    const event = control.dataset['action'];
    const photo = modal.open && id === activePhoto?.id ? activePhoto : undefined;
    switch (event) {
      case 'photo-upload':
        if (canUploadPhotos()) fileInput.click();
        return;
      case 'photo-upload-cancel':
        photoUpload?.controller.abort();
        return;
      case 'photo-group':
        groupByDate = !groupByDate;
        control.textContent = groupByDate ? 'Hide dates' : 'Show dates';
        schedule();
        try {
          localStorage.setItem(groupingKey, String(groupByDate));
        } catch {
          // The grid works without persistent storage.
        }
        return;
      case 'photo-select':
        void run(control, async () => {
          const order = await getPhotoIds();
          if (control.isConnected && canUploadPhotos()) setPhotoSelection(new PhotoSelection(order));
        });
        return;
      case 'photo-select-cancel':
        setPhotoSelection(undefined);
        return;
      case 'photo-select-all':
        if (photoSelection && photoSelection.ids.size === photoSelection.limit) {
          photoSelection.clear();
          syncPhotoSelection(photoSelection);
        } else selectAllPhotos();
        return;
      case 'photo-delete':
        if (photoSelection) confirmPhotoDeletion(photoSelection);
        return;
      case 'photo-delete-one':
        if (photo) confirmPhotoDeletion(photo);
        return;
      case 'photo-retry':
        photoCatalog.failed.clear();
        find('.photo-grid', workspace)?.focus({ preventScroll: true });
        schedule();
        return;
      case 'photo-open':
        void openPhotoById(id);
        return;
      case 'photo-exclude':
        if (photo) {
          void run(
            control,
            () =>
              save(
                { op: 'exclude', photo_id: photo.id, excluded: !photo.excluded },
                photo.excluded ? 'Photo restored to rotation.' : 'Photo excluded from all frames.',
                { photoId: photo.id, focusAction: event },
              ),
            photoError,
          );
        }
        return;
      case 'theme-confirm':
      case 'theme-reject':
      case 'theme-reset': {
        if (!modal.open || !activePhoto || id == null) return;
        const { id: photoId, themes } = activePhoto;
        const confirm = event === 'theme-confirm';
        const reset = event === 'theme-reset';
        const previous = reset ? themes.find(item => item.name === id && item.manual)?.enabled : undefined;
        if (reset && previous == null) return;
        formError($('.photo-detail', modal));
        void run(
          control,
          () =>
            save(
              {
                op: 'photo_theme',
                photo_id: photoId,
                name: id,
                ...(previous == null ? { enabled: confirm } : { enabled: null, previous }),
              },
              reset ? 'Using automatic matching.' : confirm ? 'Theme confirmed.' : 'Theme rejected.',
              { photoId, themeFocus: { name: id } },
            ),
          photoError,
        );
        return;
      }
      case 'region-unlabel': {
        const found = regionData(id);
        if (!found) return;
        const { photo: owner, region } = found;
        if (!region.label && !region.manual) return;
        const form = required('form.region-editor', HTMLFormElement, modal);
        void run(
          control,
          () =>
            save(
              { op: 'unlabel', region_id: region.id },
              region.manual ? 'Region removed.' : 'Name removed from region.',
              { photoId: owner.id },
            ),
          error => formError(form, error.message),
        );
        return;
      }
      case 'suggestion-confirm':
      case 'suggestion-reject': {
        const found = regionData(id);
        if (!found?.region.suggested_name) return;
        const { photo: owner, region } = found;
        const name = found.region.suggested_name;
        const confirm = event === 'suggestion-confirm';
        void run(
          control,
          () =>
            save(
              { op: confirm ? 'confirm' : 'reject', region_id: region.id, name },
              confirm ? 'Suggestion confirmed.' : 'Suggestion rejected.',
              { photoId: owner.id },
            ),
          photoError,
        );
        return;
      }
    }
  }

  async function openPhotoById(
    id: string | null | undefined,
    regionId?: string | null,
    trigger?: HTMLAnchorElement,
  ): Promise<void> {
    if (id == null) return;
    linkDialog(photoDialogParams(id, regionId));
    if (modal.open && activePhoto?.id === id) {
      show(activePhoto);
      return;
    }
    const tileIndex = trigger?.dataset['photoIndex'];
    const section = trigger?.closest<HTMLElement>('[data-section]')?.dataset['section'];
    if (tileIndex != null && section) {
      browser.start(id, Number(tileIndex), section, trigger?.dataset['region']);
    } else if (tileIndex != null && route().main === 'photos') {
      const index = Number(tileIndex);
      const offset = photoPage(index);
      const tile = photoCatalog.pages.get(offset)?.[index - offset];
      if (tile?.id === id) {
        browser.start(id, index);
        show(tile);
        return;
      }
    }
    dialog(
      'Photo details',
      loadingSkeleton(
        'Opening photo…',
        'stack',
        `
    <div class="region-stage"></div>
    <div class="skeleton-copy"></div><div class="skeleton-copy"></div>`,
      ),
      true,
    );
    const body = $('.dialog-body', modal);
    try {
      const photo = await getPhoto(id);
      if (modal.open && body.isConnected) show(photo);
    } catch (error) {
      if (modal.open && body.isConnected) {
        if (route().main === 'frames' && error instanceof ApiError && error.status === 404) {
          body.innerHTML = '<p class="alert" role="alert">This photo is no longer available.</p>';
          return;
        }
        body.innerHTML = `<div class="stack"><p class="alert" role="alert">${html(asError(error).message)}</p><div>${button('Try again', 'retry-photo-details')}</div></div>`;
        $('button', body).addEventListener('click', () => {
          void openPhotoById(id, regionId, trigger);
        });
      }
    }

    function show(photo: Photo): void {
      if (regionId) {
        const region = itemById(photo.regions, regionId);
        if (region || regionId === 'new') {
          regionEditor(photo, region ?? undefined, trigger);
          return;
        }
        flash('This region is no longer available.');
      }
      openPhoto(photo);
    }
  }

  function openPhoto(photo: Photo, { focusAction, themeFocus, backgroundId }: OpenPhotoOptions = {}): void {
    linkDialog(photoDialogParams(photo.id, backgroundId));
    const regions = photo.regions.filter(region => region.labelable);
    const background = photo.regions.filter(region => !region.labelable);
    const hasBodies = background.some(region => region.body_only);
    const samePhoto = activePhoto?.id === photo.id && backgroundId == null;
    const returning = samePhoto ? editorReturn : undefined;
    editorReturn = undefined;
    const backgroundOpen =
      backgroundId != null ||
      returning?.backgroundOpen ||
      (samePhoto && find('.background-regions[open]', modal));
    const boxesHidden = returning?.boxesHidden ?? (samePhoto && find('.region-board.boxes-hidden', modal));
    const previousThemes = samePhoto ? modal.querySelector<HTMLDetailsElement>('.photo-themes') : null;
    const themeTop = samePhoto && themeFocus != null ? modal.scrollTop : undefined;
    const { themes } = state();
    const assignments = new Map(photo.themes.map(assignment => [assignment.name, assignment]));
    const themesOpen =
      returning?.themesOpen ?? previousThemes?.open ?? themes.some(theme => assignments.has(theme.name));
    if (dateEditor?.photoId !== photo.id || focusAction === 'photo-date-edit') dateEditor = undefined;
    activePhoto = photo;
    dialog(
      photo.filename || 'Photo details',
      `<div class="stack photo-detail" data-photo="${html(photo.id)}">
    <div class="spread"><div class="spread photo-date-summary"><p class="help">${photoSummary(photo)}</p>
      ${button('Edit date', 'photo-date-edit', { plain: true })}</div>
      <div class="actions">${button(photo.excluded ? 'Restore to rotation' : 'Exclude from frames', 'photo-exclude', { id: photo.id, plain: true })}
        ${button('Delete photo', 'photo-delete-one', { id: photo.id, plain: true, danger: true })}</div></div>
    <div class="region-stage"><div class="region-board"><img src="${thumbUrl(photo.id)}" alt="Photo being annotated"></div></div>
    <p class="alert image-unavailable" role="status" hidden>The photo preview is unavailable. Existing labels and themes can still be edited.</p>
    ${
      background.length
        ? `<details class="background-regions"${backgroundOpen ? ' open' : ''}>
      <summary>${hasBodies ? 'Other detections' : 'Background'} (${background.length})</summary>
      <p class="help">${hasBodies ? 'No face was detected or the person is too small to label.' : 'These people are too small to count as subjects and can’t be named.'}</p>
    </details>`
        : ''
    }
    <section><div class="section-head"><h3>People & cats</h3>${button('Draw a region', 'region-draw', { href: photoHref(photo.id, 'new'), plain: true, icon: 'plus' })}</div>
    ${regions.length ? `<ol class="item-list">${regions.map((region, i) => renderRegion(photo, region, i)).join('')}</ol>` : '<p class="help">No people or cats to label.</p>'}</section>
    <details class="photo-themes"${themesOpen ? ' open' : ''}>
    <summary class="section-summary"><h3>Themes</h3>${icon('chevron')}</summary>
    ${
      themes.length
        ? `<ul class="item-list">${themes.map(theme => renderPhotoTheme(theme, assignments.get(theme.name))).join('')}</ul>`
        : '<p class="help">No themes yet. Create one in Themes.</p>'
    }</details>
    ${formErrorMarkup()}</div>`,
      true,
    );
    const stage = $('.region-stage', modal);
    const board = $('.region-board', stage);
    const image = required('img', HTMLImageElement, board);
    browser.mount(photo, stage, image);
    setupPhotoDate(photo);
    drawExistingRegions(board, photo.id, background, backgroundId);
    drawExistingRegions(board, photo.id, regions);
    regionLabels.disconnect();
    // Both the image and the label can resize as the thumbnail and fonts load.
    for (const name of board.querySelectorAll('.region-name')) {
      regionLabels.observe(name);
      if (name.parentElement) regionLabels.observe(name.parentElement);
    }
    if (find('.region-box', board)) setupRegionVisibility(board, image, !boxesHidden);
    const broken = () => {
      if (!board.isConnected) return;
      stage.hidden = true;
      find('.region-visibility', modal)?.remove();
      $('.image-unavailable', modal).hidden = false;
      const draw = $('[data-action="region-draw"]', modal);
      draw.removeAttribute('href');
      draw.setAttribute('aria-disabled', 'true');
    };
    image.addEventListener('error', broken, { once: true });
    if (image.complete && !image.naturalWidth) broken();
    if (returning) {
      const trigger = find(returning.selector, modal) ?? $('[data-action="region-draw"]', modal);
      trigger.focus({ preventScroll: true });
      modal.scrollTop = returning.top;
    } else if (themeTop != null && themeFocus != null) {
      const check = find(`.photo-themes[open] [data-photo-theme="${CSS.escape(themeFocus.name)}"]`, modal);
      // A decision replaces its button. Focus the row so the arrow keys can
      // still browse photos, but leave direct checkbox edits on the checkbox.
      const target =
        (themeFocus.checkbox ? check : check?.closest('li')) ?? $('.photo-themes summary', modal);
      target.focus({ preventScroll: true });
      modal.scrollTop = themeTop;
      // A wrapped action may have been visible below the sticky heading.
      const bounds = target.getBoundingClientRect();
      const top = $('.dialog-head', modal).getBoundingClientRect().bottom + 6;
      const bottom = modal.getBoundingClientRect().bottom - 6;
      if (bounds.top < top) modal.scrollTop += bounds.top - top;
      else if (bounds.bottom > bottom) modal.scrollTop += bounds.bottom - bottom;
    } else if (focusAction) find(`[data-action="${CSS.escape(focusAction)}"]`, modal)?.focus();
    for (const checkbox of modal.querySelectorAll('input[data-photo-theme]')) {
      if (!(checkbox instanceof HTMLInputElement)) continue;
      const name = checkbox.dataset['photoTheme'];
      if (name == null) continue;
      checkbox.addEventListener('change', () => {
        formError($('.photo-detail', modal));
        void run(
          checkbox,
          () =>
            save(
              { op: 'photo_theme', photo_id: photo.id, name, enabled: checkbox.checked },
              'Photo themes updated.',
              { photoId: photo.id, themeFocus: { name, checkbox: true } },
            ),
          error => {
            checkbox.checked = !checkbox.checked;
            photoError(error);
          },
        );
      });
    }
  }

  function setupPhotoDate(photo: Photo): void {
    const summary = $('.photo-date-summary', modal);
    // Keep an in-progress native input and its original comparison values across label and theme saves.
    if (dateEditor) show(dateEditor.form);
    $('[data-action="photo-date-edit"]', summary).addEventListener('click', () => {
      const form = document.createElement('form');
      form.className = 'spread photo-date-editor';
      form.innerHTML = `<span><input type="date" name="date" aria-label="Photo date" required min="0001-01-01" max="9999-12-31" value="${html(captureDay(photo))}"></span>
        <button type="submit" class="button primary compact">Save</button>
        ${button('Cancel', 'photo-date-cancel', { plain: true })}
        ${photo.date_source === 'manual' ? button('Reset to original', 'photo-date-reset', { plain: true }) : ''}
        ${formErrorMarkup()}`;
      show(form);
      field(form, 'date').focus();
      bindForm(form, () => saveDate(value(form, 'date')));
      $('[data-action="photo-date-cancel"]', form).addEventListener('click', () => {
        dateEditor = undefined;
        browser.setEditingDate(false);
        form.remove();
        const current = $('.photo-date-summary', modal);
        current.hidden = false;
        $('[data-action="photo-date-edit"]', current).focus();
      });
      const reset = find('[data-action="photo-date-reset"]', form);
      if (reset instanceof HTMLButtonElement) {
        reset.addEventListener('click', () => {
          formError(form);
          void run(
            reset,
            () => saveDate(null),
            error => formError(form, error.message),
          );
        });
      }
    });

    function show(form: HTMLFormElement): void {
      dateEditor = { photoId: photo.id, form };
      browser.setEditingDate(true);
      summary.hidden = true;
      summary.after(form);
    }

    function saveDate(date: string | null): Promise<void> {
      return save(
        {
          op: 'photo_date',
          photo_id: photo.id,
          date,
          previous: photo.captured_at,
          previous_source: photo.date_source,
        },
        date === null ? 'Photo date reset.' : 'Photo date saved.',
        { photoId: photo.id, focusAction: 'photo-date-edit' },
      );
    }
  }

  function photoDetail(): string {
    const pending = state().analysis_pending;
    return `${photoCatalog.total} total${pending ? ` · ${pending} pending analysis` : ''}`;
  }

  function renderPhotos(): string {
    const tools = photoSelection
      ? `<div class="photo-tools spread">
    <p id="photo-selection-status" role="status">${photoSelection.ids.size} selected</p>
    <div class="actions">
      ${button(photoSelection.ids.size === photoSelection.limit ? 'Clear' : 'Select all', 'photo-select-all', { plain: true })}
      ${button('Cancel', 'photo-select-cancel', { plain: true })}
      ${button('Delete', 'photo-delete', { plain: true, danger: true, extra: photoSelection.ids.size ? '' : 'disabled' })}
    </div>
  </div>`
      : `<div class="photo-tools spread">
    <p class="caption">${photoDetail()}</p>
    <p class="help photo-upload"><span class="photo-drop-hint">Drop photos here · </span><span id="photo-upload-formats">JPEG, PNG, HEIC, HEIF</span></p>
    <div class="actions photo-browse-actions">
      ${button(groupByDate ? 'Hide dates' : 'Show dates', 'photo-group', { plain: true })}
      ${button('Select', 'photo-select', { plain: true })}
    </div>
  </div>`;
    const uploadFeedback = `<div class="photo-upload-feedback" hidden>
    <p id="photo-upload-status" class="spread" role="status"></p>
    <progress id="photo-upload-progress" aria-label="Photo upload progress" hidden></progress>
    <button type="button" class="icon-button" data-action="photo-upload-cancel" aria-label="Cancel upload" title="Cancel upload" hidden>${icon('close')}</button>
    <details id="photo-upload-errors" hidden><summary>View failed files</summary><ul></ul></details>
  </div>`;
    return `<section id="photo-library" aria-label="Manage photos">
    <div class="photo-toolbar">
      <h2 class="photo-empty" hidden>No photos yet</h2>
      ${tools}<div class="photo-load-error alert" hidden>
      <p role="status">Some photos couldn’t load.</p>${button('Retry', 'photo-retry', { compact: true })}
    </div></div>${uploadFeedback}
    <div class="photo-grid" role="grid" aria-label="All photos"></div>
  </section>`;
  }

  function requestPhotoPages(needed: ReadonlySet<number>): void {
    const catalog = photoCatalog;
    for (const [offset, controller] of catalog.pending) {
      if (needed.has(offset)) continue;
      catalog.pending.delete(offset);
      controller.abort();
    }
    for (const offset of needed) {
      const page = catalog.pages.get(offset);
      if (page) {
        catalog.pages.delete(offset);
        catalog.pages.set(offset, page);
      } else if (!catalog.pending.has(offset) && !catalog.failed.has(offset)) {
        void fetchPhotoPage(catalog, offset);
      }
    }
  }

  async function fetchPhotoPage(catalog: Catalog, offset: number): Promise<void> {
    const controller = new AbortController();
    catalog.pending.set(offset, controller);
    try {
      const page = await loadPhotoPage(offset, controller.signal);
      if (!page || controller.signal.aborted) return;
      catalog.pages.set(offset, page.photos);
      if (catalog.pages.size > 8) {
        const first = catalog.pages.keys().next();
        if (!first.done) catalog.pages.delete(first.value);
      }
    } catch {
      if (controller.signal.aborted) return;
      catalog.failed.add(offset);
    } finally {
      if (!controller.signal.aborted) {
        catalog.pending.delete(offset);
        schedule();
      }
    }
  }

  async function loadPhotoPage(offset: number, signal: AbortSignal) {
    const catalog = photoCatalog;
    const {
      photos,
      photo_total: total,
      photo_days: days,
      library_revision: revision,
    } = await getPhotos(offset, catalog.total, signal, catalog.revision);
    if (signal.aborted || catalog !== photoCatalog) return;
    // Even an edit within one day can shift every offset between two photos.
    if (catalog.revision !== revision || catalog.total !== total) {
      if (!days) throw new Error('Missing updated photo date index');
      const pages = new Map<number, readonly Photo[]>();
      // A browser request overlaps the current photo and need not be grid-aligned.
      if (offset === photoPage(offset)) pages.set(offset, photos);
      resetPhotoCatalog(total, days, pages, revision);
      updatePhotoDetail();
      schedule();
    }
    return { catalog: photoCatalog, offset, photos };
  }

  function isPhotoDropTarget(target: EventTarget | null): boolean {
    return target instanceof Element && !!target.closest('#photo-library, [data-action="photo-upload"]');
  }

  function canUploadPhotos(): boolean {
    return route().main === 'photos' && !modal.open && !photoSelection && !photoUpload?.busy;
  }

  async function uploadPhotos(files: File[]): Promise<void> {
    if (!files.length || !canUploadPhotos()) return;
    const batch: UploadBatch = {
      controller: new AbortController(),
      total: files.length,
      added: 0,
      duplicates: 0,
      failed: [],
      busy: true,
    };
    photoUpload = batch;
    const { signal } = batch.controller;
    for (const file of files) {
      syncPhotoUpload();
      try {
        const result = await uploadPhoto(file, signal);
        if (result.status === 'added') batch.added++;
        else batch.duplicates++;
      } catch (error) {
        if (signal.aborted) break;
        batch.failed.push({ name: file.name, error: asError(error).message });
      }
    }
    syncPhotoUpload();
    // An interrupted request may already have committed, and duplicates can improve dates.
    try {
      await updateWorkspace(reloadPhotoWorkspace, { wait: true });
    } catch (error) {
      batch.reloadError = `Could not reload the library: ${asError(error).message} Reload the page to try again.`;
    }
    batch.busy = false;
    syncPhotoUpload();
  }

  function syncPhotoUpload(): void {
    const feedback = find('.photo-upload-feedback', workspace);
    if (!feedback || !photoUpload) return;
    const { controller, busy, total, added, duplicates, failed, reloadError } = photoUpload;
    const canceled = controller.signal.aborted;
    const processed = added + duplicates + failed.length;
    for (const control of document.querySelectorAll(
      '[data-action="photo-upload"], [data-action="photo-select"]',
    )) {
      control.setAttribute('aria-disabled', String(busy));
    }
    feedback.hidden = false;
    const progress = required('#photo-upload-progress', HTMLProgressElement, feedback);
    progress.max = total;
    progress.value = processed;
    progress.hidden = !busy || canceled;
    const cancel = $('[data-action="photo-upload-cancel"]', feedback);
    const uploading = !canceled && processed < total;
    if (!uploading && document.activeElement === cancel)
      $('[data-action="photo-upload"]').focus({ preventScroll: true });
    cancel.hidden = !uploading;
    const status = canceled ? 'Upload canceled' : busy ? `Uploading ${processed} of ${total}` : '';
    const counts = [
      added && `${added} added`,
      duplicates && `${duplicates} ${duplicates === 1 ? 'duplicate' : 'duplicates'}`,
      failed.length && `<span class="is-error">${failed.length} failed</span>`,
    ]
      .filter(Boolean)
      .join(' · ');
    $('#photo-upload-status', feedback).innerHTML = [
      status && `<span>${status}</span>`,
      counts && `<span class="muted">${counts}</span>`,
      reloadError && `<span class="is-error">${html(reloadError)}</span>`,
    ]
      .filter(Boolean)
      .join(' ');
    const details = $('#photo-upload-errors', feedback);
    details.hidden = busy || !failed.length;
    if (!details.hidden)
      $('ul', details).innerHTML = failed
        .map(file => `<li>${html(file.name)} — ${html(file.error)}</li>`)
        .join('');
  }

  function setPhotoSelection(selection: PhotoSelection | undefined): void {
    photoSelection = selection;
    render();
    const focus = selection ? 'photo-select-all' : 'photo-select';
    (find(`[data-action="${focus}"]`, workspace) || workspace).focus({ preventScroll: true });
  }

  function syncPhotoSelection({ ids, limit }: PhotoSelection): void {
    $('#photo-selection-status', workspace).textContent = `${ids.size} selected`;
    $('[data-action="photo-select-all"]', workspace).textContent =
      ids.size === limit ? 'Clear' : 'Select all';
    required('[data-action="photo-delete"]', HTMLButtonElement, workspace).disabled = !ids.size;
    for (const input of workspace.querySelectorAll('input[data-photo-select]')) {
      if (!(input instanceof HTMLInputElement)) continue;
      const id = input.dataset['photoSelect'];
      input.checked = id != null && ids.has(id);
    }
  }

  function selectAllPhotos(): void {
    if (!photoSelection) return;
    photoSelection.selectAll();
    syncPhotoSelection(photoSelection);
  }

  function togglePhotoSelection(input: HTMLInputElement, extend: boolean, checked: boolean): void {
    const id = input.dataset['photoSelect'];
    if (!photoSelection || id == null) return;
    photoSelection.toggle(id, extend, checked);
    syncPhotoSelection(photoSelection);
  }

  function confirmPhotoDeletion(target: Photo | PhotoSelection): void {
    const ids = 'ids' in target ? [...target.ids] : [target.id];
    if (!ids.length || deletingPhotos) return;
    const photo = 'id' in target ? target : undefined;
    const label = photo ? 'Delete photo' : `Delete ${photoCount(ids.length)}`;
    const preview = photo
      ? `<figure class="delete-preview">${media(photo.id, 'delete-thumb')}<figcaption class="help">${html(photo.filename || (photo.captured_at && captureDate(photo)))}</figcaption></figure>`
      : '';
    const cancel = photo ? button('Cancel', 'photo-open', { id: photo.id }) : button('Cancel', 'modal-close');
    dialog(
      `${label}?`,
      `<form class="stack"><div id="photo-delete-description" class="stack">${preview}
      <p>This permanently deletes ${ids.length === 1 ? 'the photo and its annotations' : 'these photos and their annotations'} from Stillroom.</p></div>
    <p id="photo-delete-progress" class="help" role="status" hidden></p>${formErrorMarkup()}<div class="form-footer">${cancel}<button type="submit" class="button danger">${label}</button></div></form>`,
    );
    modal.setAttribute('aria-describedby', 'photo-delete-description');
    const form = required('.dialog-body form', HTMLFormElement, modal);
    $('button[type="button"]', form).focus({ preventScroll: true });
    bindForm(form, () => deletePhotos(ids, form));
  }

  function deletePhotos(ids: string[], form: HTMLFormElement): Promise<void> {
    return updateWorkspace(async () => {
      deletingPhotos = true;
      const controls = [
        required('button[type="button"]', HTMLButtonElement, form),
        required('.dialog-head button', HTMLButtonElement, modal),
      ];
      for (const control of controls) control.disabled = true;
      const progress = $('#photo-delete-progress', form);
      let confirmed = 0;
      let warning: string | undefined;
      let failure = '';
      try {
        // Keep requests within the dashboard's JSON limit, even for a whole library.
        while (confirmed < ids.length) {
          const chunk = ids.slice(confirmed, confirmed + photoDeleteBatchSize);
          progress.hidden = false;
          progress.textContent =
            ids.length === 1 ? 'Deleting photo…' : `Deleting photos · ${confirmed} of ${ids.length}`;
          try {
            warning = (await action({ op: 'photo_delete', ids: chunk })) ?? warning;
            confirmed += chunk.length;
          } catch (error) {
            failure =
              ids.length === 1
                ? `Could not confirm deletion. ${asError(error).message}`
                : `Deletion stopped after ${confirmed} of ${ids.length} confirmed. ${asError(error).message}`;
            break;
          }
        }
        photoSelection = undefined;
        if (!photoUpload?.busy) photoUpload = undefined;
        let reloadError = '';
        try {
          await reloadPhotoWorkspace();
          if (
            route().main === 'themes' ||
            (route().main === 'subjects' && !deletingSubjectAnchor(confirmed > 0))
          )
            await refreshGallery();
        } catch (error) {
          if (route().main === 'photos') render();
          reloadError = `Could not reload the library: ${asError(error).message} Reload the page to try again.`;
        }
        if (modal.open && form.isConnected) closeDeletion(confirmed > 0);
        flash(
          [failure || `Deleted ${photoCount(confirmed)}.`, warning, reloadError].filter(Boolean).join(' '),
          Boolean(failure || warning || reloadError),
        );
      } finally {
        deletingPhotos = false;
        for (const control of controls) control.disabled = false;
      }
    });
  }

  function deletingSubjectAnchor(deleted: boolean) {
    return deleted && activePhoto?.regions.some(region => subjectUrl(region.id) === pageHash());
  }

  function closeDeletion(deleted: boolean): void {
    if (deleted && activePhoto) browser.deleted(activePhoto.id);
    // A subject URL identifies one appearance, which may have just been deleted.
    if (activePhoto && deletingSubjectAnchor(deleted)) {
      const next = find(`.members [data-region]:not([data-id="${CSS.escape(activePhoto.id)}"])`, workspace);
      const region = next?.dataset['region'];
      closeDialogTo(region ? subjectUrl(region) : '#subjects');
      return;
    }
    if (route().main === 'frames') render();
    modal.close();
  }

  async function reloadPhotoWorkspace(): Promise<void> {
    await readState();
    // An upload can finish while a different page has unsaved edits.
    if (route().main !== 'photos') return;
    const focused = document.activeElement?.closest('[data-action]');
    render();
    if (focused && !focused.isConnected && !modal.open)
      (replacementControl(focused) || workspace).focus({ preventScroll: true });
  }

  function regionData(id: string | undefined): { photo: Photo; region: Region } | undefined {
    if (!modal.open || !activePhoto || id == null) return undefined;
    const region = itemById(activePhoto.regions, id);
    return region?.labelable ? { photo: activePhoto, region } : undefined;
  }

  function renderRegion(photo: Photo, region: Region, index: number): string {
    const { id, kind, label, suggested_name: suggestion } = region;
    const { excluded } = photo;
    const edit = { id, href: photoHref(photo.id, id), plain: true };
    if (label) {
      const examples = state().examples.find(e => e.kind === kind && sameName(e.name, label))?.count || 0;
      const hint = recognitionHint(region, excluded) || exampleHint(kind, examples);
      return `<li><div><h3>${index + 1}. <a class="subject-link" href="${subjectUrl(id)}">${html(label)}</a></h3>
        ${hint ? `<p class="help">${hint}</p>` : ''}</div>
        ${button('Edit', 'region-label', { ...edit, extra: `aria-label="Edit label for ${html(label)}"` })}</li>`;
    }
    return `<li><div><h3>${index + 1}. ${kindLabel(kind)}</h3>
    <p class="help">${suggestion ? `Suggested: ${html(suggestion)}` : 'No label yet'}</p></div>
    <div class="actions">${suggestion ? button('Confirm', 'suggestion-confirm', { id, compact: true, primary: true }) + button('Reject', 'suggestion-reject', { id, plain: true }) : ''}
    ${button('Label', 'region-label', edit)}</div></li>`;
  }

  function regionEditor(photo: Photo, region?: Region, trigger?: HTMLElement): void {
    if (region && !region.labelable) {
      openPhoto(photo, { backgroundId: region.id });
      return;
    }
    if (trigger) {
      editorReturn = {
        top: modal.scrollTop,
        selector: region
          ? `${trigger.matches('.region-box') ? '.region-box' : 'li a'}[data-action="region-label"][data-id="${CSS.escape(region.id)}"]`
          : '[data-action="region-draw"]',
        backgroundOpen: !!find('.background-regions[open]', modal),
        boxesHidden: !!find('.region-board.boxes-hidden', modal),
        themesOpen: !!find('.photo-themes[open]', modal),
      };
    }
    linkDialog(photoDialogParams(photo.id, region?.id ?? 'new'));
    activePhoto = photo;
    if (region) {
      const hint =
        recognitionHint(region, photo.excluded) ||
        'Confirm the same name in two different photos to help Stillroom suggest it.';
      const portrait = portraitImage({ ...region, photo_id: photo.id }, '', 'Region being labeled');
      const remove =
        region.manual || region.label
          ? button(region.manual ? 'Remove region' : 'Remove label', 'region-unlabel', {
              id: region.id,
              plain: true,
              danger: true,
            })
          : '';
      dialog(
        region.label ? 'Edit label' : 'Label this region',
        `<form class="stack region-editor"><p class="help">${hint}</p><div class="label-crop">${portrait}</div>${nameInput(region.label || region.suggested_name, state().names)}
        ${formEnd(region.label ? 'Rename' : 'Save label', photo.id)}${remove}</form>`,
      );
      const form = required('.dialog-body form', HTMLFormElement, modal);
      const input = required('input[name="name"]', HTMLInputElement, form);
      input.focus();
      input.select();
      bindForm(form, () =>
        save({ op: 'label', region_id: region.id, name: value(form, 'name') }, 'Label saved.', {
          photoId: photo.id,
        }),
      );
      return;
    }
    dialog(
      'Label a new region',
      `<form class="stack"><p class="help" id="region-help">Draw a box around one face or one cat. Include the cat’s visible body, not just its face. A usable crop can help Stillroom suggest the name in other photos.</p>
    <div class="region-stage"><div class="region-board drawing"><img src="${thumbUrl(photo.id)}" alt="Photo for drawing a region" aria-describedby="region-help"><span class="region-box draft" hidden></span></div></div>
    <p id="region-status" class="help" role="status">No region selected yet.</p>
    <div class="form-grid"><label>Subject<select name="kind"><option value="person">Person</option><option value="cat">Cat</option></select></label>${nameInput(null, state().names)}</div>
    <details><summary>Enter box dimensions</summary><p class="help">Use percentages measured from the top-left corner of the photo.</p><div class="region-index">${dimensions.map(([key, label]) => `<label>${label} (%)<input type="number" name="${key}" min="${key === 'w' || key === 'h' ? '0.1' : '0'}" max="100" step="0.1" inputmode="decimal"></label>`).join('')}</div></details>
    ${formEnd('Save region', photo.id)}</form>`,
      true,
    );
    const form = required('.dialog-body form', HTMLFormElement, modal);
    setupDrawing(form);
    bindForm(form, () => {
      const coords = readBox(form);
      if (!coords) throw new Error('Draw a box inside the photo, or enter valid box dimensions.');
      const [x, y, w, h] = coords;
      return save(
        {
          op: 'region_add',
          photo_id: photo.id,
          kind: kind(value(form, 'kind')),
          x,
          y,
          w,
          h,
          name: value(form, 'name'),
        },
        'Region saved.',
        { photoId: photo.id },
      );
    });
  }
}

function renderPhotoTheme(theme: State['themes'][number], assignment?: Photo['themes'][number]): string {
  const name = html(theme.name);
  const manual = assignment?.manual === true;
  const suggested = assignment?.enabled && !manual;
  const status = manual ? (assignment.enabled ? 'Confirmed' : 'Rejected') : suggested ? 'Suggested' : '';
  const statusId = `photo-theme-status-${theme.id}`;
  const actions = manual
    ? button('Use automatic matching', 'theme-reset', {
        plain: true,
        id: theme.name,
        extra: `aria-label="Use automatic matching for ${name}"`,
      })
    : suggested
      ? button('Confirm', 'theme-confirm', { compact: true, primary: true, id: theme.name }) +
        button('Reject', 'theme-reject', { plain: true, id: theme.name })
      : '';
  return `<li tabindex="-1"><div class="check"><label><input type="checkbox" data-photo-theme="${name}" aria-label="Include in ${name}"${status ? ` aria-describedby="${statusId}"` : ''}${assignment?.enabled ? ' checked' : ''}></label>
    <div><a class="subject-link" href="#themes/${theme.id}">${name}</a>${status ? ` <span id="${statusId}">${badge(status)}</span>` : ''}</div></div>
    ${actions ? `<div class="actions">${actions}</div>` : ''}</li>`;
}

function photoSummary(photo: Photo): string {
  const day = captureDay(photo);
  const estimated = ['filename', 'filename_day', 'digitized', 'modified'].includes(photo.date_source ?? '');
  return [
    day ? `<time datetime="${html(day)}">${html(captureDate(photo))}</time>` : 'Unknown date',
    day && estimated && 'Estimated',
    photo.excluded && 'Excluded',
    !photo.analyzed && 'Analysis pending',
  ]
    .filter(Boolean)
    .join(' · ');
}

function captureDay(photo: Photo): string | undefined {
  // A camera's local calendar day must not change in the dashboard's time zone.
  return photo.captured_at?.slice(0, 10);
}

function captureDate(photo: Photo): string {
  return formatDate(captureDay(photo));
}

function photoError(error: Error): void {
  const detail = find('.photo-detail', modal);
  if (detail) formError(detail, error.message);
}

function recognitionHint(region: Region, excluded: boolean): string {
  if (excluded) return 'Excluded photos don’t count toward name suggestions.';
  if (region.manual_conflict) return 'Stillroom kept your drawing because it couldn’t match it to one face.';
  if (region.recognition_pending) return 'Checking whether this box can help with name suggestions.';
  if (region.recognizable) return '';
  if (region.body_only) return 'No face was detected for this person.';
  return region.kind === 'cat'
    ? 'Stillroom couldn’t use this cat crop for matching.'
    : 'Stillroom couldn’t find a usable face in this box for matching.';
}

function setupRegionVisibility(board: HTMLElement, image: HTMLImageElement, visible: boolean): void {
  // Keep the toggle reachable even when a box covers the entire photo.
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'icon-button region-visibility';
  $('.dialog-head form', modal).prepend(toggle);
  const background = find('.background-regions', modal);
  const hasSubjects = Boolean(find('a.region-box', board));
  function showBoxes(show: boolean): void {
    toggle.title = show ? 'Hide boxes' : 'Show boxes';
    toggle.setAttribute('aria-label', toggle.title);
    toggle.innerHTML = icon(show ? 'eye' : 'eye-off');
    board.classList.toggle('boxes-hidden', !show);
  }
  function toggleBoxes(): void {
    if (!toggle.hidden) showBoxes(board.classList.contains('boxes-hidden'));
  }
  toggle.addEventListener('click', toggleBoxes);
  image.addEventListener('click', toggleBoxes);
  if (background instanceof HTMLDetailsElement) {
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

function drawExistingRegions(
  board: HTMLElement,
  photoId: string,
  regions: Region[],
  backgroundId?: string,
): void {
  regions.forEach((region, i) => {
    const box = document.createElement(region.labelable ? 'a' : 'span');
    box.className = 'region-box';
    if (box instanceof HTMLAnchorElement) {
      box.href = photoHref(photoId, region.id);
      box.dataset['action'] = 'region-label';
      box.dataset['id'] = region.id;
      box.title = region.label
        ? `Edit label for ${region.label}`
        : `Label ${kindLabel(region.kind).toLowerCase()} ${i + 1}`;
      box.setAttribute('aria-label', box.title);
      if (!region.label) box.classList.add('pending');
      box.innerHTML = `<span class="region-number">${i + 1}</span>${region.label ? `<span class="region-name">${html(region.label)}</span>` : ''}`;
    } else {
      box.classList.add('background');
      box.setAttribute('aria-hidden', 'true');
      if (region.id === backgroundId) box.classList.add('linked');
    }
    positionBox(box, [region.x, region.y, region.w, region.h]);
    board.append(box);
  });
}

function setupDrawing(form: HTMLFormElement): void {
  const board = $('.region-board', form);
  const box = $('.region-box', board);
  const img = required('img', HTMLImageElement, board);
  const status = $('#region-status', form);
  let pointer: { id: number; start: Point } | undefined;
  const show = (coords: Box | null, updateStatus = false) => {
    box.hidden = !coords;
    if (coords) positionBox(box, coords);
    if (updateStatus)
      status.textContent = coords
        ? 'Region selected. Add a name and save it.'
        : 'Enter a box that fits inside the photo.';
  };
  function point(event: PointerEvent): Point {
    const bounds = board.getBoundingClientRect();
    const limit = (n: number) => Math.max(0, Math.min(1, n));
    return [
      limit((event.clientX - bounds.left) / bounds.width),
      limit((event.clientY - bounds.top) / bounds.height),
    ];
  }
  function rectangle(start: Point, end: Point): Box {
    const x = Math.min(start[0], end[0]);
    const y = Math.min(start[1], end[1]);
    return [x, y, Math.abs(end[0] - start[0]), Math.abs(end[1] - start[1])];
  }
  board.addEventListener('pointerdown', event => {
    if (event.button !== 0 || pointer || !img.naturalWidth) return;
    event.preventDefault();
    pointer = { id: event.pointerId, start: point(event) };
    board.setPointerCapture(pointer.id);
  });
  board.addEventListener('pointermove', event => {
    if (pointer?.id === event.pointerId) show(rectangle(pointer.start, point(event)));
  });
  board.addEventListener('pointerup', event => {
    if (pointer?.id !== event.pointerId) return;
    const [x, y, w, h] = rectangle(pointer.start, point(event));
    pointer = undefined;
    if (w >= 0.001 && h >= 0.001) {
      const round = (n: number) => Math.round(n * 1000);
      const x1 = round(x),
        y1 = round(y);
      const coords: Crop = { x: x1, y: y1, w: round(x + w) - x1, h: round(y + h) - y1 };
      for (const [key] of dimensions) field(form, key).value = (coords[key] / 10).toFixed(1);
    }
    show(readBox(form), true);
  });
  board.addEventListener('lostpointercapture', event => {
    if (pointer?.id === event.pointerId) {
      pointer = undefined;
      show(readBox(form), true);
    }
  });
  for (const [key] of dimensions) field(form, key).addEventListener('input', () => show(readBox(form), true));
  form.addEventListener(
    'invalid',
    event => {
      const details = event.target instanceof Element ? event.target.closest('details') : null;
      if (details instanceof HTMLDetailsElement) details.open = true;
    },
    true,
  );
}

function positionBox(box: HTMLElement, [x, y, w, h]: Box): void {
  box.style.left = `${x * 100}%`;
  box.style.top = `${y * 100}%`;
  box.style.width = `${w * 100}%`;
  box.style.height = `${h * 100}%`;
}

function readBox(form: HTMLFormElement): Box | null {
  const region: Crop = { x: 0, y: 0, w: 0, h: 0 };
  for (const [key] of dimensions) {
    const input = value(form, key);
    if (!input) return null;
    region[key] = Number(input) / 100;
  }
  return normalizedRegion(region);
}
