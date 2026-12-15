# Stillroom for BLOOMIN8 Canvas

Stillroom is a self-hosted photo scheduler for one or more BLOOMIN8 Canvas frames. Upload photos from your browser, choose when each frame should change, and preview the next picture for each room.

For a birthday, you can show only photos of someone you’ve named. For a holiday, describe a theme in your own words. Stillroom varies the scenes, companions and years across frames. If nothing fits, the frame keeps its current picture.

- **Local by design.** Stillroom keeps a resized JPEG and thumbnail, not the original. It crops review portraits from the larger copy as needed. The offline worker analyzes photos on the CPU. No GPU, cloud photo service or Home Assistant is required.
- **You decide who’s who.** Stillroom groups similar faces and cats. Only names you confirm count toward calendar rules. Your theme choices override the model.
- **The frame sets the pace.** Stillroom uses [Schedule Pull](https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md). A sleeping frame gets changes on its next wake, not immediately.

## Quick start

You need a Canvas with Schedule Pull support, a Linux host running Docker Compose (ARM64 or x86-64 with AVX2, AES and PCLMULQDQ), and a LAN address reachable by both your browser and the frames. In a VM, check the guest CPU flags: some virtual CPU profiles expose AVX2 but omit PCLMULQDQ.

**There’s no login.** Anyone who can reach the dashboard can browse, upload and delete photos and manage your frames. Keep it on a trusted LAN, away from the internet and guest networks.

```sh
mkdir stillroom && cd stillroom
curl -fsSLO https://raw.githubusercontent.com/goncalossilva/stillroom/main/compose.yaml
curl -fsSL https://raw.githubusercontent.com/goncalossilva/stillroom/main/.env.example -o .env
```

1. In `.env`, set `APP_URL` to the address both browsers and frames will use. For example, `http://192.168.1.10:13536` on a trusted LAN, or `https://stillroom.example.com` behind an [internal HTTPS proxy](DEPLOYMENT.md#internal-https-deployment). Use your own address, without a path.
2. Run `docker compose up -d` and open that address. The image includes the models.
3. In **Photos**, click **Upload photos** and choose JPEG, PNG or HEIC/HEIF files. Each photo can be up to 256 MiB and 64 megapixels. Exact duplicates aren’t added again. Analysis starts automatically and can take a while for a large upload. The dashboard updates as photos are processed and shows new groups and suggestions when analysis finishes. Keep your originals separately.

## Try one frame

1. Open **Calendar** to review your timezone and refresh times. New installations start with a daily refresh at 05:00 in `Europe/Lisbon`.
2. Wake the frame. In **Frames**, choose **Add frame** to search the network, or use **Add by IP** to enter its private IPv4 address. Confirm the device and orientation. Registration replaces its upstream schedule.
3. In **Frames**, choose **Preview** to see the next scheduled photos and **Current** to return. Switching views only changes the dashboard. Stillroom fills the screen, keeping faces and other subjects in view where possible. If a lone cat doesn’t fit, Stillroom favors its head when it can locate it. Hover over or tap **?** to see why it picked a photo. If the frame is awake, **Show now** sends that crop immediately without changing the wake schedule.
4. In **Subjects**, check the groups and name people or cats. You can also open a photo to label someone Stillroom missed.
5. In **Calendar**, expand **Themes** below **Special dates** to edit the six starter themes or describe your own.

In **Current**, a battery icon appears at 20% or less. Hover over it, focus it or tap it to see the charge. **Frames** flags a wake that’s over five minutes late. Choose a frame’s name for its last contact, battery, firmware and display history. Open a current, predicted or past photo to see its details in the library. **Sync now** reads an awake frame without changing its settings. Until the first confirmed display, Stillroom can show a thumbnail of the frame’s previous gallery picture if the device makes it available.

Enable **Smart Enhance** when adding or editing a frame to lift shadows and boost color in darker photos. It’s off by default. Stillroom applies its own adjustment to Preview, scheduled pictures and **Show now**, not to your library or the frame’s settings. It doesn’t sync with the mobile app.

Only a display acknowledgement confirms a scheduled picture. A download or an accepted **Show now** upload isn’t confirmation. Retries for the same wake reuse the same offer.

In **Calendar**, choose days and one or more local times, or hours and one start time. An hourly schedule repeats across midnight from the day you set it. A special date can set its own interval starting on its first day. For example, every five hours from 21:15 continues at 02:15 and 07:15 if the date range continues. Times follow the household clock. Changes take effect when the frame next checks in, without waking it early.

The highest-priority rule for the frame and local date wins. When a rule specifies both names and themes, a photo needs at least one match from **each** list. Among eligible photos, Stillroom favors different main subjects across frames, based on the names you’ve confirmed and how much of each subject is visible in the crop. Unnamed photos can still be picked. Capture dates help vary the selection, not infer age.

[How Stillroom picks the next photo](docs/photo-selection.md) explains how far back it looks, how frames coordinate and why some people appear more often.

## Manage your library

Copy the address while a photo, frame, subject review, theme or special date is open to share that view with someone who can reach Stillroom. Links open the current saved data, not unsaved edits or a deletion prompt.

Photos load as you scroll, grouped by the date on the camera. Photos without a capture date appear last under **Unknown date**. Open a photo to see its filename. Browse with **Previous** and **Next**, the left and right arrow keys, or a horizontal swipe on the photo. Close it to return to your place in the gallery.

Choose **Delete photo** to review it before confirming. To delete several photos, choose **Select**, pick the photos, then choose **Delete**. To select a range, pick the first photo and Shift-click the last, even if the first is no longer on screen.

Deletion removes Stillroom’s copies, names, annotations and scores for those photos, but keeps delivery history. To keep a photo and its reviews without showing it on frames, use **Exclude from frames** instead.

In **Subjects**, review possible matches between unnamed groups. When available, each portrait shows the camera’s original date and time. **Merge** keeps the two groups together without naming them. **Separate** remembers they’re different, while **Skip** leaves the decision for later. When there’s more than one pair, choose **Review all** to mark pairs individually and save your decisions together. Unmarked pairs stay undecided. You can also merge groups yourself or **Split** out appearances that don’t belong.

In a photo, choose a box to label a person or cat. Choose a name below the photo to open that subject, or **Edit** to rename or remove the label. Click outside the boxes to hide them, then click the photo again to bring them back. The eye button does the same.

Stillroom only asks you to name a detected person when it finds a face. Body-only detections stay under **Other detections** in the photo and can still help frame it. Existing confirmations remain editable. Small, distant people are marked as background and don’t affect matches, calendar rules, cropping or variety. On upgrade, Stillroom removes existing labels from [detections classified as background](worker/README.md#what-the-models-do). Cats and boxes you draw yourself are unaffected.

When you open an unnamed person and choose **Merge**, **Likely matches** shows up to three candidates first, including named people when there’s enough evidence. You can still pick someone else. Naming a group confirms all its appearances. Renaming a subject also updates calendar rules.

To name several appearances at once, expand **Single appearances** and choose **Select**. Pick the same person or cat in different photos, choose **Assign name**, then review the crops and enter a new name or choose a suggested one.

Stillroom can suggest a name after you confirm it in at least two different photos with a clear face or usable cat crop. Drawn boxes and excluded photos don’t count toward those examples. Open the subject to confirm or reject suggested matches together.

[Deployment and backups](DEPLOYMENT.md) · [Models and indexing](worker/README.md) · [Frame simulator](tests/frame_simulator/README.md)

## License

Stillroom is licensed under the [MIT License](LICENSE). The [bundled models](worker/licenses/NOTICE.md), [fonts](static/fonts/OFL.txt), dependencies and [test photos](worker/README.md#development-checks) retain their own terms.
