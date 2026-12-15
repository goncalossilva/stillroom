import { unit, type Rule, type Settings, type Unit } from './contracts.js';
import { $, field, find, html, icon, required, value, values } from './dom.js';

type Schedule = Pick<Settings, 'cadence' | 'cadence_unit' | 'times'>;

export function scheduleLabel(
  { cadence, cadence_unit: cadenceUnit, times }: Schedule,
  daySeparator = ' at ',
): string {
  return `${cadenceLabel(cadence, cadenceUnit)}${cadenceUnit === 'hours' ? ' from ' : daySeparator}${times.join(', ')}`;
}

export function cadenceLabel(cadence: number, cadenceUnit: Unit = 'days'): string {
  if (cadenceUnit === 'hours') return cadence === 1 ? 'Every hour' : `Every ${cadence} hours`;
  return cadence === 1 ? 'Daily' : `Every ${cadence} days`;
}

export function scheduleFields(schedule: Settings | Rule | undefined, household?: Settings): string {
  const hourly = schedule?.cadence_unit === 'hours';
  const days = hourly ? (household ? '' : 1) : schedule?.cadence;
  const hours = hourly ? schedule.cadence : '';
  const start = (hourly ? schedule : (household ?? schedule))?.times?.[0];
  return `<fieldset class="refresh-interval"><legend>Refresh every</legend><div class="refresh-fields">
      <input type="number" name="cadence_days" aria-label="Refresh interval in days" min="1" max="365" step="1" value="${html(days)}"${household ? ' placeholder="Household"' : ' required'}${hourly ? ' hidden disabled' : ''}>
      <input type="number" name="cadence_hours" aria-label="Refresh interval in hours" min="1" max="24" step="1" value="${html(hours)}" required${hourly ? '' : ' hidden disabled'}>
      <select name="cadence_unit" aria-label="Refresh interval unit"><option value="days">Days</option><option value="hours"${hourly ? ' selected' : ''}>Hours</option></select>
    </div></fieldset>
    <div data-day-times${hourly ? ' hidden' : ''}>
      ${household ? `<label class="check"><input type="checkbox" name="custom_times"${!hourly && schedule?.times?.length ? ' checked' : ''}>Use different local times</label>` : '<p class="field-title">Local refresh times</p>'}
      <div class="time-list"></div>
      ${household?.cadence_unit === 'hours' ? '<p class="help" data-day-times-note hidden>With no day interval, these times repeat daily.</p>' : ''}
    </div>
    <label${hourly ? '' : ' hidden'}>Local start time<input type="time" name="start_time" value="${html(start)}" required${hourly ? '' : ' disabled'}></label>`;
}

export function setupSchedule(
  form: HTMLFormElement,
  schedule: Settings | Rule | undefined,
  household?: Settings,
): void {
  const cadenceUnit = field(form, 'cadence_unit');
  const days = field(form, 'cadence_days');
  const hours = field(form, 'cadence_hours');
  const daily = $('[data-day-times]', form);
  const times = $('.time-list', daily);
  const note = find('[data-day-times-note]', daily);
  const start = field(form, 'start_time');
  const custom = household ? required('input[name="custom_times"]', HTMLInputElement, form) : undefined;
  const savedTimes = household && schedule?.cadence_unit === 'hours' ? null : schedule?.times;
  setupTimes(times, savedTimes?.length ? savedTimes : household?.times);

  function update(): void {
    const startLabel = start.parentElement;
    if (!(startLabel instanceof HTMLLabelElement)) throw new Error('Missing start time label');
    const hourly = cadenceUnit.value === 'hours';
    days.hidden = days.disabled = hourly;
    hours.hidden = hours.disabled = !hourly;
    daily.hidden = hourly;
    startLabel.hidden = start.disabled = !hourly;
    if (custom) custom.disabled = hourly;
    times.hidden = hourly || custom?.checked === false;
    for (const input of times.querySelectorAll('input')) input.disabled = times.hidden;
    for (const button of times.querySelectorAll('button')) button.disabled = times.hidden;
    if (note) note.hidden = times.hidden;
  }
  cadenceUnit.addEventListener('change', update);
  if (custom) {
    custom.addEventListener('change', update);
    required('button[name="reset_schedule"]', HTMLButtonElement, form).addEventListener('click', () => {
      cadenceUnit.value = 'days';
      days.value = '';
      custom.checked = false;
      update();
    });
  }
  form.addEventListener(
    'invalid',
    event => {
      if (!(event.target instanceof Element)) return;
      const details = event.target.closest('details');
      if (details) details.open = true;
    },
    true,
  );
  update();
}

export function readSchedule(form: HTMLFormElement): {
  cadence: number | null;
  cadence_unit: Unit;
  times: string[] | null;
} {
  const cadenceUnit = unit(value(form, 'cadence_unit'));
  const amount = value(form, `cadence_${cadenceUnit}`);
  const custom = form.elements.namedItem('custom_times');
  return {
    cadence: amount ? Number(amount) : null,
    cadence_unit: cadenceUnit,
    times:
      cadenceUnit === 'hours'
        ? [value(form, 'start_time')]
        : custom instanceof HTMLInputElement && !custom.checked
          ? null
          : [...new Set(values(form, 'times'))].sort(),
  };
}

function setupTimes(container: HTMLElement, times: readonly string[] | undefined): void {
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
  for (const time of times?.length ? times : ['05:00']) appendTime(time);
  add.addEventListener('click', () => appendTime('', true));
}
