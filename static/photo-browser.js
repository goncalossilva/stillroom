import { ApiError, getPhoto, getPhotoIds } from './api.js';
import { isRecord, pageSize, themeSections } from './contracts.js';
import { isUpdating, modal } from './dialogs.js';
import { $, icon, required } from './dom.js';
import { photoNeighbor, photoPage } from './grid.js';
import { pageHash, route } from './routing.js';
const sections = [...themeSections, 'members', 'suggestions'];
const orderChanged = 'The gallery order changed. Close this photo and reopen it from the gallery.';
const interactive = 'a, button, input, select, textarea, summary, [contenteditable]';
export function createPhotoBrowser(catalogView, open, loadPage, sectionPhotos) {
    let position;
    // Keep recent section orders in memory, not in every history entry. Back
    // can revisit a reviewed photo after another gallery has been opened.
    const orders = new Map();
    let order;
    let fetched;
    let request;
    let view;
    modal.addEventListener('keydown', event => {
        if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey)
            return;
        if (!view || view.editingDate || !mounted(view))
            return;
        const direction = event.key === 'ArrowLeft' ? -1 : event.key === 'ArrowRight' ? 1 : undefined;
        if (direction == null)
            return;
        const target = event.target;
        if (target instanceof Element && target.closest(interactive) && !view.nav.contains(target))
            return;
        event.preventDefault();
        void step(view, direction);
    });
    return {
        start(id, index, key, region) {
            stop();
            const section = sections.find(section => section === key);
            position = {
                id,
                index,
                origin: { id, index, ...(region && { region }) },
                revision: catalogView().revision,
                section,
            };
        },
        stop,
        get origin() {
            return position && { ...position.origin, section: position.section };
        },
        setEditingDate(editing) {
            if (!view || !position || !mounted(view))
                return;
            view.editingDate = editing;
            view.sync(position.index, total(), editing || Boolean(request));
        },
        deleted(id) {
            // The grid may still be loading the opening tile after deleting a neighbor.
            if (position?.id === id && position.index < position.origin.index)
                position.origin.index--;
        },
        mount(photo, stage, image) {
            const { main } = route();
            if (main !== 'photos' && main !== 'themes' && main !== 'subjects')
                return stop();
            const entry = history.state;
            if (position?.id !== photo.id) {
                stop();
                // Back and Forward retain the gallery context; a pasted link has none.
                if (!isRecord(entry))
                    return;
                const index = entry['galleryIndex'];
                const origin = entry['galleryOrigin'];
                if (!isIndex(index) ||
                    !isRecord(origin) ||
                    !isIndex(origin['index']) ||
                    typeof origin['id'] !== 'string')
                    return;
                const revision = entry['galleryRevision'];
                const section = sections.find(section => section === entry['gallerySection']);
                if (section && isIndex(revision))
                    order = orders.get(orderKey(section, revision));
                position = {
                    id: photo.id,
                    index,
                    origin: {
                        id: origin['id'],
                        index: origin['index'],
                        ...(typeof origin['region'] === 'string' && { region: origin['region'] }),
                    },
                    revision: isIndex(revision) ? revision : undefined,
                    section,
                };
            }
            if (position.section ? main === 'photos' : main !== 'photos')
                return stop();
            modal.classList.add('browsing-photos');
            request?.abort();
            request = undefined;
            const controls = setupControls(stage);
            view = controls;
            void step(controls);
            controls.previous.addEventListener('click', () => void step(controls, -1));
            controls.next.addEventListener('click', () => void step(controls, 1));
            bindSwipe(stage, image, direction => void step(controls, direction));
        },
    };
    function orderKey(section, revision) {
        return `${pageHash()}:${section}:${revision}`;
    }
    function total() {
        return position?.section ? (order?.length ?? 0) : catalogView().total;
    }
    function isIndex(value) {
        return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
    }
    function stop() {
        request?.abort();
        request = undefined;
        position = undefined;
        order = undefined;
        fetched = undefined;
        view = undefined;
        modal.classList.remove('browsing-photos');
    }
    // Re-establish the current position when mounting after a save or history navigation,
    // and again if an overlapping page reveals a newer snapshot while stepping.
    async function step(controls, direction) {
        if (!position || request || controls.editingDate || (direction && isUpdating()) || !mounted(controls))
            return;
        const from = position;
        const controller = new AbortController();
        request = controller;
        const current = () => !controller.signal.aborted && mounted(controls);
        let next;
        let failure = '';
        try {
            if (from.section) {
                // Review can move a photo to another section. Keep browsing the list
                // that opened the dialog rather than jumping into the new section.
                if (order?.[from.index] !== from.id) {
                    order = undefined;
                    const ids = await sectionPhotos(from.section);
                    if (!current())
                        return;
                    const index = ids?.indexOf(from.id) ?? -1;
                    if (!ids || index < 0)
                        throw new Error(orderChanged);
                    from.index = index;
                    from.revision = catalogView().revision;
                    order = ids;
                    const key = orderKey(from.section, from.revision);
                    orders.delete(key);
                    orders.set(key, ids);
                    const oldest = orders.keys().next();
                    if (orders.size > 8 && !oldest.done)
                        orders.delete(oldest.value);
                }
                if (!direction)
                    return;
                const neighbor = order[from.index + direction];
                if (!neighbor)
                    return;
                loading(order.length);
                next = await getPhoto(neighbor, controller.signal);
            }
            else {
                for (let attempt = 0; attempt < 2; attempt++) {
                    const catalog = catalogView();
                    if (from.revision !== catalog.revision) {
                        let index = cachedIndex(catalog, from.id);
                        if (index == null) {
                            loading(catalog.total);
                            const ids = await getPhotoIds();
                            if (!current())
                                return;
                            if (catalog !== catalogView())
                                continue;
                            index = ids.indexOf(from.id);
                            if (ids.length !== catalog.total || index < 0)
                                throw new Error(orderChanged);
                        }
                        from.index = index;
                        from.revision = catalog.revision;
                    }
                    if (!direction || from.index + direction < 0 || from.index + direction >= catalog.total)
                        return;
                    if (fetched?.catalog === catalog)
                        next = photoNeighbor(fetched.photos, fetched.offset, from, direction);
                    const offset = photoPage(from.index);
                    next ??= photoNeighbor(catalog.pages.get(offset), offset, from, direction);
                    if (!next) {
                        loading(catalog.total);
                        // Overlap the current photo when paging in either direction.
                        const start = direction === 1 ? from.index : Math.max(0, from.index - pageSize + 1);
                        const page = await loadPage(start, controller.signal);
                        if (!current())
                            return;
                        fetched = page;
                        if (catalog !== catalogView())
                            continue;
                        next = photoNeighbor(page?.photos, start, from, direction);
                    }
                    break;
                }
            }
            if (!next || next.id === from.id)
                throw new Error(orderChanged);
        }
        catch (error) {
            failure =
                (error instanceof Error && error.message === orderChanged) ||
                    (error instanceof ApiError && error.status === 404)
                    ? orderChanged
                    : 'Could not load the photo. Try again.';
        }
        finally {
            if (request === controller)
                request = undefined;
            if (current()) {
                const entry = history.state;
                if (isRecord(entry) &&
                    (entry['galleryIndex'] !== from.index || entry['galleryRevision'] !== from.revision)) {
                    history.replaceState({
                        ...entry,
                        galleryIndex: from.index,
                        galleryOrigin: from.origin,
                        galleryRevision: from.revision,
                        gallerySection: from.section,
                    }, '');
                }
                controls.status.textContent = failure;
                controls.sync(from.index, total(), controls.editingDate);
            }
        }
        // Editing can start while an adjacent photo is still loading.
        if (!next || !direction || failure || !current() || isUpdating() || controls.editingDate)
            return;
        const focus = document.activeElement;
        position = { ...from, id: next.id, index: from.index + direction };
        open(next);
        // Keep Enter/Space usable for successive moves, including at the boundary.
        if (focus === controls.previous)
            view?.previous.focus({ preventScroll: true });
        if (focus === controls.next)
            view?.next.focus({ preventScroll: true });
        function loading(total) {
            controls.status.textContent = 'Loading photo…';
            controls.sync(from.index, total, true);
        }
    }
    function cachedIndex(catalog, id) {
        if (fetched?.catalog === catalog) {
            const index = fetched.photos.findIndex(photo => photo.id === id);
            if (index >= 0)
                return fetched.offset + index;
        }
        for (const [offset, photos] of catalog.pages) {
            const index = photos.findIndex(photo => photo.id === id);
            if (index >= 0)
                return offset + index;
        }
        return undefined;
    }
}
function mounted({ nav, hash }) {
    return modal.open && nav.isConnected && location.hash === hash;
}
function setupControls(stage) {
    const nav = document.createElement('nav');
    nav.className = 'photo-browse';
    nav.setAttribute('aria-label', 'Browse photos');
    nav.innerHTML = `<div class="photo-browse-controls">
    <button type="button" class="text-button photo-previous" aria-label="Previous photo" aria-keyshortcuts="ArrowLeft" aria-describedby="modal-title photo-browse-position">${icon('chevron')}Previous</button>
    <span class="help" id="photo-browse-position"></span>
    <button type="button" class="text-button photo-next" aria-label="Next photo" aria-keyshortcuts="ArrowRight" aria-describedby="modal-title photo-browse-position">Next${icon('chevron')}</button>
  </div><p class="help photo-browse-status" role="status"></p>`;
    stage.before(nav);
    const previous = required('.photo-previous', HTMLButtonElement, nav);
    const next = required('.photo-next', HTMLButtonElement, nav);
    const status = $('.photo-browse-status', nav);
    const count = $('#photo-browse-position', nav);
    function sync(index, total, busy = false) {
        count.textContent = index < total ? `${index + 1} of ${total}` : '';
        previous.setAttribute('aria-disabled', String(busy || index <= 0 || index >= total));
        next.setAttribute('aria-disabled', String(busy || index >= total - 1));
    }
    return { nav, previous, next, status, sync, hash: location.hash, editingDate: false };
}
function bindSwipe(stage, image, step) {
    const slop = 12;
    let touch;
    let suppressClick = false;
    image.classList.add('photo-swipe');
    stage.addEventListener('pointerdown', event => {
        if (event.pointerType === 'touch' && !event.isPrimary) {
            if (touch)
                suppressClick = true;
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
        if (touch?.id !== event.pointerId)
            return;
        touch.vertical = Math.max(touch.vertical, Math.abs(touch.y - event.clientY));
        if (touch.vertical > slop || Math.abs(touch.x - event.clientX) > slop)
            suppressClick = true;
    });
    stage.addEventListener('pointerup', event => {
        if (touch?.id !== event.pointerId)
            return;
        const dx = event.clientX - touch.x;
        const dy = Math.max(touch.vertical, Math.abs(event.clientY - touch.y));
        touch = undefined;
        suppressClick ||= Math.abs(dx) > slop || dy > slop;
        if (Math.abs(dx) >= 56 && dy <= 30 && Math.abs(dx) > 2 * dy)
            step(dx < 0 ? 1 : -1);
    });
    stage.addEventListener('pointercancel', () => {
        touch = undefined;
    });
    stage.addEventListener('click', event => {
        if (!suppressClick || !event.detail)
            return;
        suppressClick = false;
        event.preventDefault();
        event.stopPropagation();
    }, true);
}
