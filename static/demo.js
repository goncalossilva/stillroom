// Visitors can try the actual editors and inspect draft conflicts, but cannot save changes.
const credits = document.querySelector('#credits');
document.querySelector('[aria-controls="credits"]').addEventListener('click', () => {
  credits.showModal();
  credits.scrollTop = 0;
});
credits.addEventListener('click', event => {
  if (event.target !== credits) return;
  const box = credits.getBoundingClientRect();
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) credits.close();
});

// Keep normal validation and confirmation dialogs. Stop only the final action.
const directEdits = new Set([
  'photo-exclude', 'photo-date-reset', 'region-unlabel', 'suggestion-confirm', 'suggestion-reject',
  'theme-confirm', 'theme-reject', 'theme-reset', 'match-confirm', 'match-reject', 'split-submit',
]);
const feedback = document.createElement('div');
feedback.className = 'notice demo-feedback';
feedback.setAttribute('role', 'status');
let timer;
function explain(event, message = 'Changes can’t be saved.') {
  event.preventDefault();
  event.stopImmediatePropagation();
  // The rest of the document is inert while an editor is open.
  const root = document.querySelector('dialog[open]') ?? document.body;
  root.append(feedback);
  feedback.textContent = `Read-only demo. ${message}`;
  // A full-height mobile editor can put its Save button right under the notice.
  feedback.style.bottom = '';
  const trigger = event.submitter ?? event.target.closest('button, input');
  if (trigger) {
    const control = trigger.getBoundingClientRect();
    const note = feedback.getBoundingClientRect();
    if (control.bottom > note.top && control.top < note.bottom && control.top > note.height + 16) {
      feedback.style.bottom = `${innerHeight - control.top + 16}px`;
    }
  }
  clearTimeout(timer);
  timer = setTimeout(() => feedback.remove(), 3500);
}

document.addEventListener('submit', event => {
  if (event.target.method !== 'dialog') explain(event);
}, true);
document.addEventListener('click', event => {
  feedback.remove();
  const action = event.target.closest('button[data-action]')?.dataset.action;
  if (action === 'photo-upload') explain(event, 'Uploads are disabled.');
  else if (['frame-sync', 'frame-show', 'discover'].includes(action)) explain(event, 'Frames are simulated.');
  else if (directEdits.has(action) || event.target.matches('input[data-photo-theme]')) explain(event);
}, true);
for (const name of ['dragenter', 'dragover', 'drop']) {
  document.addEventListener(name, event => {
    if (!event.dataTransfer?.types.includes('Files')) return;
    if (name === 'drop' || (name === 'dragenter' && !feedback.isConnected)) {
      return explain(event, 'Uploads are disabled.');
    }
    event.preventDefault();
    event.stopImmediatePropagation();
    event.dataTransfer.dropEffect = 'none';
  }, true);
}
