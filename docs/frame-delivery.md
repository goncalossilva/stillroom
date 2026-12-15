# How photos reach a frame

With Schedule Pull, **the Canvas calls Stillroom** when it wakes. You can close the dashboard, but the server must be reachable at refresh time.

## What the frame remembers

When you [add a frame](../README.md#your-first-frame), Stillroom checks its serial number and replaces its schedule. It sends the awake frame the server address (`APP_URL`) and a private token, then sets the first wake for about a minute after registration. Each scheduled check-in sets the next wake.

Changing the Calendar doesn’t wake a sleeping frame. If you move a daily refresh from 08:00 to 07:00, the frame still wakes at 08:00 as planned. At that check-in, Stillroom tells it to wake at 07:00 the following day.

## From Preview to Current

**Preview** shows the [next planned photo](photo-selection.md#how-a-preview-becomes-an-offer). Opening it doesn’t contact the frame. Here’s what happens at a scheduled wake:

```mermaid
sequenceDiagram
    participant C as Canvas
    participant S as Stillroom
    C->>S: Ask for a photo
    alt A photo qualifies
        S-->>C: Photo URL and next wake
        C->>S: Request the photo
        S-->>C: JPEG sized and cropped for this frame
        C->>S: Report success or failure
    else No photo qualifies
        S-->>C: Next wake only (keep the current picture)
    end
```

Stillroom records the **offer** when it gives the frame the URL. The photo, crop, orientation and Smart Enhance setting are now fixed for that offer. **Preview** can move on to the next pick before **Current** changes.

Select the frame’s name to see **Display history**. Times refer to offers and uploads, not screen changes.

| Status | What Stillroom knows |
| --- | --- |
| **Offered** | Stillroom issued a URL. It hasn’t received a result, even if the frame downloaded the JPEG. |
| **Display failed** | The frame reported failure. The status alone doesn’t tell you which step failed. |
| **Confirmed** | The frame reported success. Stillroom can’t independently read the physical screen. |
| **Uploaded, unconfirmed** | The frame accepted a **Show now** upload. This path has no display confirmation. |

**Current** shows the most recent confirmed photo. Before the first confirmation, Stillroom may show a thumbnail from the frame’s gallery. Neither is a live view.

## If the picture didn’t change

- **No new photo:** If nothing matches the Calendar, the frame keeps its picture. It still gets a next wake, but there’s no new photo in history.
- **Wake overdue:** The expected wake is at least five minutes past due. Check power, Wi-Fi and whether the frame can reach `APP_URL`. If it checks in on a later day, that day’s rules apply.
- **Offered or Display failed:** Check that the frame can [download the JPEG](../DEPLOYMENT.md#internal-https-deployment), not just reach the server. A later success can replace a failure.

If the frame retries with the same pull ID or scheduled time, it gets the same offer. If the link expired or the photo was excluded or deleted, Stillroom tells the frame to keep its picture instead of substituting another.

## When Stillroom contacts the frame

**Sync now** reads status, not the screen. **Show now** sends the preview directly to the frame’s gallery. An accepted upload counts toward [rotation](photo-selection.md#how-far-back-does-it-look), so the next pick can change. Neither action changes the next wake.

Both require an awake frame at its saved IP address. If that address changes, use **Edit frame**. Scheduled pulls can still work with an outdated saved IP because the connection goes the other way.
