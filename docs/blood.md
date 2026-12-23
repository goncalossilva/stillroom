# Stillroom in Blood

This port replaces the Rust backend with [Blood 0.0.19](https://github.com/anomalyco/blood/tree/v0.0.19). The TypeScript dashboard, Python inference worker and SQLite schema are unchanged.

## Summary

Both backends passed the same functional checks on 108 NASA photos and three simulated frames.

- **Latency:** Six of seven requests differed by less than 0.5 ms in typical response time. Rendering an uncached portrait took **35% less time** in Blood (6.28 vs 9.61 ms).
- **CPU:** Blood used **4% less CPU time** over the same workload (1.000 vs 1.041 seconds).
- **Memory:** Blood started lower (6.4 vs 23.6 MiB) but **peaked higher** (91.5 vs 78.6 MiB).
- **Executable:** With SQLite and dashboard assets external to both binaries, Blood was **3.0 MB** and Rust was **35.1 MB**.

## NASA comparison

### Response time

Each row covers **48 measured requests per backend**: 3 trials × 16 requests. Each trial also included two warm-up passes, excluded from the latency results.

Times are in **milliseconds** and measure API requests, not browser page loads.

- **Typical:** The median of each trial’s 16 times, averaged across the three trials.
- **p95:** The 46th time when all 48 are sorted from fastest to slowest. At most two requests took longer.

| Request | Rust typical | Blood typical | Rust p95 | Blood p95 |
| --- | ---: | ---: | ---: | ---: |
| Dashboard, reuse saved plans | 13.484 | 13.794 | 14.498 | 16.008 |
| Dashboard, rebuild all three plans | 15.979 | 16.441 | 17.945 | 18.467 |
| List the next 48 photos | 12.682 | 12.499 | 13.674 | 14.011 |
| List subjects | 3.062 | 3.280 | 3.519 | 3.828 |
| Open the Liftoff theme | 1.308 | 1.518 | 1.535 | 1.759 |
| Serve a cached portrait | 0.752 | 0.784 | 0.950 | 1.014 |
| Render an uncached portrait | 9.607 | 6.284 | 14.902 | 10.550 |

Each uncached portrait came from a different photo. For replanning, the harness deleted saved plans before starting the timer. Neither case cleared the OS file cache.

### CPU and memory

Each value is the **average of three server runs**, including startup and warm-up. CPU time is the total processor time per run, not time per request. Memory is the server’s resident RAM (RSS). Neither includes the Python worker, migrations or parity checks.

| Per server run | Rust | Blood |
| --- | ---: | ---: |
| CPU time, user + system | 1.041 s | 1.000 s |
| Memory when ready to serve | 23.6 MiB | 6.4 MiB |
| Memory after the last request | 78.4 MiB | 90.6 MiB |
| Highest memory use during the run | 78.6 MiB | 91.5 MiB |

<details>
<summary>Individual trials</summary>

Each cell lists trials 1, 2 and 3 in order. Response times are medians in milliseconds.

| Measurement | Rust | Blood |
| --- | ---: | ---: |
| Dashboard, saved plans | 13.859, 13.572, 13.022 | 13.976, 13.515, 13.890 |
| Dashboard, rebuild plans | 16.422, 15.986, 15.528 | 17.122, 15.855, 16.345 |
| Next 48 photos | 12.881, 12.777, 12.389 | 12.997, 12.240, 12.259 |
| Subjects | 3.247, 3.076, 2.864 | 3.302, 3.217, 3.322 |
| Liftoff theme | 1.371, 1.354, 1.200 | 1.575, 1.477, 1.503 |
| Cached portrait | 0.763, 0.799, 0.694 | 0.841, 0.742, 0.768 |
| Uncached portrait | 9.512, 9.908, 9.402 | 6.528, 6.153, 6.172 |
| CPU time (s) | 1.064, 1.045, 1.015 | 1.028, 0.986, 0.986 |
| Ready RSS (MiB) | 23.6, 23.6, 23.6 | 6.4, 6.4, 6.4 |
| Final RSS (MiB) | 78.5, 78.4, 78.4 | 90.8, 90.7, 90.2 |
| Peak RSS (MiB) | 78.7, 78.6, 78.5 | 91.7, 91.6, 91.2 |

</details>

### How the comparison ran

The [harness](../tests/compare.py) ran on an Apple M5 Max with macOS 27.2.1, without interactive use or concurrent builds. Each run started a fresh server with its own catalog copy. The order alternated: Rust/Blood, Blood/Rust, Rust/Blood. No outliers were removed.

Requests ran one at a time over loopback. Timing included a new TCP connection and the full response, but not client-side parsing. These runs don’t measure concurrent load or long-term memory use.

The runtime tests used native release builds. [Rust 1.100.1 at `ca6955a`](https://github.com/goncalossilva/stillroom/commit/ca6955a523893816657af496e10e41df86c940ee) bundled SQLite 3.54.1; Blood used system SQLite 3.54.0. The image codecs and resamplers also differ. The results compare these implementations, not the languages in isolation.

For **executable size only**, a separate Rust release build linked system SQLite and served all 27 dashboard files from disk, as Blood does. This reduced the Rust binary from 37.3 MB to 35.1 MB.

## Porting process

The first verified port took **57 minutes and 51 seconds** from the initial request, including research, implementation and the NASA benchmark. The lead agent kept Rust runnable while integrating the work of **11 subagents**. Ten worked on backend components in parallel and one built the comparison harness.

| Model | Reasoning effort | Agents | Responsibilities |
| --- | --- | ---: | --- |
| GPT-6.3 Astra | `xhigh` | 1 lead | Architecture, HTTP server, uploads, integration and builds |
| GPT-6.3 Astra | `high` | 5 | SQLite, photo selection, device discovery and I/O, catalog edits, subjects |
| GPT-6.2 Sol | `xhigh` | 5 | Calendar, image rendering, frame protocol, migrations and queue, NASA harness |
| GPT-6.2 Sol | `high` | 1 | Theme gallery and review |

### Implementation size

The Blood backend used **419 fewer lines (6.8%)**. Counts include migrations, comments and blank lines in `.rs` and `.blood` files, but exclude tests, package manifests, generated code and shared SQL.

| Backend implementation | Rust | Blood |
| --- | ---: | ---: |
| Lines | 6,130 | 5,711 |
| Source files | 41 | 29 |

## How the port works

- **Services.** [The executable](../src/main.blood) runs `migrate`, `serve` or `queue:work`. Blood functions declare services with `needs` and errors with `fails`. [Ranking](../src/ranking.blood) needs no services, [planning](../src/selection.blood) needs SQLite, and [the HTTP server](../src/server.blood) needs nine services.
- **Preview and delivery.** [The engine](../src/engine.blood) reads the library and plans in one transaction. [A frame pull](../src/protocol.blood) saves the pick, crop, enhancement and next wake. Retries reuse that offer. [Rendering](../src/rendition.blood) produces a baseline JPEG in the frame’s orientation.
- **Libraries.** [Blood packages](../package.lock) cover HTTP, images and time zones. [bsqlite](https://github.com/anomalyco/blood/tree/v0.0.19/pkg/bsqlite#file-format-and-sql-support) lacks `GLOB`, recursive CTEs and general correlated subqueries, so [the binding](../src/db.blood) calls native SQLite. The port implements [mDNS discovery](../src/discovery.blood), [migrations](../src/migrations.blood) and [queue leases and retries](../src/jobs.blood).
- **Uploads.** [The server](../src/uploads.blood) streams up to 256 MiB to disk and redirects the file to Python’s stdin. Unlike Rust’s anonymous file, this temporary file can survive a process interruption.

## Checks and reproduction

Before timing, the harness compared photo details, subjects, themes, plans, portraits and a simulated delivery with retry and acknowledgement. JPEG checks covered crop and dimensions, not identical bytes.

[Backend checks](../DEPLOYMENT.md#checks) passed on macOS and Linux arm64: 53 native Blood tests and six [black-box tests](../tests/backend.py). Dashboard checks, 65 offline worker tests, 17 model tests and the [isolated frame simulator](../tests/frame_simulator/README.md) also passed. Linux amd64 and physical frames remain unverified.

<details>
<summary>Reproduce the comparison on macOS</summary>

The harness expects two release executables, an offline exhibit copy (`stillroom.sqlite3`, `sources/`, `thumbs/`) and the matching `../stillroom-demo/photos.json`. The fixture and media are not distributed here. `--check-only` runs the parity checks without timing.

```sh
python3 tests/compare.py --repo "$PWD" --rust /path/to/rust-stillroom \
  --blood "$PWD/stillroom" --fixture /path/to/offline-nasa \
  --scratch /path/outside/the/checkout --rounds 3 --iterations 16
```

</details>
