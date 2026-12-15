import { pageSize, type Photo } from './contracts.js';
import { $, find } from './dom.js';

type CatalogView = {
  total: number;
  pages: ReadonlyMap<number, readonly Photo[]>;
  failed: ReadonlySet<number>;
};

type GridOptions = {
  catalog: () => CatalogView;
  requestPages: (needed: ReadonlySet<number>) => void;
  renderTile: (photo: Photo, index: number) => string;
  selectAll: () => boolean;
  toggleSelection: (input: HTMLInputElement, extend: boolean, checked: boolean) => void;
};

export type GridPosition = { index: number; fraction: number };

type Row = {
  node: HTMLDivElement;
  start?: number;
  end?: number;
  photos: readonly Photo[] | undefined;
};

export function photoPage(index: number): number {
  return Math.floor(index / pageSize) * pageSize;
}

export class PhotoGrid {
  private readonly toolbar: HTMLElement;
  private readonly observer: ResizeObserver;
  private readonly rows = new Map<number, Row>();
  private active = 0;
  private columns = 0;
  private pitch = 0;
  private rowHeight = 0;
  private total = 0;
  private frame: number | undefined;
  private pendingFocus: number | undefined;

  constructor(
    private readonly element: HTMLElement,
    private readonly library: HTMLElement,
    private readonly options: GridOptions,
    position?: GridPosition,
  ) {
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

  destroy(): void {
    this.observer.disconnect();
    if (this.frame != null) cancelAnimationFrame(this.frame);
  }

  schedule(): void {
    if (this.frame != null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = undefined;
      this.paint();
    });
  }

  position(): GridPosition | undefined {
    if (!this.total || !this.pitch) return undefined;
    const row = (this.inset() - this.element.getBoundingClientRect().top) / this.pitch;
    return row > 0 ? { index: Math.floor(row) * this.columns, fraction: row % 1 } : undefined;
  }

  focus(index: number, scroll = false): void {
    if (!this.total) {
      find('[data-action="photo-upload"]', this.library)?.focus();
      return;
    }
    const target = Math.max(0, Math.min(index, this.total - 1));
    if (scroll) {
      const top = this.element.getBoundingClientRect().top + Math.floor(target / this.columns) * this.pitch;
      const bottom = top + this.rowHeight;
      if (top < this.inset()) window.scrollBy(0, top - this.inset());
      else if (bottom > window.innerHeight)
        window.scrollBy(0, Math.min(top - this.inset(), bottom - window.innerHeight));
    }
    this.pendingFocus = target;
    this.paint();
  }

  private paint(position?: GridPosition): void {
    const { element, library } = this;
    const bounds = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    const columns = Number(style.getPropertyValue('--photo-columns'));
    const gap = parseFloat(style.columnGap);
    const rowHeight = ((bounds.width - (columns - 1) * gap) / columns) * 0.75;
    const pitch = rowHeight + gap;
    const catalog = this.options.catalog();
    const { total } = catalog;
    const count = Math.ceil(total / columns);
    const columnsChanged = this.columns !== columns;
    const activeElement = document.activeElement;
    const focused =
      activeElement instanceof HTMLElement && element.contains(activeElement)
        ? activeElement.dataset['photoIndex']
        : undefined;
    const focusedIndex = focused ? Number(focused) : undefined;
    const focus = this.pendingFocus ?? (columnsChanged ? focusedIndex : undefined);
    if (this.pitch !== pitch || this.total !== total || columnsChanged) {
      position ??= this.position();
      this.columns = columns;
      this.pitch = pitch;
      this.rowHeight = rowHeight;
      this.total = total;
      element.style.height = `${Math.max(0, count * pitch - gap)}px`;
      element.setAttribute('aria-rowcount', String(count));
      element.setAttribute('aria-colcount', String(columns));
      element.hidden = !total;
      library.classList.toggle('has-photos', Boolean(total));
      $('.photo-empty', library).hidden = Boolean(total);
      const select = find('[data-action="photo-select"]', library);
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
    const wanted = new Set<number>();
    for (let row = Math.max(0, first - 2); row < Math.min(count, last + 2); row++) wanted.add(row);
    // Keep an actual keyboard focus target mounted even if wheel or touch moves the viewport away.
    for (const index of [focus, focusedIndex]) {
      if (index != null && index < total) wanted.add(Math.floor(index / columns));
    }
    const needed = new Set([...wanted].map(row => photoPage(row * columns)));
    this.options.requestPages(needed);
    const failed = [...needed].some(offset => catalog.failed.has(offset));
    $('.photo-load-error', library).hidden = !failed;
    this.paintRows(
      [...wanted].sort((a, b) => a - b),
      catalog.pages,
    );
    if (focus != null && focus < total) this.active = focus;
    else if (focusedIndex != null && focusedIndex < total) this.active = focusedIndex;
    else if (this.active < first * columns || this.active >= Math.min(last * columns, total))
      this.active = first * columns;
    const controls = [...element.querySelectorAll('[data-photo-index]:not(:disabled)')].filter(
      node => node instanceof HTMLElement,
    );
    const entry =
      controls.find(node => Number(node.dataset['photoIndex']) === this.active) ||
      (focus == null
        ? controls.find(node => Number(node.dataset['photoIndex']) >= first * columns)
        : undefined);
    for (const control of controls) control.tabIndex = control === entry ? 0 : -1;
    element.tabIndex = entry ? -1 : 0;
    if (focus != null || (focusedIndex != null && !element.contains(document.activeElement))) {
      this.pendingFocus = entry ? undefined : this.active;
      (entry || element).focus({ preventScroll: true });
    }
  }

  private paintRows(wanted: number[], pages: CatalogView['pages']): void {
    const { element, rows, columns, pitch, total } = this;
    const recycled: HTMLDivElement[] = [];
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
        node.setAttribute('aria-rowindex', String(index + 1));
        element.insertBefore(node, next);
        row = { node, photos: undefined };
        rows.set(index, row);
      }
      next = row.node.nextElementSibling;
      row.node.style.top = `${index * pitch}px`;
      const start = index * columns;
      const end = Math.min(total, start + columns);
      const offset = photoPage(start);
      const photos = pages.get(offset);
      if (row.start === start && row.end === end && row.photos === photos) continue;
      row.start = start;
      row.end = end;
      row.photos = photos;
      // The page size is a multiple of each responsive column count, so a row never straddles pages.
      row.node.innerHTML = Array.from({ length: end - start }, (_, i) => {
        const photo = photos?.[start + i - offset];
        const tile = photo
          ? this.options.renderTile(photo, start + i)
          : '<div class="photo-placeholder" aria-hidden="true"></div>';
        return `<div role="gridcell">${tile}</div>`;
      }).join('');
    }
  }

  private keydown(event: KeyboardEvent): void {
    const source = event.target instanceof HTMLElement ? event.target : undefined;
    const input = source?.closest('[data-photo-select]');
    const jump = event.ctrlKey || event.metaKey;
    if (jump && event.key.toLowerCase() === 'a' && this.options.selectAll()) {
      event.preventDefault();
      return;
    }
    if (
      input instanceof HTMLInputElement &&
      (event.key === 'Enter' || (event.shiftKey && event.key === ' '))
    ) {
      event.preventDefault();
      this.options.toggleSelection(input, event.shiftKey, !input.checked);
      return;
    }
    const { columns, active, total } = this;
    const index = Number(source?.dataset['photoIndex'] ?? active);
    const page = columns * Math.max(1, Math.floor((window.innerHeight - this.inset()) / this.pitch));
    const row = Math.floor(index / columns) * columns;
    const targets: Record<string, number> = {
      ArrowLeft: index - 1,
      ArrowRight: index + 1,
      ArrowUp: index - columns,
      ArrowDown: index + columns,
      Home: jump ? 0 : row,
      End: jump ? total - 1 : row + columns - 1,
      PageUp: index - page,
      PageDown: index + page,
    };
    const target = targets[event.key];
    if (target == null) return;
    event.preventDefault();
    this.focus(target, true);
  }

  private inset(): number {
    return parseFloat(getComputedStyle(this.toolbar).top) + this.toolbar.offsetHeight;
  }
}
