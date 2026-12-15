import { action, ApiError, editSubject, getPhoto, getState, getSubject, uploadPhoto } from '../api.js';
import {
  decodeMatches,
  decodePhotos,
  decodeState,
  decodeSubject,
  decodeSubjects,
  parseUpdate,
} from '../contracts.js';
import { frameDialogHash, photoDialogParams } from '../routing.js';

// A small household in the shape returned by engine::state_page. Older confirmed
// deliveries lack a crop; the next scheduled pick always has one if there's a photo.
const id = '1'.padStart(64, '0');
const region = { id: 'a', x: 0.4, y: 0.2, w: 0.3, h: 0.3, recognizable: true, body_only: false };
const photo = {
  id,
  filename: 'astronaut.jpg',
  captured_at: null,
  excluded: false,
  analyzed: false,
  width: 512,
  height: 512,
  regions: [{ ...region, kind: 'person', label: null, suggested_name: null, manual: false, labelable: true }],
  themes: [{ name: 'Halloween', enabled: true, manual: true }],
};
const panel = { orientation: 'landscape', width: 1600, height: 1200, smart_enhance: false };
const delivery = {
  ...panel,
  photo_id: id,
  offered_at: '2026-07-13T04:30:00Z',
  confirmed: true,
  crop: null,
  immediate: false,
};
const preview = { photo_id: id, reason: 'Household rotation', crop: { x: 0, y: 0, w: 1, h: 0.75 } };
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
  priority: -1,
  cadence: null,
  cadence_unit: 'days',
  times: null,
};
const state = {
  library_revision: 0,
  frame_revision: 1,
  analysis_pending: 1,
  settings: { timezone: 'Europe/Lisbon', cadence: 1, cadence_unit: 'days', times: ['05:00'] },
  photos: [photo],
  photo_total: 1,
  frames: [frame],
  names: [],
  examples: [],
  rules: [rule],
  themes: [{ id: 1, name: 'Halloween', description: 'Costumes' }],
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
check(workspace.frames[0]?.preview.crop?.h === 0.75, 'Scheduled crop lost');
check(workspace.frames[0]?.history[0]?.crop === null, 'Legacy delivery rejected');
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
check(workspace.photos[0]?.regions[0]?.id === 'a', 'Missing region');
check(decodePhotos({ photo_total: 49, photos: [photo] }, 48).photos[0]?.id === id, 'Missing last page');
invalid(() => decodePhotos({ photo_total: 49, photos: [] }, 48));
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

check(decodeMatches([[left, right]])[0]?.[1].members[0]?.id === 'b', 'Review pair reordered');
invalid(() => decodeMatches([[left]]));
invalid(() => decodeMatches([[left, { ...right, members: [{ ...member, w: -1 }] }]]));
invalid(() => decodeSubject({ ...left, suggestions: [member, null], likely_matches: [] }));
invalid(() =>
  decodeSubjects([
    {
      key: left.key,
      kind: 'person',
      name: null,
      photos: 1,
      count: 1,
      examples: 0,
      suggestions: 0,
      match: null,
      cover: { ...member, body_only: undefined },
    },
  ]),
);

const update = { library: 7, frames: 2, pending: 0, extra: true };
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
  const detail = { ...left, suggestions: [{ ...member, id: 'suggestion' }], likely_matches: [] };
  await failure(Response.json(detail), () => getSubject('b'));
  globalThis.fetch = () => Promise.resolve(Response.json(detail));
  check((await getSubject('suggestion')).key === left.key, 'Subject link via suggestion rejected');
  await failure(Response.json({ ok: 1 }), () => action({ op: 'photo_delete', ids: [id] }));
  await failure(new Response('{', { status: 409, headers: { 'Content-Type': 'application/json' } }), () =>
    editSubject({ op: 'name', key: left.key, ids: ['a'], name: 'Ana' }),
  );
  await failure(Response.json({ error: 'This group changed.' }, { status: 409 }), () =>
    editSubject({ op: 'review', pairs: [] }),
  );
  const file = new File(['image'], 'São João.jpg');
  globalThis.fetch = (url, options) => {
    check(url === '/api/photos' && options?.body === file, 'Upload must be binary');
    const headers = new Headers(options?.headers);
    check(headers.get('X-Photo-Name') === encodeURIComponent(file.name), 'Lost upload name');
    return Promise.resolve(Response.json({ status: 'duplicate', id }));
  };
  check((await uploadPhoto(file)).status === 'duplicate', 'Duplicate upload counted as new');
} finally {
  globalThis.fetch = original;
}
