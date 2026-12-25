# CPU photo indexer

The Rust queue invokes `python -m worker.index` in the network-isolated worker. Inference runs on CPU, and the worker disables ONNX Runtime telemetry before loading it. The image build fetches the six pinned files in [`artifacts.json`](artifacts.json), checks their sizes and SHA-256 digests, and bundles them read-only at `/models`. Indexing jobs do not rehash the weights. If a needed file is missing, inference fails. See [deployment](../DEPLOYMENT.md) and [model notices](licenses/NOTICE.md).

## What the models do

- **EmbeddingGemma 2** encodes upright photos and theme descriptions into a shared 768-dimensional space. When a theme has no description, the prompt is `a photo of {name}.` Scores are independent cosines, not probabilities. Scores of `0.65` or higher count for selection; `[0.60, 0.65)` is for review only. Neither threshold is calibrated for any particular household or event. Photo vectors also help the planner avoid repeating similar scenes.
- **YuNet** looks for faces upright at up to 1280 pixels on the long edge, then at 640 on larger photos. It also checks the whole photo turned 90° in both directions at up to 640 pixels. All passes use a 0.795 score threshold and 0.30 IoU suppression. **SFace** aligns faces in the original raster using mapped landmarks. A turn can improve a weak upright hit, but a new sideways face needs valid landmarks and either a strong detection (0.90 and at least 40 pixels per side) or a successful crop retry.
- **YOLOX-S** finds people when no face is detected in the body box. After face recovery, unconfirmed body-only detections can inform framing, but never prompt for labels or appear in Subjects.
- **RF-DETR Nano** finds cats on first analysis. The worker keeps the whole body rather than a redundant head crop. Containment alone isn’t enough: a smaller cat may be standing in front. **Pet Recognition Small** encodes usable body crops, compatible with earlier cat vectors. Tiny, clipped, or frame-filling crops are for manual review only.
- **Faces inside cats:** Only a YuNet box fully inside an automatic cat box gets a second check. RF-DETR checks a tight square and one 25% wider. Only predictions covering at least half the central 30% square count. Both views must identify a cat (≥ 0.80). If only one does and the face spans at least 384 pixels, the worker checks a copy reduced to a 512-pixel long edge. The tight, wider and 20% closer views must all identify a cat there. If the original tight view was weak, both source crops must also pass with pixel averaging instead of linear resizing. A person score ≥ 0.25 in any check keeps the face. Removing a false face can restore a body-only detection it had hidden.
- **Cat framing** uses Joseph Howse’s two frontal cat face cascades bundled with `opencv-contrib-python-headless` (`cv2/data/haarcascade_frontalcatface{,_extended}.xml`, each with its own license). For an automatic cat with no other foreground subjects, the worker checks several small rotations. If it misses the face or finds only a small feature, it retries at a smaller scale with stronger contrast, requiring agreement across more angles. It repeats those checks on the saved thumbnail if needed. If neither image yields a full face, it retries the contrast pass every 45° around the full circle. Each orientation must qualify independently: at least five nearby angles must agree, with both cascades agreeing at three or more. A retry must fully contain any existing hint. Competing heads stop the search. If the cascades miss, a single verified cat face can provide the hint instead. Photo boxes and review portraits use the head when available. Matching still uses the body box, and the frame crop shifts toward the head only when the body won’t fit.
- **Face recovery** retries unclear faces and body-only detections on padded crops at several scales, mirrored and rotated in quarter turns. For drawn people and faces that still lack a usable alignment, it also tries 45° and 135° in both directions. Without a strong upright hit, a face crop uses the highest-scoring orientation where three views agree on location and alignment, including a mirrored view. A second face in a body crop or ambiguous ownership vetoes recovery.
- **Drawn boxes** keep the user’s label even if matching fails. The worker checks for one unclaimed face across the crop views or applies the usual cat crop checks. A successful drawing supplies the same kind of vector as a detection. `manual_model` records the attempted encoder separately from the drawing’s `manual` origin, so a miss isn’t retried on every job.
- **Background people** are classified after face recovery, using box area in the full upright photo. A detected face must occupy less than `0.5%` of the photo **and** have another face at least four times its area. A body with no detected face is background below `2%`. These are prominence heuristics, not recognition quality cutoffs. The comparison keeps small faces in group shots when nobody is much closer. Drawn boxes and cats are never classified as background.
- **Unnamed groups** start with pairs that all match (cosine ≥ `0.70` for faces, `0.90` for cats). To join, an appearance must score at least `0.58` for faces or `0.80` for cats against two original members and on average across the original group. New arrivals can’t recruit others. The worker never automatically combines appearances from the same photo or across a split or **Keep separate** decision.
- **Suggested merges** compare the average recognition vectors of unnamed groups, including single appearances (cosine ≥ `0.48` for faces, `0.50` for cats). Review one pair at a time or mark several decisions and save them together. Manual groups stay together; a suggested merge doesn’t label anyone.
- **Suggested names** count for photo selection, but never as examples. They need two confirmed examples from different photos, excluding the query photo, with cosine at least `0.52` for people or `0.80` for cats and a margin of `0.08` over a competing name. The crop checks cannot catch every face-only cat shot; use manual review for close-ups and lookalikes.
- **Likely matches** in the **Merge** picker for unnamed people are highlights, not worker suggestions. The server compares the group’s mean face vector with other unnamed groups using a `0.56` floor. For a name, the best matches from two different confirmed photos must each clear `0.56`, average at least `0.60`, and beat the strongest competing name by at least `0.08`. The picker shows up to three matches and never changes a group on its own.

## Indexing

The web service validates uploads and writes normalized JPEGs. The worker analyzes those copies at startup and after relevant changes, without any access to a folder of originals. It reuses completed analysis: a theme edit rescores that theme without encoding unchanged photos again.

The importer reads [date evidence](dates.py) before stripping metadata. On upgrade, the worker checks saved filenames of undated photos once. It never uses filesystem timestamps from the browser or server. A manual correction is stored separately from any imported date.

On upgrade, the worker redetects people once on previously analyzed photos, without using old boxes to guide detection. An old face keeps its ID and reviews only for a unique match in both directions (IoU ≥ 0.50, no competing overlap above 0.30). A drawing must also cover at least 75% of the face and have no competing claim. A previously disputed drawing needs the crop check to confirm the same face. The worker uses the new box and prefers the new vector. It removes unmatched and ambiguous old regions, including drawn people, and never transfers reviews from a body. Faces that become background lose their labels.

If the people refresh already ran, the worker instead checks both upright scales and both quarter turns once at the new detection threshold. It adds missed faces and retries missing alignments, including uncontested drawings. The migration and rescan remove unreviewed foreground body boxes that contain the center of a detected foreground face. Existing face boxes, drawings, vectors, names and reviews stay in place.

A migration requeues previously checked photos with automatic faces fully inside automatic cats. The worker skips drawings and faces with confirmations, rejected names or manual groups. If the only review is a separation, **both** original crops and **all three** smaller views must pass. The two cat-face cascades must also independently locate the same head (IoU ≥ 0.50) inside a single enclosing cat. This check never reads saved framing hints or uses a fallback. Retiring a false detection removes only its own separation memberships. The worker does not redetect cats or change their recognition crops.

Each photo and its progress commit together. Excluded photos wait until included again. Drawings added after the upgrade starts aren’t subject to cleanup. Neither people pass reanalyzes themes or dates.

YOLOX and RF-DETR cat boxes share a recognition key, so it can’t tell which detector found a cat. On upgrade, the worker reruns RF-DETR once on photos with automatic cats, including named ones, and finishes any pending searches on photos without cats. It uses the same duplicate filtering as new uploads. A box reproduced to within one source pixel on every edge keeps its ID, vector, framing hint and reviews. **Names and reviews on replaced or missing boxes are discarded, not transferred.** New detections go through normal matching, face checks and framing. Drawn cats stay in place. The refresh resumes after interruptions and waits until excluded photos are included again.

On upgrade, the worker retries missed and muzzle-sized cat heads once with the full set of rotations, including photos already checked at thumbnail size. It keeps existing hints unless it can expand a small one to a full face. The pass resumes after interruptions and waits until the cat is the only foreground subject in an included photo. Previously issued frame crops stay unchanged.

## Development checks

From the repository root, use uv to install the locked dependencies with CPython 3.14 on a supported wheel platform. Use Linux if wheels are unavailable on your host. Once Python is installed, only the sync needs network access:

```sh
uv sync --project worker --locked --no-build
worker/.venv/bin/ruff check --config worker/pyproject.toml worker
worker/.venv/bin/ruff format --check --config worker/pyproject.toml worker
worker/.venv/bin/ty check --project worker worker
worker/.venv/bin/python -m unittest discover -s worker/tests -v
```

Ruff requires parameter and return annotations. ty checks the worker and tests against Python 3.14 and fails on warnings and unused suppressions. No typing rules or imports are suppressed. ONNX outputs are checked before use; SQLite query types come from the catalog schema and each selected column, not from driver stubs.

To smoke-test real inference offline, use the verified weights from the image. Omit the test-only path if they are at `/models`:

```sh
STILLROOM_TEST_MODEL_DIR=/path/to/models STILLROOM_MODEL_SMOKE=1 \
  worker/.venv/bin/python -m unittest -v \
  worker.tests.test_analysis.RealInferenceTest worker.tests.test_faces.RealFaceRecoveryTest
```

The smoke test checks English and Portuguese themes, scene similarity, and reuse of analysis across offline jobs. Two fixtures can catch preprocessing and score regressions, not establish household accuracy. Fixtures: NASA's public-domain Eileen Collins photo via [scikit-image](https://github.com/scikit-image/scikit-image/blob/v0.24.0/skimage/data/astronaut.png), and Aerandir09's [Matisse](https://commons.wikimedia.org/wiki/File:Felis_silvestris_catus_gatto_Matisse.jpg), CC0.
