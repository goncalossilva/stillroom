import { pageSize, type Photo, type PhotoDay } from './contracts.js';
import { $, find, formatDate, html } from './dom.js';

type CatalogView = {
  days: readonly PhotoDay[];
  pages: ReadonlyMap<number, readonly Photo[]>;
  failed: ReadonlySet<number>;
};

type GridOptions = {
  catalog: () => CatalogView;
  requestPages: (needed: ReadonlySet<number>) => void;
  renderTile: (photo: Photo, index: number, date: string) => string;
  selectAll: () => boolean;
  toggleSelection: (input: HTMLInputElement, extend: boolean, checked: boolean) => void;
};

export type GridPosition = { index: number; fraction: number };

type PaintedRow = {
  node: HTMLDivElement;
  dateRow: HTMLElement;
  dateCell: HTMLElement;
  title: HTMLElement;
  tiles: HTMLElement;
  start?: number;
  end?: number;
  date?: string | null;
  firstPage?: readonly Photo[] | undefined;
  lastPage?: readonly Photo[] | undefined;
};

export function photoPage(index: number): number {
  return Math.floor(index / pageSize) * pageSize;
}

// Both photos must belong to one page snapshot. A deletion and an upload
// can shift page boundaries without changing the size of the library.
export function photoNeighbor(
  photos: readonly Photo[] | undefined,
  offset: number,
  from: { id: string; index: number },
  direction: -1 | 1,
): Photo | undefined {
  const index = from.index - offset;
  return photos?.[index]?.id === from.id ? photos[index + direction] : undefined;
}

export class PhotoGrid {
  private readonly toolbar: HTMLElement;
  private readonly observer: ResizeObserver;
  private readonly rows = new Map<number, PaintedRow>();
  private active = 0;
  private layout: PhotoLayout | undefined;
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
    const offset = this.inset() - this.element.getBoundingClientRect().top;
    return offset > 0 ? this.layout?.position(offset) : undefined;
  }

  focus(index: number, scroll = false): void {
    const layout = this.layout;
    if (!layout) {
      find('[data-action="photo-upload"]', this.library)?.focus();
      return;
    }
    const target = Math.max(0, Math.min(index, layout.total - 1));
    if (scroll) {
      const row = layout.row(layout.rowForPhoto(target));
      const top = this.element.getBoundingClientRect().top + row.top;
      const bottom = top + row.height - layout.gap;
      const inset = this.inset();
      if (top < inset) window.scrollBy(0, top - inset);
      else if (bottom > window.innerHeight)
        window.scrollBy(0, Math.min(top - inset, bottom - window.innerHeight));
    }
    this.pendingFocus = target;
    this.paint();
  }

  private paint(position?: GridPosition): void {
    const { element, library } = this;
    const style = getComputedStyle(element);
    const columns = Number(style.getPropertyValue('--photo-columns'));
    const gap = parseFloat(style.columnGap);
    const dateHeight = parseFloat(style.rowGap);
    const width = element.getBoundingClientRect().width;
    const catalog = this.options.catalog();
    const activeElement = document.activeElement;
    const focused =
      activeElement instanceof HTMLElement && element.contains(activeElement)
        ? activeElement.dataset['photoIndex']
        : undefined;
    const focusedIndex = focused == null ? undefined : Number(focused);
    let layout = this.layout;
    const changed =
      !layout ||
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
      element.setAttribute('aria-rowcount', String(layout ? layout.rowCount + catalog.days.length : 0));
      element.setAttribute('aria-colcount', String(columns));
      element.hidden = !layout;
      library.classList.toggle('has-photos', Boolean(layout));
      $('.photo-empty', library).hidden = Boolean(layout);
      const select = find('[data-action="photo-select"]', library);
      if (select) select.hidden = !layout;
    }
    if (!layout) {
      element.replaceChildren();
      this.rows.clear();
      $('.photo-load-error', library).hidden = true;
      if (focusedIndex != null || activeElement === element)
        find('[data-action="photo-upload"]', library)?.focus();
      return;
    }
    const { total, rowCount } = layout;
    const pending = this.pendingFocus ?? (changed ? focusedIndex : undefined);
    const focus = pending == null ? undefined : Math.min(pending, total - 1);
    const inset = this.inset();
    if (position) {
      const offset = layout.offset(position);
      window.scrollBy(0, element.getBoundingClientRect().top + offset - inset);
    }
    const top = element.getBoundingClientRect().top;
    const first = layout.rowAt(inset - top);
    const last = layout.rowAt(window.innerHeight - top);
    const wanted = new Set<number>();
    for (let row = Math.max(0, first - 2); row <= Math.min(rowCount - 1, last + 2); row++) wanted.add(row);
    // Keep an actual keyboard focus target mounted even if wheel or touch moves the viewport away.
    for (const index of [focus, focusedIndex]) {
      if (index != null && index < total) wanted.add(layout.rowForPhoto(index));
    }
    const visible = [...wanted].sort((a, b) => a - b).map(index => layout.row(index));
    const needed = new Set(visible.flatMap(({ start, end }) => [photoPage(start), photoPage(end - 1)]));
    this.options.requestPages(needed);
    const failed = [...needed].some(offset => catalog.failed.has(offset));
    $('.photo-load-error', library).hidden = !failed;
    this.paintRows(visible, catalog.pages, dateHeight, columns);
    const firstIndex = layout.row(first).start;
    if (focus != null) this.active = focus;
    else if (focusedIndex != null && focusedIndex < total) this.active = focusedIndex;
    else if (this.active < firstIndex || this.active >= layout.row(last).end) this.active = firstIndex;
    const controls = [...element.querySelectorAll('[data-photo-index]:not(:disabled)')].filter(
      node => node instanceof HTMLElement,
    );
    const entry =
      controls.find(node => Number(node.dataset['photoIndex']) === this.active) ||
      (focus == null ? controls.find(node => Number(node.dataset['photoIndex']) >= firstIndex) : undefined);
    for (const control of controls) control.tabIndex = control === entry ? 0 : -1;
    element.tabIndex = entry ? -1 : 0;
    if (focus != null || (focusedIndex != null && !element.contains(document.activeElement))) {
      this.pendingFocus = entry ? undefined : this.active;
      (entry || element).focus({ preventScroll: true });
    }
  }

  private paintRows(
    wanted: LayoutRow[],
    pages: CatalogView['pages'],
    dateHeight: number,
    columns: number,
  ): void {
    const { element, rows } = this;
    const recycled: PaintedRow[] = [];
    const keep = new Set(wanted.map(row => row.index));
    for (const [index, row] of rows) {
      if (keep.has(index)) continue;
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
      }
      row.tiles.setAttribute('aria-rowindex', String(ariaIndex));
      const firstOffset = photoPage(start);
      const lastOffset = photoPage(end - 1);
      const firstPage = pages.get(firstOffset);
      const lastPage = pages.get(lastOffset);
      if (
        row.start === start &&
        row.end === end &&
        row.date === date &&
        row.firstPage === firstPage &&
        row.lastPage === lastPage
      )
        continue;
      row.start = start;
      row.end = end;
      row.date = date;
      row.firstPage = firstPage;
      row.lastPage = lastPage;
      const label = date ? formatDate(date) : 'Unknown date';
      row.title.innerHTML = date ? `<time datetime="${html(date)}">${html(label)}</time>` : label;
      // A date section may start at any index, so a row can straddle two pages.
      row.tiles.innerHTML = Array.from({ length: end - start }, (_, i) => {
        const photoIndex = start + i;
        const photo =
          photoIndex < lastOffset
            ? firstPage?.[photoIndex - firstOffset]
            : lastPage?.[photoIndex - lastOffset];
        const tile = photo
          ? this.options.renderTile(photo, photoIndex, label)
          : '<div class="photo-placeholder" aria-hidden="true"></div>';
        return `<div role="gridcell">${tile}</div>`;
      }).join('');
    }
  }

  private createRow(): PaintedRow {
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
    const layout = this.layout;
    if (!layout) return;
    const index = Number(source?.dataset['photoIndex'] ?? this.active);
    const row = layout.row(layout.rowForPhoto(index));
    const page = Math.max(layout.pitch, window.innerHeight - this.inset());
    const targets: Record<string, number> = {
      ArrowLeft: index - 1,
      ArrowRight: index + 1,
      ArrowUp: adjacent(row.index - 1),
      ArrowDown: adjacent(row.index + 1),
      Home: jump ? 0 : row.start,
      End: jump ? layout.total - 1 : row.end - 1,
      PageUp: adjacent(Math.min(row.index - 1, layout.rowAt(row.top - page))),
      PageDown: adjacent(Math.max(row.index + 1, layout.rowAt(row.top + page))),
    };
    const target = targets[event.key];
    if (target == null) return;
    event.preventDefault();
    this.focus(target, true);

    function adjacent(nextIndex: number): number {
      if (!layout || nextIndex < 0 || nextIndex >= layout.rowCount) return index;
      const next = layout.row(nextIndex);
      return Math.min(next.start + index - row.start, next.end - 1);
    }
  }

  private inset(): number {
    return parseFloat(getComputedStyle(this.toolbar).top) + this.toolbar.offsetHeight;
  }
}

type Section = { date: string | null; start: number; end: number; row: number; top: number; number: number };
type LayoutRow = {
  index: number;
  start: number;
  end: number;
  date: string | null;
  heading: boolean;
  top: number;
  height: number;
  ariaIndex: number;
};

// Keep one record per capture day; row positions don't depend on which pages have loaded.
export class PhotoLayout {
  private readonly sections: Section[] = [];
  readonly pitch: number;
  readonly rowCount: number;
  readonly total: number;
  readonly height: number;

  constructor(
    readonly days: readonly PhotoDay[],
    readonly columns: number,
    readonly width: number,
    readonly gap: number,
    readonly dateHeight: number,
  ) {
    this.pitch = ((width - (columns - 1) * gap) / columns) * 0.75 + gap;
    let start = 0;
    let row = 0;
    for (const { date, count } of days) {
      const number = this.sections.length;
      const end = start + count;
      this.sections.push({ date, start, end, row, top: row * this.pitch + number * dateHeight, number });
      row += Math.ceil(count / columns);
      start = end;
    }
    this.rowCount = row;
    this.total = start;
    this.height = row ? row * this.pitch + days.length * dateHeight - gap : 0;
  }

  row(index: number): LayoutRow {
    const section = this.sectionAt(index, 'row');
    const within = index - section.row;
    const heading = within === 0;
    const start = section.start + within * this.columns;
    return {
      index,
      start,
      end: Math.min(start + this.columns, section.end),
      date: section.date,
      heading,
      top: section.top + (heading ? 0 : this.dateHeight + within * this.pitch),
      height: this.pitch + (heading ? this.dateHeight : 0),
      ariaIndex: index + section.number + 2,
    };
  }

  rowAt(offset: number): number {
    const section = this.sectionAt(offset, 'top');
    const within = Math.floor(Math.max(0, offset - section.top - this.dateHeight) / this.pitch);
    return Math.min(this.rowCount - 1, section.row + within);
  }

  rowForPhoto(index: number): number {
    const section = this.sectionAt(index, 'start');
    return section.row + Math.floor((index - section.start) / this.columns);
  }

  position(offset: number): GridPosition {
    const row = this.row(this.rowAt(offset));
    return { index: row.start, fraction: Math.min(1, (offset - row.top) / row.height) };
  }

  offset({ index, fraction }: GridPosition): number {
    const row = this.row(this.rowForPhoto(Math.min(index, this.total - 1)));
    return row.top + fraction * row.height;
  }

  private sectionAt(value: number, key: 'start' | 'row' | 'top'): Section {
    let low = 1;
    let high = this.sections.length;
    while (low < high) {
      const mid = Math.floor((low + high) / 2);
      const section = this.sections[mid];
      if (section && section[key] <= value) low = mid + 1;
      else high = mid;
    }
    const section = this.sections[low - 1];
    if (!section) throw new RangeError('No photo sections');
    return section;
  }
}
