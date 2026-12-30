# How Stillroom analyzes photos

**Suggested names and themes count for your frames.** A suggestion is never evidence for another suggestion. Only names you confirm can help Stillroom recognize someone in another photo.

## Where photo dates come from

Stillroom reads the capture date from EXIF, XMP or IPTC metadata. It keeps the day at the camera, even if you open the photo in another time zone. If the file contains only a day, Stillroom doesn’t invent a time.

When the capture date is missing, Stillroom looks for a camera timestamp in the filename, then a digitization date, a date-only filename or a modification date embedded in EXIF. These are **estimates**. If none is available, the date stays unknown. Stillroom never uses the upload date or the file’s modification time on your device.

A correction in **Photos → Edit date** takes precedence. Uploading the exact original again can improve the underlying date without creating another photo or replacing your correction.

## What the boxes mean

Each box marks one *appearance* of a person or cat in a photo. Finding a subject and recognizing it in another photo are separate tasks.

Stillroom looks for faces upright and with the whole photo turned 90° in either direction. On larger photos it also checks a second size. These checks don’t change how the photo is displayed.

On upgrade, Stillroom checks existing photos once with the same people detector it uses for uploads. A clear one-to-one match keeps the name and reviews on the new face box unless the face is now [in the background](#background-people). Stillroom removes old body labels and any old face or drawn person box without a clear match. You can review new faces in **Subjects**.

Stillroom also rechecks automatically detected cats once with the current detector. Drawings and unchanged cat boxes keep their names. If a box changes or disappears, its name doesn’t transfer. Review new cat boxes in **Subjects**.

A cat’s face can look like a person to the face detector. If a detected face falls entirely inside a detected cat, Stillroom checks the face up close and with a little more context. When those views disagree on a large face, it checks a smaller copy too, including a closer look at the center. Evidence of a person in any view keeps the box. A cat’s face can still guide framing without appearing as a person in **Subjects**.

The upgrade also checks existing detections. It skips drawings, named faces, rejected names and manually grouped faces. **Keep separate** tells Stillroom not to group two appearances, not whether either is a person. If that’s the only review, the face must look like a cat at both resolutions and a second detector must find a cat’s head in the same spot before Stillroom removes it. Separations between remaining appearances still apply.

For people, Stillroom lines up the eyes, nose and mouth before comparing faces. If it can’t get a usable alignment, it retries the face crop at different sizes and every 45° around the full circle.

Stillroom looks for each cat’s head, even in group photos. It tries several angles for tilted heads. If it can’t tell which cat a head belongs to, the numbered box and portrait show the visible body instead. Matching always uses the body. Boxes you draw stay as drawn.

You can label a numbered box even when Stillroom can’t use it for matching. If it missed someone, choose **Draw a region** and box one face or one cat. Include the cat’s visible body if possible.

### Background people

A tiny face counts as background only if there’s a much larger face in the same photo. That keeps a row of equally small faces in a group shot. A small body without a detected face can also count as background.

Background people don’t affect matching, Calendar rules, cropping or variety. This filter applies only to detected people, not cats or drawn boxes.

A prominent body without a detected face can still help frame the picture. Stillroom won’t ask you to name it.

## Why isn’t there a name suggestion?

Stillroom needs **two other photos** with the same confirmed name and usable face or cat crops. Excluded photos don’t count. Both examples must look similar to the new appearance, and a close match to a competing name can rule out a suggestion.

A box you draw can also count once Stillroom finds a usable crop. Your label is saved while the check is pending; reopen the photo later to check the result. Even if the box can’t be used for matching, the label can still count for your frames.

## How groups differ from names

Stillroom groups close matches in [Subjects](dashboard.md#subjects) without naming them. It won’t automatically group two appearances from the same photo or undo a separation. Check the group before naming it: the name applies to every member. Use **Split** first if someone doesn’t belong.

- **Suggested matches** appear under a name. **Confirm** adds that appearance to the subject. **Reject** rules out that name for that appearance.
- **Suggested merges** ask whether two unnamed groups or singles belong together. Merging them doesn’t give them a name. **Separate** records a decision. **Skip** leaves it open.
- **Likely matches** can appear when you choose **Merge** for an unnamed person. They’re a shortlist of up to three named or unnamed subjects. Merging into a named subject confirms that name for the group.

## How themes match

Describe what you’d see in the photo. “Candles on a cake, party hats and balloons” gives Stillroom more to compare than “a special day.” It compares the whole picture with each theme description, so a photo can match several themes or none. Renaming a theme doesn’t change the comparison. Editing its description does.

In [Themes](dashboard.md#themes), **Suggested matches** are strong enough to count automatically. **More possible matches** are for review only. If a special date uses that theme, photos taken near the occasion can move up the review list. A date alone can’t put a photo on the list or qualify it for a frame.

Choose **Confirm** or **Reject** to override a match. The choice survives a description change and affects only that photo. **Use automatic matching** removes the override. Checking a theme in photo details saves a confirmation.

## How a photo fits the frame

Stillroom fills the screen without stretching the image. It slides the crop to keep as many faces whole as possible, giving extra weight to prominent and named subjects. If a lone cat won’t fit, Stillroom tries to keep its head in view. Check the crop in **Frames → Preview**. [Who’s visible in the crop](photo-selection.md#why-do-i-see-some-people-more-often) affects how Stillroom varies upcoming picks.

**Smart Enhance** is optional per frame. Stillroom independently implements the BLOOMIN8 app’s default Gaussian shadow curve and Natural color mode. Before cropping, it checks 16 areas of the photo, giving extra weight to the center and the darkest area. It skips bright photos and those with little shadow.

The preview and the photo sent to the frame use the same adjustment. Recognition, photo selection and the saved library image stay unchanged.

## What stays on the server

The worker analyzes photos locally on the CPU, without network access. Stillroom saves an upright JPEG and a thumbnail stripped of the original metadata. The catalog stores the filename, photo date and its source when available, any date correction, boxes, reviews and numeric descriptions of scenes, faces and cats for comparison. Keep [backups](../DEPLOYMENT.md#back-up-and-restore) private and save your originals separately.

- **Exclude from frames** stops rotation, frame downloads and automatic subject matching for that photo. You can still edit it and restore it to rotation with your reviews intact.
- **Delete photo** removes the photo’s images, labels and analysis. Stillroom warns if a file couldn’t be removed. [Delivery records](frame-delivery.md#from-preview-to-current) remain, including the photo’s content ID and the reason it was picked, which can mention a name or date. Deletion doesn’t erase copies on frames or in backups.

For model choices, matching thresholds and indexing details, see the [worker guide](../worker/README.md).
