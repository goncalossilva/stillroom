import { uploadPhoto } from './api.js';
import { updateWorkspace, workspace } from './dialogs.js';
import { $, asError, find, html, icon, required } from './dom.js';
export const photoFormats = 'JPEG, PNG, HEIC, HEIF';
const uploads = $('#photo-uploads');
// Leave enough room to scroll the last row or form controls above the notices.
new ResizeObserver(() => {
    const height = uploads.offsetHeight;
    document.documentElement.style.setProperty('--upload-inset', height ? `calc(${height}px + 2rem)` : '');
}).observe(uploads);
export function bindPhotoDrop(available, upload) {
    const overlay = document.createElement('div');
    overlay.id = 'photo-drop';
    overlay.hidden = true;
    overlay.innerHTML = `<h2>Drop photos to upload</h2><p>${photoFormats}</p>`;
    document.body.append(overlay);
    // Chromium exposes dragged thumbnails as files. Don't import our own previews.
    const preview = 'application/x-stillroom-preview';
    document.addEventListener('dragstart', ({ dataTransfer }) => {
        if (dataTransfer?.types.includes('Files'))
            dataTransfer.setData(preview, '1');
    });
    document.addEventListener('dragenter', handleDrag);
    document.addEventListener('dragover', handleDrag);
    document.addEventListener('drop', handleDrag);
    document.addEventListener('dragleave', event => {
        if (!event.relatedTarget)
            overlay.hidden = true;
    });
    function handleDrag(event) {
        const data = event.dataTransfer;
        if (!data?.types.includes('Files'))
            return;
        // Never let a file drop navigate away from an edit, even when uploads are unavailable.
        event.preventDefault();
        const accept = !data.types.includes(preview) && available();
        if (event.type === 'drop') {
            overlay.hidden = true;
            if (accept)
                void upload([...data.files]);
        }
        else {
            overlay.hidden = !accept;
            data.dropEffect = accept ? 'copy' : 'none';
        }
    }
}
// The notification belongs to the batch, not the view that started it. Keep
// failed batches available for review even if another upload starts.
export async function uploadBatch(files, reload) {
    const controller = new AbortController();
    const { signal } = controller;
    const total = files.length;
    const notice = document.createElement('div');
    notice.className = 'notice photo-upload-feedback';
    notice.innerHTML = `<div role="status">
      <p class="upload-title"></p>
      <progress aria-label="Photo upload progress"></progress>
      <p class="upload-counts"></p>
    </div>
    <button type="button" class="icon-button" data-action="photo-upload-cancel" aria-label="Cancel upload" title="Cancel upload">${icon('close')}</button>`;
    const title = $('.upload-title', notice);
    const progress = required('progress', HTMLProgressElement, notice);
    const counts = $('.upload-counts', notice);
    const cancel = $('[data-action="photo-upload-cancel"]', notice);
    const failed = [];
    let added = 0;
    let duplicates = 0;
    let reloadError = '';
    let previous;
    notice.addEventListener('focusin', event => {
        if (event.relatedTarget instanceof HTMLElement && !notice.contains(event.relatedTarget))
            previous = event.relatedTarget;
    });
    cancel.onclick = () => controller.abort();
    progress.max = total;
    uploads.prepend(notice);
    uploads.scrollTop = 0;
    for (const file of files) {
        if (signal.aborted)
            break;
        update();
        try {
            const result = await uploadPhoto(file, signal);
            if (result.status === 'added')
                added++;
            else
                duplicates++;
        }
        catch (error) {
            if (signal.aborted)
                break;
            failed.push({ name: file.name, error: asError(error).message });
        }
    }
    update();
    restoreFocus();
    cancel.remove();
    // An interrupted request may already have committed, and duplicates can improve dates.
    try {
        await updateWorkspace(reload, { wait: true });
    }
    catch (error) {
        reloadError = `Could not reload the library: ${asError(error).message} Reload the page to try again.`;
    }
    progress.remove();
    const errors = failed.length > 0 || !!reloadError;
    if (!signal.aborted)
        title.textContent = errors ? 'Upload finished with errors' : 'Upload complete';
    if (!errors) {
        window.setTimeout(() => notice.remove(), 4500);
        return;
    }
    if (reloadError)
        $('[role="status"]', notice).insertAdjacentHTML('beforeend', `<p class="is-error">${html(reloadError)}</p>`);
    notice.insertAdjacentHTML('beforeend', `<button type="button" class="icon-button" aria-label="Dismiss upload results" title="Dismiss upload results">${icon('close')}</button>`);
    $('.icon-button', notice).onclick = () => {
        restoreFocus();
        notice.remove();
    };
    if (failed.length) {
        $('.is-error', counts).innerHTML = `<button type="button" class="upload-errors" aria-expanded="false"
      aria-label="${failed.length} failed ${failed.length === 1 ? 'file' : 'files'}">${failed.length} failed${icon('chevron')}</button>`;
        notice.insertAdjacentHTML('beforeend', `<ul hidden>${failed.map(file => `<li>${html(file.name)}<p>${html(file.error)}</p></li>`).join('')}</ul>`);
        const toggle = $('.upload-errors', counts);
        const list = $('ul', notice);
        toggle.onclick = () => {
            list.hidden = !list.hidden;
            toggle.setAttribute('aria-expanded', String(!list.hidden));
        };
    }
    function update() {
        const processed = added + duplicates + failed.length;
        progress.value = processed;
        progress.hidden = signal.aborted;
        title.textContent = signal.aborted
            ? 'Upload canceled'
            : processed < total
                ? `Uploading ${processed} of ${total}`
                : 'Updating library…';
        counts.innerHTML = [
            added && `${added} added`,
            duplicates && `${duplicates} ${duplicates === 1 ? 'duplicate' : 'duplicates'}`,
            failed.length && `<span class="is-error">${failed.length} failed</span>`,
        ]
            .filter(Boolean)
            .join(' · ');
    }
    function restoreFocus() {
        if (!notice.contains(document.activeElement))
            return;
        const target = previous?.isConnected ? previous : find('[data-action="photo-upload"]');
        (target ?? workspace).focus({ preventScroll: true });
    }
}
