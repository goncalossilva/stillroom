import { $, asError, button, find, html, replacementControl, required } from './dom.js';
import { isRecord } from './contracts.js';
import {
  dialogHref,
  dialogParams,
  frameDialogHash,
  pageHash,
  photoHref,
  type DialogTarget,
} from './routing.js';

export const workspace = $('#workspace');
export const modal = required('#modal', HTMLDialogElement);
const header = required('#dialog-head', HTMLTemplateElement);
let dialogTrigger: HTMLElement | undefined;
let dialogHash: string | undefined;
let noticeTimer: number | undefined;
let updating: Promise<void> | undefined;

// One entry per details view, even when moving between its editors. Opening
// a photo from a frame dialog adds an entry so Back can revisit the frame.
export function linkDialog(params: DialogTarget) {
  dialogHash = dialogHref(params);
  if (location.hash === dialogHash) return;
  if (location.hash.includes('?')) history.replaceState(history.state, '', dialogHash);
  else pushDialog(dialogHash);
}

export function pushDialog(hash: string) {
  history.pushState({ dialog: true }, '', hash);
}

export function dialog(title: string, content: string, wide = false) {
  const alreadyOpen = modal.open;
  if (!alreadyOpen)
    dialogTrigger = document.activeElement instanceof HTMLElement ? document.activeElement : workspace;
  modal.classList.toggle('wide', wide);
  modal.removeAttribute('aria-describedby');
  const head = document.importNode(header.content, true);
  const heading = $('h2', head);
  heading.textContent = title;
  heading.tabIndex = -1;
  const body = document.createElement('div');
  body.className = 'dialog-body';
  body.innerHTML = content;
  modal.replaceChildren(head, body);
  if (!alreadyOpen) modal.showModal();
  modal.scrollTop = 0;
  heading.focus({ preventScroll: true });
}

// A review can replace or disable the control that opened it.
export function closeDialogReturningTo(trigger: HTMLElement) {
  dialogTrigger = trigger;
  modal.close();
}

// If an edit removed the page behind the dialog, replace that history entry too.
export function closeDialogTo(hash: string) {
  const parent = pageHash();
  if (hasDialogEntry()) {
    const replaceParent = () => {
      if (location.hash === parent) location.replace(hash);
    };
    window.addEventListener('popstate', replaceParent, { once: true });
  } else location.replace(hash);
  modal.close();
}

function hasDialogEntry() {
  const entry: unknown = history.state;
  return isRecord(entry) && entry['dialog'] === true;
}

export function bindDialogs({
  deleting,
  restoreFocus,
  onClose,
}: {
  deleting: () => boolean;
  restoreFocus: () => boolean;
  onClose: () => void;
}) {
  // Don't dismiss a drag that started inside a field or the drawing canvas.
  let pressedBackdrop = false;
  modal.addEventListener('pointerdown', event => {
    pressedBackdrop = onBackdrop(event);
  });
  modal.addEventListener('click', event => {
    if (pressedBackdrop && onBackdrop(event) && !deleting()) modal.close();
    pressedBackdrop = false;
  });
  // Repeated Escape presses can issue a non-cancelable native close request.
  const guardDeletion = (event: Event) => {
    if (deleting() && find('#photo-delete-progress', modal)) event.preventDefault();
  };
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape') guardDeletion(event);
  });
  modal.addEventListener('cancel', guardDeletion);
  modal.addEventListener('close', () => {
    // Two quick open/close cycles can queue both close events for the same frame.
    if (modal.open || !dialogTrigger) return;
    if (dialogHash === location.hash) {
      const parent = dialogParams().has('photo') ? frameDialogHash() : undefined;
      if (hasDialogEntry()) history.back();
      else if (parent) location.replace(parent);
      else history.replaceState(null, '', pageHash());
    }
    dialogHash = undefined;
    if (!restoreFocus()) {
      const trigger =
        dialogTrigger.isConnected && !dialogTrigger.matches('.frame-photo:not([href])')
          ? dialogTrigger
          : replacementControl(dialogTrigger);
      (trigger ?? workspace).focus({ preventScroll: true });
    }
    dialogTrigger = undefined;
    onClose();
  });
}

function onBackdrop(event: MouseEvent) {
  if (event.target !== modal) return false;
  const rect = modal.getBoundingClientRect();
  return (
    event.clientX < rect.left ||
    event.clientX >= rect.right ||
    event.clientY < rect.top ||
    event.clientY >= rect.bottom
  );
}

export function formErrorMarkup() {
  return '<p class="form-error" role="alert" hidden></p>';
}

export function formEnd(label: string, photoId?: string) {
  return `${formErrorMarkup()}<div class="form-footer">${photoId == null ? button('Cancel', 'modal-close') : button('Back to photo', 'photo-open', { href: photoHref(photoId) })}<button type="submit" class="button primary">${html(label)}</button></div>`;
}

export function formError(form: HTMLElement, error?: string) {
  const message = find('.form-error', form);
  if (!message) return;
  message.hidden = !error;
  message.textContent = error || '';
  if (error) message.scrollIntoView({ block: 'nearest' });
}

export function bindForm(form: HTMLFormElement, submit: () => Promise<void>) {
  form.addEventListener('submit', event => {
    event.preventDefault();
    formError(form);
    const control =
      event.submitter instanceof HTMLButtonElement
        ? event.submitter
        : required('button[type="submit"], button:not([type])', HTMLButtonElement, form);
    void run(control, submit, error => formError(form, error.message));
  });
}

export function flash(message: string, failed = false) {
  const notice = $('#notice');
  window.clearTimeout(noticeTimer);
  notice.classList.toggle('is-error', failed);
  notice.hidden = false;
  notice.textContent = message;
  noticeTimer = window.setTimeout(
    () => {
      notice.hidden = true;
    },
    failed ? 8500 : 4500,
  );
}

export async function run(
  control: HTMLButtonElement | HTMLInputElement | null,
  operation: () => Promise<void>,
  onError: (error: Error) => void = error => flash(error.message, true),
) {
  if (control?.disabled) return;
  if (control) {
    control.disabled = true;
    control.setAttribute('aria-busy', 'true');
  }
  try {
    await operation();
  } catch (error) {
    onError(asError(error));
  } finally {
    if (control) {
      control.disabled = false;
      control.removeAttribute('aria-busy');
    }
  }
}

export function isUpdating() {
  return updating !== undefined;
}

export async function updateWorkspace(operation: () => Promise<void>, { wait = false } = {}) {
  while (updating) {
    if (!wait) throw new Error('Please wait for the current update to finish.');
    await updating.catch(() => {});
  }
  updating = Promise.resolve().then(operation);
  try {
    await updating;
  } finally {
    updating = undefined;
  }
}
