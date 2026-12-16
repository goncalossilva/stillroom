// Dialog parameters belong to the fragment, never to the server's request URL.
export function pageHash(hash = location.hash) {
  return hash.split('?')[0] || '#frames';
}

export type DialogTarget = string | Record<string, string | number>;

export function dialogHref(target: DialogTarget, hash = location.hash) {
  const query =
    typeof target === 'string'
      ? target
      : new URLSearchParams(Object.entries(target).map(([key, value]) => [key, String(value)]));
  return `${pageHash(hash)}?${query}`;
}

export function dialogParams(hash = location.hash) {
  return new URLSearchParams(hash.split('?')[1]);
}

export function frameDialogHash(hash = location.hash) {
  const base = pageHash(hash);
  if (base !== '#frames' && base !== '#frames/preview') return;
  const frame = dialogParams(hash).get('frame');
  return frame ? dialogHref({ frame }, base) : undefined;
}

export function photoDialogParams(photo: string, region?: string | null, hash = location.hash) {
  const frameHash = frameDialogHash(hash);
  const frame = frameHash && dialogParams(frameHash).get('frame');
  return { ...(frame && { frame }), photo, ...(region && { region }) };
}

export function photoHref(photo: string, region?: string, hash = location.hash) {
  return dialogHref(photoDialogParams(photo, region, hash), hash);
}

export function route() {
  const [name, detail] = pageHash().slice(1).split('/');
  const main =
    name === 'subjects' || name === 'calendar' || name === 'photos' || name === 'themes' ? name : 'frames';
  return {
    main,
    subjectId: main === 'subjects' ? detail : undefined,
    themeId: main === 'themes' ? detail : undefined,
    preview: name === 'frames' && detail === 'preview',
  };
}
