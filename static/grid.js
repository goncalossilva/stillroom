import { pageSize } from './contracts.js';
import { $, button, find, formatDate, html, icon } from './dom.js';
import { media } from './portraits.js';
import { photoHref } from './routing.js';
export function photoTile(photo, index, selection) {
    const id = html(photo.id);
    const { content, description: details } = photoThumbnail(photo);
    const description = `photo ${index + 1}, ${details}`;
    const control = `data-photo-index="${index}"${'regions' in photo ? ' tabindex="-1"' : ''}`;
    if (selection) {
        return `<div class="photo-tile photo-choice">${content}
      <input type="checkbox" ${control} data-photo-select="${id}" value="${id}" aria-label="Select ${description}"${selection.ids.has(photo.id) ? ' checked' : ''}${selection.disabled(photo.id) ? ' disabled' : ''}>
      <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`;
    }
    return `<a class="photo-tile" href="${html(photoHref(photo.id))}" ${control} data-action="photo-open" data-id="${id}" aria-label="Open ${description}">${content}</a>`;
}
export function photoThumbnail(photo, id = photo.id) {
    const status = photoStatus(photo);
    const date = photo.captured_at ? html(formatDate(photo.captured_at.slice(0, 10))) : 'Unknown date';
    const description = [date, status.description].filter(Boolean).join('. ');
    const content = `${media(id)}${status.badge ? `<span class="photo-status" aria-hidden="true">${status.badge}</span>` : ''}`;
    return { content, description };
}
export function photoStatus(photo) {
    if ('excluded' in photo && photo.excluded)
        return { badge: 'Excluded', description: 'Excluded' };
    const { people, cats, themes } = 'regions' in photo ? photoCounts(photo) : photo;
    const counts = [
        { glyph: 'person', count: people, label: people === 1 ? 'named person' : 'named people' },
        { glyph: 'cat', count: cats, label: cats === 1 ? 'named cat' : 'named cats' },
        { glyph: 'tag', count: themes, label: themes === 1 ? 'theme' : 'themes' },
    ].filter(item => item.count > 0);
    return {
        badge: counts.map(({ glyph, count }) => icon(glyph) + count).join(''),
        description: counts.map(({ count, label }) => `${count} ${label}`).join(', '),
    };
}
function photoCounts(photo) {
    const named = { person: 0, cat: 0 };
    for (const region of photo.regions) {
        if (region.labelable && region.label)
            named[region.kind]++;
    }
    return {
        people: named.person,
        cats: named.cat,
        themes: photo.themes.filter(theme => theme.enabled).length,
    };
}
// Keep the order fixed for the duration of a selection, including off-screen photos.
export class PhotoSelection {
    order;
    limit;
    ids = new Set();
    positions;
    anchor;
    constructor(order, limit = order.length) {
        this.order = order;
        this.limit = limit;
        this.positions = new Map(order.map((id, index) => [id, index]));
    }
    disabled(id) {
        return !this.positions.has(id) || (this.ids.size >= this.limit && !this.ids.has(id));
    }
    get selectAllLabel() {
        return this.order.length > this.limit ? `Select first ${this.limit}` : 'Select all';
    }
    selectAll() {
        this.clear();
        for (const id of this.order.slice(0, this.limit))
            this.ids.add(id);
    }
    clear() {
        this.ids.clear();
        this.anchor = undefined;
    }
    toggle(id, extend, checked) {
        const end = this.positions.get(id);
        if (end == null)
            return;
        if (!extend || this.anchor == null)
            this.anchor = end;
        const step = this.anchor <= end ? 1 : -1;
        for (let i = this.anchor; i !== end + step; i += step) {
            const target = this.order[i];
            if (target == null)
                continue;
            if (!checked)
                this.ids.delete(target);
            else if (this.ids.size < this.limit)
                this.ids.add(target);
        }
    }
}
export function reviewToolbar({ all, cancel, actions, id, }) {
    const options = id == null ? {} : { id };
    return `<div class="selection-tools">
    <span role="status" class="muted">0 selected</span>
    <div class="selection-actions">
      <div class="actions end">
        ${all ? button('Select all', all, { ...options, extra: 'data-review-all' }) : ''}
        ${button('Cancel', cancel, { ...options, extra: 'data-review-cancel' })}
      </div>
      <div class="actions end review-decisions">${actions
        .map(({ label, action, danger = false }) => button(label, action, { ...options, danger, extra: 'disabled' }))
        .join('')}</div>
    </div>
  </div>`;
}
export function bindSelectionCount(root, limit, maxDetail) {
    const status = $('.selection-tools [role="status"]', root);
    const label = (count, detail) => `${count} selected${detail ? ` (${detail})` : ''}`;
    status.dataset['reserve'] = label(limit, maxDetail);
    return (count, detail) => {
        status.textContent = label(count, detail);
    };
}
export function bindReviewSelection(picker, selection, select, browse) {
    const grid = $('.theme-photos, .appearance-grid', picker);
    const syncEntry = bindGalleryKeys(grid);
    bindPhotoSelection(picker, selection, cancel, syncEntry);
    function cancel() {
        const parent = picker.parentElement;
        if (!parent)
            return;
        const top = grid.getBoundingClientRect().top;
        const scrolled = top < galleryInset($('.photo-toolbar', picker));
        const index = find('[tabindex="0"]', grid)?.dataset['photoIndex'];
        browse();
        const links = $('[data-gallery]', parent);
        if (scrolled)
            window.scrollBy(0, links.getBoundingClientRect().top - top);
        if (index != null)
            setGalleryEntry(links, find(`[data-photo-index="${index}"]`, links));
        select.focus({ preventScroll: true });
    }
}
export function bindPhotoSelection(picker, selection, cancel, syncEntry) {
    const all = $('[data-review-all]', picker);
    const updateCount = bindSelectionCount(picker, selection.limit);
    const decisions = picker.querySelectorAll('.review-decisions button');
    all.dataset['reserve'] = selection.selectAllLabel;
    const sync = () => {
        const count = selection.ids.size;
        updateCount(count);
        all.textContent = count === selection.limit ? 'Clear' : selection.selectAllLabel;
        const focused = document.activeElement;
        // The virtual Photos grid replaces checkboxes as it scrolls.
        for (const box of picker.querySelectorAll('.photo-choice > input')) {
            box.checked = selection.ids.has(box.value);
            box.disabled = selection.disabled(box.value);
        }
        syncEntry?.();
        for (const control of decisions)
            control.disabled = !count;
        // A capped range can disable its own endpoint. Keep keyboard control of the picker.
        if (picker.contains(focused) && focused?.matches(':disabled'))
            all.focus({ preventScroll: true });
    };
    all.onclick = () => {
        if (selection.ids.size < selection.limit)
            selection.selectAll();
        else
            selection.clear();
        sync();
    };
    $('[data-review-cancel]', picker).onclick = cancel;
    picker.onclick = event => {
        const box = event.target;
        if (!(box instanceof HTMLInputElement))
            return;
        box.focus({ preventScroll: true });
        selection.toggle(box.value, event.shiftKey, box.checked);
        sync();
    };
    picker.onkeydown = event => {
        if (picker.matches(':disabled') || event.defaultPrevented)
            return;
        const box = event.target;
        if (event.key === 'Escape') {
            event.preventDefault();
            cancel();
        }
        else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') {
            event.preventDefault();
            selection.selectAll();
            sync();
        }
        else if (box instanceof HTMLInputElement &&
            box.type === 'checkbox' &&
            !box.disabled &&
            (event.key === 'Enter' || (event.shiftKey && event.key === ' '))) {
            event.preventDefault();
            selection.toggle(box.value, event.shiftKey, !box.checked);
            sync();
        }
    };
    sync();
}
export function photoPage(index) {
    return Math.floor(index / pageSize) * pageSize;
}
// Both photos must belong to one page snapshot. A date correction can shift
// page boundaries without changing the number of photos or even their days.
export function photoNeighbor(photos, offset, from, direction) {
    const index = from.index - offset;
    return photos?.[index]?.id === from.id ? photos[index + direction] : undefined;
}
export class PhotoGrid {
    element;
    library;
    options;
    toolbar;
    observer;
    rows = new Map();
    active = 0;
    anchor;
    layout;
    frame;
    pendingFocus;
    constructor(element, library, options, position) {
        this.element = element;
        this.library = library;
        this.options = options;
        this.toolbar = $('.photo-toolbar', library);
        this.observer = new ResizeObserver(() => this.schedule());
        this.observer.observe(element);
        this.observer.observe(this.toolbar);
        element.addEventListener('keydown', event => this.keydown(event));
        element.addEventListener('focusin', event => {
            if (event.target instanceof HTMLElement && event.target.dataset['photoIndex'] != null) {
                this.active = Number(event.target.dataset['photoIndex']);
            }
            this.schedule();
        });
        element.addEventListener('focusout', event => {
            if (!(event.relatedTarget instanceof Node && element.contains(event.relatedTarget))) {
                this.pendingFocus = undefined;
            }
            this.schedule();
        });
        this.paint(position);
    }
    destroy() {
        this.observer.disconnect();
        if (this.frame != null)
            cancelAnimationFrame(this.frame);
    }
    schedule() {
        if (this.frame != null)
            return;
        this.frame = requestAnimationFrame(() => {
            this.frame = undefined;
            this.paint();
        });
    }
    position() {
        if (!this.layout)
            return;
        // A resize can move the grid and sticky toolbar before we measure the new layout.
        if (this.anchor?.scrollY === window.scrollY)
            return this.anchor.position;
        const offset = this.inset() - this.element.getBoundingClientRect().top;
        if (offset <= 0)
            return;
        const atBottom = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 1;
        return this.layout.position(offset, atBottom);
    }
    focus(index, scroll = false, id) {
        const layout = this.layout;
        if (!layout) {
            find('[data-action="photo-upload"]')?.focus();
            return;
        }
        const target = Math.max(0, Math.min(index, layout.total - 1));
        if (scroll) {
            const row = layout.row(layout.rowForPhoto(target));
            const top = this.element.getBoundingClientRect().top + row.top;
            const bottom = top + row.height - layout.gap;
            const inset = this.inset();
            const limit = viewportBottom();
            if (top < inset)
                window.scrollBy(0, top - inset);
            else if (bottom > limit)
                window.scrollBy(0, Math.min(top - inset, bottom - limit));
        }
        this.pendingFocus = { index: target, id };
        this.paint();
    }
    paint(position) {
        const { element, library } = this;
        const style = getComputedStyle(element);
        const columns = Number(style.getPropertyValue('--photo-columns'));
        const gap = parseFloat(style.columnGap);
        const dateHeight = this.options.groupByDate() ? parseFloat(style.rowGap) : 0;
        const width = element.getBoundingClientRect().width;
        const catalog = this.options.catalog();
        const activeElement = document.activeElement;
        const focused = activeElement instanceof HTMLElement && element.contains(activeElement)
            ? activeElement.dataset
            : undefined;
        const focusedIndex = focused?.['photoIndex'] == null ? undefined : Number(focused['photoIndex']);
        let layout = this.layout;
        const changed = !layout ||
            layout.days !== catalog.days ||
            layout.columns !== columns ||
            layout.width !== width ||
            layout.gap !== gap ||
            layout.dateHeight !== dateHeight;
        if (changed) {
            position ??= this.position();
            layout = catalog.days.length
                ? new PhotoLayout(catalog.days, columns, width, gap, dateHeight)
                : undefined;
            this.layout = layout;
            element.style.height = `${layout?.height ?? 0}px`;
            element.setAttribute('aria-rowcount', String(layout?.ariaRowCount ?? 0));
            element.setAttribute('aria-colcount', String(columns));
            element.hidden = !layout;
            library.classList.toggle('has-photos', Boolean(layout));
            $('.photo-empty', library).hidden = Boolean(layout);
            const actions = find('.photo-browse-actions', library);
            if (actions)
                actions.hidden = !layout;
        }
        if (!layout) {
            element.replaceChildren();
            this.rows.clear();
            this.anchor = undefined;
            $('.photo-load-error', library).hidden = true;
            if (focusedIndex != null || activeElement === element)
                find('[data-action="photo-upload"]')?.focus();
            return;
        }
        const { total, rowCount } = layout;
        const pending = this.pendingFocus?.index ?? (changed ? focusedIndex : undefined);
        const focus = pending == null ? undefined : Math.min(pending, total - 1);
        const focusId = this.pendingFocus ? this.pendingFocus.id : (focused?.['id'] ?? focused?.['photoSelect']);
        const inset = this.inset();
        if (position) {
            position = layout.rebase(position);
            this.active = Math.min(position.index, total - 1);
            const offset = layout.offset(position);
            window.scrollBy(0, element.getBoundingClientRect().top + offset - inset);
        }
        const top = element.getBoundingClientRect().top;
        const scrollY = window.scrollY;
        const anchor = position ?? this.position();
        const first = layout.rowAt(inset - top);
        const last = layout.rowAt(window.innerHeight - top);
        const wanted = new Set();
        for (let row = Math.max(0, first - 2); row <= Math.min(rowCount - 1, last + 2); row++)
            wanted.add(row);
        // Keep an actual keyboard focus target mounted even if wheel or touch moves the viewport away.
        for (const index of [focus, focusedIndex]) {
            if (index != null && index < total)
                wanted.add(layout.rowForPhoto(index));
        }
        const visible = [...wanted].sort((a, b) => a - b).map(index => layout.row(index));
        const needed = new Set(visible.flatMap(({ start, end }) => [photoPage(start), photoPage(end - 1)]));
        this.options.requestPages(needed);
        const failed = [...needed].some(offset => catalog.failed.has(offset));
        $('.photo-load-error', library).hidden = !failed;
        this.paintRows(visible, catalog.pages, dateHeight, columns);
        // Removing old rows can clamp the scroll position. Keep the same photo until the user scrolls.
        this.anchor = anchor && { scrollY: position ? window.scrollY : scrollY, position: anchor };
        const firstIndex = layout.row(first).start;
        if (focus != null)
            this.active = focus;
        else if (focusedIndex != null && focusedIndex < total)
            this.active = focusedIndex;
        else if (this.active < firstIndex || this.active >= layout.row(last).end)
            this.active = firstIndex;
        const controls = [...element.querySelectorAll('[data-photo-index]:not(:disabled)')].filter(node => node instanceof HTMLElement);
        // Prefer the same visible photo after a reorder, but don't scroll to a distant corrected date.
        const entry = (focusId && controls.find(node => (node.dataset['id'] ?? node.dataset['photoSelect']) === focusId)) ||
            controls.find(node => Number(node.dataset['photoIndex']) === this.active) ||
            (focus == null || catalog.pages.has(photoPage(focus))
                ? controls.find(node => Number(node.dataset['photoIndex']) >= firstIndex)
                : undefined);
        for (const control of controls)
            control.tabIndex = control === entry ? 0 : -1;
        element.tabIndex = entry ? -1 : 0;
        if (focus != null || (focusedIndex != null && !element.contains(document.activeElement))) {
            this.pendingFocus = entry ? undefined : { index: this.active, id: focusId };
            (entry || element).focus({ preventScroll: true });
        }
    }
    paintRows(wanted, pages, dateHeight, columns) {
        const { element, rows } = this;
        const recycled = [];
        const keep = new Set(wanted.map(row => row.index));
        for (const [index, row] of rows) {
            if (keep.has(index))
                continue;
            rows.delete(index);
            row.node.remove();
            recycled.push(row);
        }
        let next = element.firstElementChild;
        for (const { index, start, end, date, heading, ariaIndex, top } of wanted) {
            let row = rows.get(index);
            if (!row) {
                row = recycled.pop() ?? this.createRow();
                element.insertBefore(row.node, next);
                rows.set(index, row);
            }
            next = row.node.nextElementSibling;
            row.node.style.top = `${top}px`;
            row.dateRow.hidden = !heading;
            if (heading) {
                row.dateRow.style.height = `${dateHeight}px`;
                row.dateRow.setAttribute('aria-rowindex', String(ariaIndex - 1));
                row.dateCell.setAttribute('aria-colspan', String(columns));
                if (row.date !== date) {
                    row.date = date;
                    row.title.innerHTML = date
                        ? `<time datetime="${html(date)}">${html(formatDate(date))}</time>`
                        : 'Unknown date';
                }
            }
            row.tiles.setAttribute('aria-rowindex', String(ariaIndex));
            const firstOffset = photoPage(start);
            const lastOffset = photoPage(end - 1);
            const firstPage = pages.get(firstOffset);
            const lastPage = pages.get(lastOffset);
            if (row.start === start && row.end === end && row.firstPage === firstPage && row.lastPage === lastPage)
                continue;
            row.start = start;
            row.end = end;
            row.firstPage = firstPage;
            row.lastPage = lastPage;
            // A date section may start at any index, so a row can straddle two pages.
            row.tiles.innerHTML = Array.from({ length: end - start }, (_, i) => {
                const photoIndex = start + i;
                const photo = photoIndex < lastOffset
                    ? firstPage?.[photoIndex - firstOffset]
                    : lastPage?.[photoIndex - lastOffset];
                const tile = photo
                    ? this.options.renderTile(photo, photoIndex)
                    : '<div class="photo-placeholder" aria-hidden="true"></div>';
                return `<div role="gridcell">${tile}</div>`;
            }).join('');
        }
    }
    createRow() {
        const node = document.createElement('div');
        node.className = 'photo-grid-row';
        node.setAttribute('role', 'presentation');
        node.innerHTML = `<div class="photo-date-row" role="row"><div role="gridcell"><h2 class="photo-date"></h2></div></div><div class="photo-row" role="row"></div>`;
        const dateRow = $('.photo-date-row', node);
        return {
            node,
            dateRow,
            dateCell: $('[role="gridcell"]', dateRow),
            title: $('.photo-date', dateRow),
            tiles: $('.photo-row', node),
        };
    }
    keydown(event) {
        const source = event.target instanceof HTMLElement ? event.target : undefined;
        if (!this.layout)
            return;
        const index = Number(source?.dataset['photoIndex'] ?? this.active);
        const target = gridTarget(event, this.layout, index, window.innerHeight - this.inset());
        if (target != null)
            this.focus(target, true);
    }
    inset() {
        const style = getComputedStyle(this.toolbar);
        return parseFloat(style.top) + this.toolbar.offsetHeight + parseFloat(style.marginBottom);
    }
}
// Mounted galleries have one Tab stop, like the virtual photo grid. Keep the
// native links and checkboxes focusable by pointer, arrow keys and dialog return.
export function bindGalleryKeys(grid) {
    const controls = [...grid.querySelectorAll('a, input')];
    grid.dataset['gallery'] = '';
    const sync = () => {
        if (!find('[tabindex="0"]:not(:disabled)', grid))
            setGalleryEntry(grid, find('a, input:enabled', grid));
    };
    for (const control of controls)
        control.tabIndex = -1;
    sync();
    grid.addEventListener('focusin', event => {
        if (event.target instanceof HTMLElement)
            setGalleryEntry(grid, event.target);
    });
    grid.onkeydown = event => {
        const source = event.target;
        if (!(source instanceof HTMLElement))
            return;
        const index = controls.indexOf(source);
        if (index < 0)
            return;
        const style = getComputedStyle(grid);
        const toolbar = grid.parentElement?.querySelector('.photo-toolbar:not([hidden])');
        const layout = new PhotoLayout([{ date: null, count: controls.length }], style.gridTemplateColumns.split(' ').length, grid.getBoundingClientRect().width, parseFloat(style.rowGap), 0, grid.firstElementChild?.getBoundingClientRect().height);
        const inset = toolbar ? parseFloat(getComputedStyle(toolbar).top) + toolbar.clientHeight : 0;
        const height = grid.closest('.dialog-body')?.clientHeight ?? window.innerHeight - inset;
        const target = gridTarget(event, layout, index, height, i => !controls[i]?.matches(':disabled'));
        if (target != null && target !== index)
            controls[target]?.focus();
    };
    return sync;
}
export function bindGalleryTabStops(root) {
    // Native Tab can scroll a long way to the next control. Reversing it should
    // return to the same tile unless the user has since scrolled elsewhere.
    const leftAt = new WeakMap();
    document.addEventListener('focusin', event => {
        if (!(event.relatedTarget instanceof HTMLElement))
            return;
        const grid = event.relatedTarget.closest('[data-gallery]');
        if (grid && event.target instanceof Node && !grid.contains(event.target))
            leftAt.set(grid, grid.getBoundingClientRect().top);
    });
    document.addEventListener('keydown', event => {
        if (event.key !== 'Tab' || event.defaultPrevented)
            return;
        const container = root();
        const viewport = find('.dialog-body', container)?.getBoundingClientRect();
        const bottom = viewport?.bottom ?? viewportBottom();
        for (const grid of container.querySelectorAll('[data-gallery]')) {
            if (grid.contains(document.activeElement))
                continue;
            const bounds = grid.getBoundingClientRect();
            if (!bounds.height || bounds.top === leftAt.get(grid) || bounds.top >= bottom)
                continue;
            const top = viewport?.top ?? galleryInset(grid.parentElement?.querySelector('.photo-toolbar:not([hidden])'));
            if (bounds.bottom <= top)
                continue;
            const entry = find('[tabindex="0"]:not(:disabled)', grid);
            const tile = visibleTile(grid.querySelectorAll('a, input:enabled'), entry, top, bottom);
            if (tile)
                setGalleryEntry(grid, tile);
        }
    });
}
export function galleryInset(toolbar) {
    const padding = parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop) || 0;
    return Math.max(padding, toolbar?.getBoundingClientRect().bottom ?? 0);
}
function viewportBottom() {
    const inset = parseFloat(getComputedStyle(document.documentElement).scrollPaddingBottom) || 0;
    return window.innerHeight - inset;
}
export function visibleTile(tiles, preferred, top, bottom = viewportBottom()) {
    const full = (rect) => rect.top >= top && rect.bottom <= bottom;
    if (preferred && full(preferred.getBoundingClientRect()))
        return preferred;
    let partial;
    for (const tile of tiles) {
        const rect = tile.getBoundingClientRect();
        if (rect.top >= bottom)
            break;
        if (full(rect))
            return tile;
        if (rect.bottom > top && (!partial || tile === preferred))
            partial = tile;
    }
    return partial;
}
function setGalleryEntry(grid, control) {
    const previous = find('[tabindex="0"]', grid);
    if (previous === control)
        return;
    if (previous)
        previous.tabIndex = -1;
    if (control)
        control.tabIndex = 0;
}
function gridTarget(event, layout, index, height, enabled) {
    const target = layout.keyTarget(index, event.key, height, event.ctrlKey || event.metaKey, enabled);
    if (target != null)
        event.preventDefault();
    return target;
}
// A continuous grid has one section with no heading. Neither layout needs the photo pages to be loaded.
export class PhotoLayout {
    days;
    columns;
    width;
    gap;
    dateHeight;
    sections = [];
    pitch;
    rowCount;
    ariaRowCount;
    total;
    height;
    constructor(days, columns, width, gap, dateHeight, tileHeight = ((width - (columns - 1) * gap) / columns) * 0.75) {
        this.days = days;
        this.columns = columns;
        this.width = width;
        this.gap = gap;
        this.dateHeight = dateHeight;
        this.pitch = tileHeight + gap;
        const groups = dateHeight ? days : [{ date: null, count: days.reduce((sum, day) => sum + day.count, 0) }];
        let start = 0;
        let row = 0;
        for (const { date, count } of groups) {
            const number = this.sections.length;
            const end = start + count;
            this.sections.push({ date, start, end, row, top: row * this.pitch + number * dateHeight, number });
            row += Math.ceil(count / columns);
            start = end;
        }
        this.rowCount = row;
        this.ariaRowCount = row + (dateHeight ? days.length : 0);
        this.total = start;
        this.height = row ? row * this.pitch + days.length * dateHeight - gap : 0;
    }
    row(index) {
        const section = this.sectionAt(index, 'row');
        const within = index - section.row;
        const heading = this.dateHeight > 0 && within === 0;
        const start = section.start + within * this.columns;
        return {
            index,
            start,
            end: Math.min(start + this.columns, section.end),
            date: section.date,
            heading,
            top: section.top + (heading ? 0 : this.dateHeight + within * this.pitch),
            height: this.pitch + (heading ? this.dateHeight : 0),
            ariaIndex: index + 1 + (this.dateHeight ? section.number + 1 : 0),
        };
    }
    rowAt(offset) {
        const section = this.sectionAt(offset, 'top');
        const within = Math.floor(Math.max(0, offset - section.top - this.dateHeight) / this.pitch);
        return Math.min(this.rowCount - 1, section.row + within);
    }
    rowForPhoto(index) {
        const section = this.sectionAt(index, 'start');
        return section.row + Math.floor((index - section.start) / this.columns);
    }
    keyTarget(index, key, height, jump = false, enabled = (_i) => true) {
        const row = this.row(this.rowForPhoto(index));
        const page = Math.max(this.pitch, height);
        const total = this.total;
        switch (key) {
            case 'ArrowLeft':
                return scan(index - 1, -1);
            case 'ArrowRight':
                return scan(index + 1, 1);
            case 'Home':
                return scan(jump ? 0 : row.start, 1);
            case 'End':
                return scan(jump ? total - 1 : row.end - 1, -1);
            case 'ArrowUp':
                return this.verticalTarget(row, index, row.index - 1, enabled);
            case 'ArrowDown':
                return this.verticalTarget(row, index, row.index + 1, enabled);
            case 'PageUp':
                return this.verticalTarget(row, index, Math.min(row.index - 1, this.rowAt(row.top - page)), enabled);
            case 'PageDown':
                return this.verticalTarget(row, index, Math.max(row.index + 1, this.rowAt(row.top + page)), enabled);
            default:
                return undefined;
        }
        function scan(start, step) {
            for (let i = start; i >= 0 && i < total; i += step)
                if (enabled(i))
                    return i;
            return index;
        }
    }
    position(offset, atBottom = false) {
        if (atBottom)
            return { index: this.total - 1, fraction: 1 };
        const row = this.row(this.rowAt(offset));
        const position = {
            index: row.start,
            fraction: Math.min(1, (offset - row.top) / row.height),
        };
        if (this.dateHeight) {
            const section = this.sectionAt(row.start, 'start');
            position.day = { date: section.date, offset: row.start - section.start };
        }
        return position;
    }
    rebase(position) {
        // Keep a visible day in place if a correction moved a photo across it.
        const { day } = position;
        if (!day || !this.dateHeight)
            return position;
        const section = this.sections.find(item => item.date === day.date);
        if (!section)
            return position;
        return { ...position, index: Math.min(section.start + day.offset, section.end - 1) };
    }
    offset({ index, fraction }) {
        const row = this.row(this.rowForPhoto(Math.min(index, this.total - 1)));
        return row.top + fraction * row.height;
    }
    // A capped selection or incompatible name can disable whole rows. Stay in
    // the same column when possible, but don't skip a row with a usable tile.
    verticalTarget(row, index, next, enabled) {
        const step = next > row.index ? 1 : -1;
        for (let i = next; i >= 0 && i < this.rowCount; i += step) {
            const { start, end } = this.row(i);
            const column = Math.min(start + index - row.start, end - 1);
            if (enabled(column))
                return column;
            for (let distance = 1; distance < end - start; distance++) {
                if (column - distance >= start && enabled(column - distance))
                    return column - distance;
                if (column + distance < end && enabled(column + distance))
                    return column + distance;
            }
        }
        return index;
    }
    sectionAt(value, key) {
        let low = 1;
        let high = this.sections.length;
        while (low < high) {
            const mid = Math.floor((low + high) / 2);
            const section = this.sections[mid];
            if (section && section[key] <= value)
                low = mid + 1;
            else
                high = mid;
        }
        const section = this.sections[low - 1];
        if (!section)
            throw new RangeError('No photo sections');
        return section;
    }
}
