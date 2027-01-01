// Decode only fields used by the dashboard. Extra fields are fine, but a missing
// field isn't the same as a deliberate null (for example, in a review or an update).
export const pageSize = 48;
export const themeSections = ['suggested', 'confirmed', 'possible', 'rejected'] as const;

export type State = ReturnType<typeof decodeState>;
export type Update = ReturnType<typeof decodeUpdate>;
export type Settings = State['settings'];
export type Theme = State['themes'][number];
export type ThemeDetail = ReturnType<typeof decodeTheme>;
export type ThemePhoto = ReturnType<typeof themePhoto>;
export type ThemeSection = (typeof themeSections)[number];
export type Rule = ReturnType<typeof rule>;
export type DateKind = 'once' | 'annual' | 'easter' | 'carnival' | 'first_sunday_of_may';
export type Unit = 'days' | 'hours';
export type Frame = ReturnType<typeof frame>;
export type Delivery = Frame['history'][number];
export type Orientation = 'portrait' | 'landscape';
export type Photo = ReturnType<typeof decodePhoto>;
export type PhotoDay = { date: string | null; count: number };
export type Region = Photo['regions'][number];
export type Crop = ReturnType<typeof crop>;
export type Kind = 'person' | 'cat';
export type SubjectPreference = 'normal' | 'more_often' | 'favorite';
export type Group = ReturnType<typeof decodeSubjects>[number];
export type Appearance = ReturnType<typeof appearance>;
export type SubjectDetail = ReturnType<typeof decodeSubject>;
export type ReviewGroup = ReturnType<typeof reviewGroup>;
export type MatchPair = [ReviewGroup, ReviewGroup];

export function decodeState(input: unknown) {
  const data = record(input);
  const settings = record(data['settings']);
  const calculated = record(data['calculated']);
  const cadence_unit = unit(settings['cadence_unit']);
  const { photos, photo_total, photo_days, library_revision } = decodePhotos(data, 0);
  if (!photo_days) throw new Error('The server did not send a photo date index.');
  return {
    library_revision,
    frame_revision: count(data['frame_revision']),
    analysis_pending: count(data['analysis_pending']),
    today: calendarDay(data['today']),
    calculated: {
      easter: list(calculated['easter'], calendarDay),
      carnival: list(calculated['carnival'], calendarDay),
      first_sunday_of_may: list(calculated['first_sunday_of_may'], calendarDay),
    },
    settings: {
      timezone: text(settings['timezone']),
      cadence: count(settings['cadence']),
      cadence_unit,
      times: localTimes(settings['times'], cadence_unit),
    },
    frames: list(data['frames'], frame),
    photos,
    photo_total,
    photo_days,
    names: list(data['names'], text),
    examples: list(data['examples'], item => {
      const e = record(item);
      return { kind: kind(e['kind']), name: text(e['name']), count: count(e['count']) };
    }),
    themes: list(data['themes'], item => {
      const t = record(item);
      return {
        ...theme(t),
        cover_id: nullable(t['cover_id'], text),
        confirmed: count(t['confirmed']),
        suggested: count(t['suggested']),
      };
    }),
    rules: list(data['rules'], rule),
  };
}

function theme(t: Record<string, unknown>) {
  return { id: integer(t['id']), name: text(t['name']), description: text(t['description']) };
}

export function decodeTheme(input: unknown) {
  const t = record(input);
  return {
    ...theme(t),
    confirmed: list(t['confirmed'], themePhoto),
    suggested: list(t['suggested'], themePhoto),
    possible: list(t['possible'], themePhoto),
    rejected: list(t['rejected'], themePhoto),
  };
}

function themePhoto(input: unknown) {
  const photo = record(input);
  return {
    id: text(photo['id']),
    captured_at: nullable(photo['captured_at'], text),
    ...thumbnailCounts(photo),
  };
}

function thumbnailCounts(photo: Record<string, unknown>) {
  return {
    people: count(photo['people']),
    cats: count(photo['cats']),
    themes: count(photo['themes']),
  };
}

export function parseUpdate(message: unknown): Update | null {
  if (typeof message !== 'string') return null;
  try {
    const data: unknown = JSON.parse(message);
    return decodeUpdate(data);
  } catch {
    // Keep the last valid revisions and any outstanding refresh on a bad event.
    return null;
  }
}

function decodeUpdate(input: unknown) {
  const data = record(input);
  return {
    library: count(data['library']),
    frames: count(data['frames']),
    today: calendarDay(data['today']),
    pending: nullable(data['pending'], count),
  };
}

export function decodePhotos(input: unknown, offset: number) {
  const data = record(input);
  const total = count(data['photo_total']);
  const photos = list(data['photos'], decodePhoto);
  if (photos.length !== Math.max(0, Math.min(pageSize, total - offset))) {
    throw new Error('The server did not send a complete photo page.');
  }
  return {
    photos,
    photo_total: total,
    library_revision: count(data['library_revision']),
    photo_days: data['photo_days'] === undefined ? undefined : photoDays(data['photo_days'], total),
  };
}

function photoDays(input: unknown, total: number): PhotoDay[] {
  const days = list(input, item => {
    const day = record(item);
    return { date: nullable(day['date'], text), count: count(day['count']) };
  });
  let previous: string | null | undefined;
  let sum = 0;
  for (const { date, count } of days) {
    if (
      !count ||
      previous === null ||
      (date !== null && (!/^\d{4}-\d{2}-\d{2}$/.test(date) || (previous !== undefined && date >= previous)))
    ) {
      throw new Error('The server sent an invalid photo date group.');
    }
    previous = date;
    sum += count;
  }
  if (sum !== total) throw new Error('The server did not send a complete photo date index.');
  return days;
}

function dateSource(input: unknown) {
  switch (input) {
    case 'camera':
    case 'manual':
    case 'legacy':
    case 'filename':
    case 'filename_day':
    case 'digitized':
    case 'modified':
      return input;
    default:
      throw new Error('Invalid photo date source.');
  }
}

export function decodePhoto(input: unknown) {
  const photo = record(input);
  return {
    id: text(photo['id']),
    filename: nullable(photo['filename'], text),
    captured_at: nullable(photo['captured_at'], text),
    date_source: nullable(photo['date_source'], dateSource),
    excluded: bool(photo['excluded']),
    analyzed: bool(photo['analyzed']),
    regions: list(photo['regions'], item => {
      const r = record(item);
      return {
        ...region(r),
        kind: kind(r['kind']),
        label: nullable(r['label'], text),
        suggested_name: nullable(r['suggested_name'], text),
        manual: bool(r['manual']),
        labelable: bool(r['labelable']),
        recognition_pending: bool(r['recognition_pending']),
        manual_conflict: bool(r['manual_conflict']),
      };
    }),
    themes: list(photo['themes'], item => {
      const t = record(item);
      return { name: text(t['name']), enabled: bool(t['enabled']), manual: bool(t['manual']) };
    }),
  };
}

export function decodePhotoIds(input: unknown) {
  return list(input, text);
}

export function decodeSubjects(input: unknown) {
  return list(input, item => {
    const group = record(item);
    return {
      key: text(group['key']),
      name: nullable(group['name'], text),
      preference: subjectPreference(group['preference']),
      kind: kind(group['kind']),
      photos: count(group['photos']),
      count: count(group['count']),
      suggestions: count(group['suggestions']),
      examples: count(group['examples']),
      match: nullable(group['match'], count),
      cover: appearance(group['cover']),
    };
  });
}

export function decodeSubject(input: unknown) {
  const group = record(input);
  return {
    key: text(group['key']),
    members: members(group['members'], item => ({ ...appearance(item), ...thumbnailCounts(record(item)) })),
    suggestions: list(group['suggestions'], appearance),
    likely_matches: list(group['likely_matches'], text),
  };
}

export function decodeUnnamedSubjects(input: unknown) {
  return list(input, reviewGroup);
}

export function decodeMatches(input: unknown) {
  return list(input, (item): MatchPair => {
    const sides = list(item, reviewGroup);
    const [a, b] = sides;
    if (!a || !b || sides.length !== 2 || a.kind !== b.kind || a.key === b.key) {
      throw new Error('Invalid suggested pair.');
    }
    return [a, b];
  });
}

export function decodeCandidates(input: unknown) {
  const data = record(input);
  return {
    candidates: list(data['candidates'], item => {
      const candidate = record(item);
      return { host: text(candidate['host']), name: text(candidate['name']) };
    }),
  };
}

export function decodeUpload(input: unknown): { status: 'added' | 'duplicate' } {
  const status = record(input)['status'];
  if (status !== 'added' && status !== 'duplicate') throw new Error('The server did not confirm the upload.');
  return { status };
}

export function confirmMutation(input: unknown) {
  const data = record(input);
  if (data['ok'] !== true) throw new Error('The server did not confirm the change.');
  return data['warning'] === undefined ? undefined : text(data['warning']);
}

function frame(input: unknown) {
  const f = record(input);
  return {
    ...panel(f),
    id: text(f['id']),
    link_id: integer(f['link_id']),
    host: text(f['host']),
    name: text(f['name']),
    version: nullable(f['version'], text),
    snapshot: bool(f['snapshot']),
    last_seen: nullable(f['last_seen'], text),
    next_wake: text(f['next_wake']),
    battery: nullable(f['battery'], count),
    preview: preview(f['preview']),
    history: list(f['history'], item => {
      const entry = record(item);
      return {
        ...panel(entry),
        photo_id: nullable(entry['photo_id'], text),
        offered_at: text(entry['offered_at']),
        confirmed: nullable(entry['confirmed'], bool),
        reason: nullable(entry['reason'] ?? null, text),
        immediate: bool(entry['immediate']),
        // Deliveries made before crop tracking have no stored rectangle.
        crop: nullable(entry['crop'], crop),
      };
    }),
  };
}

function panel(p: Record<string, unknown>) {
  return {
    width: count(p['width']),
    height: count(p['height']),
    orientation: orientation(p['orientation']),
    smart_enhance: bool(p['smart_enhance']),
  };
}

function preview(input: unknown) {
  const p = record(input);
  const rule_id = nullable(p['rule_id'], integer);
  const reason = text(p['reason']);
  if (p['photo_id'] === null && p['crop'] === null) return { photo_id: null, crop: null, reason, rule_id };
  return { photo_id: text(p['photo_id']), crop: crop(p['crop']), reason, rule_id };
}

function rule(input: unknown) {
  const r = record(input);
  const cadence_unit = unit(r['cadence_unit']);
  const times = nullable(r['times'], item => localTimes(item, cadence_unit));
  const cadence = nullable(r['cadence'], count);
  const base = {
    id: integer(r['id']),
    title: text(r['title']),
    frame_ids: list(r['frame_ids'], text),
    names: list(r['names'], text),
    themes: list(r['themes'], text),
    ...dates(r),
  };
  if (cadence_unit === 'hours') {
    if (cadence === null || times === null) throw new Error('Incomplete hourly schedule.');
    return { ...base, cadence_unit, cadence, times };
  }
  return { ...base, cadence_unit, cadence, times };
}

// Reject values that the editor would silently clear or replace with its defaults.
function localTimes(input: unknown, cadenceUnit: Unit) {
  const times = list(input, text);
  if (
    !times.length ||
    (cadenceUnit === 'hours' && times.length !== 1) ||
    times.some(time => !/^(?:[01]\d|2[0-3]):[0-5]\d$/.test(time))
  ) {
    throw new Error('Invalid local refresh times.');
  }
  return times;
}

// Round-trip to catch rollover (e.g. February 30) without applying the browser's timezone.
export function validDay(iso: string): boolean {
  const date = new Date(`${iso}T00:00:00Z`);
  return date.getUTCFullYear() >= 1 && date.toISOString().slice(0, 10) === iso;
}

function calendarDay(input: unknown) {
  const value = text(input);
  if (!validDay(value)) throw new Error('Invalid calendar date.');
  return value;
}

function dates(r: Record<string, unknown>) {
  const kind = dateKind(r['kind']);
  if (kind === 'once' || kind === 'annual') {
    const day = (input: unknown) => {
      const value = text(input);
      calendarDay(kind === 'annual' && value.length === 5 ? `2000-${value}` : value);
      return value;
    };
    return { kind, start: day(r['start']), end: nullable(r['end'], day) };
  }
  if (r['start'] !== null || r['end'] !== null) throw new Error('Unexpected holiday dates.');
  return { kind, start: null, end: null };
}

function reviewGroup(input: unknown) {
  const group = record(input);
  return {
    key: text(group['key']),
    kind: kind(group['kind']),
    members: members(group['members'], appearance),
  };
}

function members<T extends Appearance>(input: unknown, decode: (item: unknown) => T) {
  const result = list(input, decode);
  if (!result.length) throw new Error('Empty subject group.');
  return result;
}

function appearance(input: unknown) {
  const r = record(input);
  return {
    ...region(r),
    photo_id: text(r['photo_id']),
    captured_at: nullable(r['captured_at'], text),
    excluded: bool(r['excluded']),
  };
}

function region(r: Record<string, unknown>) {
  return {
    ...crop(r),
    id: text(r['id']),
    recognizable: bool(r['recognizable']),
    body_only: bool(r['body_only']),
  };
}

function crop(input: unknown) {
  const rect = record(input);
  const result = { x: finite(rect['x']), y: finite(rect['y']), w: finite(rect['w']), h: finite(rect['h']) };
  if (!normalizedRegion(result)) throw new Error('Invalid photo rectangle.');
  return result;
}

export function normalizedRegion({ x, y, w, h }: Crop): [number, number, number, number] | null {
  if (x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= 1.00001 && y + h <= 1.00001) return [x, y, w, h];
  return null;
}

export function orientation(input: unknown): Orientation {
  if (input === 'portrait' || input === 'landscape') return input;
  throw new Error('Invalid frame orientation.');
}

export function kind(input: unknown): Kind {
  if (input === 'person' || input === 'cat') return input;
  throw new Error('Invalid subject kind.');
}

export function subjectPreference(input: unknown): SubjectPreference {
  if (input === 'normal' || input === 'more_often' || input === 'favorite') return input;
  throw new Error('Invalid subject preference.');
}

export function unit(input: unknown): Unit {
  if (input === 'days' || input === 'hours') return input;
  throw new Error('Invalid refresh unit.');
}

export function dateKind(input: unknown): DateKind {
  if (
    input === 'once' ||
    input === 'annual' ||
    input === 'easter' ||
    input === 'carnival' ||
    input === 'first_sunday_of_may'
  )
    return input;
  throw new Error('Invalid date type.');
}

export function isRecord(input: unknown): input is Record<string, unknown> {
  return typeof input === 'object' && input !== null && !Array.isArray(input);
}

function record(input: unknown) {
  if (!isRecord(input)) throw new Error('Expected an object from the server.');
  return input;
}

function list<T>(input: unknown, decode: (item: unknown) => T): T[] {
  if (!Array.isArray(input)) throw new Error('Expected a list from the server.');
  const items: unknown[] = input;
  return items.map(decode);
}

function nullable<T>(input: unknown, decode: (value: unknown) => T) {
  return input === null ? null : decode(input);
}

function text(input: unknown) {
  if (typeof input !== 'string') throw new Error('Expected text from the server.');
  return input;
}

function bool(input: unknown) {
  if (typeof input !== 'boolean') throw new Error('Expected a boolean from the server.');
  return input;
}

function finite(input: unknown) {
  if (typeof input !== 'number' || !Number.isFinite(input)) throw new Error('Expected a finite number.');
  return input;
}

function integer(input: unknown) {
  if (typeof input !== 'number' || !Number.isSafeInteger(input)) throw new Error('Expected an integer.');
  return input;
}

function count(input: unknown) {
  const n = integer(input);
  if (n < 0) throw new Error('Expected a nonnegative integer.');
  return n;
}
