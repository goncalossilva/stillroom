import type { Rule, Settings, Unit } from './contracts.js';
import { $, field, html, icon, value, values } from './dom.js';

type Schedule = Pick<Settings, 'cadence' | 'cadence_unit' | 'times'>;

export function scheduleLabel(
  { cadence, cadence_unit: cadenceUnit, times }: Schedule,
  daySeparator = ' at ',
): string {
  return `${cadenceLabel(cadence, cadenceUnit)}${cadenceUnit === 'hours' ? ' from ' : daySeparator}${times.join(', ')}`;
}

export function ruleScheduleLabel(rule: Rule): string {
  if (rule.cadence_unit === 'hours') return scheduleLabel(rule);
  const repeats = rule.end && rule.end !== rule.start && rule.cadence;
  const interval = repeats ? cadenceLabel(repeats) : '';
  return [interval, rule.times?.join(', ')].filter(Boolean).join(' at ');
}

function cadenceLabel(cadence: number, cadenceUnit: Unit = 'days'): string {
  if (cadenceUnit === 'hours') return cadence === 1 ? 'Every hour' : `Every ${cadence} hours`;
  return cadence === 1 ? 'Daily' : `Every ${cadence} days`;
}

export function scheduleFields(defaults: Settings, special?: { rule: Rule | undefined }): string {
  const schedule = special ? special.rule : defaults;
  const hourly = schedule?.cadence_unit === 'hours';
  const custom = schedule?.cadence || schedule?.times;
  const days = !hourly && schedule?.cadence != null ? schedule.cadence : 1;
  const hours = hourly ? schedule.cadence : 4;
  const start = (hourly ? schedule : defaults).times[0];
  const dayInput = `<input type="number" name="cadence_days" aria-label="Refresh interval in days" min="1" max="365" required value="${days}">`;
  const hourInput = `<input type="number" name="cadence_hours" aria-label="Refresh interval in hours" min="1" max="24" required value="${hours}">`;
  const times = `<div data-day-times><p class="field-title">Local refresh times</p><div class="time-list"></div></div>`;
  const startTime = `<label data-start>${special ? 'Starting at' : 'Local start time'}<input type="time" name="start_time" value="${html(start)}" required></label>`;
  if (!special)
    return `<fieldset class="refresh-interval"><legend>Refresh every</legend><div class="refresh-fields">
      ${dayInput}${hourInput}
      <select name="cadence_unit" aria-label="Refresh interval unit"><option value="days">Days</option><option value="hours"${hourly ? ' selected' : ''}>Hours</option></select>
    </div></fieldset>${times}${startTime}`;

  return `<fieldset class="rule-schedule"><legend>Refresh schedule</legend>
    <div class="schedule-choices">
      <label class="check"><input type="radio" name="cadence_unit" value="default"${custom ? '' : ' checked'}><span>Default <span class="muted">· ${html(scheduleLabel(defaults))}</span></span></label>
      <label class="check"><input type="radio" name="cadence_unit" value="hours"${hourly ? ' checked' : ''}>Every few hours</label>
      <label class="check"><input type="radio" name="cadence_unit" value="days"${custom && !hourly ? ' checked' : ''}>Specific times</label>
    </div>
    <div class="form-grid">
      <label data-hours>Refresh every (hours)${hourInput}</label>${startTime}
      ${times}<label data-days>Repeat every (days)${dayInput}</label>
    </div>
  </fieldset>`;
}

export function setupSchedule(
  form: HTMLFormElement,
  defaults: Settings,
  special?: { rule: Rule | undefined },
): () => Pick<Rule, 'cadence_unit' | 'cadence' | 'times'> {
  const rule = special?.rule;
  const days = field(form, 'cadence_days');
  const hours = field(form, 'cadence_hours');
  const daily = $('[data-day-times]', form);
  const start = field(form, 'start_time');
  const saved = rule?.cadence_unit === 'days' ? rule : undefined;
  const defaultDays = defaults.cadence_unit === 'days' ? defaults.cadence : 1;
  if (saved?.times && saved.cadence === null) days.value = String(defaultDays);
  setupTimes($('.time-list', daily), saved?.times ?? defaults.times);

  function update(): void {
    const mode = value(form, 'cadence_unit');
    const kind = special && value(form, 'kind');
    const end = (kind === 'annual' || kind === 'once') && value(form, `${kind}_end`);
    const range = end && end !== value(form, `${kind}_start`);
    days.disabled = mode !== 'days' || (!!special && !range);
    hours.disabled = mode !== 'hours';
    (special ? $('[data-days]', form) : days).hidden = days.disabled;
    (special ? $('[data-hours]', form) : hours).hidden = hours.disabled;
    $('[data-start]', form).hidden = start.disabled = hours.disabled;
    daily.hidden = mode !== 'days';
    for (const input of daily.querySelectorAll('input')) input.disabled = daily.hidden;
  }
  form.addEventListener('input', event => {
    if (
      event.target instanceof Element &&
      event.target.matches('[name="cadence_unit"], [name="kind"], [data-date] input')
    )
      update();
  });
  update();

  return () => {
    const mode = value(form, 'cadence_unit');
    if (mode === 'default') return { cadence_unit: 'days', cadence: null, times: null };
    if (mode === 'hours') return { cadence_unit: mode, cadence: Number(hours.value), times: [start.value] };
    const times = [...new Set(values(form, 'times'))].sort();
    // A one-day date has no repeat interval. Keep a day-only override distinct
    // from Default: it can inherit a start time without inheriting hourly repeats.
    const inheritTimes = saved?.cadence && !saved.times && times.join() === defaults.times.join();
    const cadence = days.disabled ? (inheritTimes ? 1 : null) : Number(days.value);
    return {
      cadence_unit: 'days',
      cadence: saved?.cadence === null && cadence === defaultDays ? null : cadence,
      times: inheritTimes ? null : times,
    };
  };
}

function setupTimes(container: HTMLElement, times: readonly string[]): void {
  const list = document.createElement('div');
  list.className = 'time-list';
  const add = document.createElement('button');
  add.className = 'text-button';
  add.type = 'button';
  add.innerHTML = `${icon('plus')} Add time`;
  container.replaceChildren(list, add);
  function renumber(): void {
    const rows = [...list.children];
    rows.forEach((row, i) => {
      $('input', row).setAttribute('aria-label', `Local refresh time ${i + 1}`);
      const remove = $('button', row);
      remove.setAttribute('aria-label', `Remove local refresh time ${i + 1}`);
      remove.hidden = rows.length <= 1;
    });
  }
  function appendTime(time: string, focus = false): void {
    const row = document.createElement('div');
    row.className = 'time-row';
    row.innerHTML = `<input type="time" required name="times" value="${html(time)}"><button type="button" class="icon-button">${icon('close')}</button>`;
    $('button', row).addEventListener('click', () => {
      const next = row.nextElementSibling || row.previousElementSibling;
      row.remove();
      renumber();
      (next ? $('input', next) : add).focus();
    });
    list.append(row);
    renumber();
    if (focus) $('input', row).focus();
  }
  for (const time of times) appendTime(time);
  add.addEventListener('click', () => appendTime('', true));
}
