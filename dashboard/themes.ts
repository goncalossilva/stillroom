import { ApiError, getTheme, type Save } from './api.js';
import type { Theme, ThemeDetail, ThemeSection } from './contracts.js';
import { bindForm, dialog, flash, formEnd, linkDialog, modal, run, workspace } from './dialogs.js';
import {
  $,
  asError,
  button,
  empty,
  find,
  html,
  icon,
  link,
  loadingSkeleton,
  page,
  required,
  value,
} from './dom.js';
import { PhotoSelection, selectionKey } from './grid.js';
import { media } from './portraits.js';
import { dialogHref, photoHref } from './routing.js';

const selectionLimit = 800;
const sections = {
  suggested: 'Suggested matches',
  confirmed: 'Confirmed',
  possible: 'More possible matches',
  rejected: 'Rejected',
};
const decisions = { confirm: 'Confirm', reject: 'Reject', reset: 'Use automatic matching' };
type Decision = keyof typeof decisions;

export function themesSkeleton(detail?: string) {
  return detail
    ? '<div class="skeleton-copy"></div><div class="theme-photos">' +
        '<div class="photo-placeholder"></div>'.repeat(4) +
        '</div>'
    : `<div class="theme-covers">${'<div><div class="photo-placeholder"></div><div class="skeleton-copy"></div></div>'.repeat(3)}</div>`;
}

export function createThemes(save: Save) {
  const expanded = new Map<number, Set<ThemeSection>>();
  let request = 0;
  return { mount, openLinked };

  async function mount(themes: Theme[], id?: string) {
    const token = ++request;
    if (!id) {
      workspace.innerHTML = `${page('Themes')}<div class="theme-library">${gallery(themes)}</div>`;
      return;
    }
    const theme = themes.find(item => String(item.id) === id);
    if (!theme) {
      workspace.innerHTML = empty('Theme not found', '', link('All themes', '#themes'));
      return;
    }
    let root = find(`.theme-library[data-theme="${theme.id}"]`, workspace);
    if (!root) {
      workspace.innerHTML = `<div class="theme-library" data-theme="${theme.id}">${loadingSkeleton('Loading theme…', 'stack', themesSkeleton(id))}</div>`;
      root = $('.theme-library', workspace);
    }
    try {
      const detail = await getTheme(theme.id);
      if (token !== request || !root.isConnected) return;
      show(root, detail);
    } catch (error) {
      if (token !== request || !root.isConnected) return;
      if (find('.theme-review', root)) {
        flash(`Could not refresh this theme: ${asError(error).message}`, true);
        return;
      }
      root.innerHTML = empty(
        'Could not open theme',
        html(asError(error).message),
        button('Try again', 'theme-retry'),
      );
      $('[data-action="theme-retry"]', root).onclick = () => {
        void mount(themes, id);
      };
    }
  }

  function openLinked(params: URLSearchParams, theme?: Theme) {
    const adding = !theme && params.has('new');
    if (!adding && !(theme && params.has('edit'))) return false;
    linkDialog(adding ? 'new' : 'edit');
    dialog(
      theme ? 'Edit theme' : 'New theme',
      `<form class="stack">
        <label>Name<input name="name" required maxlength="120" value="${html(theme?.name)}" placeholder="São João do Porto"></label>
        <label>Description<textarea name="description" rows="3" required maxlength="1000" placeholder="Glowing paper balloons over Porto at night, street parties and martelinhos">${html(theme?.description)}</textarea></label>
        <p class="help">Describe what you’d see in the photo. Stillroom checks your library automatically and keeps your review decisions.</p>
        ${formEnd('Save')}</form>`,
    );
    const form = required('.dialog-body form', HTMLFormElement, modal);
    bindForm(form, () =>
      save(
        {
          op: 'theme_save',
          ...(theme && { id: theme.id }),
          name: value(form, 'name'),
          description: value(form, 'description'),
        },
        'Theme saved.',
        { close: true },
      ),
    );
    return true;
  }

  function show(root: HTMLElement, theme: ThemeDetail) {
    const open = expanded.get(theme.id) ?? new Set<ThemeSection>();
    expanded.set(theme.id, open);
    const previous = find('.theme-review', root);
    root.innerHTML = `<a class="subjects-back" href="#themes">${icon('arrow')} All themes</a>
      <div class="subject-head"><div><h1>${html(theme.name)}</h1><p class="help">${html(theme.description)}</p></div>
      ${button('Edit theme', 'theme-edit', { plain: true, href: dialogHref('edit') })}</div>
      <div class="theme-review"></div>`;
    const review = $('.theme-review', root);
    if (!theme.suggested.length && !theme.confirmed.length) {
      review.innerHTML = '<p class="help">No matches yet. You can also add this theme in photo details.</p>';
    }
    for (const key of ['suggested', 'confirmed', 'possible', 'rejected'] as const) {
      if (!theme[key].length) continue;
      const disclosure = key === 'possible' || key === 'rejected';
      const section = document.createElement(disclosure ? 'details' : 'section');
      section.dataset['section'] = key;
      const before = previous && find(`[data-section="${key}"]`, previous);
      const title = `<h2 id="theme-${key}">${sections[key]} (${theme[key].length})</h2>`;
      const select = button('Select', 'theme-select', {
        id: key,
        plain: true,
        extra: `aria-describedby="theme-${key}"`,
      });
      if (section instanceof HTMLDetailsElement) {
        section.innerHTML = `<summary class="section-summary">${title}${icon('chevron')}</summary>${select}`;
        section.open = before instanceof HTMLDetailsElement ? before.open : open.has(key);
        section.ontoggle = () => {
          if (section.open) open.add(key);
          else open.delete(key);
        };
      } else section.innerHTML = `<div class="section-head">${title}${select}</div>`;
      section.insertAdjacentHTML(
        'beforeend',
        `${key === 'possible' ? '<p class="help">These won’t count for your frames unless you confirm them.</p>' : ''}
        ${key === 'suggested' ? '<p class="help">Suggestions already count for your frames.</p>' : ''}
        <div class="theme-matches"></div>`,
      );
      review.append(section);
      // A successful save refreshes the theme while its own picker is disabled.
      const picker = before && find('.theme-selection:enabled', before);
      showPhotos(section, theme, key, picker ? new Set(selected(picker)) : undefined);
    }
  }

  function showPhotos(section: HTMLElement, theme: ThemeDetail, key: ThemeSection, checked?: Set<string>) {
    const select = $('[data-action="theme-select"]', section);
    const matches = $('.theme-matches', section);
    const photos = theme[key];
    select.hidden = !!checked;
    if (!checked) {
      matches.innerHTML = `<div class="theme-photos">${theme[key]
        .map(
          (id, i) =>
            `<a class="photo-tile" href="${html(photoHref(id))}" data-action="photo-open" aria-label="Open photo ${i + 1}">${media(id)}</a>`,
        )
        .join('')}</div>`;
      select.onclick = () => {
        showPhotos(section, theme, key, new Set());
        $('[data-action="theme-all"]', matches).focus({ preventScroll: true });
      };
      return;
    }

    const selection = new PhotoSelection(photos, Math.min(photos.length, selectionLimit));
    for (const id of photos) if (checked.has(id)) selection.ids.add(id);
    matches.innerHTML = `<fieldset class="theme-selection" aria-labelledby="theme-${key}">
      <div class="photo-toolbar spread">
        <div class="spread"><span role="status" class="muted"></span><div class="actions">
          ${button('Select all', 'theme-all', { id: key, plain: true })}
          ${button('Cancel', 'theme-cancel', { id: key, plain: true })}
        </div></div>
        <div class="actions theme-decisions"></div>
      </div>
      <div class="theme-photos">${theme[key]
        .map(
          (id, i) => `<div class="photo-tile photo-choice">${media(id)}
          <input type="checkbox" data-photo-select="${html(id)}" value="${html(id)}" aria-label="Select photo ${i + 1}"${checked.has(id) ? ' checked' : ''}>
          <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`,
        )
        .join('')}</div></fieldset>`;
    const picker = required('.theme-selection', HTMLFieldSetElement, matches);
    const cancel = () => {
      const top = $('.theme-photos', picker).getBoundingClientRect().top;
      showPhotos(section, theme, key);
      if (top < 0) window.scrollBy(0, $('.theme-photos', matches).getBoundingClientRect().top - top);
      select.focus({ preventScroll: true });
    };
    $('[data-action="theme-cancel"]', picker).onclick = cancel;
    const actions = $('.theme-decisions', picker);
    const all = $('[data-action="theme-all"]', picker);
    const boxes = picker.querySelectorAll('input');
    const selectLabel = photos.length > selection.limit ? `Select first ${selection.limit}` : 'Select all';
    const choices: Decision[] =
      key === 'confirmed'
        ? ['reset', 'reject']
        : key === 'rejected'
          ? ['reset', 'confirm']
          : ['reject', 'confirm'];
    for (const decision of choices) {
      actions.insertAdjacentHTML(
        'beforeend',
        button(decisions[decision], `theme-${decision}`, {
          id: key,
          compact: true,
          primary: decision === 'confirm',
          plain: decision === 'reset',
        }),
      );
      const control = required(`[data-action="theme-${decision}"]`, HTMLButtonElement, actions);
      control.onclick = () => void run(control, () => saveReview(section, theme, key, decision));
    }
    const sync = () => {
      const count = selection.ids.size;
      $('[role="status"]', picker).textContent = `${count} selected`;
      all.textContent = count === selection.limit ? 'Clear' : selectLabel;
      const focused = document.activeElement;
      for (const box of boxes) {
        box.checked = selection.ids.has(box.value);
        box.disabled = selection.disabled(box.value);
      }
      for (const control of actions.querySelectorAll('button')) control.disabled = !count;
      // A capped range can disable its own endpoint. Keep keyboard control of the picker.
      if (picker.contains(focused) && focused?.matches(':disabled')) all.focus({ preventScroll: true });
    };
    const selectAll = () => {
      selection.selectAll();
      sync();
      return true;
    };
    const toggleSelection = (box: HTMLInputElement, extend: boolean, checked: boolean) => {
      selection.toggle(box.value, extend, checked);
      sync();
    };
    all.onclick = () => {
      if (selection.ids.size < selection.limit) selection.selectAll();
      else selection.clear();
      sync();
    };
    picker.onclick = event => {
      const box = event.target;
      if (box instanceof HTMLInputElement) toggleSelection(box, event.shiftKey, box.checked);
    };
    picker.onkeydown = event => {
      if (picker.disabled) return;
      if (event.key === 'Escape') cancel();
      else selectionKey(event, { selectAll, toggleSelection });
    };
    sync();
  }

  async function saveReview(section: HTMLElement, theme: ThemeDetail, key: ThemeSection, decision: Decision) {
    const root = $('.theme-library', workspace);
    const picker = required('.theme-selection', HTMLFieldSetElement, section);
    const ids = selected(picker);
    if (!ids.length) return;
    const { id, name, description } = theme;
    let fresh: ThemeDetail | undefined;
    picker.disabled = true;
    try {
      await save(
        { op: 'theme_review', id, name, description, section: key, decision, ids },
        'Theme updated.',
      );
      // The write can succeed even when reloading the theme fails.
      if (picker.isConnected) showPhotos(section, theme, key);
    } catch (error) {
      if (error instanceof ApiError && error.status === 409 && section.isConnected)
        fresh = await getTheme(id);
      throw error;
    } finally {
      picker.disabled = false;
      if (fresh && section.isConnected) show(root, fresh);
      if (
        root.isConnected &&
        (document.activeElement === document.body || document.activeElement === workspace)
      ) {
        const next = find(`[data-section="${key}"] button:not([hidden])`, root);
        (next ?? $('[data-action="theme-edit"]', root)).focus({ preventScroll: true });
      }
    }
  }
}

function selected(section: HTMLElement) {
  return [...section.querySelectorAll<HTMLInputElement>('input:checked')].map(box => box.value);
}

function gallery(themes: Theme[]) {
  if (!themes.length) return empty('No themes yet', 'Add a theme to find matching photos.');
  const covers = themes.filter(theme => theme.cover_id);
  const others = themes.filter(theme => !theme.cover_id);
  return `${
    covers.length
      ? `<div class="theme-covers">${covers
          .map(theme => {
            const counts = [
              theme.suggested && `${theme.suggested}&nbsp;suggested`,
              theme.confirmed && `${theme.confirmed}&nbsp;confirmed`,
            ]
              .filter(Boolean)
              .join('<span class="theme-separator"> · </span>');
            return `<a href="#themes/${theme.id}">${media(theme.cover_id)}<h2>${html(theme.name)}</h2><p class="help">${counts}</p></a>`;
          })
          .join('')}</div>`
      : ''
  }
    ${others.length ? `<section class="unmatched-themes"><h2>No matches yet</h2>${others.map(theme => `<a href="#themes/${theme.id}" class="rule-card"><div><h3>${html(theme.name)}</h3><p class="help">${html(theme.description)}</p></div>${icon('chevron')}</a>`).join('')}</section>` : ''}`;
}
