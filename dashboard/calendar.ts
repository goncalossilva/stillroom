import type { Save } from './api.js';
import { dateKind, type DateKind, type Rule, type State, type Theme } from './contracts.js';
import { bindForm, dialog, formEnd, formErrorMarkup, linkDialog, modal, workspace } from './dialogs.js';
import { $, button, empty, formatDate, html, icon, itemById, page, required, value, values } from './dom.js';
import { cadenceLabel, readSchedule, scheduleFields, scheduleLabel, setupSchedule } from './schedule.js';

const dateKinds: Record<DateKind, string> = {
  once: 'One-off',
  annual: 'Every year',
  easter: 'Western Easter',
  carnival: 'Carnival Tuesday',
};

export function createCalendar({ state, save }: { state: () => State; save: Save }) {
  const expanded = new Set<string>();
  return { mount, dispatch, openLinked, refreshCalendarLists };

  function mount(): void {
    const snapshot = state();
    workspace.innerHTML = renderCalendar(snapshot);
    for (const selector of ['.schedule', '.themes']) {
      const section = required(selector, HTMLDetailsElement, workspace);
      section.open = expanded.has(selector);
      section.ontoggle = () => {
        if (section.open) expanded.add(selector);
        else expanded.delete(selector);
      };
    }
    const form = required('#settings-form', HTMLFormElement, workspace);
    setupSchedule(form, snapshot.settings);
    bindForm(form, () => {
      const { cadence, cadence_unit, times } = readSchedule(form);
      if (cadence === null) throw new Error('Enter a refresh interval');
      if (times === null) throw new Error('Enter at least one refresh time');
      return save(
        { op: 'settings', timezone: value(form, 'timezone'), cadence, cadence_unit, times },
        'Household schedule saved.',
      );
    });
  }

  function dispatch(control: HTMLButtonElement): void {
    const { action, id } = control.dataset;
    switch (action) {
      case 'theme-add':
        themeEditor();
        return;
      case 'theme-edit': {
        const theme = itemById(state().themes, id);
        if (theme) themeEditor(theme);
        return;
      }
      case 'rule-add':
        ruleEditor();
        return;
      case 'rule-edit':
      case 'rule-delete': {
        const rule = itemById(state().rules, id);
        if (!rule) return;
        if (action === 'rule-edit') ruleEditor(rule);
        else confirmDelete(rule);
        return;
      }
    }
  }

  function openLinked(params: URLSearchParams): boolean {
    if (params.has('theme')) {
      const id = params.get('theme');
      const theme = itemById(state().themes, id);
      if (!theme && id !== 'new') return false;
      const themes = required('.themes', HTMLDetailsElement, workspace);
      themes.open = true;
      $('summary', themes).focus();
      themeEditor(theme);
      return true;
    }
    const id = params.get('date');
    const rule = itemById(state().rules, id);
    if (!rule && id !== 'new') return false;
    ruleEditor(rule);
    return true;
  }

  // A theme rename can affect dates. Update both lists without replacing a schedule draft.
  function refreshCalendarLists(before: State): void {
    const current = state();
    if (JSON.stringify(before.rules) !== JSON.stringify(current.rules)) {
      $('#special-dates', workspace).innerHTML = renderRules(current);
    }
    if (JSON.stringify(before.themes) !== JSON.stringify(current.themes)) {
      $('#theme-list', workspace).innerHTML = renderThemes(current.themes);
    }
  }

  function themeEditor(theme?: Theme): void {
    linkDialog({ theme: theme?.id ?? 'new' });
    dialog(
      theme ? 'Edit theme' : 'New theme',
      `<form class="stack">
    <label>Name<input name="name" required maxlength="120" value="${html(theme?.name)}" placeholder="São João do Porto"></label>
    <label>Description<textarea name="description" rows="3" required maxlength="1000" placeholder="Glowing paper balloons over Porto at night, street parties and martelinhos">${html(theme?.description)}</textarea></label>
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
  }

  function ruleEditor(rule?: Rule): void {
    const { frames, names, settings, themes } = state();
    linkDialog({ date: rule?.id ?? 'new' });
    const ruleKind = rule?.kind ?? 'once';
    const subjectNames = new Set([...names, ...(rule?.names ?? [])]);
    const themeNames = new Set([...themes.map(theme => theme.name), ...(rule?.themes ?? [])]);
    dialog(
      rule ? 'Edit special date' : 'New special date',
      `<form class="stack">
    <div class="form-grid"><label>Name<input required maxlength="120" name="title" placeholder="São João in the kitchen" value="${html(rule?.title)}"></label>
      <label>Date type<select name="kind">${Object.entries(dateKinds)
        .map(
          ([kind, label]) =>
            `<option value="${kind}"${ruleKind === kind ? ' selected' : ''}>${label}</option>`,
        )
        .join('')}</select></label>
      <div class="form-grid full" data-date="once"><label>Start date<input type="date" name="once_start" required value="${ruleKind === 'once' ? html(rule?.start) : ''}"></label><label>End date (optional)<input type="date" name="once_end" value="${ruleKind === 'once' ? html(rule?.end) : ''}"></label></div>
      <div class="form-grid full paired-fields" data-date="annual"><label>Start (MM-DD)<input name="annual_start" required maxlength="5" pattern="[0-9]{2}-[0-9]{2}" placeholder="06-23" value="${rule?.kind === 'annual' ? html(rule.start.slice(-5)) : ''}"></label><label>End (MM-DD, optional)<input name="annual_end" maxlength="5" pattern="[0-9]{2}-[0-9]{2}" placeholder="06-24" value="${rule?.kind === 'annual' ? html(rule.end?.slice(-5)) : ''}"></label></div>
      <p class="full help" data-date="easter">Uses the date of Western Easter Sunday each year.</p><p class="full help" data-date="carnival">Uses Carnival Tuesday, 47 days before Western Easter Sunday.</p></div>
    <div class="rule-options">
      ${filterDisclosure(
        'Frames',
        'frame_ids',
        frames.map(frame => [frame.id, frame.name]),
        rule?.frame_ids,
        'All frames',
        'Leave unchecked to use all frames, including new ones.',
      )}
      ${filterDisclosure(
        'People & cats',
        'names',
        [...subjectNames].map(name => [name, name]),
        rule?.names,
        'No name filter',
        subjectNames.size
          ? 'Optional. At least one selected name must match.'
          : 'No names yet. Name people or cats in Subjects.',
      )}
      ${filterDisclosure(
        'Themes',
        'themes',
        [...themeNames].map(name => [name, name]),
        rule?.themes,
        'No theme filter',
        themeNames.size
          ? 'Optional. When you select both names and themes, the photo must match both groups.'
          : 'No themes yet. Create one in Calendar → Themes.',
      )}
      <details${rule?.cadence || rule?.times?.length ? ' open' : ''}>
        <summary class="section-summary">Change refresh schedule${icon('chevron')}</summary>
        <div class="form-grid">${scheduleFields(rule, settings)}</div>
        <button type="button" class="text-button" name="reset_schedule">Use household schedule</button>
      </details>
      <details>
        <summary class="section-summary"><span>Advanced settings <span class="muted" data-priority-summary></span></span>${icon('chevron')}</summary>
        <div class="form-grid"><label>Priority (highest wins)<input type="number" required name="priority" min="-2147483648" max="2147483647" step="1" value="${html(rule?.priority ?? 10)}"></label></div>
      </details>
    </div>
    <p class="help">If nothing matches, the frame keeps its picture.</p>
    ${formErrorMarkup()}<div class="form-footer">${rule ? button('Delete rule', 'rule-delete', { danger: true, id: rule.id }) : ''}<button type="submit" class="button primary">Save</button></div>
  </form>`,
      true,
    );
    const form = required('.dialog-body form', HTMLFormElement, modal);
    const kind = required('select[name="kind"]', HTMLSelectElement, form);
    function updateDates(): void {
      for (const group of form.querySelectorAll('[data-date]')) {
        if (!(group instanceof HTMLElement)) continue;
        group.hidden = group.dataset['date'] !== kind.value;
        for (const input of group.querySelectorAll('input')) input.disabled = group.hidden;
      }
    }
    kind.addEventListener('change', updateDates);
    updateDates();
    setupRuleSummaries(form);
    setupSchedule(form, rule, settings);
    bindForm(form, () => {
      const selectedKind = dateKind(kind.value);
      const dated = selectedKind === 'once' || selectedKind === 'annual';
      const start = dated ? value(form, `${selectedKind}_start`) : null;
      const end = dated ? value(form, `${selectedKind}_end`) || null : null;
      if (selectedKind === 'once' && end && start !== null && end < start) {
        throw new Error('End date must be on or after the start date.');
      }
      return save(
        {
          op: 'rule_save',
          ...(rule && { id: rule.id, previous: rule }),
          title: value(form, 'title'),
          kind: selectedKind,
          start,
          end,
          frame_ids: values(form, 'frame_ids'),
          names: values(form, 'names'),
          themes: values(form, 'themes'),
          priority: Number(value(form, 'priority')),
          ...readSchedule(form),
        },
        'Special date saved.',
        { close: true },
      );
    });
  }

  function confirmDelete(rule: Rule): void {
    dialog(
      'Delete special date?',
      `<form class="stack"><p>“${html(rule.title)}” will no longer affect your frames. Your photos and themes are not changed.</p>${formErrorMarkup()}<div class="form-footer">${button('Keep rule', 'rule-edit', { id: rule.id })}<button type="submit" class="button danger">Delete rule</button></div></form>`,
    );
    bindForm(required('.dialog-body form', HTMLFormElement, modal), () =>
      save({ op: 'rule_delete', id: rule.id, previous: rule }, 'Special date deleted.', { close: true }),
    );
  }
}

function renderCalendar(snapshot: State): string {
  const { settings, themes } = snapshot;
  const zones = [
    ...new Set([
      settings.timezone,
      Intl.DateTimeFormat().resolvedOptions().timeZone,
      'UTC',
      ...(Intl.supportedValuesOf?.('timeZone') ?? ['Europe/Lisbon']),
    ]),
  ];
  const summary = scheduleLabel(settings);
  return `${page('Calendar')}<div class="calendar"><section aria-labelledby="schedule-title"><details class="schedule"><summary class="section-summary"><div><h2 id="schedule-title">Default schedule</h2><p class="help">${html(summary)} · ${html(settings.timezone)}</p></div>${icon('chevron')}</summary>
    <form class="settings-form" id="settings-form">
      <label>Timezone<input name="timezone" list="timezones" value="${html(settings.timezone)}" required maxlength="120" autocomplete="off" spellcheck="false" placeholder="Europe/Lisbon"><datalist id="timezones">${zones.map(zone => `<option value="${html(zone)}"></option>`).join('')}</datalist></label>
      ${scheduleFields(settings)}${formErrorMarkup()}<div class="form-footer"><button type="submit" class="button primary">Save schedule</button></div>
    </form></details></section>
    <section id="special-dates" aria-labelledby="rule-list-title">${renderRules(snapshot)}</section>
    <section aria-labelledby="themes-title"><details class="themes">
      <summary class="section-summary"><h2 id="themes-title">Themes</h2>${icon('chevron')}</summary>
      <div id="theme-list">${renderThemes(themes)}</div>
    </details></section></div>`;
}

function renderRules({ frames, rules }: State): string {
  return `<div class="section-head"><h2 id="rule-list-title">Special dates</h2>${button('Add date', 'rule-add', { icon: 'plus', plain: true })}</div>${rules.length ? '' : '<p class="help">Choose different photos or times for a birthday or holiday.</p>'}
    ${rules.map(rule => renderRule(rule, frames)).join('')}`;
}

function renderRule(rule: Rule, frames: State['frames']): string {
  const target = rule.frame_ids.length
    ? rule.frame_ids.map(id => itemById(frames, id)?.name || 'Unknown frame').join(', ')
    : 'All frames';
  const schedule =
    rule.cadence_unit === 'hours'
      ? scheduleLabel(rule)
      : [rule.cadence ? cadenceLabel(rule.cadence) : '', ...(rule.times ?? [])].filter(Boolean).join(' · ');
  const date = describeDates(rule);
  const filter = [
    rule.names.length ? `Photos of ${rule.names.join(' or ')}` : '',
    rule.themes.length ? `Theme: ${rule.themes.join(' or ')}` : '',
  ]
    .filter(Boolean)
    .join(' · ');
  return `<article class="rule-card"><div><h3>${html(rule.title)}</h3><p class="help">${html(date)} · ${html(target)}</p>
    <p class="help">${html([filter, schedule].filter(Boolean).join(' · '))}</p></div>
    <button class="icon-button" data-action="rule-edit" data-id="${html(rule.id)}" aria-label="Edit ${html(rule.title)}">${icon('chevron')}</button></article>`;
}

function renderThemes(themes: readonly Theme[]): string {
  const add = button('Add theme', 'theme-add', { icon: 'plus', plain: true });
  if (!themes.length) return empty('No themes yet', 'Describe a theme to find matching photos.', add);
  return `<div class="section-actions">${add}</div><ul>${themes
    .map(
      theme => `<li>
    <div><h3>${html(theme.name)}</h3><p class="help">${html(theme.description || 'No description')}</p></div>
    <button type="button" class="icon-button" data-action="theme-edit" data-id="${html(theme.id)}" aria-label="Edit ${html(theme.name)}">${icon('chevron')}</button>
  </li>`,
    )
    .join('')}</ul>`;
}

function describeDates(rule: Rule): string {
  if (rule.start === null) return dateKinds[rule.kind];
  const describe = (day: string) =>
    rule.kind === 'annual'
      ? new Intl.DateTimeFormat(undefined, { month: 'long', day: 'numeric', timeZone: 'UTC' }).format(
          new Date(`2000-${day.slice(-5)}T00:00:00Z`),
        )
      : formatDate(day);
  const dates =
    rule.end && rule.end !== rule.start
      ? `${describe(rule.start)} – ${describe(rule.end)}`
      : describe(rule.start);
  return rule.kind === 'annual' ? `${dates} every year` : dates;
}

function setupRuleSummaries(form: HTMLFormElement): void {
  for (const summary of form.querySelectorAll<HTMLElement>('[data-filter-summary]')) {
    const details = summary.closest('details');
    if (!details) continue;
    const fallback = summary.dataset['filterSummary'] ?? '';
    const update = () => {
      const checked = [...details.querySelectorAll<HTMLInputElement>('input:checked')];
      const preview = checked.slice(0, 2).map(input => input.labels?.item(0)?.textContent?.trim());
      if (checked.length > 2) preview.push(`${checked.length - 2} more`);
      summary.textContent = preview.length ? preview.join(', ') : fallback;
    };
    details.addEventListener('change', update);
    update();
  }
  const priority = required('input[name="priority"]', HTMLInputElement, form);
  const summary = $('[data-priority-summary]', form);
  const update = () => {
    summary.textContent = priority.validity.valid ? `Priority ${priority.value}` : 'Priority';
  };
  priority.addEventListener('input', update);
  update();
}

function filterDisclosure(
  title: string,
  name: string,
  options: readonly (readonly [string, string])[],
  selected: readonly string[] = [],
  fallback: string,
  help: string,
): string {
  const labelId = `rule-${name}-label`;
  return `<details>
    <summary class="section-summary"><span><span id="${labelId}">${html(title)}</span> <span class="muted" data-filter-summary="${html(fallback)}"></span></span>${icon('chevron')}</summary>
    <fieldset aria-labelledby="${labelId}"><p class="help">${help}</p>${options.length ? `<div class="check-list">${options.map(([id, label]) => `<label class="check"><input type="checkbox" name="${name}" value="${html(id)}"${selected.includes(id) ? ' checked' : ''}> ${html(label)}</label>`).join('')}</div>` : ''}</fieldset>
  </details>`;
}
