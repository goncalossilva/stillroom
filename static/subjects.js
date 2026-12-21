import { ApiError, editSubject, getMatches, getSubject, getSubjects, getUnnamedSubjects } from './api.js';
import { isRecord, subjectPreference, } from './contracts.js';
import { bindForm, closeDialogReturningTo, dialog, flash, formEnd, formError, formErrorMarkup, isUpdating, linkDialog, modal, run, updateWorkspace, workspace, } from './dialogs.js';
import { $, asError, button, empty, find, html, icon, kindLabel, loadingSkeleton, photoCount, required, skeletonPortrait, value, } from './dom.js';
import { bindGalleryKeys, bindReviewSelection, bindSelectionCount, galleryInset, PhotoSelection, photoThumbnail, reviewToolbar, visibleTile, } from './grid.js';
import { exampleHint, nameInput, portraitImage, sameName, subjectUrl } from './portraits.js';
import { dialogHref, pageHash, photoHref, route } from './routing.js';
const maxAssignment = 1000;
const preferenceLabels = {
    normal: 'Normal',
    more_often: 'More often',
    favorite: 'Favorite',
};
export function createSubjects({ render, openLinkedDialog, readState, }) {
    // Background refreshes reuse the gallery root; revisiting Subjects gets a new one.
    const skippedRecommendations = new WeakMap();
    const subjectDialogs = new WeakMap();
    const splitRoutes = new WeakMap();
    const matchSelections = new WeakMap();
    let preferCrops;
    let currentView;
    document.addEventListener('keydown', event => {
        if (event.key !== 'Escape' || event.defaultPrevented || modal.open || isUpdating())
            return;
        const cancel = find('.subject-selection [data-action="subject-cancel"]', workspace);
        if (!cancel)
            return;
        event.preventDefault();
        cancel.click();
    });
    return { loadSubjects, fetchSubjects, showSubjects, openLinkedSubject, syncSplitRoute, photoOrder };
    async function photoOrder(section) {
        const items = (await currentView)?.detail?.[section];
        // Several appearances can open the same photo. Only visit it once.
        return items && [...new Set(items.map(item => item.photo_id))];
    }
    function syncSplitRoute() {
        const root = find('.subjects', workspace);
        if (root)
            splitRoutes.get(root)?.();
    }
    function openLinkedSubject(params) {
        const root = find('.subjects', workspace);
        return root ? subjectDialogs.get(root)?.(params) : undefined;
    }
    async function loadSubjects(root) {
        const loading = root.firstElementChild;
        if (!loading)
            return;
        // Wait for this view's current members before resolving a shared review.
        subjectDialogs.set(root, () => {
            root.dataset['openLink'] = 'true';
            return true;
        });
        try {
            currentView = fetchSubjects();
            const subjects = await currentView;
            if (!loading.isConnected)
                return;
            showSubjects(root, subjects);
        }
        catch (error) {
            if (!loading.isConnected)
                return;
            const current = route();
            root.innerHTML = empty('Could not open subjects', html(asError(error).message), current.main === 'subjects' && current.subjectId
                ? '<a class="text-button" href="#subjects">All subjects</a>'
                : button('Try again', 'subjects-retry', { primary: true }));
        }
    }
    async function fetchSubjects() {
        const current = route();
        const id = current.main === 'subjects' && current.subjectId ? decodeURIComponent(current.subjectId) : undefined;
        const [groups, detail] = await Promise.all([getSubjects(), id ? getSubject(id) : undefined]);
        if (!detail)
            return { groups, group: undefined, detail: undefined };
        const group = groups.find(g => g.key === detail.key);
        if (!group || group.count !== detail.members.length)
            throw new Error('This group changed. Open it again from Subjects.');
        return { groups, group, detail };
    }
    function showSubjects(root, view) {
        currentView = Promise.resolve(view);
        const { groups, group, detail } = view;
        subjectDialogs.delete(root);
        splitRoutes.delete(root);
        if (!groups.length) {
            root.innerHTML = empty('No subjects yet', 'People and cats will appear here as photos are analyzed.', `<a class="button primary" href="#photos">Go to photos${icon('arrow')}</a>`);
        }
        else if (detail) {
            showSubject(root, groups, group, detail);
        }
        else {
            showSubjectGallery(root, groups);
        }
        if (root.dataset['openLink']) {
            delete root.dataset['openLink'];
            openLinkedDialog();
        }
    }
    function showSubjectGallery(root, groups) {
        const skipped = skippedRecommendations.get(root) ?? new Set();
        const pairs = recommendedMerges(groups).filter(pair => !skipped.has(pairKey(pair)));
        const current = find('.recommended-merge', root)?.dataset['pair'];
        root.innerHTML = `${pairs.length
            ? `<section class="recommended-merge" aria-labelledby="recommended-merge-title">
      <div class="recommended-pair" aria-live="polite" aria-atomic="true"></div>
      <div class="actions"><a class="text-button" data-action="recommended-merge">Merge</a>
        <a class="text-button" data-action="recommended-separate">Separate</a>
        ${button('Skip', 'recommended-skip')}</div>
      ${pairs.length > 1 ? button(`Review all ${pairs.length} pairs`, 'recommended-all', { href: dialogHref('review') }) : ''}
    </section>`
            : ''}${subjectGallery(groups)}`;
        for (const grid of root.querySelectorAll('.subject-grid'))
            bindGalleryKeys(grid);
        const select = find('[data-action="subject-select"]', root);
        if (select instanceof HTMLButtonElement) {
            select.onclick = () => void run(select, async () => {
                const unnamed = await getUnnamedSubjects();
                if (!select.isConnected || modal.open)
                    return;
                if (!unnamed.length)
                    return render();
                selectSubjects(root, groups, unnamed).focus({ preventScroll: true });
            });
        }
        const first = pairs[0];
        if (!first)
            return;
        const card = $('.recommended-merge', root);
        const preview = $('.recommended-pair', card);
        let index = Math.max(0, pairs.findIndex(pair => pairKey(pair) === current));
        const currentPair = () => pairs[index] ?? first;
        const showPair = () => {
            const pair = currentPair();
            card.dataset['pair'] = pairKey(pair);
            for (const op of ['merge', 'separate']) {
                const link = required(`[data-action="recommended-${op}"]`, HTMLAnchorElement, card);
                link.href = dialogHref({ [op]: pair[0].cover.id, with: pair[1].cover.id });
            }
            preview.innerHTML = `<div><p class="caption">Suggested merge${pairs.length > 1 ? ` · ${index + 1} of ${pairs.length}` : ''}</p>
        <h2 id="recommended-merge-title">${matchQuestion(pair[0])}</h2></div>
        <div class="recommended-portraits">${pair.map(group => `<div>${portraitImage(group.cover)}<p class="help">${appearances(group.count)}</p></div>`).join('')}</div>`;
        };
        showPair();
        subjectDialogs.set(root, params => {
            if (params.has('review')) {
                void reviewPairs();
                return true;
            }
            // Never open whichever pair happens to occupy an old recommendation's rank.
            const op = params.has('separate') ? 'separate' : 'merge';
            const selected = pairs.findIndex(([a, b]) => a.cover.id === params.get(op) && b.cover.id === params.get('with'));
            const pair = pairs[selected];
            if (!pair || !card.isConnected)
                return false;
            if (index !== selected) {
                index = selected;
                showPair();
            }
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
    }
    async function reviewPairs() {
        linkDialog('review');
        const title = 'Suggested merges';
        const placeholder = `<div><div class="skeleton-copy"></div><div class="merge-review">${skeletonPortrait}</div></div>`;
        dialog(title, loadingSkeleton('Loading suggestions…', 'recommended-review', placeholder.repeat(4)), true);
        const loading = $('.dialog-body', modal);
        try {
            const pairs = await getMatches();
            if (modal.open && loading.isConnected)
                showPairReview(title, pairs);
        }
        catch (error) {
            if (!modal.open || !loading.isConnected)
                return;
            loading.innerHTML = `<p class="alert" role="alert">${html(asError(error).message)}</p>${button('Try again', 'review-retry')}`;
            $('button', loading).onclick = () => {
                void reviewPairs();
            };
        }
    }
    function showPairReview(title, pairs, previous) {
        if (!pairs.length) {
            dialog(title, `<p>${previous ? 'Nothing was saved. ' : ''}There are no more pairs to review.</p>`);
            return;
        }
        dialog(title, `<form class="pair-review">
      <p class="help">Mark pairs to save. Select again to clear.</p>
      ${pairs
            .map((pair, i) => `<section class="review-pair" aria-labelledby="pair-${i}">
        <div class="section-head"><h3 id="pair-${i}">${i + 1}. ${matchQuestion(pair[0])}</h3>
          <div class="actions" role="group" aria-labelledby="pair-${i}">
            ${['Merge', 'Separate'].map(label => `<button type="button" class="button compact" value="${label.toLowerCase()}" aria-pressed="false">${label}</button>`).join('')}
          </div></div>
        <div class="recommended-review">${pair
            .map(({ members }, side) => `<div>
          ${pair.some(g => g.members.length > 1) ? `<p class="help">${appearances(members.length)}</p>` : ''}
          <div class="merge-review${members.length < pair[side === 0 ? 1 : 0].members.length ? ' shorter' : ''}">${members.map(reviewPortrait).join('')}</div>
        </div>`)
            .join('')}</div>
      </section>`)
            .join('')}
      <div class="review-footer">${formErrorMarkup()}<div class="spread"><span role="status" class="help"></span>
        <button type="submit" class="button primary">Save choices</button></div></div>
    </form>`, true);
        const form = required('.pair-review', HTMLFormElement, modal);
        const submit = required('button[type="submit"]', HTMLButtonElement, form);
        const choices = new Map();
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
            if (!groups)
                return;
            const pair = pairFields(...groups);
            // Preserve choices across a rerank only for the exact groups that were reviewed.
            const key = JSON.stringify(pair);
            const controls = section.querySelectorAll('button');
            const choose = (op) => {
                if (op)
                    choices.set(key, { ...pair, op });
                else
                    choices.delete(key);
                for (const control of controls)
                    control.setAttribute('aria-pressed', String(control.value === op));
            };
            const saved = previous?.get(key);
            if (saved)
                choose(saved.op);
            for (const control of controls) {
                const op = control.value;
                if (op !== 'merge' && op !== 'separate')
                    continue;
                control.onclick = () => {
                    if (submit.hasAttribute('aria-busy'))
                        return;
                    choose(choices.get(key)?.op === op ? null : op);
                    sync();
                };
            }
        });
        sync();
        if (previous)
            formError(form, 'Suggestions changed. Nothing was saved. Check your choices.');
        bindForm(form, async () => {
            try {
                await saveSubjects({ op: 'review', pairs: [...choices.values()] }, 'Review saved.');
            }
            catch (error) {
                if (!(error instanceof ApiError) || error.status !== 409)
                    throw error;
                const current = await getMatches();
                if (modal.open && form.isConnected)
                    showPairReview(title, current, choices);
            }
        });
    }
    async function reviewRecommendation(card, [group, target], op) {
        linkDialog({ [op]: group.cover.id, with: target.cover.id });
        const title = matchQuestion(group);
        const separate = op === 'separate';
        function changed() {
            modal.close();
            render();
            flash('The groups changed. Please review the latest suggestions.');
        }
        const columns = [group, target].map(({ count }) => `<div><div class="skeleton-copy"></div>
      <div class="merge-review">${skeletonPortrait.repeat(Math.min(count, 6))}</div></div>`);
        dialog(title, loadingSkeleton('Loading appearances…', 'recommended-review', columns.join('')), true);
        const loading = $('.dialog-body', modal);
        try {
            const [source, other] = await Promise.all([getSubject(group.cover.id), getSubject(target.cover.id)]);
            if (!modal.open || !loading.isConnected)
                return;
            if (!card.isConnected ||
                source.key !== group.key ||
                other.key !== target.key ||
                source.members.length !== group.count ||
                other.members.length !== target.count)
                return changed();
            dialog(title, `<form>
        <div class="section-head"><p>${separate ? 'Keep these groups separate?' : 'Merge these two groups?'}</p>${formEnd(separate ? 'Separate' : 'Merge')}</div>
        <div class="recommended-review">${[source, other]
                .map(({ members }, i) => `<section aria-labelledby="recommended-group-${i}">
          <h3 id="recommended-group-${i}">Group ${i + 1}</h3><p class="help">${appearances(members.length)}</p>
          <div class="merge-review">${members.map(reviewPortrait).join('')}</div>
        </section>`)
                .join('')}</div></form>`, true);
            const form = required('.dialog-body form', HTMLFormElement, modal);
            // Submit precisely what was reviewed; the server rejects changes made since then.
            const fields = pairFields(source, other);
            bindForm(form, async () => {
                try {
                    await saveSubjects({ op, ...fields, recommended: true }, separate ? 'Subjects kept separate.' : 'Subjects merged.');
                }
                catch (error) {
                    if (!(error instanceof ApiError) || error.status !== 409)
                        throw error;
                    if (modal.open && form.isConnected)
                        changed();
                }
            });
        }
        catch (error) {
            if (!modal.open || !loading.isConnected)
                return;
            if (error instanceof ApiError && error.status === 404)
                return changed();
            modal.close();
            flash(asError(error).message, true);
        }
    }
    function selectSubjects(root, groups, unnamed, previous = []) {
        const section = $('.unnamed', root);
        const head = $('.spread', section);
        const select = $('[data-action="subject-select"]', head);
        const list = $('.subject-grid', section);
        const names = groups.filter(hasName).sort((a, b) => a.name.localeCompare(b.name));
        const covers = new Map(groups.map(g => [g.key, g.cover.id]));
        const picker = document.createElement('div');
        picker.className = 'subject-selection';
        picker.innerHTML = `<div class="photo-toolbar">${reviewToolbar({
            cancel: 'subject-cancel',
            actions: [{ label: 'Assign name', action: 'subject-assign' }],
        })}</div>
      <p class="help">Pick the same person or cat</p>
      <div class="subject-grid">${unnamed.map((g, i) => subjectChoice(g, i, covers.get(g.key))).join('')}</div>`;
        const anchor = subjectAnchor(list);
        head.hidden = true;
        list.replaceWith(picker);
        const toolbar = $('.photo-toolbar', picker);
        const updateCount = bindSelectionCount(toolbar, Math.min(unnamed.length, maxAssignment), unnamed.some(group => group.members.length > 1) ? appearances(maxAssignment) : undefined);
        const choicesGrid = $('.subject-grid', picker);
        const syncEntry = bindGalleryKeys(choicesGrid);
        const boxes = picker.querySelectorAll('input');
        const options = unnamed.flatMap((group, i) => {
            const box = boxes[i];
            return box && !box.disabled ? [{ group, box }] : [];
        });
        const cancel = $('[data-action="subject-cancel"]', picker);
        const assign = required('[data-action="subject-assign"]', HTMLButtonElement, picker);
        const selected = () => options.flatMap(({ group, box }) => (box.checked ? [group] : []));
        const sync = () => {
            const choices = selected();
            const first = choices[0];
            const photos = new Set(choices.flatMap(g => g.members.map(r => r.photo_id)));
            for (const { group, box } of options) {
                box.disabled =
                    !box.checked &&
                        (photos.size + group.members.length > maxAssignment ||
                            (first != null && first.kind !== group.kind) ||
                            group.members.some(r => photos.has(r.photo_id)));
            }
            updateCount(choices.length, photos.size > choices.length ? appearances(photos.size) : undefined);
            assign.disabled = !choices.length;
            syncEntry();
            return assign.disabled ? cancel : assign;
        };
        // A retry must not select new or changed members behind an unchanged cover.
        if (previous.length) {
            const reviewed = new Set(previous.map(g => JSON.stringify(g)));
            for (const { group, box } of options)
                box.checked = reviewed.has(JSON.stringify(group));
        }
        picker.onchange = sync;
        cancel.onclick = () => {
            if (modal.open || isUpdating())
                return;
            const position = subjectAnchor(choicesGrid, toolbar);
            picker.replaceWith(list);
            head.hidden = false;
            (restoreSubjectAnchor(list, position) ?? select).focus({ preventScroll: true });
        };
        assign.onclick = () => {
            assign.focus({ preventScroll: true });
            const choices = selected();
            const first = choices[0];
            if (!first)
                return;
            assignName(root, choices, names.filter(g => g.kind === first.kind), conflicts => {
                for (const { box, group } of options)
                    if (conflicts.has(group.key))
                        box.checked = false;
                closeDialogReturningTo(sync());
            });
        };
        const trigger = sync();
        const tile = restoreSubjectAnchor(choicesGrid, anchor, toolbar);
        if (previous.length)
            return trigger;
        return (tile ? find('input:enabled', tile) : find('input:enabled', picker)) ?? cancel;
    }
    function assignName(root, choices, names, deselect) {
        const members = choices.flatMap(g => g.members);
        dialog(`Name ${appearances(members.length)}`, `<form class="stack assign-name">
      ${nameInput('', names.map(g => g.name))}
      <div class="merge-review">${members.map(reviewPortrait).join('')}</div>
      ${formEnd('Assign name')}</form>`);
        const form = required('.dialog-body form', HTMLFormElement, modal);
        const input = required('input[name="name"]', HTMLInputElement, form);
        input.focus();
        const portraits = $('.merge-review', form);
        input.oninput = () => {
            formError(form);
            for (const tile of portraits.querySelectorAll('.conflict'))
                tile.classList.remove('conflict');
        };
        bindForm(form, async () => {
            const name = value(form, 'name');
            const group = names.find(g => sameName(g.name, name));
            const assign = (destination) => saveSubjects({
                op: 'assign',
                groups: choices.map(({ key, members }) => ({
                    key,
                    members: members.map(({ id, x, y, w, h }) => ({ id, x, y, w, h })),
                })),
                ...destination,
            }, `Name assigned to ${appearances(members.length)}.`);
            input.readOnly = true;
            try {
                if (!group) {
                    await assign({ name });
                    return;
                }
                const detail = await getSubject(group.cover.id);
                if (!modal.open || !form.isConnected)
                    return;
                if (detail.key === group.key && detail.members.length === group.count) {
                    const photos = new Set(detail.members.map(r => r.photo_id));
                    const conflicts = choices.filter(g => g.members.some(r => photos.has(r.photo_id)));
                    if (conflicts.length) {
                        const marked = new Set(conflicts.flatMap(g => g.members));
                        members.forEach((r, i) => portraits.children[i]?.classList.toggle('conflict', marked.has(r)));
                        $('.conflict', portraits).scrollIntoView({ block: 'nearest' });
                        const count = members.filter(r => photos.has(r.photo_id)).length;
                        formError(form, `${group.name} is already named in ${photoCount(count)}. `);
                        const error = $('.form-error', form);
                        error.insertAdjacentHTML('beforeend', button('Deselect marked', 'subject-deselect'));
                        $('button', error).onclick = () => deselect(new Set(conflicts.map(g => g.key)));
                        return;
                    }
                    await assign({ target: group.key, target_ids: appearanceIds(detail.members) });
                    return;
                }
            }
            catch (error) {
                if (!(error instanceof ApiError) || (error.status !== 409 && error.status !== 404))
                    throw error;
            }
            finally {
                input.readOnly = false;
            }
            const [current, unnamed] = await Promise.all([fetchSubjects(), getUnnamedSubjects()]);
            if (!root.isConnected || !modal.open || !form.isConnected)
                return;
            const picker = $('.subject-selection', root);
            const anchor = subjectAnchor($('.subject-grid', picker), $('.photo-toolbar', picker));
            showSubjects(root, current);
            const section = find('.unnamed', root);
            const trigger = unnamed.length && section ? selectSubjects(root, current.groups, unnamed, choices) : undefined;
            if (section)
                restoreSubjectAnchor($('.subject-grid', section), anchor, find('.photo-toolbar', section));
            closeDialogReturningTo(trigger ?? workspace);
            flash('Appearances changed. Nothing was saved. Check your selection.', true);
        });
    }
    function showSubject(root, groups, group, detail) {
        const { members, suggestions } = detail;
        const picker = find('.match-selection:enabled', root);
        const checkedMatches = picker ? matchSelections.get(picker)?.(detail) : undefined;
        let crops = preferCrops ?? !group.name;
        const others = groups.filter(g => g.kind === group.kind && g.key !== group.key);
        const hint = group.name
            ? exampleHint(group.kind, group.examples)
            : members.length > 1
                ? 'Check the group before naming it. Split off any appearances that don’t belong.'
                : members[0]?.recognizable === false
                    ? 'This appearance can be named but won’t help suggest matches.'
                    : '';
        const nameAction = button(group.name ? 'Edit' : 'Name subject', 'subject-name', {
            ...(!group.name && { compact: true, primary: true }),
            href: dialogHref('name'),
        });
        root.innerHTML = `<a class="subjects-back" href="#subjects">${icon('arrow')} All subjects</a>
      <div class="subject-head"><div><h1>${html(subjectTitle(group))}</h1><p class="help">${photoCount(group.photos)}${hint ? ` · ${hint}` : ''}</p></div>
        <div class="actions">${nameAction}
          ${others.length ? button('Merge', 'subject-merge', { href: dialogHref('merge') }) : ''}
          ${members.length > 1 ? button('Split', 'subject-split', { href: dialogHref('split') }) : ''}</div>
      </div>
      ${suggestions.length
            ? `<section class="matches" data-section="suggestions" aria-labelledby="suggested-matches-title">
        <div class="section-head"><h2 id="suggested-matches-title">Suggested matches (${suggestions.length})</h2>
          ${button('Select', 'match-select', { extra: 'aria-describedby="suggested-matches-title"' })}</div>
        <div class="match-photos"></div></section>`
            : ''}
      <section class="members" data-section="members" aria-labelledby="members-title"><div class="section-head"><h2 id="members-title">${group.name ? 'Confirmed' : 'Appearances'}</h2>
        ${button(crops ? 'Show photos' : 'Show crops', 'subject-toggle')}</div>${appearanceGrid(members, crops)}</section>`;
        bindGalleryKeys($('.members .appearance-grid', root));
        const drawMembers = (selected) => {
            $('.members .appearance-grid', root).outerHTML = appearanceGrid(members, crops, selected);
            bindGalleryKeys($('.members .appearance-grid', root));
        };
        const toggle = required('[data-action="subject-toggle"]', HTMLButtonElement, root);
        const split = members.length > 1 ? splitSubject(root, detail, drawMembers) : undefined;
        subjectDialogs.set(root, params => {
            if (params.has('name'))
                nameSubject(group, others, detail);
            else if (params.has('split') && split)
                split();
            else if (params.has('merge') && others.length)
                mergeSubject(group, others, detail, params.get('merge'));
            else
                return false;
            return true;
        });
        toggle.onclick = () => {
            crops = !crops;
            preferCrops = crops;
            toggle.textContent = crops ? 'Show photos' : 'Show crops';
            drawMembers();
        };
        if (suggestions.length)
            reviewMatches(root, detail, checkedMatches);
    }
    function reviewMatches(root, { key, suggestions }, checked) {
        const section = $('.matches', root);
        const select = $('[data-action="match-select"]', section);
        const content = $('.match-photos', section);
        const grid = (selected) => `<p class="help">Suggestions already count for your frames. Only confirmed names help identify more photos.</p>
      ${appearanceGrid(suggestions, true, selected)}`;
        const decisions = ['reject', 'confirm'];
        const toolbar = reviewToolbar({
            all: 'match-all',
            cancel: 'match-cancel',
            actions: [
                { label: 'Reject', action: 'match-reject' },
                { label: 'Confirm', action: 'match-confirm' },
            ],
        });
        select.onclick = () => {
            draw(new Set());
            $('[data-action="match-all"]', content).focus({ preventScroll: true });
        };
        draw(checked);
        function draw(previous) {
            select.hidden = !!previous;
            if (!previous) {
                content.innerHTML = grid();
                bindGalleryKeys($('.appearance-grid', content));
                return;
            }
            const selection = new PhotoSelection(suggestions.map(item => item.id));
            for (const { id } of suggestions)
                if (previous.has(id))
                    selection.ids.add(id);
            content.innerHTML = `<fieldset class="review-selection match-selection" aria-labelledby="suggested-matches-title">
        <div class="photo-toolbar">${toolbar}</div>${grid(selection.ids)}</fieldset>`;
            const picker = required('.match-selection', HTMLFieldSetElement, content);
            // Editing a member photo or retrying a stale review can refresh this
            // section. Keep only the exact suggestions that were already reviewed.
            matchSelections.set(picker, detail => {
                if (detail.key !== key)
                    return undefined;
                const reviewed = new Set(suggestions.filter(item => selection.ids.has(item.id)).map(item => JSON.stringify(item)));
                return new Set(detail.suggestions.filter(item => reviewed.has(JSON.stringify(item))).map(item => item.id));
            });
            bindReviewSelection(picker, selection, select, () => draw());
            for (const op of decisions) {
                const control = required(`[data-action="match-${op}"]`, HTMLButtonElement, picker);
                control.onclick = () => void run(control, () => saveMatches(picker, op, selection.ids));
            }
        }
        async function saveMatches(picker, op, selected) {
            const ids = [...selected];
            if (!ids.length)
                return;
            picker.disabled = true;
            try {
                await saveSubjects({ op, key, ids }, op === 'confirm' ? 'Matches confirmed.' : 'Matches rejected.');
                // A successful write can outlast a failed refresh. Don't offer to submit it again.
                if (picker.isConnected)
                    draw();
            }
            catch (error) {
                if (!(error instanceof ApiError) || error.status !== 409 || !picker.isConnected)
                    throw error;
                const current = await fetchSubjects().catch((failure) => {
                    if (!(failure instanceof ApiError) || failure.status !== 404)
                        throw failure;
                    return undefined;
                });
                if (!picker.isConnected)
                    return;
                if (!current) {
                    location.hash = '#subjects';
                    flash('This subject is no longer available. Nothing was saved.', true);
                    return;
                }
                picker.disabled = false;
                showSubjects(root, current);
                flash('Suggestions changed. Nothing was saved. Check your selection.', true);
            }
            finally {
                picker.disabled = false;
                if (root.isConnected && !modal.open && document.activeElement === document.body) {
                    const next = find('[data-action="match-all"], [data-action="match-select"]:not([hidden])', root);
                    (next ?? find('[data-action="subject-name"]', root) ?? workspace).focus({ preventScroll: true });
                }
            }
        }
    }
    function nameSubject(group, others, detail, draft) {
        linkDialog('name');
        const impact = group.name
            ? 'Changing the name also updates calendar rules that use it.'
            : `This confirms the name for ${appearances(group.count)}.`;
        dialog(group.name ? `Edit ${group.name}` : `Name this ${kindLabel(group.kind).toLowerCase()}`, `<form class="stack">
      <p>${impact}</p>${nameInput(draft?.name ?? group.name, others.filter(hasName).map(g => g.name))}
      ${group.name ? preferenceSelect(draft?.preference ?? group.preference) : ''}
      ${formEnd(group.name ? 'Save' : 'Confirm name')}</form>`);
        const form = required('.dialog-body form', HTMLFormElement, modal);
        const input = required('input[name="name"]', HTMLInputElement, form);
        input.focus();
        input.select();
        bindForm(form, async () => {
            const name = value(form, 'name');
            const target = others.find(g => g.name && sameName(g.name, name));
            const fields = { key: detail.key, ids: appearanceIds(detail.members), name };
            if (!group.name) {
                return target
                    ? confirmMerge(form, group, target, detail)
                    : saveSubjects({ op: 'name', ...fields }, 'Name saved.');
            }
            const select = required('select[name="preference"]', HTMLSelectElement, form);
            const preference = subjectPreference(select.value);
            const editDraft = { name: input.value, preference };
            input.readOnly = select.disabled = true;
            try {
                if (target) {
                    await confirmMerge(form, group, target, detail, () => nameSubject(group, others, detail, editDraft));
                }
                else {
                    await saveSubjects({
                        op: 'edit',
                        ...fields,
                        previous_name: group.name,
                        preference,
                        previous_preference: group.preference,
                    }, 'Subject saved.');
                }
            }
            finally {
                input.readOnly = select.disabled = false;
            }
        });
    }
    function mergeSubject(group, others, detail, linkedTarget) {
        const target = others.find(g => g.cover.id === linkedTarget);
        if (target) {
            linkDialog({ merge: target.cover.id });
            dialog('Merge subjects?', loadingSkeleton('Loading appearances…', 'stack', `<div class="merge-pair">${skeletonPortrait.repeat(2)}</div>`));
            const body = $('.dialog-body', modal);
            void run(null, () => confirmMerge(body, group, target, detail), error => {
                if (modal.open && body.isConnected)
                    body.innerHTML = `<p class="alert" role="alert">${html(asError(error).message)}</p>`;
            });
            return;
        }
        linkDialog('merge');
        const title = `Merge ${group.name || subjectTitle(group).toLowerCase()} with…`;
        dialog(title, `<div class="subjects merge-picker">${formErrorMarkup()}${subjectGallery(others, true, detail.likely_matches)}</div>`, true);
        $('.dialog-head h2', modal).innerHTML =
            `<span class="merge-source" aria-hidden="true">${portraitImage(group.cover)}</span>
      <span class="merge-source-title" title="${html(title)}">${html(title)}</span>`;
        const picker = $('.merge-picker', modal);
        for (const grid of picker.querySelectorAll('.subject-grid'))
            bindGalleryKeys(grid);
        if (linkedTarget)
            formError(picker, 'This match is no longer available.');
    }
    async function confirmMerge(source, group, target, detail, backToEdit) {
        const other = await getSubject(target.cover.id);
        if (!source.isConnected || !modal.open)
            return;
        if (other.key !== target.key || other.members.length !== target.count)
            throw new Error('This group changed. Open it again from Subjects.');
        linkDialog({ merge: target.cover.id });
        const name = target.name || group.name;
        const message = group.name && target.name
            ? `Merge ${html(group.name)} into ${html(target.name)} across photos and calendar rules. The merged subject keeps the “Show on frames” setting for ${html(target.name)}.`
            : name
                ? `Confirm ${html(name)} for ${appearances(group.name ? target.count : group.count)}.`
                : 'Keep these appearances together as one unnamed subject.';
        const footer = backToEdit
            ? `${formErrorMarkup()}<div class="form-footer">${button('Back to edit', 'subject-edit-back')}<button type="submit" class="button primary">Merge</button></div>`
            : formEnd('Merge');
        dialog('Merge subjects?', `<form class="stack"><div class="merge-pair">${reviewPortrait(group.cover)}${icon('arrow')}${reviewPortrait(target.cover)}</div><p>${message}</p>
      ${!target.name && target.count > 1 ? `<div class="merge-review">${other.members.map(reviewPortrait).join('')}</div>` : ''}${footer}</form>`);
        const form = required('.dialog-body form', HTMLFormElement, modal);
        const back = backToEdit
            ? required('[data-action="subject-edit-back"]', HTMLButtonElement, form)
            : undefined;
        if (back && backToEdit)
            back.onclick = backToEdit;
        bindForm(form, async () => {
            if (back)
                back.disabled = true;
            try {
                await saveSubjects({ op: 'merge', ...pairFields(detail, other) }, 'Subjects merged.');
            }
            finally {
                if (back)
                    back.disabled = false;
            }
        });
    }
    function splitSubject(root, { key, members }, drawMembers) {
        const section = $('.members', root);
        const head = $('.section-head', section);
        const trigger = $('[data-action="subject-split"]', root);
        let splitHash;
        $('.appearance-grid', section).insertAdjacentHTML('beforebegin', `<div class="photo-toolbar" hidden>${reviewToolbar({
            cancel: 'split-cancel',
            actions: [{ label: 'Split off', action: 'split-submit' }],
        })}${formErrorMarkup()}</div>
      <div id="subject-split-help" class="split-help help" hidden><p>Select the appearances that belong together in a new, unnamed subject. Leave at least one appearance.</p>
        ${members.some(item => item.body_only) ? '<p>If you split off an appearance without a detected face, its label is removed and it leaves Subjects.</p>' : ''}</div>`);
        const help = $('.split-help', section);
        const toolbar = $('.photo-toolbar', section);
        const updateCount = bindSelectionCount(toolbar, members.length);
        const cancel = required('[data-action="split-cancel"]', HTMLButtonElement, toolbar);
        const submit = required('[data-action="split-submit"]', HTMLButtonElement, toolbar);
        const canSplit = (count) => count > 0 && count < members.length;
        const sync = () => {
            const count = checkedAppearances(root).length;
            submit.disabled = !canSplit(count) || submit.hasAttribute('aria-busy');
            updateCount(count);
        };
        const leave = () => {
            if (!splitHash || location.hash === splitHash)
                return;
            const restoreFocus = location.hash === pageHash(splitHash);
            // Leaving Split can put a long list of suggestions back above these photos.
            const anchor = subjectAnchor($('.appearance-grid', section), toolbar, 'data-photo-index');
            splitHash = undefined;
            root.classList.remove('split-selection');
            head.hidden = false;
            help.hidden = toolbar.hidden = true;
            drawMembers();
            if (!restoreFocus)
                return;
            const tile = restoreSubjectAnchor($('.appearance-grid', section), anchor);
            if (tile)
                tile.focus({ preventScroll: true });
            else
                trigger.focus();
        };
        const dismiss = () => {
            if (submit.hasAttribute('aria-busy'))
                return;
            const entry = history.state;
            if (isRecord(entry) && entry['split'] === true)
                history.back();
            else {
                history.replaceState(null, '', pageHash());
                leave();
            }
        };
        const open = () => {
            if (splitHash)
                return;
            splitHash = dialogHref('split');
            if (!location.hash.includes('?'))
                history.pushState({ split: true }, '', splitHash);
            else if (location.hash !== splitHash)
                history.replaceState(history.state, '', splitHash);
            root.classList.add('split-selection');
            head.hidden = true;
            help.hidden = toolbar.hidden = false;
            formError(toolbar);
            drawMembers(new Set());
            sync();
            cancel.focus();
        };
        splitRoutes.set(root, leave);
        cancel.setAttribute('aria-describedby', help.id);
        cancel.onclick = dismiss;
        root.onkeydown = event => {
            if (!splitHash || modal.open || event.key !== 'Escape')
                return;
            event.preventDefault();
            dismiss();
        };
        section.onchange = () => {
            formError(toolbar);
            sync();
        };
        submit.onclick = () => {
            const ids = checkedAppearances(root);
            if (!canSplit(ids.length))
                return;
            const selected = new Set(ids);
            const next = members.find(item => selected.has(item.id) && !item.body_only);
            const remaining = members.find(item => !selected.has(item.id));
            if (!remaining)
                return;
            const anchor = route().subjectId;
            const reanchor = anchor && selected.has(decodeURIComponent(anchor)) ? subjectUrl(remaining.id) : undefined;
            const grid = $('.appearance-grid', section);
            formError(toolbar);
            void run(submit, async () => {
                grid.inert = cancel.disabled = true;
                try {
                    await saveSubjects({ op: 'split', key, ids, member_ids: appearanceIds(members) }, next ? 'New subject created.' : 'Removed from Subjects.', () => {
                        if (grid.isConnected)
                            finishSplit(subjectUrl((next ?? remaining).id), reanchor);
                    });
                }
                finally {
                    grid.inert = cancel.disabled = false;
                }
            }, error => formError(toolbar, error.message)).finally(() => {
                sync();
                if (document.activeElement === document.body && find('.form-error:not([hidden])', toolbar))
                    submit.focus({ preventScroll: true });
            });
        };
        return open;
    }
    function finishSplit(destination, survivingParent) {
        const parent = pageHash();
        const entry = history.state;
        if (survivingParent && isRecord(entry) && entry['split'] === true) {
            // Only a locally opened Split has a parent entry we can reanchor.
            const staysOnSource = destination === survivingParent;
            // Body-only splits don't open a new group. Keep Forward out of selection mode.
            if (staysOnSource)
                history.replaceState(null, '', destination);
            window.addEventListener('popstate', () => {
                if (location.hash !== parent)
                    return;
                if (staysOnSource)
                    location.replace(survivingParent);
                else {
                    history.replaceState(history.state, '', survivingParent);
                    location.hash = destination;
                }
            }, { once: true });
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
    function saveSubjects(command, message, follow) {
        return updateWorkspace(async () => {
            const hashBefore = location.hash;
            const routeBefore = pageHash(hashBefore);
            const body = find('.dialog-body', modal);
            await editSubject(command);
            try {
                await readState();
                if (pageHash() !== routeBefore)
                    return;
                if (command.op === 'assign' ||
                    ((command.op === 'edit' || command.op === 'confirm' || command.op === 'reject') &&
                        location.hash === hashBefore)) {
                    const root = find('.subjects', workspace);
                    const subjects = await fetchSubjects();
                    if (root?.isConnected)
                        showSubjects(root, subjects);
                }
                else if (!follow || location.hash !== hashBefore)
                    render();
                flash(message);
            }
            catch (error) {
                flash(`${message} Could not reload subjects: ${asError(error).message}`, true);
            }
            finally {
                if (location.hash === hashBefore)
                    follow?.();
                if (modal.open && body?.isConnected)
                    modal.close();
            }
        });
    }
}
export function subjectsSkeleton(subjectId) {
    if (subjectId)
        return loadingSkeleton('Loading subject…', 'subject-detail', `
    <div class="subject-head"><div class="skeleton-copy"></div><div class="actions"><span class="skeleton-line"></span></div></div>
    <div class="section-head"><span class="skeleton-line"></span><span class="skeleton-line"></span></div>
    <div class="appearance-grid crops">${skeletonPortrait.repeat(12)}</div>`);
    const portrait = `<div class="subject">${skeletonPortrait}<span class="skeleton-copy"></span></div>`;
    return loadingSkeleton('Loading subjects…', 'subject-grid', portrait.repeat(12));
}
const appearances = (count) => `${count} ${count === 1 ? 'appearance' : 'appearances'}`;
const appearanceIds = (list) => list.map(region => region.id);
const subjectTitle = (group) => group.name || `Unnamed ${kindLabel(group.kind).toLowerCase()}`;
const matchQuestion = ({ kind }) => `Same ${kindLabel(kind).toLowerCase()}?`;
const pairKey = (pair) => pair
    .map(g => g.key)
    .sort()
    .join(' ');
const hasName = (group) => !!group.name;
function preferenceSelect(preference) {
    return `<label>Show on frames<select name="preference">${Object.entries(preferenceLabels)
        .map(([value, label]) => `<option value="${value}"${value === preference ? ' selected' : ''}>${label}</option>`)
        .join('')}</select></label>`;
}
function recommendedMerges(groups) {
    const ranks = new Map();
    for (const group of groups) {
        const rank = group.match;
        if (rank == null || !Number.isInteger(rank) || rank < 1)
            continue;
        const pair = ranks.get(rank);
        if (pair)
            pair.push(group);
        else
            ranks.set(rank, [group]);
    }
    return [...ranks]
        .sort(([a], [b]) => a - b)
        .flatMap(([, pair]) => {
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
function pairFields(left, right) {
    return {
        key: left.key,
        ids: appearanceIds(left.members),
        target: right.key,
        target_ids: appearanceIds(right.members),
    };
}
function subjectGallery(groups, picking = false, matches = []) {
    const likely = matches.flatMap(key => {
        const group = groups.find(g => g.key === key);
        return group ? [group] : [];
    });
    const rest = groups.filter(g => !likely.includes(g));
    const unnamed = rest.filter(g => !g.name);
    const sections = [
        ['Likely matches', likely],
        ['Named', rest.filter(g => g.name)],
        ['Unnamed', unnamed],
    ];
    return sections
        .map(([title, items]) => {
        if (!items.length)
            return '';
        const grid = `<div class="subject-grid">${items
            .map((group, index) => {
            const count = group.count > 1 ? appearances(group.count) : '';
            const label = group.name
                ? ''
                : ` aria-label="${kindLabel(group.kind)} ${index + 1}${count ? `, ${count}` : ''}"`;
            const portrait = `${portraitImage(group.cover)}${group.name ? `<span class="subject-name">${html(group.name)}</span>` : ''}
        ${count ? `<span class="help">${count}</span>` : ''}${group.suggestions && !picking ? `<span class="review-count">${group.suggestions} to review</span>` : ''}`;
            return picking
                ? `<a class="subject" href="${html(dialogHref({ merge: group.cover.id }))}" data-merge="${html(group.cover.id)}"${label}>${portrait}</a>`
                : `<a class="subject" href="${subjectUrl(group.cover.id)}"${items === unnamed ? ` data-subject-group="${html(group.key)}"` : ''}${label}>${portrait}</a>`;
        })
            .join('')}</div>`;
        if (picking || items !== unnamed)
            return `<section><h2>${title}</h2>${grid}</section>`;
        return `<section class="unnamed" aria-labelledby="unnamed-title"><div class="spread"><h2 id="unnamed-title">${title}</h2>
        ${button('Select', 'subject-select')}</div>${grid}</section>`;
    })
        .join('');
}
function subjectAnchor(grid, toolbar, attribute = 'data-subject-group') {
    const top = galleryInset(toolbar);
    if (grid.getBoundingClientRect().top >= top)
        return;
    const tiles = grid.querySelectorAll(`[${attribute}]`);
    const tile = visibleTile(tiles, find(`[${attribute}]:focus-within`, grid), top);
    const key = tile?.getAttribute(attribute);
    if (tile && key != null)
        return { selector: `[${attribute}="${CSS.escape(key)}"]`, top: tile.getBoundingClientRect().top };
    return undefined;
}
function restoreSubjectAnchor(grid, anchor, toolbar) {
    if (!anchor)
        return;
    const tile = find(anchor.selector, grid);
    if (tile)
        window.scrollBy(0, tile.getBoundingClientRect().top - Math.max(anchor.top, galleryInset(toolbar)));
    return tile;
}
function subjectChoice({ key, kind, members }, index, coverId) {
    // Keep the gallery portrait when several members have equally good crops.
    const cover = members.find(r => r.id === coverId) ?? members[0];
    if (!cover)
        throw new Error('Empty subject group.');
    const reason = members.length > maxAssignment
        ? 'Name separately'
        : new Set(members.map(r => r.photo_id)).size !== members.length
            ? 'Split first'
            : '';
    const label = `Select ${kindLabel(kind).toLowerCase()} ${index + 1}, ${appearances(members.length)}`;
    const portrait = members.length === 1
        ? reviewPortrait(cover)
        : portraitImage(cover, `<span class="photo-caption">${reason || `×${members.length}`}</span>`);
    return `<div class="photo-tile photo-choice" data-subject-group="${html(key)}">${portrait}
    <input type="checkbox" aria-label="${label}${reason ? `, ${reason}` : ''}"${reason ? ' disabled' : ''}>
    <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`;
}
function reviewPortrait(region) {
    // Keep the camera’s calendar date and clock, regardless of its UTC offset.
    const stamp = region.captured_at;
    const capture = stamp?.match(/^(\d{4}-\d{2}-\d{2})(?:[T ](\d{2}:\d{2})|$)/);
    const date = capture?.[1];
    const clock = capture?.[2];
    if (!date)
        return portraitImage(region);
    return portraitImage(region, `<time class="photo-caption capture-stamp" datetime="${html(stamp)}">${date}${clock ? `<span> ${clock}</span>` : ''}</time>`);
}
function checkedAppearances(root) {
    return Array.from(root.querySelectorAll('.members input:checked'), input => input.value);
}
function appearanceGrid(items, crops, selection) {
    return `<div class="appearance-grid${crops ? ' crops' : ''}">${items
        .map((item, index) => {
        const { content, description } = !crops && 'people' in item
            ? photoThumbnail(item, item.photo_id)
            : { content: portraitImage(item), description: item.excluded ? 'Excluded' : '' };
        const label = [`appearance ${index + 1}`, description].filter(Boolean).join(', ');
        // Crops and split choices don't show the photo badges.
        const caption = item.excluded && (crops || selection) ? '<span class="photo-caption">Excluded</span>' : '';
        return selection
            ? `<div class="appearance photo-tile photo-choice">${content}${caption}
          <input type="checkbox" name="region" data-photo-index="${index}" value="${html(item.id)}" aria-label="Select ${label}"${selection.has(item.id) ? ' checked' : ''}>
          <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`
            : `<div class="appearance"><a class="photo-tile" href="${html(photoHref(item.photo_id))}" data-action="photo-open" data-id="${html(item.photo_id)}" data-region="${html(item.id)}" data-photo-index="${index}" aria-label="Open photo for ${label}">${content}${caption}</a></div>`;
    })
        .join('')}</div>`;
}
