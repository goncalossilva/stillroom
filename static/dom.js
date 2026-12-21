// Optional lookups use find. Required controls must have the expected browser type.
export function find(selector, root = document) {
    const element = root.querySelector(selector);
    return element instanceof HTMLElement ? element : null;
}
export function required(selector, type, root = document) {
    const element = root.querySelector(selector);
    if (!(element instanceof type))
        throw new Error(`Missing ${type.name}: ${selector}`);
    return element;
}
export const $ = (selector, root) => required(selector, HTMLElement, root);
export const asError = (reason) => (reason instanceof Error ? reason : new Error(String(reason)));
const entities = {
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
};
export function html(value) {
    return String(value ?? '').replace(/[&<>"']/g, char => entities[char] ?? char);
}
export const icon = (name) => `<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
export const badge = (text) => `<span class="badge">${html(text)}</span>`;
export const kindLabel = (kind) => (kind === 'cat' ? 'Cat' : 'Person');
export const photoCount = (count) => `${count} ${count === 1 ? 'photo' : 'photos'}`;
export const itemById = (list, id) => (id == null ? undefined : list.find(item => String(item.id) === String(id)));
export function field(form, name) {
    const control = form.elements.namedItem(name);
    if (control instanceof HTMLInputElement ||
        control instanceof HTMLSelectElement ||
        control instanceof HTMLTextAreaElement)
        return control;
    throw new Error(`Missing form field: ${name}`);
}
export function value(form, name) {
    const control = form.elements.namedItem(name);
    return (control instanceof RadioNodeList ? control : field(form, name)).value.trim();
}
export function values(form, name) {
    return new FormData(form).getAll(name).map(item => {
        if (typeof item !== 'string')
            throw new Error(`Expected text for ${name}.`);
        return item;
    });
}
export function button(label, event, { href, icon: glyph, primary, compact, danger, id, extra = '' } = {}) {
    const cls = [primary ? 'button primary' : 'text-button', compact && 'compact', danger && 'danger']
        .filter(Boolean)
        .join(' ');
    const attrs = `class="${cls}" data-action="${event}"${id == null ? '' : ` data-id="${html(id)}"`} ${extra}`;
    const content = `${glyph ? icon(glyph) : ''}${html(label)}`;
    return href == null
        ? `<button type="button" ${attrs}>${content}</button>`
        : `<a href="${html(href)}" ${attrs}>${content}</a>`;
}
export function page(title, detail = '') {
    return `<header class="page-head">${detail ? `<p class="caption">${html(detail)}</p>` : ''}<h1>${title}</h1></header>`;
}
export function empty(title, description, buttons = '') {
    return `<div class="empty"><h2>${title}</h2><p>${description}</p>${buttons ? `<div class="actions">${buttons}</div>` : ''}</div>`;
}
export function loadingSkeleton(message, layout, content) {
    return `<p class="help loading-status" role="status">${html(message)}</p>
    <div class="skeleton ${layout}" aria-hidden="true">${content}</div>`;
}
export const skeletonPortrait = '<span class="portrait-crop"></span>';
export function formatDate(raw, style = 'date', timezone) {
    if (!raw)
        return '—';
    const date = new Date(raw);
    if (Number.isNaN(date.valueOf()))
        return raw;
    const options = style === 'brief'
        ? { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }
        : style === 'timestamp'
            ? { dateStyle: 'medium', timeStyle: 'short' }
            : { dateStyle: 'long' };
    const timeZone = /^\d{4}-\d{2}-\d{2}$/.test(raw) ? 'UTC' : timezone;
    try {
        return new Intl.DateTimeFormat(undefined, { ...options, timeZone }).format(date);
    }
    catch {
        return new Intl.DateTimeFormat(undefined, options).format(date);
    }
}
export function replacementControl(trigger) {
    if (trigger instanceof HTMLAnchorElement) {
        if (trigger.matches('.frame-occasion'))
            return document.getElementById(trigger.id);
        const { href, dataset } = trigger;
        const source = dataset['photoSource'];
        if (!source)
            return [...document.querySelectorAll('#tools a, main a')].find(link => link.href === href);
        const photo = find(`.frame-photo[href][data-photo-source="${CSS.escape(source)}"]`, $('#workspace'));
        if (photo)
            return photo;
        trigger = trigger.closest('article')?.querySelector('.frame-title');
    }
    if (!(trigger instanceof HTMLElement))
        return undefined;
    if (trigger.matches('.frame-help button'))
        return document.getElementById(trigger.id);
    const { action, id } = trigger.dataset;
    for (const control of document.querySelectorAll('#tools [data-action], main [data-action]')) {
        if (control instanceof HTMLElement &&
            control.dataset['action'] === action &&
            control.dataset['id'] === id)
            return control;
    }
    return undefined;
}
