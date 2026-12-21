import { $, asError, button, find, html, replacementControl, required } from './dom.js';
import { isRecord } from './contracts.js';
import { dialogHref, dialogParams, frameDialogHash, pageHash, photoHref, } from './routing.js';
export const workspace = $('#workspace');
export const modal = required('#modal', HTMLDialogElement);
const header = required('#dialog-head', HTMLTemplateElement);
let dialogTrigger;
let dialogHash;
let noticeTimer;
let updating;
let activeHelp;
// One entry per details view, even when moving between its editors. Opening
// a photo from a frame dialog adds an entry so Back can revisit the frame.
export function linkDialog(params) {
    dialogHash = dialogHref(params);
    if (location.hash === dialogHash)
        return;
    if (location.hash.includes('?'))
        history.replaceState(history.state, '', dialogHash);
    else
        pushDialog(dialogHash);
}
export function pushDialog(hash) {
    history.pushState({ dialog: true }, '', hash);
}
export function dialog(title, content, wide = false) {
    hideHelp();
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
    if (!alreadyOpen)
        modal.showModal();
    modal.scrollTop = 0;
    heading.focus({ preventScroll: true });
}
// A review can replace or disable the control that opened it.
export function closeDialogReturningTo(trigger) {
    dialogTrigger = trigger;
    modal.close();
}
// If an edit removed the page behind the dialog, replace that history entry too.
export function closeDialogTo(hash) {
    const parent = pageHash();
    if (hasDialogEntry()) {
        const replaceParent = () => {
            if (location.hash === parent)
                location.replace(hash);
        };
        window.addEventListener('popstate', replaceParent, { once: true });
    }
    else
        location.replace(hash);
    modal.close();
}
function hasDialogEntry() {
    const entry = history.state;
    return isRecord(entry) && entry['dialog'] === true;
}
export function bindDialogs({ deleting, restoreFocus, onClose, }) {
    // Don't dismiss a drag that started inside a field or the drawing canvas.
    let pressedBackdrop = false;
    modal.addEventListener('pointerdown', event => {
        pressedBackdrop = onBackdrop(event);
    });
    modal.addEventListener('click', event => {
        if (pressedBackdrop && onBackdrop(event) && !deleting())
            modal.close();
        pressedBackdrop = false;
    });
    // Repeated Escape presses can issue a non-cancelable native close request.
    const guardDeletion = (event) => {
        if (deleting() && find('#photo-delete-progress', modal))
            event.preventDefault();
    };
    document.addEventListener('keydown', event => {
        if (event.key !== 'Escape')
            return;
        if (hideHelp(modal.open ? modal : workspace))
            event.preventDefault();
        guardDeletion(event);
    });
    document.addEventListener('pointerdown', event => {
        if (!(event.target instanceof Node) || !activeHelp?.trigger.parentElement?.contains(event.target))
            hideHelp();
    });
    document.addEventListener('visibilitychange', () => {
        if (document.hidden)
            hideHelp();
    });
    window.addEventListener('scroll', positionHelp, true);
    window.addEventListener('resize', positionHelp);
    window.visualViewport?.addEventListener('scroll', positionHelp);
    window.visualViewport?.addEventListener('resize', positionHelp);
    modal.addEventListener('cancel', guardDeletion);
    modal.addEventListener('close', () => {
        // Two quick open/close cycles can queue both close events for the same frame.
        if (modal.open || !dialogTrigger)
            return;
        hideHelp(modal);
        if (dialogHash === location.hash) {
            const parent = dialogParams().has('photo') ? frameDialogHash() : undefined;
            if (hasDialogEntry())
                history.back();
            else if (parent)
                location.replace(parent);
            else
                history.replaceState(null, '', pageHash());
        }
        dialogHash = undefined;
        if (!restoreFocus()) {
            const trigger = dialogTrigger.isConnected && !dialogTrigger.matches('.frame-photo:not([href])')
                ? dialogTrigger
                : replacementControl(dialogTrigger);
            (trigger ?? workspace).focus({ preventScroll: true });
        }
        dialogTrigger = undefined;
        onClose();
    });
}
function onBackdrop(event) {
    if (event.target !== modal)
        return false;
    const rect = modal.getBoundingClientRect();
    return (event.clientX < rect.left ||
        event.clientX >= rect.right ||
        event.clientY < rect.top ||
        event.clientY >= rect.bottom);
}
export function helpButton(id, symbol, label, description, classes = '') {
    const describedBy = description ? ` aria-describedby="tip-${id}"` : '';
    return `<div class="frame-help ${classes}"><button type="button" id="${id}" aria-label="${html(label)}"${describedBy}>${symbol}</button>
    <div role="tooltip" id="tip-${id}" hidden>${html(description ?? label)}</div></div>`;
}
export function bindHelp(root) {
    for (const help of root.querySelectorAll('.frame-help')) {
        const trigger = required('button', HTMLButtonElement, help);
        const tip = $('[role="tooltip"]', help);
        // Switching views can put a different help button under a stationary pointer.
        let hovering = false;
        function show() {
            if (activeHelp?.tip !== tip)
                hideHelp();
            activeHelp = { trigger, tip };
            tip.hidden = false;
            positionHelp();
        }
        function hide() {
            if (activeHelp?.tip === tip)
                hideHelp();
        }
        help.onpointermove = event => {
            if (event.pointerType !== 'mouse' || hovering)
                return;
            hovering = true;
            show();
        };
        help.onpointerleave = event => {
            hovering = false;
            if (event.pointerType === 'mouse' && !trigger.matches(':focus-visible'))
                hide();
        };
        trigger.onfocus = () => {
            if (trigger.matches(':focus-visible'))
                show();
        };
        trigger.onblur = hide;
        trigger.onclick = () => {
            const closed = tip.hidden;
            trigger.focus({ preventScroll: true });
            if (closed)
                show();
            else
                hide();
        };
    }
}
export function hideHelp(root) {
    if (!activeHelp || (root && !root.contains(activeHelp.tip)))
        return false;
    const { tip } = activeHelp;
    const wasVisible = tip.isConnected && !tip.hidden;
    activeHelp = undefined;
    tip.hidden = true;
    return wasVisible;
}
function positionHelp() {
    if (!activeHelp)
        return;
    const { trigger, tip } = activeHelp;
    const help = trigger.parentElement;
    if (!tip.isConnected || !help) {
        hideHelp();
        return;
    }
    if (!help.matches('.date-help'))
        return;
    const anchor = trigger.getBoundingClientRect();
    const origin = help.getBoundingClientRect();
    const bounds = help.closest('dialog')?.getBoundingClientRect();
    const viewport = window.visualViewport;
    const x = viewport?.offsetLeft ?? 0;
    const y = viewport?.offsetTop ?? 0;
    const right = Math.min(x + (viewport?.width ?? document.documentElement.clientWidth), bounds?.right ?? Infinity);
    const bottom = Math.min(y + (viewport?.height ?? document.documentElement.clientHeight), bounds?.bottom ?? Infinity);
    const left = Math.max(x, bounds?.left ?? 0);
    const top = Math.max(y, bounds?.top ?? 0);
    if (anchor.top >= bottom || anchor.bottom <= top || anchor.left >= right || anchor.right <= left) {
        hideHelp();
        return;
    }
    const inset = 12;
    const below = bottom - anchor.bottom - inset;
    const above = anchor.top - top - inset;
    tip.style.setProperty('--help-max-width', `${Math.max(0, right - left - 2 * inset)}px`);
    tip.style.removeProperty('--help-max-height');
    const placeAbove = below < tip.offsetHeight && above > below;
    tip.style.setProperty('--help-max-height', `${Math.max(0, placeAbove ? above : below)}px`);
    const edge = Math.max(left + inset, Math.min(anchor.left - 10, right - tip.offsetWidth - inset));
    tip.style.left = `${edge - origin.left}px`;
    tip.style.top = `${(placeAbove ? anchor.top - tip.offsetHeight : anchor.bottom) - origin.top}px`;
}
export function formErrorMarkup() {
    return '<p class="form-error" role="alert" hidden></p>';
}
export function formEnd(label, photoId) {
    return `${formErrorMarkup()}<div class="form-footer">${photoId == null ? button('Cancel', 'modal-close') : button('Back to photo', 'photo-open', { href: photoHref(photoId) })}<button type="submit" class="button primary">${html(label)}</button></div>`;
}
export function formError(form, error) {
    const message = find('.form-error', form);
    if (!message)
        return;
    message.hidden = !error;
    message.textContent = error || '';
    if (error)
        message.scrollIntoView({ block: 'nearest' });
}
export function bindForm(form, submit) {
    form.addEventListener('submit', event => {
        event.preventDefault();
        formError(form);
        const control = event.submitter instanceof HTMLButtonElement
            ? event.submitter
            : required('button[type="submit"], button:not([type])', HTMLButtonElement, form);
        void run(control, submit, error => formError(form, error.message));
    });
}
export function flash(message, failed = false) {
    const notice = $('#notice');
    window.clearTimeout(noticeTimer);
    notice.classList.toggle('is-error', failed);
    notice.hidden = false;
    notice.textContent = message;
    noticeTimer = window.setTimeout(() => {
        notice.hidden = true;
    }, failed ? 8500 : 4500);
}
export async function run(control, operation, onError = error => flash(error.message, true)) {
    if (control?.disabled)
        return;
    if (control) {
        control.disabled = true;
        control.setAttribute('aria-busy', 'true');
    }
    try {
        await operation();
    }
    catch (error) {
        onError(asError(error));
    }
    finally {
        if (control) {
            control.disabled = false;
            control.removeAttribute('aria-busy');
        }
    }
}
export function isUpdating() {
    return updating !== undefined;
}
export async function updateWorkspace(operation, { wait = false } = {}) {
    while (updating) {
        if (!wait)
            throw new Error('Please wait for the current update to finish.');
        await updating.catch(() => { });
    }
    updating = Promise.resolve().then(operation);
    try {
        await updating;
    }
    finally {
        updating = undefined;
    }
}
