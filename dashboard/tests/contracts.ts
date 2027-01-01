import { action, ApiError, editSubject, getPhoto, getState, getSubject, uploadPhoto } from '../api.js';
import {
  decodeMatches,
  decodePhoto,
  decodePhotos,
  decodeState,
  decodeSubject,
  decodeSubjects,
  decodeTheme,
  decodeUnnamedSubjects,
  parseUpdate,
  type Group,
} from '../contracts.js';
import { PhotoLayout, PhotoSelection, photoNeighbor, photoStatus } from '../grid.js';
import { dialogHref, dialogParams, frameDialogHash, photoDialogParams, photoHref } from '../routing.js';
import { ruleScheduleLabel } from '../schedule.js';
import './occasions.js';

// A small household in the shape returned by engine::state_page. Older confirmed
// deliveries lack a crop; the next scheduled pick always has one if there's a photo.
const id = '1'.padStart(64, '0');
const region = { id: 'a', x: 0.4, y: 0.2, w: 0.3, h: 0.3, recognizable: true, body_only: false };
const photo = {
  id,
  filename: 'astronaut.jpg',
  captured_at: null,
  date_source: null,
  excluded: false,
  analyzed: false,
  width: 512,
  height: 512,
  regions: [
    {
      ...region,
      kind: 'person',
      label: null,
      suggested_name: null,
      manual: false,
      labelable: true,
      recognition_pending: false,
      manual_conflict: false,
    },
  ],
  themes: [{ name: 'Halloween', enabled: true, manual: true }],
};
const panel = { orientation: 'landscape', width: 1600, height: 1200, smart_enhance: false };
const delivery = {
  ...panel,
  photo_id: id,
  offered_at: '2026-07-13T04:30:00Z',
  confirmed: true,
  reason: 'The next-best photo was already picked for another frame.',
  crop: null,
  immediate: false,
};
const preview = {
  photo_id: id,
  reason: 'Household rotation',
  rule_id: null,
  crop: { x: 0, y: 0, w: 1, h: 0.75 },
};
const frame = {
  ...panel,
  id: 'hall',
  name: 'Hall',
  link_id: 1,
  host: '192.0.2.1',
  next_wake: '2030-07-14T05:10:00Z',
  battery: 0,
  last_seen: null,
  version: null,
  snapshot: false,
  history: [delivery],
  preview,
};
const rule = {
  id: 1,
  title: 'Birthday',
  kind: 'annual',
  start: '06-24',
  end: null,
  frame_ids: [],
  names: [],
  themes: [],
  cadence: null,
  cadence_unit: 'days',
  times: null,
};
const state = {
  library_revision: 0,
  frame_revision: 1,
  analysis_pending: 1,
  today: '2026-07-13',
  calculated: {
    easter: ['2026-04-05', '2027-03-28', '2028-04-16'],
    carnival: ['2026-02-17', '2027-02-09', '2028-02-29'],
    first_sunday_of_may: ['2026-05-03', '2027-05-02', '2028-05-07'],
  },
  settings: { timezone: 'Europe/Lisbon', cadence: 1, cadence_unit: 'days', times: ['05:00'] },
  photos: [photo],
  photo_total: 1,
  photo_days: [{ date: null, count: 1 }],
  frames: [frame],
  names: [],
  examples: [],
  rules: [rule],
  themes: [{ id: 1, name: 'Halloween', description: 'Costumes', confirmed: 1, suggested: 0, cover_id: id }],
};
const member = { ...region, photo_id: id, excluded: false, captured_at: null };
const left = { key: 'person:single:a', kind: 'person', members: [member] };
const right = {
  key: 'person:single:b',
  kind: 'person',
  members: [{ ...member, id: 'b', photo_id: '2'.padStart(64, '0') }],
};

function check(ok: boolean, message: string) {
  if (!ok) throw new Error(message);
}

function invalid(decode: () => unknown) {
  try {
    decode();
  } catch (error) {
    if (error instanceof Error && !(error instanceof TypeError)) return;
    throw error;
  }
  throw new Error(`Accepted malformed input: ${decode.toString()}`);
}

const workspace = decodeState(state);
const [single, range] = decodeState({
  ...state,
  rules: [null, '06-28'].map(end => ({ ...rule, end, cadence: 2, times: ['09:00'] })),
}).rules;
check(!!single && ruleScheduleLabel(single) === '09:00', 'A single day cannot repeat every two days');
check(!!range && ruleScheduleLabel(range) === 'Every 2 days at 09:00', 'Missing repeat interval');
check(workspace.frames[0]?.preview.crop?.h === 0.75, 'Scheduled crop lost');
check(workspace.frames[0]?.history[0]?.crop === null, 'Legacy delivery rejected');
check(workspace.frames[0]?.history[0]?.reason === delivery.reason, 'Delivered explanation lost');
check(
  frameDialogHash(`#frames/preview?frame=1&photo=${id}&region=a`) === '#frames/preview?frame=1',
  'Return from a photo editor to the same frame and view',
);
check(
  photoDialogParams(id, 'new', `#frames?frame=1&photo=${id}`).frame === '1',
  'Photo edits retain their frame context',
);
check(
  !photoDialogParams(id, null, '#photos?frame=1').frame && !frameDialogHash('#frames/preview'),
  'Gallery photos have no frame dialog parent',
);
const editor = photoHref(id, 'worker:a+b&c', '#frames/preview?frame=1');
check(
  frameDialogHash(editor) === '#frames/preview?frame=1' &&
    dialogParams(editor).get('region') === 'worker:a+b&c',
  'Opening a region in another tab lost the frame or region',
);
check(
  photoHref(id, undefined, '#subjects/worker%3Aa?merge') === `#subjects/worker%3Aa?photo=${id}` &&
    dialogHref('split', '#subjects/worker%3Aa?name') === '#subjects/worker%3Aa?split',
  'A new link inherited the previous subject dialog',
);
check(workspace.photos[0]?.regions[0]?.id === 'a', 'Missing region');
const drawn = { ...photo.regions[0], manual: true, label: 'Ana', recognizable: false };
const [pending, usable, kept] = decodePhoto({
  ...photo,
  analyzed: true,
  regions: [
    { ...drawn, recognition_pending: true },
    { ...drawn, recognizable: true },
    { ...drawn, manual_conflict: true },
  ],
}).regions;
check(pending?.recognition_pending === true && !pending.recognizable, 'Pending drawn label lost');
check(usable?.manual === true && usable.recognizable, 'Usable drawn label lost');
check(kept?.manual_conflict === true && !kept.recognizable, 'Ambiguous drawing lost');
invalid(() => decodePhoto({ ...photo, regions: [{ ...drawn, recognition_pending: 'true' }] }));
invalid(() => decodePhoto({ ...photo, regions: [{ ...drawn, manual_conflict: 1 }] }));
const cat = { ...photo.regions[0], id: 'b', kind: 'cat', label: 'Pip' };
const catOnly = photoStatus(decodePhoto({ ...photo, regions: [...photo.regions, cat], themes: [] }));
check(
  catOnly.description === '1 named cat' &&
    catOnly.badge.includes('#i-cat') &&
    !catOnly.badge.includes('#i-person'),
  'A named cat was counted as a person',
);
const mixedPhoto = decodePhoto({ ...photo, regions: [{ ...photo.regions[0], label: 'Ana' }, cat] });
check(
  photoStatus(mixedPhoto).description === '1 named person, 1 named cat, 1 theme',
  'Mixed photo counts lost',
);
const page = { photo_total: 49, library_revision: 3 };
check(decodePhotos({ ...page, photos: [photo] }, 48).photos[0]?.id === id, 'Missing last page');
invalid(() => decodePhotos({ ...page, photos: [] }, 48));
invalid(() => decodePhoto({ ...photo, date_source: 'uploaded' }));
const secondId = '2'.padStart(64, '0');
const overlap = decodePhotos({ ...page, photos: [photo, { ...photo, id: secondId }] }, 47).photos;
const tile = { id, captured_at: null, people: 1, cats: 1, themes: 1 };
const theme = {
  ...state.themes[0],
  confirmed: [tile],
  suggested: [],
  possible: [{ ...tile, id: secondId }],
  rejected: [],
};
const candidate = decodeTheme(theme).possible[0];
check(
  candidate?.id === secondId && photoStatus(candidate).badge === photoStatus(mixedPhoto).badge,
  'Theme thumbnails should show the same badges as Photos',
);
invalid(() => decodeTheme({ ...theme, suggested: [{ ...tile, cats: -1 }] }));
invalid(() => decodeTheme({ ...theme, suggested: 1 }));

const selection = new PhotoSelection(['a', 'b', 'c', 'd', 'e'], 3);
selection.toggle('e', false, true);
selection.toggle('a', true, true);
check(
  [...selection.ids].join('') === 'edc' && selection.disabled('b'),
  'A reverse range exceeded the review limit or dropped its anchor',
);
selection.toggle('d', true, false);
check(
  selection.ids.size === 1 && selection.ids.has('c') && !selection.disabled('b'),
  'Deselecting a range did not free the other choices',
);
selection.selectAll();
check(
  selection.selectAllLabel === 'Select first 3' && [...selection.ids].join('') === 'abc',
  'Bulk selection should advertise and select only the first batch',
);
selection.clear();
selection.toggle('b', true, true);
check([...selection.ids].join('') === 'b', 'Clear left a stale selection anchor');
const exactBatch = new PhotoSelection(['a', 'b', 'c'], 3);
check(exactBatch.selectAllLabel === 'Select all', 'A section that fits in one batch should offer Select all');
check(photoNeighbor(overlap, 47, { id, index: 47 }, 1)?.id === secondId, 'Lost the next page');
check(photoNeighbor(overlap, 47, { id: secondId, index: 48 }, -1)?.id === id, 'Lost the previous page');
check(!photoNeighbor(overlap, 47, { id: secondId, index: 47 }, 1), 'Followed a stale gallery offset');
invalid(() => decodeState({ ...state, today: '2026-02-29' }));
invalid(() => decodeState({ ...state, photo_days: [] }));
invalid(() => decodeState({ ...state, photo_days: [{ date: 'not a day', count: 1 }] }));
check(workspace.photo_days[0]?.date === null, 'Undated photos lost');

// A short first day, a date covering two pages and undated photos share the same index space.
const days = [
  { date: '2026-07-14', count: 3 },
  { date: '2026-07-13', count: 48 },
  { date: null, count: 5 },
];
const wide = new PhotoLayout(days, 4, 444, 12, 40);
const crossPage = wide.row(wide.rowForPhoto(48));
check(crossPage.start === 47 && crossPage.end === 51, 'A date row crossing a page boundary was split');
check(wide.row(0).end === 3 && wide.row(1).start === 3, 'Photos from different days share a row');
check(wide.row(wide.rowCount - 1).end === 56 && wide.rowCount === 15, 'Undated photo rows lost');
const undated = wide.row(wide.rowForPhoto(51));
const anchor = wide.position(undated.top + 10);
check(anchor.index === 51, 'Heading belongs to the first row of its own date');
const narrow = new PhotoLayout(days, 2, 328, 8, 40);
check(narrow.position(narrow.offset(anchor)).index === 51, 'Date heading lost its scroll anchor on resize');
check(narrow.rowAt(narrow.height) === narrow.rowCount - 1, 'Viewport ran past the final photo row');

const continuous = new PhotoLayout(days, 4, 444, 12, 0);
check(continuous.row(0).end === 4 && !continuous.row(0).heading, 'A date left a gap in the continuous grid');
check(continuous.rowCount === 14 && continuous.ariaRowCount === 14, 'Hidden headings counted as rows');
check(continuous.row(13).ariaIndex === 14 && wide.ariaRowCount === 18, 'Incorrect accessible row number');
const mixed = continuous.row(continuous.rowForPhoto(51));
check(mixed.start === 48 && mixed.end === 52, 'Undated photos did not fill the preceding row');
check(continuous.rowAt(continuous.offset(anchor)) === mixed.index, 'Hiding dates lost the anchored photo');
const selectable = (index: number) => index <= 13 || (index >= 20 && index <= 24) || index === 29;
const move = (index: number, key: string) => continuous.keyTarget(index, key, 500, false, selectable);
check(move(13, 'ArrowDown') === 21 && move(21, 'ArrowUp') === 13, 'A disabled row shifted the column');
check(move(21, 'ArrowDown') === 24, 'A disabled column skipped a usable row');
check(move(13, 'End') === 13 && move(13, 'ArrowRight') === 20, 'Disabled tiles blocked row navigation');
check(wide.keyTarget(6, 'ArrowUp', 500) === 2, 'Moving to a shorter date row left the grid');
const bottom = continuous.position(continuous.height - 500, true);
check(wide.offset(bottom) >= wide.height, 'Showing dates scrolled away from the last photo');
invalid(() =>
  decodeState({ ...state, photos: [{ ...photo, regions: [{ ...photo.regions[0], kind: 'dog' }] }] }),
);
invalid(() =>
  decodeState({
    ...state,
    photos: [{ ...photo, themes: [{ name: 'Halloween', enabled: 1, manual: true }] }],
  }),
);
invalid(() => decodeState({ ...state, frames: [{ ...frame, preview: { ...preview, crop: null } }] }));
invalid(() =>
  decodeState({ ...state, frames: [{ ...frame, history: [{ ...delivery, confirmed: 'false' }] }] }),
);
invalid(() => decodeState({ ...state, settings: { ...state.settings, times: [] } }));
invalid(() => decodeState({ ...state, settings: { ...state.settings, times: ['27:00'] } }));
invalid(() =>
  decodeState({
    ...state,
    rules: [{ ...rule, cadence_unit: 'hours', cadence: 3, times: ['08:00', '16:00'] }],
  }),
);
invalid(() => decodeState({ ...state, rules: [{ ...rule, end: '02-30' }] }));
invalid(() => decodeState({ ...state, rules: [{ ...rule, kind: 'once', start: '2026-01-03', end: 'bad' }] }));
invalid(() => decodeState({ ...state, rules: [{ ...rule, cadence_unit: 'hours' }] }));
invalid(() => decodeState({ ...state, rules: [{ ...rule, names: ['Ana', null] }] }));

invalid(() => decodeUnnamedSubjects([{ ...left, members: [] }]));
invalid(() => decodeUnnamedSubjects([{ ...left, members: [member, { ...member, y: -1 }] }]));
check(decodeMatches([[left, right]])[0]?.[1].members[0]?.id === 'b', 'Review pair reordered');
invalid(() => decodeMatches([[left]]));
invalid(() => decodeMatches([[left, { ...right, members: [{ ...member, w: -1 }] }]]));
const subject = {
  ...left,
  members: [{ ...member, people: 1, cats: 1, themes: 1 }],
  suggestions: [{ ...member, id: 'suggestion' }],
  likely_matches: [],
};
const appearance = decodeSubject(subject).members[0];
check(
  appearance != null && photoStatus(appearance).badge === photoStatus(mixedPhoto).badge,
  'Subject photos lost their badges or required counts on portrait suggestions',
);
invalid(() => decodeSubject({ ...subject, members: [member] }));
invalid(() => decodeSubject({ ...subject, suggestions: [member, null] }));
const group = {
  key: left.key,
  kind: 'person',
  name: null,
  photos: 1,
  count: 1,
  examples: 0,
  suggestions: 0,
  match: null,
  cover: member,
} satisfies Omit<Group, 'preference'>;
const unnamed = { ...group, preference: 'normal' } satisfies Group;
const named = { ...group, key: 'person:name:ana', name: 'Ana', preference: 'more_often' } satisfies Group;
const [normal, moreOften, favorite] = decodeSubjects([
  unnamed,
  named,
  { ...named, key: 'person:name:bea', name: 'Bea', preference: 'favorite' } satisfies Group,
]);
check(normal?.preference === 'normal', 'Unnamed subject lost its normal preference');
check(moreOften?.preference === 'more_often' && favorite?.preference === 'favorite', 'Named preference lost');
invalid(() => decodeSubjects([group]));
for (const preference of ['sometimes', 2, null]) invalid(() => decodeSubjects([{ ...named, preference }]));
invalid(() => decodeSubjects([{ ...unnamed, cover: { ...member, body_only: undefined } }]));

const update = { library: 7, frames: 2, today: state.today, pending: 0, extra: true };
check(parseUpdate(JSON.stringify(update))?.pending === 0, 'Zero is not idle');
check(parseUpdate(JSON.stringify({ ...update, pending: null }))?.pending === null, 'Missing idle update');
for (const value of [-1, 0.5, '1', true, undefined, Number.MAX_SAFE_INTEGER + 1]) {
  for (const key of ['library', 'frames', 'pending']) {
    check(parseUpdate(JSON.stringify({ ...update, [key]: value })) === null, `Invalid ${key} accepted`);
  }
}
check(parseUpdate('{') === null && parseUpdate('null') === null, 'Malformed event accepted');

// Exercise the real transport boundary, not just individual object decoders.
async function failure(response: Response, send: () => Promise<unknown>) {
  let requests = 0;
  globalThis.fetch = () => {
    requests++;
    return Promise.resolve(response.clone());
  };
  try {
    await send();
  } catch (error) {
    check(error instanceof ApiError && error.status === response.status, 'Lost HTTP status');
    check(requests === 1, 'Replayed request after a failed response');
    return;
  }
  throw new Error('Accepted an invalid response');
}

const original = globalThis.fetch;
try {
  await failure(Response.json({ ...state, settings: null }), getState);
  await failure(Response.json({ ...photo, id: 'wrong' }), () => getPhoto(id));
  await failure(Response.json(subject), () => getSubject('b'));
  globalThis.fetch = () => Promise.resolve(Response.json(subject));
  check((await getSubject('suggestion')).key === left.key, 'Subject link via suggestion rejected');
  await failure(Response.json({ ok: 1 }), () => action({ op: 'photo_delete', ids: [id] }));
  await failure(new Response('{', { status: 409, headers: { 'Content-Type': 'application/json' } }), () =>
    editSubject({ op: 'name', key: left.key, ids: ['a'], name: 'Ana' }),
  );
  await failure(Response.json({ error: 'This group changed.' }, { status: 409 }), () =>
    editSubject({ op: 'review', pairs: [] }),
  );
  const file = new File(['image'], 'São João.jpg', { type: 'image/jpeg' });
  const { signal } = new AbortController();
  globalThis.fetch = (url, options) => {
    check(url === '/api/photos' && options?.body === file, 'Upload must be binary');
    check(options?.signal === signal, 'Cancel must stop the active transfer');
    const headers = new Headers(options?.headers);
    check(headers.get('Content-Type') === 'application/octet-stream', 'Wrong upload content type');
    check(headers.get('X-Photo-Name') === encodeURIComponent(file.name), 'Lost upload name');
    return Promise.resolve(Response.json({ status: 'duplicate', id }));
  };
  check((await uploadPhoto(file, signal)).status === 'duplicate', 'Duplicate upload counted as new');
} finally {
  globalThis.fetch = original;
}
