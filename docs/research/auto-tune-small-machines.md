# Auto-tune on smaller machines: 6, 8 and 12 GB cards, 16 to 32 GB RAM

> Measured 2026-11-30 on the development machine (RTX 4080 16 GB, 62.6 GiB
> RAM, NVMe SSD) made to look smaller, with the real Ares `0a8ffef` and a test
> instance of Easy-Ares. The larger machine's results are in
> [auto-tune-results.md](auto-tune-results.md). The
> auto-tuner was removed on 2026-12-25; see
> [defaults-against-tuning.md](defaults-against-tuning.md).

## How a smaller machine was made

- **VRAM.** A small CUDA program held GPU memory until the card had what a
  6, 8 or 12 GB card would have free with this desktop running (it uses
  1.2 GB): 4.9, 6.9 and 10.8 GB. There was no VRAM limit in Settings.
- **RAM.** A second program held RAM, filled with random data so the zram
  swap could not compress it, until 85 % of 16, 24 or 32 GB was available
  (13.6, 20.4 and 27.2 GiB).
- **Each run** started a fresh test Easy-Ares with no measured profiles:
  a first-time user. The configuration was the recommended settings plus the
  model's Thinking template, and a Balanced search with 3 timed repeats, cold
  and warm, a test prompt of 25 % of the context and 128-token replies. The
  27B had up to 6 loads, Flash-Next up to 6 (the drafter is Strata's
  `mtp-q2_0.gguf`).
- **What does not match a real small machine.** Ares and Easy-Ares still saw a
  16 GB card and 62.6 GiB of RAM, so the parts they set aside as a sixteenth of
  the card or of RAM came out larger: about 0.25 GiB too cautious on a 12 GB
  card and 0.6 GiB on a 6 GB card. Results near the edge lean cautious.

Reading speed is the prefill of a cold prompt (nothing cached), in tokens a
second, with the seconds to the first token. Warm is the conversation's next
turn, from the prompt cache.

## Qwen3.8 27B

RAM made no difference: the 27B runs on the GPU only, and the results at 16,
24 and 32 GB agreed within 1 %.

| Card | Quant | Context | Writing | Reading (cold) | First token, cold | Warm |
|---|---|---|---|---|---|---|
| 6 GB | any | does not load: IQ2_XXS alone takes 6.9 GiB | | | | |
| 8 GB | any | does not load: Ares can plan 5.4 GiB, IQ2_XXS takes 6.9 | | | | |
| 12 GB | **UD-IQ2_XXS** | **68,608** | **57 tok/s** (no MTP block) | 1,620 tok/s | 10.5 s (17K tokens) | 0.14 s |
| 12 GB | UD-Q2_K_XL | loads only without the drafter, with 1,664 tokens: too little to use | | | | |
| 12 GB | UD-IQ3_XXS, IQ3_S, Q3_K_XL | does not load: the model takes 10.0 GiB or more, Ares can plan 9.4 | | | | |

So for the 27B a 12 GB card is the smallest that works, with IQ2_XXS. The
estimate's first guess for that card (81,920 tokens) was 19 % too long; the
search found the boundary with Ares' own figure (68,864) on the next load.

## Qwen3.8 Flash-Next

No quant loads on a 6 GB card (its dense parts take 4.2 GiB of weights and
Ares had 3.4 GiB to give) or on an 8 GB card: at any context down to 8,192
tokens, with the drafter or without, Ares had "no room for the indexer's keys
… next to the experts' slots". On a 12 GB card every quant loads; RAM decides
the speed. The RAM budget is what the recommender set: 9G, 16G and 23G.

| RAM | Quant | Context | Writing, drafter / none | Reading (cold), drafter / none | First token, cold (32K) | Warm |
|---|---|---|---|---|---|---|
| 16 GB | UD-IQ2_XS | 131,072 | **7.5** / 6.3 tok/s | 952 / 1,353 tok/s | 34 s | 9.9 s |
| 16 GB | UD-Q2_K_XL | 131,072 | 7.2 / 5.7 | 954 / 1,077 | 35 s | 10.7 s |
| 16 GB | UD-IQ3_XXS | 122,880 (131,072 ran out of RAM) | 6.2 / — | 856 / — | 36 s | 13.1 s |
| 16 GB | UD-Q3_K_XL | 36,864 (longer ran out of RAM) | 5.8 / — | 542 / — | 17 s (9K) | 11.6 s |
| 24 GB | UD-IQ2_XS | 131,072 | **9.0** / 8.4 | 1,122 / 1,276 | 29 s | 6.8 s |
| 24 GB | UD-Q2_K_XL | 131,072 | 8.2 / 6.5 | 1,071 / 1,403 | 30 s | 7.7 s |
| 24 GB | UD-IQ3_XXS | 131,072 | 6.2 / **6.6** | 955 / 1,138 | 34 s | 10.1 s |
| 24 GB | UD-Q3_K_XL | 131,072 | 5.8 / 4.7 | 849 / 1,040 | 39 s | 10.5 s |
| 32 GB | UD-IQ2_XS | 131,072 | **12.4** / 11.2 | 1,274 / 1,423 | 26 s | 5.4 s |
| 32 GB | UD-Q2_K_XL | 131,072 | 10.9 / 7.9 | 1,213 / 1,101 | 27 s | 6.7 s |
| 32 GB | UD-IQ3_XXS | 131,072 | 8.8 / 8.7 | 1,146 / 1,216 | 29 s | 6.5 s |
| 32 GB | UD-Q3_K_XL | 131,072 | 7.4 / 6.1 | 996 / 1,241 | 33 s | 7.9 s |

For comparison, on the full machine (62.6 GiB, the RTX 4080 at 14.8G) the
same quants wrote 17 to 24 tok/s, read about 1,400 tok/s, and a warm turn
started in 0.6 s.

What follows:

- **On a small machine pick the smallest quant**: IQ2_XS is the fastest at
  every RAM size, and the bigger quants only cost speed (and, at 16 GB,
  context).
- **RAM is the speed**: IQ2_XS writes 7.5, 9.0 and 12.4 tok/s at 16, 24 and 32
  GB. The experts that do not fit are read from the SSD.
- **The drafter helps writing less, and costs reading**: it adds 0 to 38 %
  to writing, and on IQ3_XXS at 24 GB it lost; reading is 5 to 30 % slower with
  it, as the drafter's memory comes out of the experts'.
- **A warm turn is slow**: 5 to 13 s to the first token, against 0.6 s on the
  full machine, as the conversation's cached state comes back from the SSD.
- **At 16 GB a long prompt runs out of RAM after loading**: IQ3_XXS and
  Q3_K_XL loaded at 131,072 tokens and then refused a 32K-token prompt.
  Ares answered with a 507 ("the engine's RAM limit (--ram) had no room for
  4.0 MiB more of this request's K and V") or with a 500 internal engine error
  ("the RAM limit of 8.67 GiB has no room for 112.6 MiB more of checkpoints");
  the second should be a 507 as well. The search treated both as "this context
  does not fit" and found a shorter one that works.

## What these runs changed in Easy-Ares

Found here and fixed:

- **Flash-Next's context is searched** when the card cannot hold the one asked
  for: the indexer's keys of every page are in VRAM. With no figure from Ares
  the search halves (never below 8,192), then tries halfway back up; it never
  goes above the configuration's own context.
- **When nothing loads, the variants run at the shortest context tried**, so
  "without the drafter" has its best chance.
- **The RAM variant offers what the machine can spare** (available less a
  sixteenth, as the recommender), not the total; it had tried 43G on a 16 GB
  machine.
- **A context below 8,192 tokens is not ranked**: the verdict says too few fit
  and that a smaller quant or more VRAM is needed (the 27B Q2_K_XL on 12 GB).
- **The micro-batch is tuned** (1,024 and 2,048 rows; see below).

- **A recommendation must load.** The recommender gave Flash-Next 131,072
  tokens on any card, also where it never loads. The estimate now counts
  what Ares keeps in RAM whatever happens: the expert tier's floor (the
  experts a decode step can pick that VRAM does not hold, 7.44 GiB on a 12 GB
  card) and the step record of the prompt batch (920 MiB), and in VRAM at
  least a row's picks and 8 free slots per layer. The recommender keeps the
  context whose K and V fit the RAM budget with 512 MiB to spare, shortens it
  while the estimate says it does not load, then tries without the drafter,
  and otherwise recommends no context and says why. Checked on the real Ares
  with Flash-Next UD-IQ4_XS and a prompt filling 90 % of the context:

  | Machine | Before | Now |
  |---|---|---|
  | 12 GB card, 24 GB RAM | 131,072: served a 118K-token prompt | the same |
  | 12 GB card, 16 GB RAM | 84,992: refused the prompt (507, the tier at its floor) | 9,216: served |
  | 8 GB card, 32 GB RAM | 131,072 without the drafter: did not load | none: "does not load on this machine", with the reason |

Fixed since (2026-12-03):

- The search shortened the context even when the error was not about context
  (a 6 GB card: the dense weights do not fit at any length). It now stops at
  the first load that fails on the model itself (`search::context_can_help`)
  and says a smaller quantization or a larger card is needed.
- When the context search used all the loads (IQ3_XXS and Q3_K_XL at 16 GB),
  the drafter was never tried off. The last load now goes to the drafter.

## Step sizes: batch and micro-batch

Measured on the full machine (RTX 4080 at the 14.8G VRAM limit, 62.6 GiB RAM)
with the owner's usual configurations, changing only the step sizes. Each
setting was loaded on its own and timed three times, cold and warm.

Ares' defaults (`ares --help`, `docs/dev/architecture/flash-next-prompts.md`):

- **27B**: the micro-batch (`--ubatch-size`) is 512 rows, fixed. The prompt
  batch (`--batch-size`) cannot be wider than it; Ares refuses that.
- **Flash-Next**: the micro-batch is computed, the largest power of two up to
  4,096 whose scratch (about 0.7 MiB a row) fits in a thirty-second of the
  smaller card: 512 rows on a 16 GB card. The prompt batch is 32,768 rows,
  read layer by layer on VRAM the expert slots lend, so each expert is read
  once for the whole step.

### 27B UD-IQ3_XXS, MTP drafter, q8

| Micro-batch | VRAM for the model (without K/V) | Longest context | Reading at 64K (16K prompt) | Reading at 90K (22K prompt) | Writing |
|---|---|---|---|---|---|
| 256 | | 90,112 | 1,479 tok/s (−11 %) | 1,452 (−10 %) | 127–130 tok/s |
| **512 (default)** | about 10.5 GiB | **90,112** | 1,663 | 1,619 | 119–120 |
| 1,024 | 10.66 GiB | 85,248 | **1,817 (+9 %)** | does not fit | 131 |
| 2,048 | 11.04 GiB | 73,984 | 1,852 (+11 %) | does not fit | 126 |
| 4,096 | 11.79 GiB | 51,328 | does not fit at 64K | | |

### Flash-Next UD-IQ4_XS, 131,072 tokens, 50G RAM, MTP drafter

| Setting | Reading (32K prompt) | First token, cold | Writing |
|---|---|---|---|
| **Default** (micro-batch 512, batch 32,768) | 1,294 tok/s | 25.2 s | 15.8 tok/s |
| Micro-batch 256 | 1,116 (−14 %) | 29.0 s | 14.8 |
| **Micro-batch 1,024** | **1,494 (+15 %)** | **21.8 s** | 16.0 |
| Micro-batch 2,048 | 1,435 (+11 %) | 22.7 s | 16.3 |
| Batch 16,384 | 1,292 (no change) | 25.2 s | 16.5 |
| Batch 8,192 | 1,155 (−11 %) | 28.1 s | 17.0 |
| Batch 4,096 | 940 (−27 %) | 34.5 s | 18.1 |

Memory, from Ares' load log (27B at 65,536 tokens; Flash-Next's load log
is not read yet, roadmap item 11, so its figures are the estimate's):

| | VRAM Ares took | RAM step buffers | Writing, six runs |
|---|---|---|---|
| 27B micro-batch 256 | 13,117 MiB (−102) | 5.7 MiB | 90–136 tok/s |
| **27B micro-batch 512** | **13,219 MiB** | 10.7 MiB | 84–127 |
| 27B micro-batch 1,024 | 13,424 MiB (+205) | 20.7 MiB | 92–134 |
| 27B micro-batch 2,048 | 13,824 MiB (+605) | 20.8 MiB | 89–133 |
| 27B micro-batch 4,096 | does not fit at 65,536 tokens (about +1.4 GiB) | | |

- On the 27B the step's scratch is VRAM the context cannot have: 1,024
  rows cost 205 MiB (the longest context went from 90,112 to 85,248 tokens), 2,048 cost 605 MiB
  (73,984 tokens). RAM hardly changes.
- On Flash-Next the plan fills the card whatever the micro-batch, so the
  card is no fuller: the larger scratch comes out of the expert slots. By the
  estimate 1,024 rows take about 480 MiB more, some 190 of 3,168 slots (6 %);
  2,048 about 1.4 GiB. Fewer experts in VRAM means more read from RAM, which
  could cost writing speed, but none showed above the noise.
- The prompt batch (`batch-size`) on Flash-Next takes no memory of its own:
  a wide step borrows the expert slots' VRAM while a prompt is read and gives
  it back after. A smaller batch only reads slower.
- No step size needs more RAM free. On a small card the micro-batch is
  paid in context (27B) or expert slots (Flash-Next), never in RAM.

What follows:

- **A micro-batch of 1,024 reads prompts 9 % (27B) to 15 % (Flash-Next)
  faster** than the default of 512. 2,048 adds little or nothing more; 256 is
  slower. The default is not the fastest: it is a choice for context.
- **On the 27B it costs context**: 1,024 takes about 0.2 GiB more and leaves
  85,248 tokens instead of 90,112; 2,048 leaves 73,984. On Flash-Next the
  extra scratch comes out of the expert slots, and writing did not get slower.
- **Flash-Next's default prompt batch is the fastest**, as Ares' docs say;
  smaller batches only read slower. Auto-tune does not try them.
- **Writing speed hardly depends on either**: the spread between runs of one
  setting (Flash-Next batch 4,096: 14.9, 18.1, 18.1 tok/s; the 27B's drafts
  accepted 56 to 65 %) is as large as the differences between settings. A
  ranking by writing speed alone cannot tell step sizes apart; reading speed
  can.
- Writing on Flash-Next was 15.8 tok/s here against 21.5 the day before with
  the same settings: other programs' use of RAM and the page cache that day
  moves it more than any step size.

Auto-tune now tries a micro-batch of 1,024 and 2,048 after the drafter and
RAM variants; on the 27B a size that does not fit at the longest context is
measured again at the context Ares says it leaves. With the Longest context
goal the 27B tries 256 instead.
