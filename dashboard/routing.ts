// Dialog parameters belong to the fragment, never to the server's request URL.
export function pageHash(hash = location.hash) {
  return hash.split('?')[0] || '#frames';
}

export function route() {
  const [name, detail] = pageHash().slice(1).split('/');
  const main = name === 'subjects' || name === 'calendar' || name === 'photos' ? name : 'frames';
  return {
    main,
    subjectId: main === 'subjects' ? detail : undefined,
    preview: name === 'frames' && detail === 'preview',
  };
}
