# Qwen4-35B-A3B on Ares e67c0cd

> Measured 2026-12-06 on the development machine (RTX 4080 16 GB under the
> usual 14.8G VRAM limit, 62.6 GiB RAM, i9-11900) with Ares `e67c0cd`
> through a test Easy-Ares. The model is Qwen4-35B-A3B UD-Q4_K_M (35.2 GB in
> two files; 18.77 GiB of experts, 256 a layer, 8 used per token, and its MTP
> block as layer 40). K and V in q8, one request at a time.

Ares `e67c0cd` is the first build that runs this model
(prometheion/ares#188), and the first that keeps a mixture's K and V in RAM
with only page 0 and the indexer keys in VRAM (prometheion/ares#201).

## How it was measured

The runs are the ones used for the 27B and Flash-Next
([flash-next-ram-levels.md](flash-next-ram-levels.md)): prompts with a
unique first line, 256 tokens out, temperature 0.6, top-p 0.95, top-k 20,
seed 42. Reading is prompt tokens over the time to the first token;
writing is the tokens after the first over the time to the last; the next
turn is one more short question in the same conversation. Ranges are the
runs' spread (three runs at 90K, two at 128K and 1M).

## 90,112 tokens, every expert in RAM (`ram 24G`)

| Prompt | Reading, none / MTP | Writing, none / MTP | First token, none / MTP | Next turn |
|---|---|---|---|---|
| 22K | 2,470–2,880 / 2,180–2,500 tok/s | 40–46 / 48–60 tok/s | 7.6–8.9 / 8.8–10.1 s | 0.85–1.01 s |
| 16K | 2,910–2,930 / 2,560–2,590 tok/s | 47–52 / 55–62 tok/s | 5.5 / 6.2–6.3 s | 0.33–0.43 s |

Flash-Next IQ4_XS on the same card at its best (`ram 53G`) wrote 20 to 22
tok/s and read 1,330 to 1,550 tok/s: the 35B is about twice as fast at both.

## 131,072 tokens (`ram 26G`, image projector in RAM)

| Prompt | Reading, none / MTP | Writing, none / MTP | First token, none / MTP | Next turn |
|---|---|---|---|---|
| 16K | 2,600–3,050 / 2,390–2,620 tok/s | 40.5–40.9 / 43.1–52.8 tok/s | 5.3–6.2 / 6.1–6.7 s | 0.37–0.46 s |
| 64K | 1,950–2,645 / 1,880–2,380 tok/s | 42.1–42.9 / 41.3–43.4 tok/s | 24–33 / 27–34 s | 0.83–0.90 s |
| 120K | 1,820–2,015 / 1,770–1,930 tok/s | 41.4–45.2 / 44.3–47.7 tok/s | 60–66 / 62–68 s | 0.56–0.60 s |

The context took 161.5 MiB of VRAM and left 5,960 expert slots (60 % of
the experts). Ares held 25.3 to 26.7 GiB of RAM after the 120K prompts.

## 1,048,576 tokens (`ram 36G`, no drafter)

| Prompt | Reading | Writing | First token | Next turn |
|---|---|---|---|---|
| 16K | 2,740–3,040 tok/s | 42–45 tok/s | 5.3–5.9 s | 0.37 s |
| 256K (255,683 tokens) | 2,120–2,140 tok/s | 36–38 tok/s | 119–121 s | 0.72–0.73 s |

The model's whole context took 1.25 GiB of VRAM for its indexer keys and
left 5,120 slots (52 % of the experts). Ares held 27.5 GiB of RAM after the
256K prompts and 36.0 GiB at its peak, the whole budget.

## What follows

- **K and V in RAM cost writing little at depth:** 41 to 48 tok/s at 120K
  tokens, as at 16K; 36 to 38 at 256K. Reading falls from about 2,900 tok/s
  at 16K to about 1,900 at 120K.
- **A long context costs VRAM only for its keys.** 1,048,576 tokens took
  840 slots from the 5,960 of 131,072, and short prompts ran as fast.
- **RAM sets the length.** At 131,072 tokens the K and V are 1.3 GiB beside
  18.8 GiB of experts; a full 1,048,576 would take about 10.6 GiB.
- **The MTP block is worth little on one card.** It wrote 10 to 20 % faster
  on 16K and 22K prompts at 90K, within the spread at 128K, and read 5 to
  10 % slower every time; its experts take about 500 slots. Ares leaves it
  off for this model by default. On `b85c4346` it is worth more, and the setup
  turns it on ([defaults-against-tuning.md](defaults-against-tuning.md)).
- **Thinking, effort and images** answered correctly: `reasoning_effort`
  `low`, `high`, `xhigh`, `none` and `off` are taken, `minimal` is refused
  by name, and `medium` is the template's default.
- **The first load with `drafters mtp`** took 135 s: Ares wrote the model's
  MTP block to its own data folder (`~/.local/share/ares/models/drafters/`)
  before loading. Later loads took 13 to 25 s.

## Against Strata and llama.cpp

The same 16K and 22K prompts, two runs each, Ares stopped while the others
ran. Ares: `ram 24G`, 131,072 tokens, no drafter, with `--step-profile 64`.
llama.cpp `c59af87cb`: the same UD-Q4_K_M, `--fit on`, q8 K and V, 131,072
tokens. Strata 0.1.75.1 (q4-lite engine): its own UD-Q4_K_XL pack and
configuration (int8 K and V, 1,048,576 tokens, expert cache `auto`), with
its MTP drafter and with it removed.

| Engine | Reading (cold, warm) | Writing |
|---|---|---|
| Ares, no drafter | 2,790 / 3,060–3,180 tok/s | 47–59 tok/s |
| Strata, no MTP | 1,540 / 3,320–3,590 tok/s | 68 / 95–104 tok/s |
| Strata, MTP | 1,250 / 2,810–3,290 tok/s | 73 / 104–109 tok/s |
| llama.cpp, `--fit` | 1,030–1,055 tok/s | 19–21 tok/s |
| llama.cpp, `--fit`, MTP | 870–900 tok/s | 15–16 tok/s |

(Cold is the first prompt after the load; Strata's expert cache adapts
over its first request.)

- **llama.cpp is not faster here.** `--fit` keeps the experts of whole
  layers on the CPU, so about 60 % of every token's experts are computed
  by the CPU. Ares and Strata keep the hot experts of every layer on the
  card.
- **Strata writes about twice as fast without any drafter.** Its token
  step takes about 10 ms; Ares' takes 15–16 ms on one-row steps, more
  with the sampler and short prompts in between.
- **The caches are not the difference.** Ares found 93–94 % of a token's
  experts in VRAM (6,000 slots), Strata 95–96 % (3,899 slots and its
  adaptive tier).
- **Ares' step is bound by the host.** The step profile gives 12–13 ms of
  host recording and 3.3 ms of host waiting for a 15–16 ms step:
  the host is busy the whole step, so the card waits for it.
  `ares_graph_pieces_total` stays 0. Ares launches the mixture's kernels
  one by one, with no CUDA graphs. Its graphs are only for the dense
  pipeline: a mixture step's kernels wait for experts the host brings,
  and making a graph mid-step could wait forever
  (`docs/dev/experiments/kernel-profile.md` in Ares). Strata replays
  captured token graphs ("windows" of 1 to 12 tokens) and decides
  routing and cache hits on the device.
- **Ares waits for its misses through the host.** Per layer the host
  reads the route record, then the CPU computes the missed experts or
  the host uploads them. The counters: 6.8 ms of expert waits per step
  (2.0 s on the CPU, 2.8 s on uploads from RAM over 1,287 steps). Strata's
  GPU reads its 1–3 % of missed experts over PCIe itself.

What would close the gap is Ares' work, not Easy-Ares': graphs for
mixture steps (instantiated at load or between steps), and misses served
without a host round trip per layer.

## Auto-tune

A tuning job (objective `balanced`, search) from the recommended
configuration: `ram 24G`, 131,072 tokens, image projector in RAM, the
drafter off. Prompts of 32,700 tokens (a quarter of the context), three
runs per candidate, the median kept. Four loads in 320 s.

| # | Tried | Reading | Writing | Writing, the three runs |
|---|---|---|---|---|
| 1 | The configuration as saved | 2,334 tok/s | 36.2 tok/s | 25.0, 36.2, 42.3 |
| 2 | `ram 22G` | 2,293 tok/s | 39.6 tok/s | 28.2, 39.6, 47.2 |
| 3 | `ubatch-size 1024` | 2,827 tok/s | 45.3 tok/s | 36.9, 45.3, 46.7 |
| 4 | `ubatch-size 2048` | 2,923 tok/s | 48.0 tok/s | 37.0, 48.0, 49.2 |

- **A micro-batch of 2,048 reads about 25 % faster** (2,780 to 3,070 tok/s
  against 2,320 to 2,540 in every run); Flash-Next gained 15 % from the
  same. It also wrote faster, but writing spread widely between runs.
- **`ram 22G`** was the search's budget for every expert before it counted
  the K and V that Ares e67c0cd keeps in RAM (fixed since: it now offers
  the recommendation's 24G). It ran as fast as 24G.
- **The MTP drafter fails to load now and then.** The first job started
  with it on and its first load failed while Ares measured the price of a
  step ("no outcome for the window of slot 0"). Loaded by hand, 3 of 8
  fresh loads with `drafters mtp` failed and none of 5 without. The owner
  knew of an issue with MTP on Qwen4. It has not come back on `b85c4346`,
  and the recommendation drafts with the block again since 2026-12-25.

## On the integrated GPU

The i9-11900's UHD Graphics 750 does not run Ares `e67c0cd`. A qwen4exp
model is refused on Vulkan before a device is opened; the 27B
(`qwen35`, UD-IQ3_XXS, 5,120 tokens, `--backend vulkan --devices 0`) is
refused when the device is set up, because Ares' Vulkan prefill kernels
need cooperative matrices, which this GPU lacks. Ares numbers the Vulkan
devices with the integrated GPU first (device 0), not in `vulkaninfo`'s
order.

## Reproducing

The scripts are outside the repository, in `~/.cache/easy-ares-test/llama`:
`q35-lib.sh` (the shared helpers), `q35-bench.sh` (90K, MTP and none),
`q35-128k.sh`, `q35-1m.sh`, and for the comparison `q35-prof.sh`, `q35-llama.sh` and `q35-strata.sh`, with the client `bench.sh` and the prompt
generator `gen.sh`. The raw lines are in the `.log` files beside them.
