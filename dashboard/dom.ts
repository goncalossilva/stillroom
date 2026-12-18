import type { Kind } from './contracts.js';

// Optional lookups use find. Required controls must have the expected browser type.
export function find(selector: string, root: ParentNode = document) {
  const element = root.querySelector(selector);
  return element instanceof HTMLElement ? element : null;
}

export function required<T extends HTMLElement>(
  selector: string,
  type: new () => T,
  root: ParentNode = document,
): T {
  const element = root.querySelector(selector);
  if (!(element instanceof type)) throw new Error(`Missing ${type.name}: ${selector}`);
  return element;
}

export const $ = (selector: string, root?: ParentNode) => required(selector, HTMLElement, root);
export const asError = (reason: unknown) => (reason instanceof Error ? reason : new Error(String(reason)));

const entities: Record<string, string> = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
};
export function html(value: string | number | null | undefined) {
  return String(value ?? '').replace(/[&<>"']/g, char => entities[char] ?? char);
}

export const icon = (name: string) => `<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
export const badge = (text: string) => `<span class="badge">${html(text)}</span>`;
export const kindLabel = (kind: Kind) => (kind === 'cat' ? 'Cat' : 'Person');
export const photoCount = (count: number) => `${count} ${count === 1 ? 'photo' : 'photos'}`;
export const itemById = <T extends { id: string | number }>(
  list: readonly T[],
  id: string | number | null | undefined,
) => (id == null ? undefined : list.find(item => String(item.id) === String(id)));

export function field(form: HTMLFormElement, name: string) {
  const control = form.elements.namedItem(name);
  if (
    control instanceof HTMLInputElement ||
    control instanceof HTMLSelectElement ||
    control instanceof HTMLTextAreaElement
  )
    return control;
  throw new Error(`Missing form field: ${name}`);
}

export function value(form: HTMLFormElement, name: string) {
  const control = form.elements.namedItem(name);
  return (control instanceof RadioNodeList ? control : field(form, name)).value.trim();
}

export function values(form: HTMLFormElement, name: string) {
  return new FormData(form).getAll(name).map(item => {
    if (typeof item !== 'string') throw new Error(`Expected text for ${name}.`);
    return item;
  });
}

type ButtonOptions = {
  href?: string;
  icon?: string;
  primary?: boolean;
  compact?: boolean;
  plain?: boolean;
  danger?: boolean;
  id?: string | number;
  extra?: string;
};

export function button(
  label: string,
  event: string,
  { href, icon: glyph, primary, compact, plain, danger, id, extra = '' }: ButtonOptions = {},
) {
  const cls = [
    plain ? 'text-button' : 'button',
    primary && 'primary',
    compact && 'compact',
    danger && 'danger',
  ]
    .filter(Boolean)
    .join(' ');
  const attrs = `class="${cls}" data-action="${event}"${id == null ? '' : ` data-id="${html(id)}"`} ${extra}`;
  const content = `${glyph ? icon(glyph) : ''}${html(label)}`;
  return href == null
    ? `<button type="button" ${attrs}>${content}</button>`
    : `<a href="${html(href)}" ${attrs}>${content}</a>`;
}

export function link(label: string, href: string, glyph?: string) {
  return `<a class="button" href="${href}">${html(label)}${glyph ? icon(glyph) : ''}</a>`;
}

export function page(title: string, detail = '') {
  return `<header class="page-head">${detail ? `<p class="caption">${html(detail)}</p>` : ''}<h1>${title}</h1></header>`;
}

export function empty(title: string, description: string, buttons = '') {
  return `<div class="empty"><h2>${title}</h2><p>${description}</p>${buttons ? `<div class="actions">${buttons}</div>` : ''}</div>`;
}

export function loadingSkeleton(message: string, layout: string, content: string) {
  return `<p class="help loading-status" role="status">${html(message)}</p>
    <div class="skeleton ${layout}" aria-hidden="true">${content}</div>`;
}
export const skeletonPortrait = '<span class="portrait-crop"></span>';

export function formatDate(
  raw: string | null | undefined,
  style: 'date' | 'brief' | 'timestamp' = 'date',
  timezone?: string,
) {
  if (!raw) return '—';
  const date = new Date(raw);
  if (Number.isNaN(date.valueOf())) return raw;
  const options: Intl.DateTimeFormatOptions =
    style === 'brief'
      ? { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }
      : style === 'timestamp'
        ? { dateStyle: 'medium', timeStyle: 'short' }
        : { dateStyle: 'long' };
  const timeZone = /^\d{4}-\d{2}-\d{2}$/.test(raw) ? 'UTC' : timezone;
  try {
    return new Intl.DateTimeFormat(undefined, { ...options, timeZone }).format(date);
  } catch {
    return new Intl.DateTimeFormat(undefined, options).format(date);
  }
}

export function replacementControl(trigger: Element | null | undefined) {
  if (trigger instanceof HTMLAnchorElement) {
    if (trigger.matches('.frame-occasion')) return document.getElementById(trigger.id);
    const { href, dataset } = trigger;
    const source = dataset['photoSource'];
    if (!source)
      return [...document.querySelectorAll<HTMLAnchorElement>('#tools a, main a')].find(
        link => link.href === href,
      );
    const photo = find(`.frame-photo[href][data-photo-source="${CSS.escape(source)}"]`, $('#workspace'));
    if (photo) return photo;
    trigger = trigger.closest('article')?.querySelector('.frame-title');
  }
  if (!(trigger instanceof HTMLElement)) return undefined;
  if (trigger.matches('.frame-help button')) return document.getElementById(trigger.id);
  const { action, id } = trigger.dataset;
  for (const control of document.querySelectorAll('#tools [data-action], main [data-action]')) {
    if (
      control instanceof HTMLElement &&
      control.dataset['action'] === action &&
      control.dataset['id'] === id
    )
      return control;
  }
  return undefined;
}
