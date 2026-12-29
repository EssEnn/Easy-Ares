# Roadmap

What is left to do. What is built is in the [README](../README.md#what-it-does).

Owner's decisions are marked "Locked decisions" in
[recommendations.md](recommendations.md), [ares-builds.md](ares-builds.md),
[updates.md](updates.md) and [simple-mode.md](simple-mode.md). Do not change
them without the owner.

## Next

| # | Piece | Where |
|---|---|---|
| 1 | With Ares' first release: install it through Easy-Ares, then publish Easy-Ares 0.1.0 | [updates.md](updates.md), [self-update.md](self-update.md) |
| 2 | Update Easy-Ares 0.1.0 to the release after it, by the button and automatically | [self-update.md](self-update.md) |
| 3 | Read what Ares now reports as data in place of its log wording: the fields of the JSON log for a load and a request, load progress in `/v1/models`, `requests_waiting`, `ares_vram_bytes` | `src/memory.rs`, `src/requests.rs`, `src/stats.rs` |
| 4 | Measure the micro-batch for mixtures again: Ares changed what a larger one costs (prometheion/ares#410) after the recommended values were measured | `src/recommend.rs` |
| 5 | GPUs of AMD: read their memory, so that they get a memory fit and recommended settings | `src/hardware.rs`, `src/memory.rs` |
| 6 | Recommendations for several models sharing RAM, and for splits over several GPUs | [recommendations.md](recommendations.md) |

Smaller next steps are at the end of [updates.md](updates.md),
[self-update.md](self-update.md) and [desktop.md](desktop.md).

## Parked

- **Request queue and model-switch scheduling**, batching requests per model
  to save model switches. The proposal is on the branch
  `docs/queue-proposal`. The owner parked it; do not build it unless asked.
