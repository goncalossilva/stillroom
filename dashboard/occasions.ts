import { validDay, type DateKind, type State } from './contracts.js';

export type Occasion = {
  id?: number;
  kind: DateKind;
  start: string | null;
  end: string | null;
  frame_ids: string[];
};

type CalendarState = Pick<State, 'today' | 'calculated'> & {
  rules: readonly (Occasion & { id: number; title: string })[];
  frames: readonly Pick<State['frames'][number], 'id' | 'name'>[];
};
type Status = {
  active: string[];
  overrides: string[];
  conflict: { day: string; winners: Map<string, string[]> } | null;
  next: string | null;
};
type Range = { start: string; end: string };

export function dateStatus(rule: Occasion, { rules, frames, today, calculated }: CalendarState): Status {
  const status: Status = { active: [], overrides: [], conflict: null, next: null };
  const last = new Date(`${today}T00:00:00Z`);
  last.setUTCDate(last.getUTCDate() + 730);
  const window = {
    start: today,
    end: last.getUTCFullYear() > 9999 ? '9999-12-31' : last.toISOString().slice(0, 10),
  };
  const dates = occurrences(rule, calculated, window);
  if (!dates) return status;
  if (rule.kind !== 'once' && rule.kind !== 'annual') {
    status.next = dates.find(date => date.start >= today)?.start ?? null;
  }
  if (!dates.some(date => date.start <= window.end && today <= date.end)) return status;

  const ids = new Set(rule.frame_ids);
  const targets = frames.filter(frame => targetsFrame(ids, frame.id));
  if (!targets.length) return status;
  const index = rules.findIndex(saved => saved.id === rule.id);
  const priority = index === -1 ? rules.length : index;

  // The first shared day with any earlier rule is the first loss. Keep only the
  // rules that can win on that day, in priority order, to resolve each frame.
  let day: string | null = null;
  const blockers: { title: string; ids: Set<string> }[] = [];
  for (const other of rules.slice(0, priority)) {
    const otherIds = new Set(other.frame_ids);
    if (!targets.some(frame => targetsFrame(otherIds, frame.id))) continue;
    const otherDates = occurrences(other, calculated, window);
    const overlap = otherDates && firstOverlap(dates, otherDates, window);
    if (overlap === null) continue;
    if (day === null || overlap < day) {
      day = overlap;
      blockers.length = 0;
    }
    if (overlap === day) blockers.push({ title: other.title, ids: otherIds });
  }

  const winners = new Map<string, string[]>();
  const activeIds: string[] = [];
  const runsToday = dates.some(date => date.start <= today && today <= date.end);
  for (const frame of targets) {
    const winner = blockers.find(other => targetsFrame(other.ids, frame.id));
    if (winner) {
      const names = winners.get(winner.title);
      if (names) names.push(frame.name);
      else winners.set(winner.title, [frame.name]);
    }
    if (runsToday && (!winner || day !== today)) {
      activeIds.push(frame.id);
      status.active.push(frame.name);
    }
  }
  if (day !== null) status.conflict = { day, winners };

  const overrides = new Set<string>();
  if (activeIds.length) {
    for (const other of rules.slice(priority + 1)) {
      const otherIds = new Set(other.frame_ids);
      if (!activeIds.some(id => targetsFrame(otherIds, id))) continue;
      if (occurrences(other, calculated, window)?.some(date => date.start <= today && today <= date.end)) {
        overrides.add(other.title);
      }
    }
  }
  status.overrides = [...overrides];
  return status;
}

function occurrences(
  { kind, start, end }: Occasion,
  calculated: State['calculated'],
  window: Range,
): Range[] | null {
  if (kind !== 'once' && kind !== 'annual') {
    return start === null && end === null ? calculated[kind].map(day => ({ start: day, end: day })) : null;
  }
  const valid = (day: string) => validDay(kind === 'annual' && day.length === 5 ? `2000-${day}` : day);
  if (start === null || !valid(start) || (end !== null && !valid(end))) return null;
  if (kind === 'once') return end !== null && end < start ? null : [{ start, end: end ?? start }];

  const from = start.slice(-5);
  const to = end?.slice(-5) ?? from;
  const wrap = Number(to < from);
  const ranges: Range[] = [];
  // A wrapped occurrence may start the preceding year. Both endpoints must
  // exist in their respective years or the entire occurrence is skipped.
  const firstYear = Number(window.start.slice(0, 4)) - wrap;
  const lastYear = Number(window.end.slice(0, 4));
  for (let year = firstYear; year <= lastYear; year++) {
    const start = annualDay(year, from);
    const end = annualDay(year + wrap, to);
    if (start && end) ranges.push({ start, end });
  }
  return ranges;
}

function annualDay(year: number, monthDay: string): string | null {
  if (year > 9999) return null;
  const day = `${String(year).padStart(4, '0')}-${monthDay}`;
  // A wrap can start in year zero, a leap year; monthDay is already validated.
  return year === 0 || validDay(day) ? day : null;
}

function firstOverlap(dates: Range[], otherDates: Range[], window: Range): string | null {
  // Each set of occurrences is ordered and internally disjoint.
  for (const date of dates) {
    for (const other of otherDates) {
      const start = date.start > other.start ? date.start : other.start;
      const day = start > window.start ? start : window.start;
      if (day <= date.end && day <= other.end && day <= window.end) return day;
    }
  }
  return null;
}

function targetsFrame(ids: Set<string>, id: string): boolean {
  return ids.size === 0 || ids.has(id);
}
