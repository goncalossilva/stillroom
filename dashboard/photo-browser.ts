import { getPhotos } from './api.js';
import { isRecord, pageSize, type Photo } from './contracts.js';
import { isUpdating, modal } from './dialogs.js';
import { $, icon, required } from './dom.js';
import { photoNeighbor, photoPage } from './grid.js';

type CatalogView = { total: number; pages: ReadonlyMap<number, readonly Photo[]> };
type Tile = { id: string; index: number };
type Position = Tile & { origin: Tile };
type Direction = -1 | 1;

const orderChanged = 'The gallery order changed. Close this photo and reopen it from the gallery.';
const interactive = 'a, button, input, select, textarea, summary, [contenteditable]';

export function createPhotoBrowser(catalogView: () => CatalogView, open: (photo: Photo) => void) {
  let position: Position | undefined;
  let fetched: { catalog: CatalogView; offset: number; photos: readonly Photo[] } | undefined;
  let request: AbortController | undefined;
  let view: ReturnType<typeof setupControls> | undefined;

  modal.addEventListener('keydown', event => {
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (!view || !mounted(view)) return;
    const direction = event.key === 'ArrowLeft' ? -1 : event.key === 'ArrowRight' ? 1 : undefined;
    if (direction == null) return;
    const target = event.target;
    if (target instanceof Element && target.closest(interactive) && !view.nav.contains(target)) return;
    event.preventDefault();
    void step(view, direction);
  });

  return {
    start(id: string, index: number) {
      stop();
      position = { id, index, origin: { id, index } };
    },
    stop,
    get origin() {
      return position?.origin;
    },
    deleted(id: string) {
      // The grid may still be loading the opening tile after deleting a neighbor.
      if (position?.id === id && position.index < position.origin.index) position.origin.index--;
    },
    mount(photo: Photo, stage: HTMLElement, image: HTMLImageElement) {
      const entry: unknown = history.state;
      if (position?.id !== photo.id) {
        stop();
        // Back and Forward retain the gallery context; a pasted link has none.
        if (!isRecord(entry)) return;
        const index = entry['galleryIndex'];
        const origin = entry['galleryOrigin'];
        if (
          !isIndex(index) ||
          !isRecord(origin) ||
          !isIndex(origin['index']) ||
          typeof origin['id'] !== 'string'
        )
          return;
        position = { id: photo.id, index, origin: { id: origin['id'], index: origin['index'] } };
      }
      if (isRecord(entry) && entry['galleryIndex'] !== position.index)
        history.replaceState({ ...entry, galleryIndex: position.index, galleryOrigin: position.origin }, '');
      modal.classList.add('browsing-photos');
      request?.abort();
      request = undefined;
      const controls = setupControls(stage, position.index, catalogView().total);
      view = controls;
      controls.previous.addEventListener('click', () => void step(controls, -1));
      controls.next.addEventListener('click', () => void step(controls, 1));
      bindSwipe(stage, image, direction => void step(controls, direction));
    },
  };

  function isIndex(value: unknown): value is number {
    return (
      typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 && value < catalogView().total
    );
  }

  function stop(): void {
    request?.abort();
    request = undefined;
    position = undefined;
    fetched = undefined;
    view = undefined;
    modal.classList.remove('browsing-photos');
  }

  async function step(controls: NonNullable<typeof view>, direction: Direction): Promise<void> {
    if (!position || request || isUpdating() || !mounted(controls)) return;
    const from = position;
    const index = from.index + direction;
    const catalog = catalogView();
    if (index < 0 || index >= catalog.total || from.index >= catalog.total) return;
    const controller = new AbortController();
    request = controller;
    const current = () => !controller.signal.aborted && mounted(controls);
    let next: Photo | undefined;
    let failure = '';
    try {
      const offset = photoPage(from.index);
      if (fetched?.catalog === catalog) next = photoNeighbor(fetched.photos, fetched.offset, from, direction);
      next ??= photoNeighbor(catalog.pages.get(offset), offset, from, direction) ?? (await load());
      if (catalogView() !== catalog || !next || next.id === from.id) throw new Error(orderChanged);
    } catch (error) {
      failure =
        error instanceof Error && error.message === orderChanged
          ? orderChanged
          : 'Could not load the photo. Try again.';
    } finally {
      if (request === controller) request = undefined;
      if (current()) {
        controls.status.textContent = failure;
        controls.sync(from.index, catalogView().total);
      }
    }

    if (!next || failure || !current() || isUpdating()) return;
    const focus = document.activeElement;
    position = { id: next.id, index, origin: from.origin };
    open(next);
    // Keep Enter/Space usable for successive moves, including at the boundary.
    if (focus === controls.previous) view?.previous.focus({ preventScroll: true });
    if (focus === controls.next) view?.next.focus({ preventScroll: true });

    async function load(): Promise<Photo | undefined> {
      controls.status.textContent = 'Loading photo…';
      controls.sync(from.index, catalog.total, true);
      // Overlap the current photo when paging in either direction.
      const offset = direction === 1 ? from.index : Math.max(0, from.index - pageSize + 1);
      const result = await getPhotos(offset, catalog.total, controller.signal);
      if (!current()) return undefined;
      if (result.photo_total !== catalog.total) throw new Error(orderChanged);
      fetched = { catalog, offset, photos: result.photos };
      return photoNeighbor(result.photos, offset, from, direction);
    }
  }
}

function mounted({ nav, hash }: ReturnType<typeof setupControls>): boolean {
  return modal.open && nav.isConnected && location.hash === hash;
}

function setupControls(stage: HTMLElement, index: number, total: number) {
  const nav = document.createElement('nav');
  nav.className = 'photo-browse';
  nav.setAttribute('aria-label', 'Browse photos');
  nav.innerHTML = `<div class="photo-browse-controls">
    <button type="button" class="button photo-previous" aria-label="Previous photo" aria-keyshortcuts="ArrowLeft" aria-describedby="modal-title photo-browse-position">${icon('chevron')}Previous</button>
    <span class="help" id="photo-browse-position"></span>
    <button type="button" class="button photo-next" aria-label="Next photo" aria-keyshortcuts="ArrowRight" aria-describedby="modal-title photo-browse-position">Next${icon('chevron')}</button>
  </div><p class="help photo-browse-status" role="status"></p>`;
  stage.before(nav);
  const previous = required('.photo-previous', HTMLButtonElement, nav);
  const next = required('.photo-next', HTMLButtonElement, nav);
  const status = $('.photo-browse-status', nav);
  const count = $('#photo-browse-position', nav);
  function sync(index: number, total: number, busy = false) {
    count.textContent = index < total ? `${index + 1} of ${total}` : '';
    previous.setAttribute('aria-disabled', String(busy || index <= 0 || index >= total));
    next.setAttribute('aria-disabled', String(busy || index >= total - 1));
  }
  sync(index, total);
  return { nav, previous, next, status, sync, hash: location.hash };
}

function bindSwipe(stage: HTMLElement, image: HTMLImageElement, step: (direction: Direction) => void) {
  const slop = 12;
  let touch: { id: number; x: number; y: number; vertical: number } | undefined;
  let suppressClick = false;
  image.classList.add('photo-swipe');
  stage.addEventListener('pointerdown', event => {
    if (event.pointerType === 'touch' && !event.isPrimary) {
      if (touch) suppressClick = true;
      touch = undefined;
      return;
    }
    suppressClick = false;
    touch =
      event.pointerType === 'touch' && event.target === image
        ? { id: event.pointerId, x: event.clientX, y: event.clientY, vertical: 0 }
        : undefined;
  });
  stage.addEventListener('pointermove', event => {
    if (touch?.id !== event.pointerId) return;
    touch.vertical = Math.max(touch.vertical, Math.abs(touch.y - event.clientY));
    if (touch.vertical > slop || Math.abs(touch.x - event.clientX) > slop) suppressClick = true;
  });
  stage.addEventListener('pointerup', event => {
    if (touch?.id !== event.pointerId) return;
    const dx = event.clientX - touch.x;
    const dy = Math.max(touch.vertical, Math.abs(event.clientY - touch.y));
    touch = undefined;
    suppressClick ||= Math.abs(dx) > slop || dy > slop;
    if (Math.abs(dx) >= 56 && dy <= 30 && Math.abs(dx) > 2 * dy) step(dx < 0 ? 1 : -1);
  });
  stage.addEventListener('pointercancel', () => {
    touch = undefined;
  });
  stage.addEventListener(
    'click',
    event => {
      if (!suppressClick || !event.detail) return;
      suppressClick = false;
      event.preventDefault();
      event.stopPropagation();
    },
    true,
  );
}
