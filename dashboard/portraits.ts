import { normalizedRegion, type Crop, type Delivery, type Kind } from './contracts.js';
import { html, icon } from './dom.js';

export const thumbUrl = (id: string, enhance = false) =>
  `/api/thumb/${encodeURIComponent(id)}${enhance ? '?smart_enhance=true' : ''}`;
// Keep names out of URLs. Any appearance can lead back to its subject, even after a merge.
export const subjectUrl = (id: string) => `#subjects/${encodeURIComponent(id)}`;

export function media(id: string | null, className = '', delivery?: Delivery) {
  return imageMedia(
    id == null ? '' : picture(thumbUrl(id, delivery?.smart_enhance), delivery?.crop),
    className,
  );
}

export function imageMedia(image: string, className: string) {
  return `<span class="media ${className}">${icon('image')}${image}</span>`;
}

export function picture(src: string, crop?: Crop | null, attributes = '') {
  if (!src) return '';
  // Scale the upright thumbnail so the normalized rectangle fills its clipping box.
  let clip = '';
  if (crop) {
    const { x, y, w, h } = crop;
    clip = ` class="cropped-picture" style="--crop-left:${(-100 * x) / w}%;--crop-top:${(-100 * y) / h}%;--crop-width:${100 / w}%;--crop-height:${100 / h}%"`;
  }
  return `<img src="${html(src)}" alt="" loading="lazy"${clip}${attributes}>`;
}

export function portraitImage(r: Crop & { id: string; photo_id: string }, caption = '', alt = '') {
  const box = [r.x, r.y, r.w, r.h];
  return `<span class="portrait-crop"><img loading="lazy" decoding="async" src="/api/portrait/${encodeURIComponent(r.id)}" alt="${html(alt)}" data-thumb="${thumbUrl(r.photo_id)}" data-crop="${box.join(',')}">${caption}</span>`;
}

// Only download the whole thumbnail if the source portrait could not load.
export function bindPortraits() {
  document.addEventListener(
    'error',
    event => {
      const img = event.target;
      if (!(img instanceof HTMLImageElement) || !img.matches('.portrait-crop img') || img.hidden) return;
      const thumb = img.dataset['thumb'];
      if (thumb) {
        delete img.dataset['thumb'];
        img.classList.add('thumb-fallback');
        img.src = thumb;
      } else {
        img.hidden = true;
        img.insertAdjacentHTML(
          'beforebegin',
          `<span class="portrait-unavailable" role="img" aria-label="Portrait unavailable">${icon('image')}</span>`,
        );
      }
    },
    true,
  );

  document.addEventListener(
    'load',
    event => {
      const img = event.target;
      if (!(img instanceof HTMLImageElement) || !img.matches('.portrait-crop img')) return;
      if (img.classList.contains('thumb-fallback')) positionThumbnail(img);
      img.classList.add('loaded');
    },
    true,
  );
}

function positionThumbnail(img: HTMLImageElement) {
  const [x, y, w, h] = (img.dataset['crop'] ?? '').split(',').map(Number);
  if (x == null || y == null || w == null || h == null || !normalizedRegion({ x, y, w, h })) return;
  const { naturalWidth: width, naturalHeight: height } = img;
  const side = Math.min(width, height, Math.max(w * width, h * height) * 1.45);
  const start = (center: number, size: number) =>
    Math.min(size - side, Math.max(0, center * size - side / 2));
  img.style.width = `${(100 * width) / side}%`;
  img.style.left = `${(-100 * start(x + w / 2, width)) / side}%`;
  img.style.top = `${(-100 * start(y + h / 2, height)) / side}%`;
}

// Match the catalog’s SQLite NOCASE collation.
export function sameName(a: string, b: string) {
  const fold = (name: string) => name.replace(/[A-Z]/g, c => c.toLowerCase());
  return fold(a) === fold(b);
}

export function exampleHint(kind: Kind, count: number) {
  if (count >= 2) return '';
  const subject = kind === 'cat' ? 'cat' : 'person';
  const example = kind === 'cat' ? 'a clear view of the cat' : 'a clear face';
  return `For name suggestions, confirm this ${subject} in ${count ? 'one more photo' : 'two different photos'} with ${example}.`;
}

export function nameInput(name: string | null, names: string[]) {
  return `<label>Name<input name="name" required maxlength="120" list="subject-names" value="${html(name)}" placeholder="Choose or enter a name"></label><datalist id="subject-names">${names.map(item => `<option value="${html(item)}"></option>`).join('')}</datalist>`;
}
