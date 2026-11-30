# Flash-Next with less and less RAM

> Measured 2026-11-30 on the development machine (RTX 4080 16 GB, 62.6 GiB
> RAM, Samsung 980 NVMe, i9-11900) with Ares `192928b` through a test
> Easy-Ares. The model is Qwen3.8 Flash-Next UD-IQ4_XS (87.2 GiB in four
> files), K and V in q8, 90,112 tokens of context, one request at a time.

## How it was measured

- **The card** was the whole 16 GB card under the usual 14.8G VRAM limit.
- **RAM.** The top level is the whole machine after a restart (57.1 GiB
  free). For 48, 32, 24 and 16 GB a program held RAM, filled with random
  data so the compressed swap could not shrink it, until 85 % of that size
  was free. Easy-Ares' recommender then set Ares' RAM budget (`ram`) for each
  level: 53G, 36G, 23G, 16G and 9G. What neither the card nor that budget
  holds, Ares reads from the SSD while it runs.
- **Each level** ran twice: with the MTP drafter (Strata's `mtp-q2_0.gguf`)
  and with `drafters = none`.
- **The runs** were the same as for the 27B: prompts of 22,000 and 16,000
  tokens, each with a unique first line, three runs each, 256 tokens out,
  temperature 0.6, top-p 0.95, top-k 20, seed 42. Reading is prompt tokens
  over the time to the first token; writing is the tokens after the first
  over the time to the last; the next turn is one more short question in the
  same conversation. The tables give the median of three runs.

## Results

16,000-token prompt:

| RAM | Budget | Ares RAM | Writing, MTP / none (tok/s) | Reading, MTP / none (tok/s) | First token, MTP / none | Next turn, MTP / none |
|---|---|---|---|---|---|---|
| 64 GB (57 free) | 53G | 52.6 GiB | 20.3 / **22.4** | 1,332 / **1,551** | 12.0 / 10.3 s | 0.97 / 0.79 s |
| 48 GB | 36G | 37.7 GiB | **24.7** / 19.0 | 1,398 / 1,411 | 11.5 / 11.4 s | 0.92 / 0.95 s |
| 32 GB | 23G | 23.8 GiB | 13.6 / 12.1 | 1,196 / 1,266 | 13.4 / 12.6 s | 1.61 / 1.33 s |
| 24 GB | 16G | 16.5 GiB | 10.8 / 10.6 | 1,011 / 1,144 | 15.8 / 14.0 s | 2.20 / 1.86 s |
| 16 GB | 9G | 10.9 GiB | 9.6 / 8.0 | 890 / 951 | 18.0 / 16.8 s | 2.53 / 2.55 s |

22,000-token prompt:

| RAM | Writing, MTP / none (tok/s) | Reading, MTP / none (tok/s) | First token, MTP / none | Next turn, MTP / none |
|---|---|---|---|---|
| 64 GB | 20.7–20.8 (2 runs) / 19.5 | 1,122–1,425 / 1,497 | 15.4–19.6 / 14.7 s | 1.9–14.6 / 1.95 s |
| 48 GB | 19.0 / 17.1 | 1,489 / 1,522 | 14.8 / 14.5 s | 2.31 / 2.40 s |
| 32 GB | 14.4 / 14.4 | 1,282 / 1,405 | 17.2 / 15.7 s | 3.03 / 2.75 s |
| 24 GB | 10.6 / 10.2 | 1,166 / 1,220 | 18.9 / 18.0 s | 3.78 / 3.06 s |
| 16 GB | 7.4 / 8.3 | 1,028 / 1,147 | 21.4 / 19.2 s | 5.31 / 4.38 s |

Load (apply, start, first reply): 47 to 64 s at the top level, the first
loads after a restart with nothing in the page cache; 23 to 35 s below it.
VRAM in use was 15.7 to 15.8 GB at every level.

At 64 GB with the drafter, the third 22K run returned no tokens and one
next turn took 14.6 s; they are left out of the medians or shown as a range.

## What follows

- **Above about 36G of RAM budget, more RAM does not help.** 48 and 64 GB
  write at the same speed, about 20 tok/s, within the spread between runs
  (the 48 GB drafter runs were the fastest, 24.7 tok/s).
- **Below that, RAM is the speed.** Writing falls to about 14 tok/s at
  32 GB, 10.5 at 24 GB and 8 at 16 GB: more experts come from the SSD each
  step.
- **Reading holds up better:** 1,400 to 1,550 tok/s with 36G or more, down
  to 900 to 1,150 at 16 GB.
- **The next turn gets slower with less RAM**: under 1 s at 48 GB and more,
  1.3 to 1.6 s at 32 GB, 2.5 s at 16 GB for the 16K conversation.
- **The drafter helps little on Flash-Next**: within the spread at most
  levels, and it costs some reading speed (the drafter's memory comes out of
  the experts').
- **What limits it at the top**: the CPU computes the experts the card does
  not hold. During the 16 GB runs Ares had five expert threads at about
  100 % of a core each and the GPU at 100 %. The i9-11900 has 8 cores and no
  AVX-VNNI, so Ares runs its AVX2 kernels.

## Reproducing

`~/.cache/easy-ares-test/llama/fn-ram.sh` (outside the repository) runs the
whole set against a test Easy-Ares; the RAM holder is
`~/.cache/easy-ares-test/hogs/ramhog`. The raw lines are in `fn-ram.log`
beside the script.
