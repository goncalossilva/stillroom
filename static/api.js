// The public site has no network client. Decode the snapshot just as the live dashboard does.
import { decodeState, decodePhotos, decodePhoto, decodeSubjects, decodeSubject, decodeTheme,
         decodeUnnamedSubjects, decodeMatches, pageSize } from './contracts.js';
import catalog from './catalog.js';

const photos = new Map(catalog.photos.map(photo => [photo.id, photo]));
const subjects = new Map();
for (const group of catalog.details) {
  for (const region of [...group.members, ...group.suggestions]) subjects.set(region.id, group);
}

export class ApiError extends Error {
  constructor(message, status) {
    super(message);
    this.status = status;
  }
}

function lookup(value) {
  if (!value) throw new ApiError('This item is not in the demo.', 404);
  return value;
}

export const getState = async () => decodeState({ ...catalog.state, photos: catalog.photos.slice(0, pageSize) });
export const getPhotoIds = async () => [...photos.keys()];
export const getPhotos = async offset => decodePhotos({
  library_revision: catalog.state.library_revision,
  photo_total: photos.size,
  photos: catalog.photos.slice(offset, offset + pageSize),
}, offset);
export const getPhoto = async id => decodePhoto(lookup(photos.get(id)));
export const getSubjects = async () => decodeSubjects(catalog.subjects);
export const getSubject = async id => decodeSubject(lookup(subjects.get(id)));
export const getTheme = async id => decodeTheme(lookup(catalog.themes.find(theme => theme.id === id)));
export const getMatches = async () => decodeMatches(catalog.matches);
export const getUnnamedSubjects = async () => decodeUnnamedSubjects(catalog.unnamed);
export const discover = async () => ({ candidates: [] });
export const action = async () => { throw new ApiError('This demo is read-only.', 403); };
export const editSubject = action;
export const uploadPhoto = action;
