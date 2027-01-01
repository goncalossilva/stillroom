# Using Stillroom

[Connect your first frame](../README.md#your-first-frame), then use the five dashboard views below. Cmd-click (Ctrl-click on Windows or Linux) a photo, subject, theme, frame name or calendar entry to open it in a new tab. To share a view, copy the browser address. Links open saved data, not unsaved edits or deletion prompts.

In Photos, Subjects and Themes, press Tab to enter or leave a grid. Use the arrow keys to move between tiles, Home or End to reach either end of a row, and Page Up or Page Down to move a screen at a time.

## Frames

If **Add frame** doesn’t find your Canvas, keep the frame awake and choose **Add by IP**. Enter its private IPv4 address and check the device and orientation before registering it.

**Current** shows the last photo the frame confirmed, or a previous gallery thumbnail if available before the first confirmation.

Select the frame’s name for its last contact, battery, firmware and [display history](frame-delivery.md#from-preview-to-current). A battery icon appears at 20% or less. Stillroom flags a wake that’s more than five minutes late.

**Preview** shows the next crop for each frame. If a special date applies to that refresh, open it below **Next wake**.

Use **?** in either view to see [why Stillroom picked the photo](photo-selection.md). **Current** shows the explanation saved with the confirmed delivery. Open a current, upcoming or past photo to see its details.

Switch between views without sending anything. The e-ink effect plays only on the first switch after you open or reload the dashboard.

- **Show now** sends the preview to an awake frame’s gallery without moving its next wake. An accepted upload doesn’t confirm that the screen changed.
- **Sync now** reads an awake frame’s status without changing its settings.
- **Smart Enhance** lifts shadows in darker photos. Turn it on when adding or editing a frame. It affects previews and photos sent to that frame, not the library, device settings or mobile app.

## Photos

Choose **Upload photos** in Photos or drop files anywhere on any dashboard tab. Stillroom accepts JPEG, PNG, HEIC and HEIF files up to 256 MiB and 64 megapixels each.

You can switch dashboard tabs while an upload runs. Progress stays at the bottom of the screen. Choose **×** beside the progress bar to cancel. Photos already imported stay in the library.

If any uploads fail, select the failure count to see which files failed and why. The notice stays until you dismiss it.

Stillroom keeps one copy of each photo and starts [photo analysis](photo-analysis.md) automatically. Groups and suggestions appear when analysis finishes.

Photos are grouped by date, including [estimated dates](photo-analysis.md#where-photo-dates-come-from). **Unknown date** comes last. Choose **Hide dates** for one continuous grid in the same order, or **Show dates** to bring the groups back. Your browser remembers the choice.

Open a photo to see its filename. Browse with the arrow keys, **Previous** and **Next**, or a horizontal swipe. Close the photo to return to your place in the gallery.

- **Estimated** appears in photo details, not on the grid. Choose **Edit date** to correct any photo or date an undated one. **Reset to original** removes your correction.
- Select a numbered box to label a person or cat. Select a name below the photo to open the subject, or **Edit** to change the label. Tap outside the boxes or use the eye button to hide or show them.
- If Stillroom missed someone, choose **Draw a region** and box one face or one cat. To delete a drawn box, open its label and choose **Remove region**.
- Under **Themes**, select a theme’s name to open it. **Confirm** or **Reject** a suggestion, or use the checkbox to change whether the photo belongs to that theme. Choose **Use automatic matching** next to a **Confirmed** or **Rejected** theme to undo your decision, even on a photo excluded from frames.
- **Exclude from frames** takes a photo out of rotation without losing your reviews.
- **Delete photo** removes Stillroom’s copies, labels and scores after confirmation. It doesn’t erase delivery history or copies sent to a frame’s gallery.
- To delete several photos, choose **Select**, pick the photos, then choose **Delete**. Shift-click to select a range, or use **Select all** (Cmd+A or Ctrl+A) for the whole library. **Clear** unchecks all photos. **Cancel** or Escape leaves selection without deleting anything.

## Subjects

**Named** and **Unnamed** show people and cats with the most appearances first. Naming a group confirms all its appearances. Use **Split** first if someone doesn’t belong.

Open a named person or cat and choose **Edit** to change their name or how often they appear. Under **Show on frames**, choose **Normal** (default), **More often** or **Favorite**. This [favors photos where they’re visible](photo-selection.md#why-do-i-see-some-people-more-often) on all frames without reserving turns. Renaming updates calendar rules. Merging into another named subject keeps that subject’s setting.

- Open a portrait or photo to browse that section with **Previous** and **Next**, the arrow keys or a horizontal swipe. A photo with several appearances is shown only once.
- **Suggested merges:** **Merge** groups appearances without naming them. **Separate** remembers that they’re different. **Skip** leaves the decision for later. With several pairs, choose **Review all** to save multiple decisions together. Unmarked pairs stay undecided.
- **Manual merges:** When you choose **Merge** for an unnamed person, **Likely matches** can show up to three candidates. You can still pick someone else.
- **Bulk naming:** Choose **Select** beside **Unnamed**, pick groups or single appearances of the same person or cat, then choose **Assign name**. Review all the portraits and enter a new name or choose an existing one. Each photo can appear only once in the selection. Choose **Cancel** or press Escape to return to browsing without losing your place.
- **Name suggestions:** Confirm the same name in at least two different photos with usable face or cat crops. Drawn boxes can count once Stillroom finds a usable crop. Excluded photos don’t count. Suggested names count for your frames, but only confirmed names can help identify more photos. Open the subject to browse its suggestions. Choose **Select** beside **Suggested matches**, then pick appearances or use **Select all** (Cmd+A or Ctrl+A). Press Enter to toggle the focused appearance, or Shift-click or Shift+Space to select a range within the section. Choose **Confirm** or **Reject** to save the selection together, or **Cancel** (Escape) to leave it unchanged.

Stillroom won’t ask you to name a person without a detected face. Body-only detections under **Other detections** can still help frame the photo. Existing confirmations remain editable. [Background people](photo-analysis.md#background-people) don’t affect matching, calendar rules, cropping or variety.

## Themes

Open a starter theme or choose **Add theme** and describe what you’d see in the photo. **Edit theme** lets you change its name or description. Stillroom checks your photos automatically when the description changes.

- **Suggested matches** and **Confirmed** photos both count for your frames. **More possible matches** don’t count unless you confirm them.
- Open a photo and browse that section with **Previous** and **Next**, the arrow keys or a horizontal swipe. Reviewing a match won’t change the order while the photo is open.
- To review several photos, choose **Select** beside a section heading. Tap photos, Shift-click a range, or use **Select all** (Cmd+A or Ctrl+A) for up to 800 photos at a time. Confirm or reject your selection, or choose **Cancel** to return to browsing without changes.
- To undo a decision, select photos under **Confirmed** or **Rejected** and choose **Use automatic matching**. Rejected photos stay in your library.

## Calendar

In **Default schedule**, choose days and one or more local times, or hours and one start time. Hourly schedules continue across midnight. For example, every five hours from 21:15 continues at 02:15 and 07:15. Changes take effect when the frame checks in, without waking it early.

Under **Special dates**, choose **Add date** to set different photos or times for one or more frames. Keep **Default**, refresh **Every few hours** starting on the first day, or pick **Specific times**. For a date range, you can also choose how many days to wait between repeats.

If dates overlap, each frame uses the first matching date in the list. **Reorder** special dates to change which date takes precedence. The calendar icon marks dates active today. Hover over or tap **!** to see which frames will use another date instead. This also works while you edit, before you save.

If you choose both names and themes, a photo must match at least one of each. See [How Stillroom picks the next photo](photo-selection.md) for examples and details on rotation across frames.
