import { dateStatus, type Occasion } from '../occasions.js';

const today = '2027-05-02';
const calendar = {
  today,
  calculated: {
    easter: ['2027-03-28', '2028-04-16', '2029-04-01'],
    carnival: ['2027-02-09', '2028-02-29', '2029-02-13'],
    first_sunday_of_may: ['2027-05-02', '2028-05-07', '2029-05-06'],
  },
  frames: [
    { id: 'hall', name: 'Hall' },
    { id: 'kitchen', name: 'Kitchen' },
    { id: 'studio', name: 'Studio' },
  ],
  rules: [],
} satisfies Parameters<typeof dateStatus>[1];

function check(ok: boolean, message: string): void {
  if (!ok) throw new Error(message);
}

function once(id: number, title: string, start = today, frame_ids: string[] = []) {
  return { id, title, start, end: null, kind: 'once' as const, frame_ids };
}

const hall = once(4, 'Hall date', today, ['hall']);
const kitchen = once(3, 'Kitchen date', today, ['kitchen']);
const original = once(5, 'Edited date', '2027-05-03', ['hall']);
const fallback = once(1, 'Fallback date');
const hallFallback = once(2, 'Hall fallback', today, ['hall']);
const ordered = { ...calendar, rules: [hall, kitchen, original, fallback, hallFallback] };
const draft: Occasion = { kind: 'once', start: today, end: null, frame_ids: [] };
const edited = dateStatus({ ...draft, id: original.id }, ordered);
check(edited.active.join() === 'Studio', 'An edited date wins on frames left uncovered by earlier dates');
check(edited.overrides.join() === 'Fallback date', 'Only dates on frames won today are overridden');
check(
  edited.conflict?.day === today &&
    edited.conflict.winners.size === 2 &&
    edited.conflict.winners.get('Hall date')?.join() === 'Hall' &&
    edited.conflict.winners.get('Kitchen date')?.join() === 'Kitchen',
  'Losses today are grouped by their actual winning dates',
);
const added = dateStatus(draft, ordered);
check(
  !added.active.length && added.conflict?.winners.get('Fallback date')?.join() === 'Studio',
  'A new date is appended after saved dates',
);

const atLimit = once(1, 'In horizon', '2029-05-01', ['studio']);
const beyond = once(2, 'Outside horizon', '2029-05-02');
const sooner = once(3, 'Sooner date', '2027-05-03', ['hall']);
const spanning = { ...draft, end: beyond.start };
check(
  dateStatus(spanning, { ...calendar, rules: [atLimit, sooner] }).conflict?.day === sooner.start,
  'Conflict search uses the earliest loss, not the highest priority competitor',
);
const atHorizon = dateStatus(spanning, { ...calendar, rules: [beyond, atLimit] });
check(
  atHorizon.active.length === 3 && atHorizon.conflict?.day === atLimit.start,
  'Day 730 is included without affecting which frames the date wins today',
);
check(
  dateStatus(spanning, { ...calendar, rules: [beyond] }).conflict === null,
  'Day 731 is outside the planner lookahead',
);

const winter: Occasion = { kind: 'annual', start: '12-31', end: '02-29', frame_ids: [] };
check(
  !dateStatus(winter, { ...calendar, today: '2027-01-01' }).active.length,
  'An invalid leap-day endpoint skips the entire annual occurrence',
);
const leapDay = once(1, 'Leap day', '2028-02-29');
const winterStatus = dateStatus(winter, { ...calendar, today: '2028-01-01', rules: [leapDay] });
check(
  winterStatus.active.length === 3 && winterStatus.conflict?.day === leapDay.start,
  'Annual wraps span New Year and include their end date',
);

const carnival: Occasion = { kind: 'carnival', start: null, end: null, frame_ids: [] };
const carnivalStatus = dateStatus(carnival, { ...calendar, rules: [leapDay] });
check(
  carnivalStatus.next === leapDay.start && carnivalStatus.conflict?.day === leapDay.start,
  'Past calculated dates are skipped and the next date participates in conflict checks',
);
const may = dateStatus({ ...carnival, kind: 'first_sunday_of_may' }, calendar);
check(
  may.next === today && may.active.length === 3,
  'Calculated dates can be active and next on the same day',
);

for (const invalid of [
  { ...draft, start: null },
  { ...draft, end: '2027-05-01' },
  { ...winter, end: '02-30' },
  { ...carnival, start: leapDay.start },
]) {
  const status = dateStatus(invalid, ordered);
  check(
    !status.active.length && !status.overrides.length && status.conflict === null && status.next === null,
    'Incomplete or invalid drafts have no date status',
  );
}
