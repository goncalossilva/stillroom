import { ApiError, getTheme } from './api.js';
import { themeSections } from './contracts.js';
import { bindForm, dialog, flash, formEnd, linkDialog, modal, run, workspace } from './dialogs.js';
import { $, asError, button, empty, find, html, icon, loadingSkeleton, page, required, value, } from './dom.js';
import { bindGalleryKeys, bindReviewSelection, PhotoSelection, photoTile, reviewToolbar } from './grid.js';
import { media } from './portraits.js';
import { dialogHref } from './routing.js';
const selectionLimit = 800;
const sections = {
    suggested: 'Suggested matches',
    confirmed: 'Confirmed',
    possible: 'More possible matches',
    rejected: 'Rejected',
};
const decisions = { confirm: 'Confirm', reject: 'Reject', reset: 'Use automatic matching' };
export function themesSkeleton(detail) {
    return detail
        ? '<div class="skeleton-copy"></div><div class="theme-photos">' +
            '<div class="photo-placeholder"></div>'.repeat(4) +
            '</div>'
        : `<div class="theme-covers">${'<div><div class="photo-placeholder"></div><div class="skeleton-copy"></div></div>'.repeat(3)}</div>`;
}
export function createThemes(save) {
    const expanded = new Map();
    let current;
    return {
        mount,
        openLinked,
        photoOrder: async (section) => (await current)?.[section].map(photo => photo.id),
    };
    async function mount(themes, id) {
        const previous = current;
        current = undefined;
        if (!id) {
            workspace.innerHTML = `${page('Themes')}<div class="theme-library">${gallery(themes)}</div>`;
            const covers = find('.theme-covers', workspace);
            if (covers)
                bindGalleryKeys(covers);
            return;
        }
        const theme = themes.find(item => String(item.id) === id);
        if (!theme) {
            workspace.innerHTML = empty('Theme not found', '', '<a class="text-button" href="#themes">All themes</a>');
            return;
        }
        let root = find(`.theme-library[data-theme="${theme.id}"]`, workspace);
        if (!root) {
            workspace.innerHTML = `<div class="theme-library" data-theme="${theme.id}">${loadingSkeleton('Loading theme…', 'stack', themesSkeleton(id))}</div>`;
            root = $('.theme-library', workspace);
        }
        const request = getTheme(theme.id);
        current = request;
        try {
            const detail = await request;
            if (request !== current || !root.isConnected)
                return;
            show(root, detail);
        }
        catch (error) {
            if (request !== current || !root.isConnected)
                return;
            if (find('.theme-review', root)) {
                current = previous;
                flash(`Could not refresh this theme: ${asError(error).message}`, true);
                return;
            }
            root.innerHTML = empty('Could not open theme', html(asError(error).message), button('Try again', 'theme-retry', { primary: true }));
            $('[data-action="theme-retry"]', root).onclick = () => {
                void mount(themes, id);
            };
        }
    }
    function openLinked(params, theme) {
        const adding = !theme && params.has('new');
        if (!adding && !(theme && params.has('edit')))
            return false;
        linkDialog(adding ? 'new' : 'edit');
        dialog(theme ? 'Edit theme' : 'New theme', `<form class="stack">
        <label>Name<input name="name" required maxlength="120" value="${html(theme?.name)}" placeholder="São João do Porto"></label>
        <label>Description<textarea name="description" rows="3" required maxlength="1000" placeholder="Glowing paper balloons over Porto at night, street parties and martelinhos">${html(theme?.description)}</textarea></label>
        <p class="help">Describe what you’d see in the photo. Stillroom checks your library automatically and keeps your review decisions.</p>
        ${formEnd('Save')}</form>`);
        const form = required('.dialog-body form', HTMLFormElement, modal);
        bindForm(form, () => save({
            op: 'theme_save',
            ...(theme && { id: theme.id }),
            name: value(form, 'name'),
            description: value(form, 'description'),
        }, 'Theme saved.', { close: true }));
        return true;
    }
    function show(root, theme) {
        current = Promise.resolve(theme);
        const open = expanded.get(theme.id) ?? new Set();
        expanded.set(theme.id, open);
        const previous = find('.theme-review', root);
        root.innerHTML = `<a class="subjects-back" href="#themes">${icon('arrow')} All themes</a>
      <div class="subject-head"><div><h1>${html(theme.name)}</h1><p class="help">${html(theme.description)}</p></div>
      ${button('Edit theme', 'theme-edit', { href: dialogHref('edit') })}</div>
      <div class="theme-review"></div>`;
        const review = $('.theme-review', root);
        if (!theme.suggested.length && !theme.confirmed.length) {
            review.innerHTML = '<p class="help">No matches yet. You can also add this theme in photo details.</p>';
        }
        for (const key of themeSections) {
            if (!theme[key].length)
                continue;
            const disclosure = key === 'possible' || key === 'rejected';
            const section = document.createElement(disclosure ? 'details' : 'section');
            section.dataset['section'] = key;
            section.setAttribute('aria-labelledby', `theme-${key}`);
            const before = previous && find(`[data-section="${key}"]`, previous);
            const title = `<h2 id="theme-${key}">${sections[key]} (${theme[key].length})</h2>`;
            const select = button('Select', 'theme-select', {
                id: key,
                extra: `aria-describedby="theme-${key}"`,
            });
            if (section instanceof HTMLDetailsElement) {
                section.innerHTML = `<summary class="section-summary">${title}${icon('chevron')}</summary>${select}`;
                section.open = before instanceof HTMLDetailsElement ? before.open : open.has(key);
                section.ontoggle = () => {
                    if (section.open)
                        open.add(key);
                    else
                        open.delete(key);
                };
            }
            else
                section.innerHTML = `<div class="section-head">${title}${select}</div>`;
            section.insertAdjacentHTML('beforeend', '<div class="theme-matches"></div>');
            review.append(section);
            // A successful save refreshes the theme while its own picker is disabled.
            const picker = before && find('.theme-selection:enabled', before);
            showPhotos(section, theme, key, picker ? new Set(selected(picker)) : undefined);
        }
    }
    function showPhotos(section, theme, key, checked) {
        const select = $('[data-action="theme-select"]', section);
        const matches = $('.theme-matches', section);
        const photos = theme[key];
        const help = key === 'possible'
            ? 'These won’t count for your frames unless you confirm them.'
            : key === 'suggested'
                ? 'Suggestions already count for your frames.'
                : '';
        const grid = (selection) => `${help ? `<p class="help">${help}</p>` : ''}<div class="theme-photos">${photos.map((photo, i) => photoTile(photo, i, selection)).join('')}</div>`;
        select.hidden = !!checked;
        if (!checked) {
            matches.innerHTML = grid();
            bindGalleryKeys($('.theme-photos', matches));
            select.onclick = () => {
                showPhotos(section, theme, key, new Set());
                $('[data-action="theme-all"]', matches).focus({ preventScroll: true });
            };
            return;
        }
        const selection = new PhotoSelection(photos.map(photo => photo.id), Math.min(photos.length, selectionLimit));
        for (const { id } of photos)
            if (checked.has(id))
                selection.ids.add(id);
        const choices = key === 'confirmed'
            ? ['reset', 'reject']
            : key === 'rejected'
                ? ['reset', 'confirm']
                : ['reject', 'confirm'];
        const toolbar = reviewToolbar({
            all: 'theme-all',
            cancel: 'theme-cancel',
            actions: choices.map(decision => ({ label: decisions[decision], action: `theme-${decision}` })),
            id: key,
        });
        matches.innerHTML = `<fieldset class="review-selection theme-selection" aria-labelledby="theme-${key}">
      <div class="photo-toolbar">${toolbar}</div>${grid(selection)}</fieldset>`;
        const picker = required('.theme-selection', HTMLFieldSetElement, matches);
        bindReviewSelection(picker, selection, select, () => showPhotos(section, theme, key));
        for (const decision of choices) {
            const control = required(`[data-action="theme-${decision}"]`, HTMLButtonElement, picker);
            control.onclick = () => void run(control, () => saveReview(section, theme, key, decision));
        }
    }
    async function saveReview(section, theme, key, decision) {
        const root = $('.theme-library', workspace);
        const picker = required('.theme-selection', HTMLFieldSetElement, section);
        const ids = selected(picker);
        if (!ids.length)
            return;
        const { id, name, description } = theme;
        let fresh;
        picker.disabled = true;
        try {
            await save({ op: 'theme_review', id, name, description, section: key, decision, ids }, 'Theme updated.');
            // The write can succeed even when reloading the theme fails.
            if (picker.isConnected)
                showPhotos(section, theme, key);
        }
        catch (error) {
            if (error instanceof ApiError && error.status === 409 && section.isConnected)
                fresh = await getTheme(id);
            throw error;
        }
        finally {
            picker.disabled = false;
            if (fresh && section.isConnected)
                show(root, fresh);
            if (root.isConnected &&
                (document.activeElement === document.body || document.activeElement === workspace)) {
                const next = find(`[data-section="${key}"] button:not([hidden])`, root);
                (next ?? $('[data-action="theme-edit"]', root)).focus({ preventScroll: true });
            }
        }
    }
}
function selected(section) {
    return [...section.querySelectorAll('input:checked')].map(box => box.value);
}
function gallery(themes) {
    if (!themes.length)
        return empty('No themes yet', 'Add a theme to find matching photos.');
    const matched = themes.filter(theme => theme.cover_id);
    const unmatched = themes.filter(theme => !theme.cover_id);
    const cards = [...matched, ...unmatched].map(theme => {
        const cover = theme.cover_id
            ? media(theme.cover_id)
            : `<span class="media theme-prints">${icon('prints')}</span>`;
        const counts = [
            theme.suggested && `${theme.suggested}&nbsp;suggested`,
            theme.confirmed && `${theme.confirmed}&nbsp;confirmed`,
        ]
            .filter(Boolean)
            .join('<span class="theme-separator"> · </span>');
        return `<a href="#themes/${theme.id}">${cover}<h2>${html(theme.name)}</h2><p class="help">${counts || 'No matches yet'}</p></a>`;
    });
    return `<div class="theme-covers">${cards.join('')}</div>`;
}
