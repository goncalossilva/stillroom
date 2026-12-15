import { ApiError, editSubject, getMatches, getSubject, getSubjects } from './api.js';
import type { Assignment, PairChoice, SubjectCommand } from './api.js';
import {
  isRecord,
  type Appearance,
  type Group,
  type Kind,
  type MatchPair,
  type SubjectDetail,
} from './contracts.js';
import {
  bindForm,
  dialog,
  flash,
  formEnd,
  formError,
  formErrorMarkup,
  linkDialog,
  modal,
  run,
  updateWorkspace,
  workspace,
} from './dialogs.js';
import {
  $,
  asError,
  button,
  empty,
  find,
  html,
  icon,
  kindLabel,
  link,
  loadingSkeleton,
  photoCount,
  required,
  skeletonPortrait,
  value,
} from './dom.js';
import { exampleHint, media, nameInput, portraitImage, sameName, subjectUrl } from './portraits.js';
import { pageHash, route } from './routing.js';

type GroupPair = [Group, Group];
type PairOp = PairChoice['op'];
type NamedGroup = Group & { name: string };
type SubjectsView = { groups: Group[] } & (
  | { group: Group; detail: SubjectDetail }
  | { group: undefined; detail: undefined }
);

export function createSubjects({
  render,
  openLinkedDialog,
  readState,
}: {
  render: () => void;
  openLinkedDialog: () => void;
  readState: () => Promise<void>;
}) {
  // Background refreshes reuse the gallery root; revisiting Subjects gets a new one.
  const skippedRecommendations = new WeakMap<HTMLElement, Set<string>>();
  const subjectDialogs = new WeakMap<HTMLElement, (params: URLSearchParams) => boolean>();
  const splitRoutes = new WeakMap<HTMLElement, () => void>();
  let singlesOpen: boolean | undefined;
  let preferCrops: boolean | undefined;

  return { loadSubjects, fetchSubjects, showSubjects, openLinkedSubject, syncSplitRoute };

  function syncSplitRoute() {
    const root = find('.subjects', workspace);
    if (root) splitRoutes.get(root)?.();
  }

  function openLinkedSubject(params: URLSearchParams) {
    const root = find('.subjects', workspace);
    return root ? subjectDialogs.get(root)?.(params) : undefined;
  }

  async function loadSubjects(root: HTMLElement) {
    const loading = root.firstElementChild;
    if (!loading) return;
    // Wait for this view's current members before resolving a shared review.
    subjectDialogs.set(root, () => {
      root.dataset['openLink'] = 'true';
      return true;
    });
    try {
      const subjects = await fetchSubjects();
      if (!loading.isConnected) return;
      showSubjects(root, subjects);
    } catch (error) {
      if (!loading.isConnected) return;
      const current = route();
      root.innerHTML = empty(
        'Could not open subjects',
        html(asError(error).message),
        current.main === 'subjects' && current.subjectId
          ? link('All subjects', '#subjects')
          : button('Try again', 'subjects-retry'),
      );
    }
  }

  async function fetchSubjects(): Promise<SubjectsView> {
    const current = route();
    const id =
      current.main === 'subjects' && current.subjectId ? decodeURIComponent(current.subjectId) : undefined;
    const [groups, detail] = await Promise.all([getSubjects(), id ? getSubject(id) : undefined]);
    if (!detail) return { groups, group: undefined, detail: undefined };
    const group = groups.find(g => g.key === detail.key);
    if (!group || group.count !== detail.members.length)
      throw new Error('This group changed. Open it again from Subjects.');
    return { groups, group, detail };
  }

  function showSubjects(root: HTMLElement, { groups, group, detail }: SubjectsView) {
    subjectDialogs.delete(root);
    splitRoutes.delete(root);
    if (!groups.length) {
      root.innerHTML = empty(
        'No subjects yet',
        'People and cats will appear here as photos are analyzed.',
        link('Go to photos', '#photos', 'arrow'),
      );
    } else if (detail) {
      showSubject(root, groups, group, detail);
    } else {
      showSubjectGallery(root, groups);
    }
    if (root.dataset['openLink']) {
      delete root.dataset['openLink'];
      openLinkedDialog();
    }
  }

  function showSubjectGallery(root: HTMLElement, groups: Group[]) {
    const skipped = skippedRecommendations.get(root) ?? new Set<string>();
    const pairs = recommendedMerges(groups).filter(pair => !skipped.has(pairKey(pair)));
    const current = find('.recommended-merge', root)?.dataset['pair'];
    const expanded = root.querySelector('details')?.open ?? singlesOpen;
    const compact = { compact: true };
    root.innerHTML = `${
      pairs.length
        ? `<section class="recommended-merge" aria-labelledby="recommended-merge-title">
      <div class="recommended-pair" aria-live="polite" aria-atomic="true"></div>
      <div class="actions">${button('Merge', 'recommended-merge', { ...compact, primary: true })}
        ${button('Separate', 'recommended-separate', compact)}
        ${button('Skip', 'recommended-skip', compact)}</div>
      ${pairs.length > 1 ? button(`Review all ${pairs.length} pairs`, 'recommended-all', { plain: true }) : ''}
    </section>`
        : ''
    }${subjectGallery(groups)}`;
    const singles = root.querySelector('details');
    if (singles) {
      if (expanded !== undefined) singles.open = expanded;
      singles.ontoggle = () => {
        singlesOpen = singles.open;
      };
    }
    const select = find('[data-action="singles-select"]', root);
    if (select) select.onclick = () => selectSingles(root, groups);
    const first = pairs[0];
    if (!first) return;

    const card = $('.recommended-merge', root);
    const preview = $('.recommended-pair', card);
    let index = Math.max(
      0,
      pairs.findIndex(pair => pairKey(pair) === current),
    );
    const currentPair = () => pairs[index] ?? first;
    const showPair = () => {
      const pair = currentPair();
      card.dataset['pair'] = pairKey(pair);
      preview.innerHTML = `<div><p class="caption">Suggested merge${pairs.length > 1 ? ` · ${index + 1} of ${pairs.length}` : ''}</p>
        <h2 id="recommended-merge-title">${matchQuestion(pair[0])}</h2></div>
        <div class="recommended-portraits">${pair.map(group => `<div>${portraitImage(group.cover)}<p class="help">${appearances(group.count)}</p></div>`).join('')}</div>`;
    };
    showPair();
    const all = find('[data-action="recommended-all"]', card);
    if (all)
      all.onclick = () => {
        all.focus({ preventScroll: true });
        void reviewPairs();
      };
    subjectDialogs.set(root, params => {
      if (params.has('review')) {
        void reviewPairs();
        return true;
      }
      // Never open whichever pair happens to occupy an old recommendation's rank.
      const op = params.has('separate') ? 'separate' : 'merge';
      const selected = pairs.findIndex(
        ([a, b]) => a.cover.id === params.get(op) && b.cover.id === params.get('with'),
      );
      const pair = pairs[selected];
      if (!pair || !card.isConnected) return false;
      index = selected;
      showPair();
      void reviewRecommendation(card, pair, op);
      return true;
    });
    $('[data-action="recommended-skip"]', card).onclick = () => {
      if (pairs.length > 1) {
        index = (index + 1) % pairs.length;
        showPair();
        return;
      }
      skipped.add(pairKey(currentPair()));
      skippedRecommendations.set(root, skipped);
      card.remove();
      workspace.focus({ preventScroll: true });
    };
    const operations: PairOp[] = ['merge', 'separate'];
    for (const op of operations) {
      const control = $(`[data-action="recommended-${op}"]`, card);
      control.onclick = () => {
        control.focus({ preventScroll: true });
        void reviewRecommendation(card, currentPair(), op);
      };
    }
  }

  async function reviewPairs() {
    linkDialog('review');
    const title = 'Suggested merges';
    const placeholder = `<div><div class="skeleton-copy"></div><div class="merge-review">${skeletonPortrait}</div></div>`;
    dialog(title, loadingSkeleton('Loading suggestions…', 'recommended-review', placeholder.repeat(4)), true);
    const loading = $('.dialog-body', modal);
    try {
      const pairs = await getMatches();
      if (modal.open && loading.isConnected) showPairReview(title, pairs);
    } catch (error) {
      if (!modal.open || !loading.isConnected) return;
      loading.innerHTML = `<p class="alert" role="alert">${html(asError(error).message)}</p>${button('Try again', 'review-retry', { plain: true })}`;
      $('button', loading).onclick = () => {
        void reviewPairs();
      };
    }
  }

  function showPairReview(title: string, pairs: MatchPair[], previous?: Map<string, PairChoice>) {
    if (!pairs.length) {
      dialog(title, `<p>${previous ? 'Nothing was saved. ' : ''}There are no more pairs to review.</p>`);
      return;
    }
    dialog(
      title,
      `<form class="pair-review">
      <p class="help">Mark pairs to save. Select again to clear.</p>
      ${pairs
        .map(
          (pair, i) => `<section class="review-pair" aria-labelledby="pair-${i}">
        <div class="section-head"><h3 id="pair-${i}">${i + 1}. ${matchQuestion(pair[0])}</h3>
          <div class="actions" role="group" aria-labelledby="pair-${i}">
            ${['Merge', 'Separate'].map(label => `<button type="button" class="button compact" value="${label.toLowerCase()}" aria-pressed="false">${label}</button>`).join('')}
          </div></div>
        <div class="recommended-review">${pair
          .map(
            ({ members }, side) => `<div>
          ${pair.some(g => g.members.length > 1) ? `<p class="help">${appearances(members.length)}</p>` : ''}
          <div class="merge-review${members.length < pair[side === 0 ? 1 : 0].members.length ? ' shorter' : ''}">${members.map(reviewPortrait).join('')}</div>
        </div>`,
          )
          .join('')}</div>
      </section>`,
        )
        .join('')}
      <div class="review-footer">${formErrorMarkup()}<div class="spread"><span role="status" class="help"></span>
        <button type="submit" class="button primary">Save choices</button></div></div>
    </form>`,
      true,
    );
    const form = required('.pair-review', HTMLFormElement, modal);
    const submit = required('button[type="submit"]', HTMLButtonElement, form);
    const choices = new Map<string, PairChoice>();
    const sync = () => {
      const merges = [...choices.values()].filter(pair => pair.op === 'merge').length;
      $('[role="status"]', form).textContent = choices.size
        ? `${merges} to merge · ${choices.size - merges} to separate`
        : 'No pairs marked';
      submit.disabled = !choices.size || choices.size > 100;
      formError(form, choices.size > 100 ? 'Save up to 100 pairs at a time.' : '');
    };
    form.querySelectorAll('.review-pair').forEach((section, i) => {
      const groups = pairs[i];
      if (!groups) return;
      const pair = pairFields(...groups);
      // Preserve choices across a rerank only for the exact groups that were reviewed.
      const key = JSON.stringify(pair);
      const controls = section.querySelectorAll('button');
      const choose = (op: PairOp | null) => {
        if (op) choices.set(key, { ...pair, op });
        else choices.delete(key);
        for (const control of controls) control.setAttribute('aria-pressed', String(control.value === op));
      };
      const saved = previous?.get(key);
      if (saved) choose(saved.op);
      for (const control of controls) {
        const op = control.value;
        if (op !== 'merge' && op !== 'separate') continue;
        control.onclick = () => {
          if (submit.hasAttribute('aria-busy')) return;
          choose(choices.get(key)?.op === op ? null : op);
          sync();
        };
      }
    });
    sync();
    if (previous) formError(form, 'Suggestions changed. Nothing was saved. Check your choices.');
    bindForm(form, async () => {
      try {
        await saveSubjects({ op: 'review', pairs: [...choices.values()] }, 'Review saved.');
      } catch (error) {
        if (!(error instanceof ApiError) || error.status !== 409) throw error;
        const current = await getMatches();
        if (modal.open && form.isConnected) showPairReview(title, current, choices);
      }
    });
  }

  async function reviewRecommendation(card: HTMLElement, [group, target]: GroupPair, op: PairOp) {
    linkDialog({ [op]: group.cover.id, with: target.cover.id });
    const title = matchQuestion(group);
    const separate = op === 'separate';
    function changed() {
      modal.close();
      render();
      flash('The groups changed. Please review the latest suggestions.');
    }
    const columns = [group, target].map(
      ({ count }) => `<div><div class="skeleton-copy"></div>
      <div class="merge-review">${skeletonPortrait.repeat(Math.min(count, 6))}</div></div>`,
    );
    dialog(title, loadingSkeleton('Loading appearances…', 'recommended-review', columns.join('')), true);
    const loading = $('.dialog-body', modal);
    try {
      const [source, other] = await Promise.all([getSubject(group.cover.id), getSubject(target.cover.id)]);
      if (!modal.open || !loading.isConnected) return;
      if (
        !card.isConnected ||
        source.key !== group.key ||
        other.key !== target.key ||
        source.members.length !== group.count ||
        other.members.length !== target.count
      )
        return changed();

      dialog(
        title,
        `<form>
        <div class="section-head"><p>${separate ? 'Keep these groups separate?' : 'Merge these two groups?'}</p>${formEnd(separate ? 'Separate' : 'Merge')}</div>
        <div class="recommended-review">${[source, other]
          .map(
            ({ members }, i) => `<section aria-labelledby="recommended-group-${i}">
          <h3 id="recommended-group-${i}">Group ${i + 1}</h3><p class="help">${appearances(members.length)}</p>
          <div class="merge-review">${members.map(reviewPortrait).join('')}</div>
        </section>`,
          )
          .join('')}</div></form>`,
        true,
      );
      const form = required('.dialog-body form', HTMLFormElement, modal);
      // Submit precisely what was reviewed; the server rejects changes made since then.
      const fields = pairFields(source, other);
      bindForm(form, async () => {
        try {
          await saveSubjects(
            { op, ...fields, recommended: true },
            separate ? 'Subjects kept separate.' : 'Subjects merged.',
          );
        } catch (error) {
          if (!(error instanceof ApiError) || error.status !== 409) throw error;
          if (modal.open && form.isConnected) changed();
        }
      });
    } catch (error) {
      if (!modal.open || !loading.isConnected) return;
      if (error instanceof ApiError && error.status === 404) return changed();
      modal.close();
      flash(asError(error).message, true);
    }
  }

  function selectSingles(root: HTMLElement, groups: Group[], previous: Group[] = []) {
    const section = $('.singles', root);
    const select = $('[data-action="singles-select"]', section);
    const list = required('details', HTMLDetailsElement, section);
    const names = groups.filter(hasName).sort((a, b) => a.name.localeCompare(b.name));
    const singles = groups.filter(g => !g.name && g.count === 1);
    list.open = true;
    list.hidden = true;
    const picker = document.createElement('div');
    picker.className = 'single-selection';
    picker.innerHTML = `<div class="photo-toolbar spread"><span role="status" class="muted"></span>
      <div class="actions">${button('Cancel', 'singles-cancel', { plain: true })}
        ${button('Assign name', 'singles-assign', { primary: true, compact: true })}</div></div>
      <div class="subject-grid">${singles
        .map(
          ({ cover, kind }, i) => `<div class="photo-tile photo-choice">
        ${reviewPortrait(cover)}<input type="checkbox" aria-label="Select ${kindLabel(kind).toLowerCase()} ${i + 1}" value="${html(cover.id)}">
        <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`,
        )
        .join('')}</div>`;
    section.append(picker);
    const boxes = picker.querySelectorAll('input');
    const options = singles.flatMap((group, i) => {
      const box = boxes[i];
      return box ? [{ group, box }] : [];
    });
    const assign = required('[data-action="singles-assign"]', HTMLButtonElement, picker);
    const selected = () => options.flatMap(({ group, box }) => (box.checked ? [group] : []));
    const sync = () => {
      const choices = selected();
      const first = choices[0];
      const photos = new Set(choices.map(g => g.cover.photo_id));
      for (const {
        group: { kind, cover },
        box,
      } of options) {
        box.disabled =
          !!first &&
          !box.checked &&
          (first.kind !== kind || photos.has(cover.photo_id) || choices.length >= 1000);
      }
      $('[role="status"]', picker).textContent = choices.length
        ? `${choices.length} selected`
        : 'Choose one subject';
      assign.disabled = !choices.length;
    };
    // A retry can move a body crop to a face without changing the appearance ID.
    const reviewed = new Set(previous.map(g => JSON.stringify(g.cover)));
    for (const { group, box } of options) box.checked = reviewed.has(JSON.stringify(group.cover));
    picker.onchange = sync;
    $('[data-action="singles-cancel"]', picker).onclick = () => {
      picker.remove();
      list.hidden = false;
      select.focus();
    };
    assign.onclick = () => {
      assign.focus({ preventScroll: true });
      const choices = selected();
      const first = choices[0];
      if (!first) return;
      assignName(
        root,
        choices,
        names.filter(g => g.kind === first.kind),
        conflicts => {
          for (const box of boxes) if (conflicts.has(box.value)) box.checked = false;
          sync();
          modal.close();
        },
      );
    };
    sync();
    if (!previous.length) {
      picker.scrollIntoView({ block: 'start' });
      boxes[0]?.focus({ preventScroll: true });
    }
  }

  function assignName(
    root: HTMLElement,
    choices: Group[],
    names: NamedGroup[],
    deselect: (conflicts: Set<string>) => void,
  ) {
    const covers = choices.map(g => g.cover);
    dialog(
      `Name ${appearances(covers.length)}`,
      `<form class="stack assign-name">
      ${nameInput(
        '',
        names.map(g => g.name),
      )}
      <div class="merge-review">${covers.map(reviewPortrait).join('')}</div>
      ${formEnd('Assign name')}</form>`,
    );
    const form = required('.dialog-body form', HTMLFormElement, modal);
    const input = required('input[name="name"]', HTMLInputElement, form);
    input.focus();
    const portraits = $('.merge-review', form);
    input.oninput = () => {
      formError(form);
      for (const tile of portraits.querySelectorAll('.conflict')) tile.classList.remove('conflict');
    };
    bindForm(form, async () => {
      const name = value(form, 'name');
      const group = names.find(g => sameName(g.name, name));
      const assign = (destination: Assignment) =>
        saveSubjects(
          {
            op: 'assign',
            ids: appearanceIds(covers),
            boxes: covers.map(r => [r.x, r.y, r.w, r.h]),
            ...destination,
          },
          `Name assigned to ${appearances(covers.length)}.`,
        );
      input.readOnly = true;
      try {
        if (!group) {
          await assign({ name });
          return;
        }
        const detail = await getSubject(group.cover.id);
        if (!modal.open || !form.isConnected) return;
        if (detail.key === group.key && detail.members.length === group.count) {
          const photos = new Set(detail.members.map(r => r.photo_id));
          const conflicts = covers.filter(r => photos.has(r.photo_id));
          if (conflicts.length) {
            covers.forEach((r, i) =>
              portraits.children[i]?.classList.toggle('conflict', photos.has(r.photo_id)),
            );
            $('.conflict', portraits).scrollIntoView({ block: 'nearest' });
            formError(form, `${group.name} is already named in ${photoCount(conflicts.length)}. `);
            const error = $('.form-error', form);
            error.insertAdjacentHTML(
              'beforeend',
              button('Deselect marked', 'singles-deselect', { plain: true }),
            );
            $('button', error).onclick = () => deselect(new Set(appearanceIds(conflicts)));
            return;
          }
          await assign({ target: group.key, target_ids: appearanceIds(detail.members) });
          return;
        }
      } catch (error) {
        if (!(error instanceof ApiError) || (error.status !== 409 && error.status !== 404)) throw error;
      } finally {
        input.readOnly = false;
      }
      const current = await fetchSubjects();
      if (!root.isConnected || !modal.open || !form.isConnected) return;
      showSubjects(root, current);
      if (find('.singles', root)) selectSingles(root, current.groups, choices);
      modal.close();
      flash('Appearances changed. Nothing was saved. Check your selection.', true);
    });
  }

  function showSubject(root: HTMLElement, groups: Group[], group: Group, detail: SubjectDetail) {
    const { members, suggestions } = detail;
    let crops = preferCrops ?? !group.name;
    const others = groups.filter(g => g.kind === group.kind && g.key !== group.key);
    const hint = group.name
      ? exampleHint(group.kind, group.examples)
      : members.length > 1
        ? 'Check the group before naming it. Split off any appearances that don’t belong.'
        : members[0]?.recognizable === false
          ? 'This appearance can be named but won’t help suggest matches.'
          : '';
    const plain = { plain: true };
    const primary = { compact: true, primary: true };
    root.innerHTML = `<a class="subjects-back" href="#subjects">${icon('arrow')} All subjects</a>
      <div class="subject-head"><div><h1>${html(subjectTitle(group))}</h1><p class="help">${photoCount(group.photos)}${hint ? ` · ${hint}` : ''}</p></div>
        <div class="actions">${group.name ? button('Rename', 'subject-name', plain) : button('Name subject', 'subject-name', primary)}
          ${others.length ? button('Merge', 'subject-merge', plain) : ''}
          ${members.length > 1 ? button('Split', 'subject-split', plain) : ''}</div>
      </div>
      ${
        suggestions.length
          ? `<section class="matches" aria-labelledby="suggested-matches-title"><div class="section-head"><h2 id="suggested-matches-title">Suggested matches (${suggestions.length})</h2><div class="actions">
        ${button('Select all', 'match-all', plain)}${button('Reject', 'match-reject', { compact: true })}${button('Confirm', 'match-confirm', primary)}</div></div>
        ${appearanceGrid(suggestions, true, 'matches')}</section>`
          : ''
      }
      <section class="members"><div class="section-head"><h2>${group.name ? 'Confirmed' : 'Appearances'}</h2>
        ${button(crops ? 'Show photos' : 'Show crops', 'subject-toggle', plain)}</div>${appearanceGrid(members, crops)}</section>`;

    const name = () => nameSubject(group, others, detail);
    const merge = (target?: string | null) => mergeSubject(group, others, detail, target);
    const drawMembers = (selected?: ReadonlySet<string>) => {
      $('.members .appearance-grid', root).outerHTML = appearanceGrid(members, crops, selected);
    };
    const toggle = required('[data-action="subject-toggle"]', HTMLButtonElement, root);
    const split = members.length > 1 ? splitSubject(root, detail, toggle, drawMembers) : undefined;
    $('[data-action="subject-name"]', root).onclick = name;
    if (others.length) $('[data-action="subject-merge"]', root).onclick = () => merge();
    subjectDialogs.set(root, params => {
      if (params.has('name')) name();
      else if (params.has('split') && split) split();
      else if (params.has('merge') && others.length) merge(params.get('merge'));
      else return false;
      return true;
    });
    toggle.onclick = () => {
      crops = !crops;
      preferCrops = crops;
      toggle.textContent = crops ? 'Show photos' : 'Show crops';
      if (root.classList.contains('split-selection')) drawMembers(new Set(checkedAppearances(root)));
      else drawMembers();
    };
    if (suggestions.length) reviewMatches($('.matches', root), detail.key);
  }

  function reviewMatches(section: HTMLElement, key: string) {
    const all = $('[data-action="match-all"]', section);
    const confirm = required('[data-action="match-confirm"]', HTMLButtonElement, section);
    const reject = required('[data-action="match-reject"]', HTMLButtonElement, section);
    const boxes = [...section.querySelectorAll('input')];
    const selected = () => boxes.filter(box => box.checked).map(box => box.value);
    function sync() {
      const count = selected().length;
      all.textContent = count === boxes.length ? 'Clear' : 'Select all';
      confirm.hidden = reject.hidden = !count;
      confirm.textContent = count ? `Confirm ${count}` : 'Confirm';
      reject.textContent = count ? `Reject ${count}` : 'Reject';
    }
    section.onchange = sync;
    all.onclick = () => {
      const checked = selected().length !== boxes.length;
      for (const box of boxes) box.checked = checked;
      sync();
    };
    confirm.onclick = () => {
      void run(confirm, () => saveSubjects({ op: 'confirm', key, ids: selected() }, 'Matches confirmed.'));
    };
    reject.onclick = () => {
      void run(reject, () => saveSubjects({ op: 'reject', key, ids: selected() }, 'Matches rejected.'));
    };
    sync();
  }

  function nameSubject(group: Group, others: Group[], detail: SubjectDetail) {
    linkDialog('name');
    const impact = group.name
      ? 'This also updates calendar rules that use this name.'
      : `This confirms the name for ${appearances(group.count)}.`;
    dialog(
      group.name ? `Rename ${group.name}` : `Name this ${kindLabel(group.kind).toLowerCase()}`,
      `<form class="stack">
      <p>${impact}</p>${nameInput(
        group.name,
        others.filter(hasName).map(g => g.name),
      )}
      ${formEnd(group.name ? 'Rename' : 'Confirm name')}</form>`,
    );
    const form = required('.dialog-body form', HTMLFormElement, modal);
    const input = required('input[name="name"]', HTMLInputElement, form);
    input.focus();
    input.select();
    bindForm(form, () => {
      const name = value(form, 'name');
      const target = others.find(g => g.name && sameName(g.name, name));
      return target
        ? confirmMerge(form, group, target, detail)
        : saveSubjects(
            { op: 'name', key: detail.key, ids: appearanceIds(detail.members), name },
            'Name saved.',
          );
    });
  }

  function mergeSubject(group: Group, others: Group[], detail: SubjectDetail, linkedTarget?: string | null) {
    const target = others.find(g => g.cover.id === linkedTarget);
    if (target) {
      linkDialog({ merge: target.cover.id });
      dialog(
        'Merge subjects?',
        loadingSkeleton(
          'Loading appearances…',
          'stack',
          `<div class="merge-pair">${skeletonPortrait.repeat(2)}</div>`,
        ),
      );
      const body = $('.dialog-body', modal);
      void run(
        null,
        () => confirmMerge(body, group, target, detail),
        error => {
          if (modal.open && body.isConnected)
            body.innerHTML = `<p class="alert" role="alert">${html(asError(error).message)}</p>`;
        },
      );
      return;
    }
    linkDialog('merge');
    const title = `Merge ${group.name || subjectTitle(group).toLowerCase()} with…`;
    dialog(
      title,
      `<div class="subjects merge-picker">${formErrorMarkup()}${subjectGallery(others, true, detail.likely_matches)}</div>`,
      true,
    );
    $('.dialog-head h2', modal).innerHTML =
      `<span class="merge-source" aria-hidden="true">${portraitImage(group.cover)}</span>
      <span class="merge-source-title" title="${html(title)}">${html(title)}</span>`;
    const picker = $('.merge-picker', modal);
    if (linkedTarget) formError(picker, 'This match is no longer available.');
    picker.onclick = event => {
      if (!(event.target instanceof Element)) return;
      const control = event.target.closest('[data-merge]');
      if (control instanceof HTMLButtonElement) mergeSubject(group, others, detail, control.dataset['merge']);
    };
  }

  async function confirmMerge(source: HTMLElement, group: Group, target: Group, detail: SubjectDetail) {
    const other = await getSubject(target.cover.id);
    if (!source.isConnected || !modal.open) return;
    if (other.key !== target.key || other.members.length !== target.count)
      throw new Error('This group changed. Open it again from Subjects.');
    linkDialog({ merge: target.cover.id });
    const name = target.name || group.name;
    const message =
      group.name && target.name
        ? `Merge ${html(group.name)} into ${html(name)} across photos and calendar rules.`
        : name
          ? `Confirm ${html(name)} for ${appearances(group.name ? target.count : group.count)}.`
          : 'Keep these appearances together as one unnamed subject.';
    dialog(
      'Merge subjects?',
      `<form class="stack"><div class="merge-pair">${reviewPortrait(group.cover)}${icon('arrow')}${reviewPortrait(target.cover)}</div><p>${message}</p>
      ${!target.name && target.count > 1 ? `<div class="merge-review">${other.members.map(reviewPortrait).join('')}</div>` : ''}${formEnd('Merge')}</form>`,
    );
    bindForm(required('.dialog-body form', HTMLFormElement, modal), () =>
      saveSubjects({ op: 'merge', ...pairFields(detail, other) }, 'Subjects merged.'),
    );
  }

  function splitSubject(
    root: HTMLElement,
    { key, members }: SubjectDetail,
    toggle: HTMLButtonElement,
    drawMembers: (selected?: ReadonlySet<string>) => void,
  ) {
    const section = $('.members', root);
    const heading = $('h2', section);
    const title = heading.textContent;
    const trigger = $('[data-action="subject-split"]', root);
    let splitHash: string | undefined;
    $('.appearance-grid', section).insertAdjacentHTML(
      'beforebegin',
      `<div id="subject-split-help" class="split-help help" hidden><p>Select the appearances that belong together in a new, unnamed subject.</p>
        ${members.some(item => item.body_only) ? '<p>If you split off an appearance without a detected face, its label is removed and it leaves Subjects.</p>' : ''}</div>
      <div class="split-toolbar photo-toolbar" hidden><div class="spread"><span role="status" class="muted"></span>
        <div class="actions">${button('Cancel', 'split-cancel', { plain: true })}
          ${button('Split off', 'split-submit', { primary: true, compact: true })}</div></div>${formErrorMarkup()}</div>`,
    );
    const help = $('.split-help', section);
    const toolbar = $('.split-toolbar', section);
    const status = $('[role="status"]', toolbar);
    const cancel = required('[data-action="split-cancel"]', HTMLButtonElement, toolbar);
    const submit = required('[data-action="split-submit"]', HTMLButtonElement, toolbar);
    const canSplit = (count: number) => count > 0 && count < members.length;
    const sync = () => {
      const count = checkedAppearances(root).length;
      submit.disabled = !canSplit(count) || submit.hasAttribute('aria-busy');
      submit.textContent = count ? `Split off ${count}` : 'Split off';
      status.textContent = count === members.length ? 'Leave at least one appearance.' : `${count} selected`;
    };
    const leave = () => {
      if (!splitHash || location.hash === splitHash) return;
      const restoreFocus = location.hash === pageHash(splitHash);
      splitHash = undefined;
      root.classList.remove('split-selection');
      heading.textContent = title;
      heading.removeAttribute('aria-describedby');
      heading.removeAttribute('tabindex');
      help.hidden = toolbar.hidden = true;
      drawMembers();
      if (restoreFocus) trigger.focus();
    };
    const dismiss = () => {
      if (submit.hasAttribute('aria-busy')) return;
      const entry: unknown = history.state;
      if (isRecord(entry) && entry['split'] === true) history.back();
      else {
        history.replaceState(null, '', pageHash());
        leave();
      }
    };
    const open = () => {
      if (splitHash) return;
      splitHash = `${pageHash()}?split`;
      if (!location.hash.includes('?')) history.pushState({ split: true }, '', splitHash);
      else if (location.hash !== splitHash) history.replaceState(history.state, '', splitHash);
      root.classList.add('split-selection');
      heading.textContent = 'Split subject';
      heading.setAttribute('aria-describedby', help.id);
      heading.tabIndex = -1;
      help.hidden = toolbar.hidden = false;
      formError(toolbar);
      drawMembers(new Set());
      sync();
      heading.focus();
    };
    splitRoutes.set(root, leave);
    trigger.onclick = open;
    cancel.onclick = dismiss;
    root.onkeydown = event => {
      if (!splitHash || modal.open || event.key !== 'Escape') return;
      event.preventDefault();
      dismiss();
    };
    section.onchange = () => {
      formError(toolbar);
      sync();
    };
    submit.onclick = () => {
      const ids = checkedAppearances(root);
      if (!canSplit(ids.length)) return;
      const selected = new Set(ids);
      const next = members.find(item => selected.has(item.id) && !item.body_only);
      const remaining = members.find(item => !selected.has(item.id));
      if (!remaining) return;
      const anchor = route().subjectId;
      const reanchor =
        anchor && selected.has(decodeURIComponent(anchor)) ? subjectUrl(remaining.id) : undefined;
      const grid = $('.appearance-grid', section);
      formError(toolbar);
      void run(
        submit,
        async () => {
          grid.inert = toggle.disabled = cancel.disabled = true;
          try {
            await saveSubjects(
              { op: 'split', key, ids, member_ids: appearanceIds(members) },
              next ? 'New subject created.' : 'Removed from Subjects.',
              () => {
                if (grid.isConnected) finishSplit(subjectUrl((next ?? remaining).id), reanchor);
              },
            );
          } finally {
            grid.inert = toggle.disabled = cancel.disabled = false;
          }
        },
        error => formError(toolbar, error.message),
      ).finally(() => {
        sync();
        if (document.activeElement === document.body && find('.form-error:not([hidden])', toolbar))
          submit.focus({ preventScroll: true });
      });
    };
    return open;
  }

  function finishSplit(destination: string, survivingParent?: string) {
    const parent = pageHash();
    const entry: unknown = history.state;
    if (survivingParent && isRecord(entry) && entry['split'] === true) {
      // Only a locally opened Split has a parent entry we can reanchor.
      const staysOnSource = destination === survivingParent;
      // Body-only splits don't open a new group. Keep Forward out of selection mode.
      if (staysOnSource) history.replaceState(null, '', destination);
      window.addEventListener(
        'popstate',
        () => {
          if (location.hash !== parent) return;
          if (staysOnSource) location.replace(survivingParent);
          else {
            history.replaceState(history.state, '', survivingParent);
            location.hash = destination;
          }
        },
        { once: true },
      );
      history.back();
      return;
    }
    // Replace the selection entry so Back does not reopen a completed split.
    location.replace(destination);
    if (parent === destination) {
      window.scrollTo(0, 0);
      render();
      workspace.focus({ preventScroll: true });
    }
  }

  function saveSubjects(command: SubjectCommand, message: string, follow?: () => void) {
    return updateWorkspace(async () => {
      const hashBefore = location.hash;
      const routeBefore = pageHash(hashBefore);
      const body = find('.dialog-body', modal);
      await editSubject(command);
      try {
        await readState();
        if (pageHash() !== routeBefore) return;
        if (command.op === 'assign') {
          const root = find('.subjects', workspace);
          const subjects = await fetchSubjects();
          if (root?.isConnected) showSubjects(root, subjects);
        } else if (!follow || location.hash !== hashBefore) render();
        flash(message);
      } catch (error) {
        flash(`${message} Could not reload subjects: ${asError(error).message}`, true);
      } finally {
        if (location.hash === hashBefore) follow?.();
        if (modal.open && body?.isConnected) modal.close();
      }
    });
  }
}

export function subjectsSkeleton(subjectId?: string) {
  if (subjectId)
    return loadingSkeleton(
      'Loading subject…',
      'subject-detail',
      `
    <div class="subject-head"><div class="skeleton-copy"></div><div class="actions"><span class="skeleton-line"></span></div></div>
    <div class="section-head"><span class="skeleton-line"></span><span class="skeleton-line"></span></div>
    <div class="appearance-grid crops">${skeletonPortrait.repeat(12)}</div>`,
    );
  const portrait = `<div class="subject">${skeletonPortrait}<span class="skeleton-copy"></span></div>`;
  return loadingSkeleton('Loading subjects…', 'subject-grid', portrait.repeat(12));
}

const appearances = (count: number) => `${count} ${count === 1 ? 'appearance' : 'appearances'}`;
const appearanceIds = (list: Appearance[]) => list.map(region => region.id);
const subjectTitle = (group: Group) => group.name || `Unnamed ${kindLabel(group.kind).toLowerCase()}`;
const matchQuestion = ({ kind }: { kind: Kind }) => `Same ${kindLabel(kind).toLowerCase()}?`;
const pairKey = (pair: GroupPair) =>
  pair
    .map(g => g.key)
    .sort()
    .join(' ');
const hasName = (group: Group): group is NamedGroup => !!group.name;

function recommendedMerges(groups: Group[]): GroupPair[] {
  const ranks = new Map<number, Group[]>();
  for (const group of groups) {
    const rank = group.match;
    if (rank == null || !Number.isInteger(rank) || rank < 1) continue;
    const pair = ranks.get(rank);
    if (pair) pair.push(group);
    else ranks.set(rank, [group]);
  }
  return [...ranks]
    .sort(([a], [b]) => a - b)
    .flatMap<GroupPair>(([, pair]) => {
      const [group, target] = pair;
      return pair.length === 2 &&
        group &&
        target &&
        !group.name &&
        !target.name &&
        group.kind === target.kind &&
        group.key !== target.key
        ? [[group, target]]
        : [];
    });
}

function pairFields(
  left: Pick<SubjectDetail, 'key' | 'members'>,
  right: Pick<SubjectDetail, 'key' | 'members'>,
) {
  return {
    key: left.key,
    ids: appearanceIds(left.members),
    target: right.key,
    target_ids: appearanceIds(right.members),
  };
}

function subjectGallery(groups: Group[], picking = false, matches: string[] = []) {
  const likely = matches.flatMap(key => {
    const group = groups.find(g => g.key === key);
    return group ? [group] : [];
  });
  const rest = groups.filter(g => !likely.includes(g));
  const sections: [title: string, items: Group[], singles?: boolean][] = [
    ['Likely matches', likely],
    ['Named', rest.filter(g => g.name)],
    ['Unidentified', rest.filter(g => !g.name && g.count > 1)],
    ['Single appearances', rest.filter(g => !g.name && g.count === 1), true],
  ];
  return sections
    .map(([title, items, singles]) => {
      if (!items.length) return '';
      const grid = `<div class="subject-grid">${items
        .map((group, index) => {
          const label = singles ? ` aria-label="${kindLabel(group.kind)} ${index + 1}"` : '';
          const portrait = singles
            ? portraitImage(group.cover)
            : `${portraitImage(group.cover)}<span>${html(group.name || kindLabel(group.kind))}</span>
        <span class="help">${photoCount(group.photos)}</span>${group.suggestions && !picking ? `<span class="review-count">${group.suggestions} to review</span>` : ''}`;
          return picking
            ? `<button type="button" class="subject" data-merge="${html(group.cover.id)}"${label}>${portrait}</button>`
            : `<a class="subject" href="${subjectUrl(group.cover.id)}"${label}>${portrait}</a>`;
        })
        .join('')}</div>`;
      if (!singles) return `<section><h2>${title}</h2>${grid}</section>`;
      const actions = picking
        ? ''
        : `<div class="section-actions">${button('Select', 'singles-select', { plain: true })}</div>`;
      return `<section class="singles"><details${items.length === groups.length ? ' open' : ''}>
        <summary class="section-summary"><h2>${title}</h2>${icon('chevron')}</summary>
        ${actions}${grid}
      </details></section>`;
    })
    .join('');
}

function reviewPortrait(region: Appearance) {
  // Keep the camera’s calendar date and clock, regardless of its UTC offset.
  const stamp = region.captured_at;
  const capture = stamp?.match(/^(\d{4}-\d{2}-\d{2})(?:[T ](\d{2}:\d{2})|$)/);
  const date = capture?.[1];
  const clock = capture?.[2];
  if (!date) return portraitImage(region);
  return portraitImage(
    region,
    `<time class="photo-caption capture-stamp" datetime="${html(stamp)}">${date}${clock ? `<span> ${clock}</span>` : ''}</time>`,
  );
}

function checkedAppearances(root: HTMLElement) {
  return Array.from(root.querySelectorAll<HTMLInputElement>('.members input:checked'), input => input.value);
}

function appearanceGrid(items: Appearance[], crops: boolean, selection?: 'matches' | ReadonlySet<string>) {
  const split = selection === 'matches' ? undefined : selection;
  return `<div class="appearance-grid${crops ? ' crops' : ''}">${items
    .map((item, index) => {
      const photo = `${crops ? portraitImage(item) : media(item.photo_id)}${item.excluded ? '<span class="photo-caption">Excluded</span>' : ''}`;
      const checkbox = selection
        ? `<input type="checkbox" name="region" value="${html(item.id)}" aria-label="Select appearance ${index + 1}"${split?.has(item.id) ? ' checked' : ''}>`
        : '';
      return split
        ? `<div class="appearance photo-tile photo-choice">${photo}${checkbox}<span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`
        : `<div class="appearance"><button class="photo-tile" type="button" data-action="photo-open" data-id="${html(item.photo_id)}" data-region="${html(item.id)}" aria-label="Open photo for appearance ${index + 1}">${photo}</button>
        ${checkbox}</div>`;
    })
    .join('')}</div>`;
}
