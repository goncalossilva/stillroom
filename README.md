# Stillroom for BLOOMIN8 Canvas

Stillroom is a self-hosted photo scheduler for one or more BLOOMIN8 Canvas frames. Give it a folder of photos, choose when each frame should change, and preview the next picture for each room.

For a birthday, you can show only photos of someone you’ve named. For a holiday, describe a theme in your own words. Stillroom varies the scenes, companions and years across frames. If nothing fits, the frame keeps its current picture.

- **Local by design.** The offline worker reads JPEG, PNG and HEIF/HEIC originals from a read-only mount. Photo analysis runs on the CPU. No GPU, cloud photo service or Home Assistant is required.
- **You decide who’s who.** Stillroom suggests names for people and cats. Only confirmed names count toward rules. Your theme choices override the model.
- **The frame sets the pace.** Stillroom uses [Schedule Pull](https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md). A sleeping frame gets changes on its next wake, not immediately.

## Quick start

You need a Canvas with Schedule Pull support, a Linux host running Docker Compose (ARM64 or x86-64 with AVX2, AES and PCLMULQDQ), and a LAN address reachable by both your browser and the frames. In a VM, check the guest CPU flags: some virtual CPU profiles expose AVX2 but omit PCLMULQDQ.

**There’s no login.** Anyone who can reach Stillroom can browse your photos and manage your frames. Keep it on a trusted LAN, away from the internet and guest networks.

```sh
mkdir stillroom && cd stillroom
curl -fsSLO https://raw.githubusercontent.com/goncalossilva/stillroom/main/compose.yaml
curl -fsSL https://raw.githubusercontent.com/goncalossilva/stillroom/main/.env.example -o .env
```

1. In `compose.yaml`, change the worker’s `source: /srv/photos` to your existing photo directory. Keep `/photos` read-only. For network or removable storage, set up a [library marker](DEPLOYMENT.md#photo-storage) before the first scan.
2. In `.env`, set `APP_URL` to the address both browsers and frames will use. For example, `http://192.168.1.10:13536` on a trusted LAN, or `https://stillroom.example.com` behind an [internal HTTPS proxy](DEPLOYMENT.md#internal-https-deployment). Use your own address, without a path.
3. Run `docker compose up -d` and open that address. The image includes the models. The first scan starts automatically and can take a while for a large library.

## Try one frame

1. Open **Calendar** and set your timezone and refresh times.
2. Wake the frame. In **Frames**, choose **Discover** or enter its private IPv4 address. Confirm the device and orientation. Registration replaces its upstream schedule.
3. Check **Preview**. After the frame wakes, look for a confirmed display in its history. A download alone doesn’t count, and retries for the same wake reuse the same offer.
4. In **Library**, confirm or reject suggestions and mark missed people or cats. Reviews follow the photo if you move or rename it.
5. Open **Library → Themes** to edit the six starter themes or describe your own.

The highest-priority rule for the frame and local date wins. When a rule specifies both names and themes, a photo needs at least one match from **each** list. Stillroom ranks only eligible photos and uses capture dates for variety, not to infer age.

[Deployment and backups](DEPLOYMENT.md) · [Models and indexing](worker/README.md) · [Frame simulator](tests/frame_simulator/README.md)

## License

Stillroom is licensed under the [MIT License](LICENSE). The [bundled models](worker/licenses/NOTICE.md), [fonts](static/fonts/OFL.txt), dependencies and [test photos](worker/README.md#development-checks) retain their own terms.
