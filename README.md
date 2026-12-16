# Stillroom for BLOOMIN8 Canvas

Stillroom is a self-hosted photo scheduler for BLOOMIN8 Canvas. Upload photos from your browser, set a schedule, and preview the next picture for each canvas.

For a birthday, you can show only photos of that person. For a holiday, describe a theme in your own words, like “Christmas morning around the tree.” Stillroom varies the people, scenes and years across frames.

Stillroom groups photos of people and cats for you to review in **Subjects**. Suggested names and themes count toward calendar rules unless you reject them. Analysis runs locally on your CPU, without a GPU, cloud service or Home Assistant.

## Quick start

You’ll need a Canvas with [Schedule Pull](https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md) and a Linux host running Docker Compose (ARM64 or x86-64 with AVX2, AES and PCLMULQDQ).

**Keep Stillroom on a trusted LAN.** There’s no login. Anyone who can reach the dashboard can view, upload and delete photos and manage your frames.

```sh
mkdir stillroom && cd stillroom
curl -fsSLO https://raw.githubusercontent.com/goncalossilva/stillroom/main/compose.yaml
curl -fsSL https://raw.githubusercontent.com/goncalossilva/stillroom/main/.env.example -o .env
```

Set `APP_URL` in `.env` to an address your browser and frames can reach, such as `http://192.168.1.10:13536` or an [internal HTTPS address](DEPLOYMENT.md#internal-https-deployment).

Run `docker compose up -d`, then open that address.

## Your first frame

1. **Photos → Upload photos.** Choose JPEG, PNG, HEIC or HEIF files. Keep your originals. Stillroom saves a resized JPEG and a thumbnail.
2. **Calendar → Default schedule.** Check the timezone and refresh times. The default is daily at 05:00 in `Europe/Lisbon`.
3. **Frames → Add frame.** Wake your Canvas, then confirm the device and orientation. Registration replaces the frame’s existing schedule.
4. **Frames → Preview.** See what’s coming at the next wake. If the frame is awake, **Show now** sends the photo without changing the schedule.

## Guides

[Using Stillroom](docs/dashboard.md) · [Photo analysis](docs/photo-analysis.md) · [Photo selection](docs/photo-selection.md) · [Frame delivery](docs/frame-delivery.md)

[Deployment and backups](DEPLOYMENT.md) · [Models and indexing](worker/README.md) · [Frame simulator](tests/frame_simulator/README.md)

## License

Stillroom’s code is licensed under the [MIT License](LICENSE).
