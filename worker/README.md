# CPU photo indexer

The Rust queue invokes `python -m worker.index` in the network-isolated worker. Inference runs on CPU. The image build fetches the five pinned files in [`artifacts.json`](artifacts.json), checks their sizes and SHA-256 digests, and bundles them read-only at `/models`. Indexing jobs do not rehash the weights. If a needed file is missing, inference fails. See [deployment](../DEPLOYMENT.md) and [model notices](licenses/NOTICE.md).

## What the models do

- **EmbeddingGemma 2** encodes upright photos and theme descriptions into a shared 768-dimensional space. When a theme has no description, the prompt is `a photo of {name}.` Scores are independent cosines, not probabilities. The provisional `0.65` cutoff is not calibrated for any particular household or event. Photo vectors also help the planner avoid repeating similar scenes.
- **YOLOX-S** finds people and cats. **YuNet** detects faces; **SFace** encodes usable aligned faces. A matched face takes precedence over a duplicate person box. **Pet Recognition Small** encodes usable cat body crops. Tiny, clipped, or frame-filling crops may still be reviewed but are not used to suggest identities.
- **Unnamed groups** use the saved face and cat vectors. Every pair in an automatic group must be similar and come from different photos. A manual merge or split takes precedence over regrouping.
- Names are suggestions, never confirmations. They need two confirmed examples from different photos, excluding the query photo, with cosine at least `0.60` for people or `0.80` for cats and a margin of `0.08` over a competing name. The crop checks cannot catch every face-only cat shot; use manual review for close-ups and lookalikes.

## Indexing

The web service validates uploads and writes normalized JPEGs. The worker analyzes those copies at startup and after relevant changes, without any access to a folder of originals. It reuses completed analysis: a theme edit rescores that theme without encoding unchanged photos again.

## Development checks

```sh
uv sync --project worker --locked --no-build
worker/.venv/bin/ruff check --config worker/pyproject.toml worker
worker/.venv/bin/ruff format --check --config worker/pyproject.toml worker
worker/.venv/bin/mypy --config-file worker/pyproject.toml worker
worker/.venv/bin/python -m unittest discover -s worker/tests -v
# Use verified weights from the image. Omit the test-only path if they are at /models.
STILLROOM_TEST_MODEL_DIR=/path/to/models STILLROOM_MODEL_SMOKE=1 \
  worker/.venv/bin/python -m unittest worker.tests.test_analysis.RealInferenceTest -v
```

The smoke test checks English and Portuguese themes, scene similarity, and reuse of analysis across offline jobs. Two fixtures can catch preprocessing and score regressions, not establish household accuracy. Fixtures: NASA's public-domain Eileen Collins photo via [scikit-image](https://github.com/scikit-image/scikit-image/blob/v0.24.0/skimage/data/astronaut.png), and Aerandir09's [Matisse](https://commons.wikimedia.org/wiki/File:Felis_silvestris_catus_gatto_Matisse.jpg), CC0.
