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
    // Keep an open shortlist and unrelated selections when reviewing or editing a photo.
    const previous = new Map<string, Set<string>>();
    for (const section of root.querySelectorAll<HTMLElement>('[data-section]')) {
      const key = section.dataset['section'];
      if (key && !section.matches('details:not([open])')) previous.set(key, new Set(selected(section)));
    }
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
      const title = `<h2>${sections[key]} (${theme[key].length})</h2>`;
      if (section instanceof HTMLDetailsElement) {
        section.innerHTML = `<summary class="section-summary">${title}${icon('chevron')}</summary>`;
        section.open = previous.has(key);
      }
      section.insertAdjacentHTML(
        'beforeend',
        `<div class="section-head">${disclosure ? '' : title}
        <div class="actions">${button('Select all', 'theme-all', { id: key, plain: true })}</div></div>
        ${key === 'possible' ? '<p class="help">These won’t count for your frames unless you confirm them.</p>' : ''}
        ${key === 'suggested' ? '<p class="help">Suggestions already count for your frames.</p>' : ''}
        <div class="theme-photos">${theme[key]
          .map(
            (id, i) => `<div class="appearance">
            <a class="photo-tile" href="${html(photoHref(id))}" data-action="photo-open" aria-label="Open photo ${i + 1}">${media(id)}</a>
            <input type="checkbox" value="${html(id)}" aria-label="Select photo ${i + 1}"${previous.get(key)?.has(id) ? ' checked' : ''}>
          </div>`,
          )
          .join('')}</div>`,
      );
      review.append(section);
      bindReview(section, theme, key);
    }
  }

  function bindReview(section: HTMLElement, theme: ThemeDetail, key: ThemeSection) {
    const actions = $('.actions', section);
    const all = $('[data-action="theme-all"]', actions);
    const boxes = [...section.querySelectorAll('input')];
    const limit = Math.min(boxes.length, selectionLimit);
    const selectLabel = boxes.length > limit ? `Select first ${limit}` : 'Select all';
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
      control.onclick = () => {
        const ids = selected(section);
        if (!ids.length) return;
        const { id, name, description } = theme;
        void run(control, async () => {
          try {
            await save(
              { op: 'theme_review', id, name, description, section: key, decision, ids },
              'Theme updated.',
            );
          } catch (error) {
            if (error instanceof ApiError && error.status === 409 && section.isConnected) {
              const root = $('.theme-library', workspace);
              const fresh = await getTheme(id);
              if (section.isConnected) show(root, fresh);
            }
            throw error;
          }
        });
      };
    }
    const sync = () => {
      const count = selected(section).length;
      $('.section-head', section).classList.toggle('photo-toolbar', count > 0);
      all.textContent = count === limit ? 'Clear' : selectLabel;
      if (limit < boxes.length) {
        for (const box of boxes) box.disabled = count >= limit && !box.checked;
      }
      for (const decision of choices) {
        const control = $(`[data-action="theme-${decision}"]`, actions);
        control.hidden = !count;
        control.textContent = `${decisions[decision]}${decision === 'reset' ? '' : ` ${count}`}`;
      }
    };
    all.onclick = () => {
      const check = selected(section).length < limit;
      for (const [i, box] of boxes.entries()) box.checked = check && i < limit;
      sync();
    };
    section.onchange = sync;
    sync();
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
