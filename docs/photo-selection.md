# How Stillroom picks the next photo

Stillroom chooses **photos, not people**. It first finds the photos allowed by the Calendar, then picks the highest-scoring one for each frame. It favors variety without trying to give everyone equal time.

In **Frames**, use **?** on a current or upcoming photo to see what gave it the biggest advantage over the next-best match. For example, if both photos are from 2026 but only one features a favorite, the explanation can point to your preference rather than the year. If the top photos tied or only one qualified, Stillroom says so.

**Reconstructed** means Stillroom replayed an older pick using the saved offers and today’s library. The same photo won again, but the original comparison wasn’t recorded.

## Which photos can win?

Only available photos that aren’t excluded can win. Stillroom uses the first special date in Calendar that matches the frame and local day. Rules don’t stack.

- A list of names requires **at least one** confirmed or suggested name. Unnamed groups and possible merges don’t count.
- A list of themes requires **at least one** confirmed or suggested theme. Your choices override automatic matches. Photos under **More possible matches** don’t count.
- With both lists, the photo must match **both** conditions. With neither, even an unnamed or undated photo can win.

If nothing qualifies, the frame keeps its picture. Stillroom doesn’t relax the rule. If only one photo qualifies, it can repeat.

## Why do I see some people more often?

Someone in 100 photos has more chances to appear in a different scene, year or combination of people than someone in five. Stillroom doesn’t give them 20 times the weight, nor does it reserve turns for the person with fewer photos. It scores each photo on its own merits.

In **Subjects → Edit → Show on frames**, **More often** and **Favorite** give photos of that person or cat an advantage over **Normal**. A close-up gets more of a boost than a tiny face in a crowd. When someone comes up again as a smaller subject, their preference gives less of a boost. The boost recovers as the earlier pick ages. Someone cropped out of the picture adds nothing. Several preferred subjects can contribute, up to a shared limit. These choices don’t guarantee a particular frequency or override the Calendar.

After a close-up of someone, another portrait of them is less attractive than a portrait of someone new, all else equal. Adding a small companion to the second portrait won’t cancel out the repeated lead. A group shot where the same person is barely visible gets a smaller penalty.

Three distinctions matter:

- **Calendar eligibility** uses confirmed and currently suggested names in the full photo, even if a particular frame crops someone out.
- **Upcoming picks** use the actual crop for each frame. A name outside the crop contributes nothing to variety. An unnamed subject can still stand out, but Stillroom can’t track that person by name. Background detections don’t count.
- **Past offers** use the names confirmed or suggested in the full photo **now**, not a record of who was visible in the old crop. Rejecting a suggestion today can therefore change how that photo counts in history.

When a special date requires one particular name, Stillroom doesn’t penalize that name for repeating or reduce its preference boost. It can still vary companions, and it puts more weight on changes of scene and year.

[Photo dates](photo-analysis.md#where-photo-dates-come-from) can help vary the year and favor pictures taken near a named occasion. Stillroom uses your corrections, recorded capture dates, dates retained from older imports and estimates from camera-style filename timestamps. Weaker estimates affect only the gallery. Photo dates never set wake times or decide which photos qualify.

## How far back does it look?

A scheduled **offer** counts as soon as Stillroom gives a frame the photo URL, even if the frame hasn’t downloaded it. A reported failure or a wake with no photo doesn’t count. A retry reuses the offer if the frame sends the same `pull_id` or `cron_time`. Without either match, Stillroom treats the request as a new wake.

Opening Preview doesn’t count either. An accepted **Show now** upload does: it consumes the pick without moving the next wake or confirming that the screen changed.

| When choosing for one frame | What matters |
| --- | --- |
| That frame | Its last **12** qualifying offers, with more weight on recent ones. |
| Each other frame | Its most recent qualifying offer. Not its last 12. |
| Every frame, including this one | Its latest confirmed photo, even if older than the recent window. |
| Other upcoming picks | Photos already planned for the other frames, including picks made earlier in the same planning pass. |

The clock is **offers, not days**. With one daily refresh and no manual uploads or failures, today’s offer is first, yesterday’s is second and the offer from 11 days ago is twelfth. At one refresh every two hours, the same window covers about a day. A week asleep doesn’t age a frame’s own offers.

| Offer on this frame, newest first | 1st | 2nd | 3rd | 4th | 7th | 12th |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Recency weight | 100% | 90% | 69% | 50% | 20% | 7% |

These are comparison weights, not probabilities. If a person appears in several recent photos, the **strongest** historical weight counts, not the sum. Even the twelfth offer can keep a name from earning the novelty bonus.

**Display history** in frame details shows the last eight photo offers, including failures, plus the latest confirmed one if it’s older. That’s a display limit, not a retention policy. Expiring a download doesn’t erase its history. [Deleting a photo](../src/engine/photos.rs) removes its images and labels but preserves the delivery record.

### Repeating the exact photograph

There’s a separate, longer memory for individual photos. With **N** available, non-excluded photos, Stillroom discourages reusing any photo in the last **N** qualifying offers **across the whole household**. With 600 photos and three daily frames, that’s about 200 days. It doesn’t track everyone in those photos for 200 days.

The window counts offers, not distinct photos. A photo offered twice gets twice the base household penalty of one offered once. Further offers still take up slots, but the penalty stops growing. That way, if a long-running special date allows only two photos, Stillroom can still favor the one you didn’t just see.

Once half a rotation has passed since the photo’s last offer, Stillroom gradually reduces this penalty if a preferred subject is visible. The separate penalties for recent repeats and near-duplicates stay in full effect. There’s no guarantee that every photo appears before any repeats. A special date doesn’t shrink the household window to its shortlist.

## How a preview becomes an offer

Stillroom keeps one next pick per frame. Opening Preview repeatedly doesn’t shuffle the photos. Changes to names, display preferences, suggestions, photo dates, availability, theme matches, Calendar rules or crops can invalidate saved picks. Rotating one frame can change another frame’s pick because the two crops may now show the same person. Reviewing unnamed pairs doesn’t change picks. If a frame wakes late on a different local day, the new day’s rules apply.

Stillroom considers saved picks first, then fills missing ones in wake order. Each choice influences the next; it doesn’t try every possible combination. A pull consumes only that frame’s pick. The photo and crop are fixed for that offer, although excluding or deleting the photo can prevent a later download. A frame’s acknowledgement is its report of success, not an independent reading of the screen.

## Scoring reference for developers

[The planner](../src/selection.rs) is deterministic. `PlanBatch` orders pending picks by the later of the scheduled wake and now, then by frame ID. `choose` breaks equal scores by ascending photo ID. `Match::of` filters first; `References::score` then adds the following terms. Larger scores win.

| Term | Calculation |
| --- | --- |
| Subject and theme | `0.55 × subject prominence + 0.35 × best matching rule theme score`. Manual inclusion scores 1; automatic eligibility starts at 0.65. |
| Named variety | `0.4 × strongest novelty − 0.7 × strongest repetition`, weighted by prominence in the candidate crop. |
| Scene and year | Reward distance from reference photos. Coefficients are 0.45 and 0.35, or 0.75 and 0.60 for rules with names. Missing dates or incompatible scene vectors aren’t evidence of variety. |
| Calendar proximity | For rules with names, up to 0.25 for capture month/day near the start of the occasion, falling to zero at 31 days. |
| Subject preference | Add `bonus = 0.9 × min(1, sum of visible preferences)`. For each distinct subject, let `s = √(a / max(m, 0.0625))` using their largest visible area `a` and the largest subject area `m`. Multiply their strength (0, 0.4 or 0.8) by `s × (1 − exposure × (1 − s))`. Exposure is the strongest historical or planned name weight, or zero for a sole required Calendar name. This blends from square-root to linear area weighting as exposure rises. |
| Repeat penalty | Subtract the **largest** of `6 × exact-repeat weight`, `3 × near-duplicate weight` (scene cosine ≥ 0.92), or the household penalty below. |

The household penalty is `min(2, offers of this photo in the rotation) × (1 − bonus × clamp(2 × age − 1, 0, 1))`. Age is the position of its most recent qualifying household offer (newest = 1) divided by **N**.

`References::new` uses `1 / (1 + (i / 3)²)` for this frame’s offers, with `i = 0` for the newest. Other frames’ latest offers, every frame’s latest confirmation and cached plans have weight 0.9. New plans have weight 1.0. Overlapping references keep the maximum. These weights affect names, scenes, years and recent repeats, not Calendar eligibility or the household window.

`Photo::visible_subjects` uses the same [cover crop](../src/device/rendition.rs) as rendering. For a named region covering fraction `a` of the crop, with largest visible subject area `m`, `VisibleSubjects::name_weight` is `min(1, 2 × √a × a/m)`. This discounts small companions even if the main subject is unnamed. `subject_variety` gives novelty only to names absent from history, reduced by their prominence in other plans. The square root applies to **visible area**, never to a person’s photo count.

For changes, follow `load_history` and `load_photos` for the two windows, [plan invalidation](../src/engine.rs), [scheduled offers and acknowledgements](../src/engine/protocol.rs) and [Show now](../src/engine/frames.rs). The planner tests in `src/selection.rs` cover eligibility, cached plans, simultaneous wakes, crop visibility and rotation beyond 12 offers.
