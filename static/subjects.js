'use strict';

// Keep names out of URLs. Any appearance can lead back to its subject, even after a merge.
const subjectUrl = id => `#library/subjects/${encodeURIComponent(id)}`;
const subjectTitle = group => group.name || `Unnamed ${kindLabel(group.kind).toLowerCase()}`;
const appearances = count => `${count} ${count === 1 ? 'appearance' : 'appearances'}`;
const appearanceIds = list => list.map(region => region.id);
// Background refreshes reuse the gallery root; revisiting Subjects gets a new one.
const skippedRecommendations = new WeakMap();
const subjectDialogs = new WeakMap();

function openLinkedSubject(params) {
  const root = $('.subjects', workspace);
  return subjectDialogs.get(root)?.(params);
}

// Match the catalog’s SQLite NOCASE collation.
function sameName(a, b) {
  const fold = name => name.replace(/[A-Z]/g, c => c.toLowerCase());
  return fold(a) === fold(b);
}

async function loadSubjects(root) {
  const loading = root.firstElementChild;
  // Wait for this view's current members before resolving a shared review.
  subjectDialogs.set(root, () => { root.dataset.openLink = 'true'; return true; });
  try {
    const subjects = await fetchSubjects();
    if (!loading.isConnected) return;
    showSubjects(root, subjects);
  } catch (error) {
    if (!loading.isConnected) return;
    root.innerHTML = empty('Could not open subjects', html(error.message), pageHash().split('/')[2] ? link('All subjects', '#library/subjects') : button('Try again', 'subjects-retry'));
  }
}

async function fetchSubjects() {
  const id = pageHash().split('/')[2];
  const [groups, detail] = await Promise.all([api('subjects'), id && api(`subjects/${id}`)]);
  const group = detail && groups.find(g => g.key === detail.key);
  if (detail && group?.count !== detail.members.length) throw new Error('This group changed. Open it again from Subjects.');
  return { groups, group, detail };
}

function showSubjects(root, { groups, group, detail }) {
  subjectDialogs.delete(root);
  if (!groups.length) {
    root.innerHTML = empty('No subjects yet', 'People and cats will appear here as photos are analyzed.', link('Go to photos', '#library', 'arrow'));
  } else if (detail) {
    showSubject(root, groups, group, detail);
  } else {
    showSubjectGallery(root, groups);
  }
  if (root.dataset.openLink) {
    delete root.dataset.openLink;
    openLinkedDialog();
  }
}

function showSubjectGallery(root, groups) {
  const skipped = skippedRecommendations.get(root) ?? new Set();
  const pairKey = pair => pair.map(g => g.key).sort().join(' ');
  const pairs = recommendedMerges(groups).filter(pair => !skipped.has(pairKey(pair)));
  const current = $('.recommended-merge', root)?.dataset.pair;
  const expanded = $('details', root)?.open;
  const compact = { compact: true };
  root.innerHTML = `${pairs.length ? `<section class="recommended-merge" aria-labelledby="recommended-merge-title">
    <div class="recommended-pair" aria-live="polite" aria-atomic="true"></div>
    <div class="actions">${button('Merge', 'recommended-merge', { ...compact, primary: true })}
      ${button('Separate', 'recommended-separate', compact)}
      ${button('Skip', 'recommended-skip', compact)}</div>
    ${pairs.length > 1 ? button(`Review all ${pairs.length} pairs`, 'recommended-all', { plain: true }) : ''}
  </section>` : ''}${subjectGallery(groups)}`;
  const singles = $('details', root);
  if (singles && expanded != null) singles.open = expanded;
  const select = $('[data-action="singles-select"]', root);
  if (select) select.onclick = () => selectSingles(root, groups);
  if (!pairs.length) return;

  const card = $('.recommended-merge', root);
  const preview = $('.recommended-pair', card);
  let index = Math.max(0, pairs.findIndex(pair => pairKey(pair) === current));
  const showPair = () => {
    const pair = pairs[index];
    card.dataset.pair = pairKey(pair);
    preview.innerHTML = `<div><p class="caption">Suggested merge${pairs.length > 1 ? ` · ${index + 1} of ${pairs.length}` : ''}</p>
      <h2 id="recommended-merge-title">${matchQuestion(pair[0])}</h2></div>
      <div class="recommended-portraits">${pair.map(group => `<div>${portraitImage(group.cover)}<p class="help">${appearances(group.count)}</p></div>`).join('')}</div>`;
  };
  showPair();
  const all = $('[data-action="recommended-all"]', card);
  if (all) all.onclick = () => {
    all.focus({ preventScroll: true });
    reviewPairs();
  };
  subjectDialogs.set(root, params => {
    if (params.has('review')) {
      reviewPairs();
      return true;
    }
    // Never open whichever pair happens to occupy an old recommendation's rank.
    const op = params.has('separate') ? 'separate' : 'merge';
    const selected = pairs.findIndex(([a, b]) => a.cover.id === params.get(op) && b.cover.id === params.get('with'));
    if (selected < 0 || !card.isConnected) return false;
    index = selected;
    showPair();
    reviewRecommendation(card, pairs[index], op);
    return true;
  });
  $('[data-action="recommended-skip"]', card).onclick = () => {
    if (pairs.length > 1) {
      index = (index + 1) % pairs.length;
      showPair();
      return;
    }
    skipped.add(card.dataset.pair);
    skippedRecommendations.set(root, skipped);
    card.remove();
    workspace.focus({ preventScroll: true });
  };
  for (const op of ['merge', 'separate']) {
    const control = $(`[data-action="recommended-${op}"]`, card);
    control.onclick = () => {
      control.focus({ preventScroll: true });
      reviewRecommendation(card, pairs[index], op);
    };
  }
}

function recommendedMerges(groups) {
  const ranks = new Map();
  for (const group of groups) {
    const rank = group.match;
    if (!Number.isInteger(rank) || rank < 1) continue;
    if (!ranks.has(rank)) ranks.set(rank, []);
    ranks.get(rank).push(group);
  }
  return [...ranks].sort(([a], [b]) => a - b).flatMap(([, pair]) => {
    const [group, target] = pair;
    return pair.length === 2 && !group.name && !target.name && group.kind === target.kind && group.key !== target.key ? [pair] : [];
  });
}

const matchQuestion = group => `Same ${kindLabel(group.kind).toLowerCase()}?`;

async function reviewPairs() {
  linkDialog('review');
  const title = 'Suggested merges';
  const placeholder = `<div><div class="skeleton-copy"></div><div class="merge-review">${skeletonPortrait}</div></div>`;
  dialog(title, loadingSkeleton('Loading suggestions…', 'recommended-review', placeholder.repeat(4)), true);
  const loading = $('.dialog-body', modal);
  try {
    const pairs = await api('subject-matches');
    if (modal.open && loading.isConnected) showPairReview(title, pairs);
  } catch (error) {
    if (!modal.open || !loading.isConnected) return;
    loading.innerHTML = `<p class="alert" role="alert">${html(error.message)}</p>${button('Try again', 'review-retry', { plain: true })}`;
    $('button', loading).onclick = reviewPairs;
  }
}

function pairFields(left, right) {
  return { key: left.key, ids: appearanceIds(left.members), target: right.key, target_ids: appearanceIds(right.members) };
}

function showPairReview(title, pairs, previous) {
  if (!pairs.length) {
    dialog(title, `<p>${previous ? 'Nothing was saved. ' : ''}There are no more pairs to review.</p>`);
    return;
  }
  dialog(title, `<form class="pair-review">
    <p class="help">Mark pairs to save. Select again to clear.</p>
    ${pairs.map((pair, i) => `<section class="review-pair" aria-labelledby="pair-${i}">
      <div class="section-head"><h3 id="pair-${i}">${i + 1}. ${matchQuestion(pair[0])}</h3>
        <div class="actions" role="group" aria-labelledby="pair-${i}">
          ${['Merge', 'Separate'].map(label => `<button type="button" class="button compact" value="${label.toLowerCase()}" aria-pressed="false">${label}</button>`).join('')}
        </div></div>
      <div class="recommended-review">${pair.map(({ members }, side) => `<div>
        ${pair.some(g => g.members.length > 1) ? `<p class="help">${appearances(members.length)}</p>` : ''}
        <div class="merge-review${members.length < pair[1 - side].members.length ? ' shorter' : ''}">${members.map(reviewPortrait).join('')}</div>
      </div>`).join('')}</div>
    </section>`).join('')}
    <div class="review-footer">${formErrorMarkup()}<div class="spread"><span role="status" class="help"></span>
      <button type="submit" class="button primary">Save choices</button></div></div>
  </form>`, true);
  const form = $('.pair-review', modal);
  const submit = $('button[type="submit"]', form);
  const choices = new Map();
  const sync = () => {
    const merges = [...choices.values()].filter(pair => pair.op === 'merge').length;
    $('[role="status"]', form).textContent = choices.size ? `${merges} to merge · ${choices.size - merges} to separate` : 'No pairs marked';
    submit.disabled = !choices.size || choices.size > 100;
    formError(form, choices.size > 100 ? 'Save up to 100 pairs at a time.' : '');
  };
  form.querySelectorAll('.review-pair').forEach((section, i) => {
    const pair = pairFields(...pairs[i]);
    // Preserve choices across a rerank only for the exact groups that were reviewed.
    const key = JSON.stringify(pair);
    const controls = section.querySelectorAll('button');
    const choose = op => {
      if (op) choices.set(key, { ...pair, op });
      else choices.delete(key);
      for (const control of controls) control.setAttribute('aria-pressed', control.value === op);
    };
    if (previous?.has(key)) choose(previous.get(key).op);
    for (const control of controls) control.onclick = () => {
      if (submit.hasAttribute('aria-busy')) return;
      choose(choices.get(key)?.op === control.value ? null : control.value);
      sync();
    };
  });
  sync();
  if (previous) formError(form, 'Suggestions changed. Nothing was saved. Check your choices.');
  bindForm(form, async () => {
    try {
      await saveSubjects({ op: 'review', pairs: [...choices.values()] }, 'Review saved.');
    } catch (error) {
      if (error.status !== 409) throw error;
      const current = await api('subject-matches');
      if (modal.open && form.isConnected) showPairReview(title, current, choices);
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
    const [source, other] = await Promise.all([group, target].map(g => api(`subjects/${encodeURIComponent(g.cover.id)}`)));
    if (!modal.open || !loading.isConnected) return;
    if (!card.isConnected || source.key !== group.key || other.key !== target.key
      || source.members.length !== group.count || other.members.length !== target.count) return changed();

    dialog(title, `<form>
      <div class="section-head"><p>${separate ? 'Keep these groups separate?' : 'Merge these two groups?'}</p>${formEnd(separate ? 'Separate' : 'Merge')}</div>
      <div class="recommended-review">${[source, other].map(({ members }, i) => `<section aria-labelledby="recommended-group-${i}">
        <h3 id="recommended-group-${i}">Group ${i + 1}</h3><p class="help">${appearances(members.length)}</p>
        <div class="merge-review">${members.map(reviewPortrait).join('')}</div>
      </section>`).join('')}</div></form>`, true);
    const form = $('.dialog-body form', modal);
    // Submit precisely what was reviewed; the server rejects changes made since then.
    const fields = { op, ...pairFields(source, other), recommended: true };
    bindForm(form, async () => {
      try {
        await saveSubjects(fields, separate ? 'Subjects kept separate.' : 'Subjects merged.');
      } catch (error) {
        if (error.status !== 409) throw error;
        if (modal.open && form.isConnected) changed();
      }
    });
  } catch (error) {
    if (!modal.open || !loading.isConnected) return;
    if (error.status === 404) return changed();
    modal.close();
    flash(error.message, true);
  }
}

function subjectGallery(groups, picking = false, matches = []) {
  const likely = matches.map(key => groups.find(g => g.key === key)).filter(Boolean);
  const rest = groups.filter(g => !likely.includes(g));
  const sections = [
    ['Likely matches', likely],
    ['Named', rest.filter(g => g.name)],
    ['Unidentified', rest.filter(g => !g.name && g.count > 1)],
    ['Single appearances', rest.filter(g => !g.name && g.count === 1), true],
  ];
  return sections.map(([title, items, collapsible]) => {
    if (!items.length) return '';
    const grid = `<div class="subject-grid">${items.map(group => {
      const portrait = `${portraitImage(group.cover)}<span>${html(group.name || kindLabel(group.kind))}</span>
        <span class="help">${photoCount(group.photos)}</span>${group.suggestions && !picking ? `<span class="review-count">${group.suggestions} to review</span>` : ''}`;
      return picking
        ? `<button type="button" class="subject" data-merge="${html(group.cover.id)}">${portrait}</button>`
        : `<a class="subject" href="${subjectUrl(group.cover.id)}">${portrait}</a>`;
    }).join('')}</div>`;
    if (!collapsible) return `<section><h2>${title}</h2>${grid}</section>`;
    const list = `<details ${items.length === groups.length ? 'open' : ''}><summary>${title} (${items.length})</summary>${grid}</details>`;
    const canAssign = !picking && groups.some(g => g.name && items.some(item => item.kind === g.kind));
    return canAssign ? `<section class="singles">${button('Select', 'singles-select', { plain: true })}${list}</section>` : list;
  }).join('');
}

function selectSingles(root, groups, previous = []) {
  const section = $('.singles', root);
  const select = $('[data-action="singles-select"]', section);
  const list = $('details', section);
  const names = groups.filter(g => g.name).sort((a, b) => a.name.localeCompare(b.name));
  const kinds = new Set(names.map(g => g.kind));
  const singles = groups.filter(g => !g.name && g.count === 1 && kinds.has(g.kind));
  list.open = true;
  list.hidden = select.hidden = true;
  const picker = document.createElement('div');
  picker.className = 'single-selection';
  picker.innerHTML = `<div class="photo-toolbar spread"><span role="status" class="muted"></span>
    <div class="actions">${button('Cancel', 'singles-cancel', { plain: true })}
      ${button('Assign name', 'singles-assign', { primary: true, compact: true })}</div></div>
    <div class="subject-grid">${singles.map(({ cover, kind }, i) => `<div class="photo-tile photo-choice">
      ${reviewPortrait(cover)}<input type="checkbox" aria-label="Select ${kindLabel(kind).toLowerCase()} ${i + 1}" value="${html(cover.id)}">
      <span class="photo-checkbox" aria-hidden="true">${icon('check')}</span></div>`).join('')}</div>`;
  section.append(picker);
  const boxes = [...picker.querySelectorAll('input')];
  const assign = $('[data-action="singles-assign"]', picker);
  const selected = () => singles.filter((_, i) => boxes[i].checked);
  const sync = () => {
    const choices = selected();
    const photos = new Set(choices.map(g => g.cover.photo_id));
    for (const [i, { kind, cover }] of singles.entries()) {
      boxes[i].disabled = choices.length > 0 && !boxes[i].checked &&
        (choices[0].kind !== kind || photos.has(cover.photo_id) || choices.length >= 1000);
    }
    $('[role="status"]', picker).textContent = choices.length ? `${choices.length} selected` : 'Choose one subject';
    assign.disabled = !choices.length;
  };
  // A retry can move a body crop to a face without changing the appearance ID.
  const reviewed = new Set(previous.map(g => JSON.stringify(g.cover)));
  boxes.forEach((box, i) => { box.checked = reviewed.has(JSON.stringify(singles[i].cover)); });
  picker.onchange = sync;
  $('[data-action="singles-cancel"]', picker).onclick = () => {
    picker.remove();
    list.hidden = select.hidden = false;
    select.focus();
  };
  assign.onclick = () => {
    assign.focus({ preventScroll: true });
    const choices = selected();
    assignName(root, choices, names.filter(g => g.kind === choices[0].kind), conflicts => {
      for (const box of boxes) if (conflicts.has(box.value)) box.checked = false;
      sync();
      modal.close();
    });
  };
  sync();
  if (!previous.length) {
    picker.scrollIntoView({ block: 'start' });
    boxes[0].focus({ preventScroll: true });
  }
}

function assignName(root, choices, names, deselect) {
  const covers = choices.map(g => g.cover);
  dialog(`Name ${appearances(covers.length)}`, `<form class="stack assign-name">
    <label>Existing name<select name="target" required>
      <option value="">Choose a name</option>${names.map((g, i) => `<option value="${i}">${html(g.name)}</option>`).join('')}
    </select></label>
    <div class="merge-review">${covers.map(reviewPortrait).join('')}</div>
    ${formEnd('Assign name')}</form>`);
  const form = $('.dialog-body form', modal);
  const target = field(form, 'target');
  target.focus();
  const portraits = $('.merge-review', form);
  target.onchange = () => {
    formError(form);
    for (const tile of portraits.children) tile.classList.remove('conflict');
  };
  bindForm(form, async () => {
    const group = names[target.value];
    target.disabled = true;
    try {
      const detail = await api(`subjects/${encodeURIComponent(group.cover.id)}`);
      if (!modal.open || !form.isConnected) return;
      if (detail.key === group.key && detail.members.length === group.count) {
        const photos = new Set(detail.members.map(r => r.photo_id));
        const conflicts = covers.filter(r => photos.has(r.photo_id));
        if (conflicts.length) {
          covers.forEach((r, i) => portraits.children[i].classList.toggle('conflict', photos.has(r.photo_id)));
          $('.conflict', portraits).scrollIntoView({ block: 'nearest' });
          formError(form, `${group.name} is already named in ${photoCount(conflicts.length)}. `);
          const error = $('.form-error', form);
          error.insertAdjacentHTML('beforeend', button('Deselect marked', 'singles-deselect', { plain: true }));
          $('button', error).onclick = () => deselect(new Set(appearanceIds(conflicts)));
          return;
        }
        await saveSubjects({
          op: 'assign', ids: appearanceIds(covers), boxes: covers.map(r => [r.x, r.y, r.w, r.h]),
          target: group.key, target_ids: appearanceIds(detail.members),
        }, `Name assigned to ${appearances(covers.length)}.`);
        return;
      }
    } catch (error) {
      if (error.status !== 409 && error.status !== 404) throw error;
    } finally {
      target.disabled = false;
    }
    const current = await fetchSubjects();
    if (!root.isConnected || !modal.open || !form.isConnected) return;
    showSubjects(root, current);
    if ($('.singles', root)) selectSingles(root, current.groups, choices);
    modal.close();
    flash('Appearances changed. Nothing was saved. Check your selection.', true);
  });
}

function reviewPortrait(region) {
  // Keep the camera’s calendar date and clock, regardless of its UTC offset.
  const capture = region.captured_at?.match(/^(\d{4}-\d{2}-\d{2})(?:[T ](\d{2}:\d{2})|$)/);
  if (!capture) return portraitImage(region);
  const [, date, clock] = capture;
  return portraitImage(region, `<time class="photo-caption capture-stamp" datetime="${html(region.captured_at)}">${date}${clock ? `<span> ${clock}</span>` : ''}</time>`);
}

function portraitImage(r, caption = '', alt = '') {
  const box = normalizedRegion(r);
  const fallback = box && r.photo_id != null ? ` data-thumb="${thumbUrl(r.photo_id)}" data-crop="${box.join(',')}"` : '';
  return `<span class="portrait-crop"><img loading="lazy" decoding="async" src="/api/portrait/${encodeURIComponent(r.id)}" alt="${html(alt)}"${fallback}>${caption}</span>`;
}

// Only download the whole thumbnail if the source portrait could not load.
document.addEventListener('error', event => {
  const img = event.target;
  if (!img.matches?.('.portrait-crop img') || img.hidden) return;
  const thumb = img.dataset.thumb;
  if (thumb) {
    delete img.dataset.thumb;
    img.classList.add('thumb-fallback');
    img.src = thumb;
  } else {
    img.hidden = true;
    img.insertAdjacentHTML('beforebegin', `<span class="portrait-unavailable" role="img" aria-label="Portrait unavailable">${icon('image')}</span>`);
  }
}, true);

document.addEventListener('load', event => {
  const img = event.target;
  if (!img.matches?.('.portrait-crop img')) return;
  if (img.classList.contains('thumb-fallback')) {
    const [x, y, w, h] = img.dataset.crop.split(',').map(Number);
    const { naturalWidth: width, naturalHeight: height } = img;
    const side = Math.min(width, height, Math.max(w * width, h * height) * 1.45);
    const start = (center, size) => Math.min(size - side, Math.max(0, center * size - side / 2));
    img.style.width = `${100 * width / side}%`;
    img.style.left = `${-100 * start(x + w / 2, width) / side}%`;
    img.style.top = `${-100 * start(y + h / 2, height) / side}%`;
  }
  img.classList.add('loaded');
}, true);

function exampleHint(kind, count) {
  if (count >= 2) return '';
  const subject = kind === 'cat' ? 'cat' : 'person';
  const example = kind === 'cat' ? 'a clear view of the cat' : 'a clear face';
  return `For name suggestions, confirm this ${subject} in ${count ? 'one more photo' : 'two different photos'} with ${example}.`;
}

function showSubject(root, groups, group, detail) {
  const { members, suggestions } = detail;
  let crops = $('.members .appearance-grid', root)?.classList.contains('crops') ?? !group.name;
  const others = groups.filter(g => g.kind === group.kind && g.key !== group.key);
  const hint = group.name ? exampleHint(group.kind, group.examples)
    : members.length > 1 ? 'Check the group before naming it. Split off any appearances that don’t belong.'
    : !members[0].recognizable ? 'This appearance can be named but won’t help suggest matches.' : '';
  const plain = { plain: true };
  const primary = { compact: true, primary: true };
  root.innerHTML = `<a class="subjects-back" href="#library/subjects">${icon('arrow')} All subjects</a>
    <div class="subject-head"><div><h1>${html(subjectTitle(group))}</h1><p class="help">${photoCount(group.photos)}${hint ? ` · ${hint}` : ''}</p></div>
      <div class="actions">${group.name ? button('Rename', 'subject-name', plain) : button('Name subject', 'subject-name', primary)}
        ${others.length ? button('Merge', 'subject-merge', plain) : ''}
        ${members.length > 1 ? button('Split', 'subject-split', plain) : ''}</div>
    </div>
    ${suggestions.length ? `<section class="matches" aria-labelledby="suggested-matches-title"><div class="section-head"><h2 id="suggested-matches-title">Suggested matches (${suggestions.length})</h2><div class="actions">
      ${button('Select all', 'match-all', plain)}${button('Reject', 'match-reject', { compact: true })}${button('Confirm', 'match-confirm', primary)}</div></div>
      ${appearanceGrid(suggestions, true, true)}</section>` : ''}
    <section class="members"><div class="section-head"><h2>${group.name ? 'Confirmed' : 'Appearances'}</h2>
      ${button(crops ? 'Show photos' : 'Show crops', 'subject-toggle', plain)}</div>${appearanceGrid(members, crops)}</section>`;

  const edit = (op, fields, message, follow) => saveSubjects({ op, key: group.key, ids: appearanceIds(members), ...fields }, message, follow);
  const name = () => nameSubject(group, others, edit);
  const merge = target => mergeSubject(group, others, edit, detail.likely_matches, target);
  const split = () => splitSubject(members, edit);
  $('[data-action="subject-name"]', root).onclick = name;
  if (others.length) $('[data-action="subject-merge"]', root).onclick = () => merge();
  if (members.length > 1) $('[data-action="subject-split"]', root).onclick = split;
  subjectDialogs.set(root, params => {
    if (params.has('name')) name();
    else if (params.has('split') && members.length > 1) split();
    else if (params.has('merge') && others.length) merge(params.get('merge'));
    else return false;
    return true;
  });
  const toggle = $('[data-action="subject-toggle"]', root);
  toggle.onclick = () => {
    crops = !crops;
    toggle.textContent = crops ? 'Show photos' : 'Show crops';
    $('.members .appearance-grid', root).outerHTML = appearanceGrid(members, crops);
  };
  if (suggestions.length) reviewMatches($('.matches', root), edit);
}

function appearanceGrid(items, crops, selectable = false) {
  return `<div class="appearance-grid${crops ? ' crops' : ''}">${items.map((item, index) => `<div class="appearance">
    <button class="photo-tile" type="button" data-action="photo-open" data-id="${html(item.photo_id)}" aria-label="Open photo for appearance ${index + 1}">
      ${crops ? portraitImage(item) : media(item.photo_id)}${item.excluded ? '<span class="photo-caption">Excluded</span>' : ''}</button>
    ${selectable ? `<input type="checkbox" name="region" value="${html(item.id)}" aria-label="Select appearance ${index + 1}">` : ''}</div>`).join('')}</div>`;
}

function reviewMatches(section, edit) {
  const all = $('[data-action="match-all"]', section);
  const confirm = $('[data-action="match-confirm"]', section);
  const reject = $('[data-action="match-reject"]', section);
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
  confirm.onclick = () => run(confirm, () => edit('confirm', { ids: selected() }, 'Matches confirmed.'));
  reject.onclick = () => run(reject, () => edit('reject', { ids: selected() }, 'Matches rejected.'));
  sync();
}

function nameSubject(group, others, edit) {
  linkDialog('name');
  const impact = group.name ? 'This also updates calendar rules that use this name.' : `This confirms the name for ${appearances(group.count)}.`;
  dialog(group.name ? `Rename ${group.name}` : `Name this ${kindLabel(group.kind).toLowerCase()}`, `<form class="stack">
    <p>${impact}</p>${nameInput(group.name, others.map(g => g.name).filter(Boolean))}
    ${formEnd(group.name ? 'Rename' : 'Confirm name')}</form>`);
  const form = $('.dialog-body form', modal);
  field(form, 'name').focus();
  field(form, 'name').select();
  bindForm(form, () => {
    const name = value(form, 'name');
    const target = others.find(g => g.name && sameName(g.name, name));
    return target ? confirmMerge(form, group, target, edit) : edit('name', { name }, 'Name saved.');
  });
}

function mergeSubject(group, others, edit, matches, linkedTarget) {
  const target = others.find(g => g.cover.id === linkedTarget);
  if (target) {
    linkDialog({ merge: target.cover.id });
    dialog('Merge subjects?', loadingSkeleton('Loading appearances…', 'stack', `<div class="merge-pair">${skeletonPortrait.repeat(2)}</div>`));
    const body = $('.dialog-body', modal);
    return run(null, () => confirmMerge(body, group, target, edit), error => {
      if (modal.open && body.isConnected) body.innerHTML = `<p class="alert" role="alert">${html(error.message)}</p>`;
    });
  }
  linkDialog('merge');
  dialog(`Merge ${group.name || 'subject'} with…`, `<div class="subjects merge-picker">${formErrorMarkup()}${subjectGallery(others, true, matches)}</div>`, true);
  const picker = $('.merge-picker', modal);
  if (linkedTarget) formError(picker, 'This match is no longer available.');
  picker.onclick = event => {
    const control = event.target.closest('[data-merge]');
    if (control) mergeSubject(group, others, edit, matches, control.dataset.merge);
  };
}

async function confirmMerge(source, group, target, edit) {
  const detail = await api(`subjects/${encodeURIComponent(target.cover.id)}`);
  if (!source.isConnected || !modal.open) return;
  if (detail.key !== target.key || detail.members.length !== target.count) throw new Error('This group changed. Open it again from Subjects.');
  linkDialog({ merge: target.cover.id });
  const name = target.name || group.name;
  const message = group.name && target.name ? `Merge ${html(group.name)} into ${html(name)} across photos and calendar rules.`
    : name ? `Confirm ${html(name)} for ${appearances(group.name ? target.count : group.count)}.` : 'Keep these appearances together as one unnamed subject.';
  dialog('Merge subjects?', `<form class="stack"><div class="merge-pair">${reviewPortrait(group.cover)}${icon('arrow')}${reviewPortrait(target.cover)}</div><p>${message}</p>
    ${!target.name && target.count > 1 ? `<div class="merge-review">${detail.members.map(reviewPortrait).join('')}</div>` : ''}${formEnd('Merge')}</form>`);
  bindForm($('.dialog-body form', modal), () => edit('merge', { target: target.key, target_ids: appearanceIds(detail.members) }, 'Subjects merged.'));
}

function splitSubject(members, edit) {
  linkDialog('split');
  dialog('Split subject', `<form class="stack"><p>Select the appearances that belong together in a new, unnamed subject.</p>
    ${members.some(item => item.body_only) ? '<p class="help">If you split off an appearance without a detected face, its label is removed and it leaves Subjects.</p>' : ''}
    <div class="split-grid">${members.map((item, i) => `<label>${portraitImage(item)}<input type="checkbox" name="region" value="${html(item.id)}" aria-label="Select appearance ${i + 1}"></label>`).join('')}</div>
    ${formEnd('Split off')}</form>`, true);
  const form = $('.dialog-body form', modal);
  const submit = $('button[type="submit"]', form);
  form.onchange = () => {
    const count = values(form, 'region').length;
    submit.disabled = !count || count === members.length;
    submit.textContent = count ? `Split off ${count}` : 'Split off';
  };
  submit.disabled = true;
  bindForm(form, () => {
    const ids = values(form, 'region');
    const selected = new Set(ids);
    const next = members.find(item => selected.has(item.id) && !item.body_only);
    if (next) return edit('split', { ids }, 'New subject created.', next.id);
    return edit('split', { ids }, 'Removed from Subjects.', members.find(item => !selected.has(item.id)).id);
  });
}

function saveSubjects(command, message, follow) {
  return updateWorkspace(async () => {
    const routeBefore = pageHash();
    const body = $('.dialog-body', modal);
    await api('subjects', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(command) });
    try {
      await readState();
      if (pageHash() !== routeBefore) return;
      if (follow && pageHash() !== subjectUrl(follow)) location.hash = subjectUrl(follow);
      else if (command.op === 'assign') {
        const root = $('.subjects', workspace);
        const subjects = await fetchSubjects();
        if (root?.isConnected) {
          updateLibraryDetail();
          showSubjects(root, subjects);
        }
      } else render();
      flash(message);
    } catch (error) {
      flash(`${message} Could not reload the library: ${error.message}`, true);
    } finally {
      if (modal.open && body?.isConnected) modal.close();
    }
  });
}
