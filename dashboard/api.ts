import {
  confirmMutation,
  decodeCandidates,
  decodeMatches,
  decodePhoto,
  decodePhotoIds,
  decodePhotos,
  decodeState,
  decodeSubject,
  decodeSubjects,
  decodeTheme,
  decodeUnnamedSubjects,
  decodeUpload,
  isRecord,
  type Crop,
  type DateKind,
  type Kind,
  type Orientation,
  type Photo,
  type ThemeSection,
  type Rule,
  type Settings,
  type SubjectPreference,
  type Unit,
} from './contracts.js';

type FrameFields = { name: string; orientation: Orientation; smart_enhance?: boolean };
export type Action =
  | ({ op: 'frame_add'; host: string } & FrameFields)
  | ({ op: 'frame_update'; id: string; host?: string } & FrameFields)
  | { op: 'frame_sync'; id: string }
  | {
      op: 'frame_show';
      id: string;
      photo_id: string;
      next_wake: string;
      orientation: Orientation;
      crop: Crop;
      smart_enhance: boolean;
    }
  | { op: 'photo_delete'; ids: string[] }
  | {
      op: 'photo_date';
      photo_id: string;
      date: string | null;
      previous: string | null;
      previous_source: Photo['date_source'];
    }
  | {
      op: 'theme_review';
      id: number;
      name: string;
      description: string;
      section: ThemeSection;
      decision: 'confirm' | 'reject' | 'reset';
      ids: string[];
    }
  | { op: 'exclude'; photo_id: string; excluded: boolean }
  | ({ op: 'photo_theme'; photo_id: string; name: string } & (
      | { enabled: boolean }
      | { enabled: null; previous: boolean }
    ))
  | { op: 'label' | 'confirm' | 'reject'; region_id: string; name: string }
  | { op: 'unlabel'; region_id: string }
  | ({ op: 'region_add'; photo_id: string; kind: Kind; name: string } & Crop)
  | ({ op: 'settings' } & Settings)
  | { op: 'theme_save'; id?: number; name: string; description: string }
  | { op: 'rule_delete'; id: number; previous: Rule }
  | { op: 'rule_order'; previous: number[]; ids: number[] }
  | {
      op: 'rule_save';
      id?: number;
      previous?: Rule;
      title: string;
      kind: DateKind;
      start: string | null;
      end: string | null;
      frame_ids: string[];
      names: string[];
      themes: string[];
      cadence: number | null;
      cadence_unit: Unit;
      times: string[] | null;
    };

export type ThemeFocus = { name: string; checkbox?: boolean };

export type Save = (
  command: Action,
  success: string,
  options?: {
    close?: boolean;
    photoId?: string;
    themeFocus?: ThemeFocus;
    focusAction?: string;
  },
) => Promise<void>;

type Selection = { key: string; ids: string[] };
type Target = { target: string; target_ids: string[] };
export type Assignment = Target | { name: string };
export type PairChoice = { op: 'merge' | 'separate' } & Selection & Target;
export type SubjectCommand =
  | ({ op: 'name'; name: string } & Selection)
  | ({
      op: 'edit';
      name: string;
      previous_name: string;
      preference: SubjectPreference;
      previous_preference: SubjectPreference;
    } & Selection)
  | ({ op: 'confirm' | 'reject' } & Selection)
  | ({ op: 'split'; member_ids: string[] } & Selection)
  | (PairChoice & { recommended?: true })
  | { op: 'review'; pairs: PairChoice[] }
  | ({ op: 'assign'; groups: { key: string; members: (Crop & { id: string })[] }[] } & Assignment);

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

export const getState = () => request('state', decodeState);
export const getPhotoIds = () => request('photo-ids', decodePhotoIds);
export const getPhotos = (offset: number, knownTotal: number, signal: AbortSignal, revision: number) =>
  request(
    `photos?offset=${offset}&known_total=${knownTotal}&known_revision=${revision}`,
    input => decodePhotos(input, offset),
    {
      signal,
    },
  );
export const getPhoto = (id: string, signal?: AbortSignal) =>
  request(
    `photos/${encodeURIComponent(id)}`,
    input => {
      const photo = decodePhoto(input);
      if (photo.id !== id) throw new Error('The server did not send the requested photo.');
      return photo;
    },
    signal ? { signal } : undefined,
  );
export const getTheme = (id: number) =>
  request(`themes/${id}`, input => {
    const detail = decodeTheme(input);
    if (detail.id !== id) throw new Error('The server did not send the requested theme.');
    return detail;
  });
export const getSubjects = () => request('subjects', decodeSubjects);
export const getSubject = (id: string) =>
  request(`subjects/${encodeURIComponent(id)}`, input => {
    const detail = decodeSubject(input);
    if (!detail.members.some(r => r.id === id) && !detail.suggestions.some(r => r.id === id)) {
      throw new Error('The server did not send the requested subject.');
    }
    return detail;
  });
export const getUnnamedSubjects = () => request('unnamed-subjects', decodeUnnamedSubjects);
export const getMatches = () => request('subject-matches', decodeMatches);
export const discover = () => request('action', decodeCandidates, post({ op: 'discover' }));
export const action = (command: Action) => request('action', confirmMutation, post(command));
export const editSubject = (command: SubjectCommand) => request('subjects', confirmMutation, post(command));
export const uploadPhoto = (file: File, signal: AbortSignal) =>
  request('photos', decodeUpload, {
    method: 'POST',
    signal,
    body: file,
    headers: {
      'Content-Type': 'application/octet-stream',
      'X-Photo-Name': encodeURIComponent(file.name),
    },
  });

function post(command: Action | { op: 'discover' } | SubjectCommand): RequestInit {
  return { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(command) };
}

// Only the endpoint chooses the decoder. Never retry a write, even if a successful
// response is unreadable: the server may already have committed it.
async function request<T>(path: string, decode: (body: unknown) => T, options?: RequestInit): Promise<T> {
  const response = await fetch(`/api/${path}`, { credentials: 'omit', cache: 'no-store', ...options });
  const status = response.status;
  let body: unknown;
  if (response.headers.get('content-type')?.includes('application/json')) {
    try {
      body = await response.json();
    } catch {
      throw new ApiError(`The server returned invalid JSON (HTTP ${status}).`, status);
    }
  }
  if (isRecord(body) && typeof body['error'] === 'string') throw new ApiError(body['error'], status);
  if (!response.ok) throw new ApiError(`The server returned HTTP ${status}.`, status);
  try {
    return decode(body);
  } catch (error) {
    throw new ApiError(error instanceof Error ? error.message : 'Invalid server response.', status);
  }
}
