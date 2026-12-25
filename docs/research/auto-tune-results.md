# Auto-tune results: Qwen3.8 27B and Flash-Next quants

> Measured 2026-11-30 on the development machine with Easy-Ares'
> **Find the best settings** (Phase 4), the real Ares `0a8ffef`, and a test
> instance of Easy-Ares; the owner's install was stopped meanwhile.
> The auto-tuner was removed on 2026-12-25; see
> [defaults-against-tuning.md](defaults-against-tuning.md).

Machine: RTX 4080 16 GB with a 14.8 GiB VRAM limit, 62.6 GiB RAM, NVMe SSD.
Every run: the recommended settings for a new configuration plus the
model's Thinking template, K/V in q8 (never varied), a Balanced search of at
most 6 loads (4 for Flash-Next), 3 timed repeats per candidate, a test
prompt filling 25 % of the context, cold and warm runs, 128-token replies.
Writing speeds are the middle of the three cold runs.

Models from `unsloth/Qwen3.8-27B-GGUF` and `unsloth/Qwen3.8-Flash-Next-GGUF`
(Unsloth Dynamic quants). Quality is not measured: fewer bits may answer
worse, and auto-tune never trades quality for speed on its own.

## Qwen3.8 27B (dense, fits in VRAM)

| Quant | File | Longest context that loads | Recommended (512 MiB spare) | Writing with MTP | Without a drafter | Drafts accepted | Reading | First token, cold (25 % of the longest context) | First token, warm |
|---|---|---|---|---|---|---|---|---|---|
| UD-IQ2_XXS | 6.7 GiB | 208,896 | 192,512 | 50.6 tok/s (no MTP block) | 50.6 | — | 1,391 tok/s | 37.5 s (52K tokens) | 0.15 s |
| UD-Q2_K_XL | 9.3 GiB | 123,904 | 109,568 | **179 tok/s** | 46.2 | 82 % | 1,530 | 20.2 s (31K) | 0.22 s |
| UD-IQ3_XXS | 10.2 GiB | 96,256 | 79,872 | 146 tok/s | 43.9 | 67 % | 1,599 | 15.0 s (24K) | 0.13 s |
| UD-IQ3_S | 11.2 GiB | 67,584 | 53,248 | 112 tok/s | 42.1 | 55 % | 1,664 | 10.2 s (17K) | 0.13 s |
| UD-Q3_K_XL | 12.2 GiB | 36,864 | 21,504 | 129 tok/s | 40.4 | 57 % | 1,759 | 5.2 s (9K) | 0.13 s |

What follows:

- **The MTP drafter is worth 2.5 to 4 times the writing speed** on every
  quant that has one. Without it, speed follows the file size (46 down to
  40 tok/s); with it, speed follows how many drafts are accepted, which
  depends on the text: the three cold runs of one setting spread widely
  (Q2_K_XL 107, 179 and 236 tok/s), while without the drafter they agree to
  0.1 tok/s.
- **UD-IQ2_XXS has no MTP block** (the recommender found none and Ares
  never drafted, at 90K, 131K, 180K or 200K tokens). It trades all of the
  drafter's speed for context: 209K tokens at 51 tok/s.
- **UD-Q2_K_XL is the fastest and still holds 124K tokens**; IQ3_XXS holds
  96K; each bigger quant gives up about 30K tokens of context.
- Reading speed (prefill) is 1,400 to 1,760 tok/s and barely depends on the
  quant; the first token of a cold prompt is a matter of its length. Warm
  (the conversation's next turn from the prompt cache) is 0.13 to 0.23 s.
- Ares' own "the devices hold about N tokens" figure was within a few
  hundred tokens of the boundary every time (IQ3_XXS: 96,512 said, 96,256
  loaded).

## Qwen3.8 Flash-Next (mixture of experts, experts in RAM)

Context 131,072 tokens (the context is in RAM; not searched), the RAM budget
recommended by Ares' rule, and the MTP drafter `mtp-q2_0.gguf` (Strata's,
architecture `qwen4exp-mtp`).

| Quant | Files | RAM budget | Writing with MTP | Without a drafter | Drafts accepted | Other RAM budget tried | Reading | First token, cold (32K tokens) | Warm |
|---|---|---|---|---|---|---|---|---|---|
| UD-IQ2_XS | 70.6 GiB | 43G | 21.1 tok/s | 18.7 | 84 % | | 1,431 tok/s | 22.9 s | 0.57 s |
| UD-Q2_K_XL | 74.1 GiB | 46G | **23.8 tok/s** | 17.9 | 86 % | | 1,442 | 22.7 s | 0.63 s |
| UD-IQ3_XXS | 77.9 GiB | 49G | 19.6 tok/s | 16.6 | 84 % | 50G: 18.6 | 1,420 | 23.0 s | 0.69 s |
| UD-Q3_K_XL | 83.3 GiB | 49G | 17.0 tok/s | failed (507) | 79 % | 56G: 15.6 | 1,395 | 23.4 s | 4.06 s |
| UD-IQ4_XS (earlier, 2026-11-29) | 93.7 GiB | 50G | 21.5 tok/s | | 77–90 % | 41G: 19.1 | | | |

What follows:

- **The drafter adds 13 to 33 %** on Flash-Next (less than on the 27B: the
  experts read from RAM and the SSD dominate a step).
- **UD-Q2_K_XL is the fastest Flash-Next here**, ahead of the bigger quants:
  on this machine speed follows how much of the model stays in RAM.
- **Checked again on 2026-12-03** (Ares 192928b, the estimate with the
  expert tier's floor): UD-IQ3_XXS at 131,072 tokens with a 16G RAM budget,
  its experts far larger than the budget, served an 86,328-token prompt
  (1,434 tok/s reading); the estimate had said it loads, keeping 1.24 GiB
  for the context beyond VRAM. The refusal below was not reproduced; the
  UD-Q3_K_XL file was no longer on the machine.
- **UD-Q3_K_XL is too big for 62.6 GiB at 131K tokens.** Its experts take
  nearly all of the 49G budget, and a 32K-token prompt without the drafter
  was refused: "the engine's RAM limit (--ram) had no room for 4.6 MiB more
  of this request's K and V beyond VRAM" (HTTP 507). Its warm runs were also
  slow (4 s), as the prompt cache had no room.
- **More RAM for Ares was slower**, not faster (IQ3_XXS 50G: 18.6 against
  19.6; Q3_K_XL 56G: 15.6 against 17.0): the operating system's page cache,
  which serves the 26.8 GiB n-gram table and the experts read from the SSD,
  shrinks. the recommended budget (Ares' rule: hold back about a sixteenth of RAM)
  is the better one.

## Drafter files from the Hub

Unsloth publishes separate MTP files (`MTP/mtp-Qwen3.8-27B-Q4_0.gguf`,
`MTP/mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf` and others). Their GGUF
architecture is the model's own (`qwen35`, `qwen4exp`), not the
`qwen35-mtp` or `qwen4exp-mtp` of an MTP block, and Ares `0a8ffef` refuses
them: "a file of architecture 'qwen4exp' is no drafter of this model".
Easy-Ares now refuses such a file when a configuration is saved, with that
reason, instead of failing at Apply. Strata's `mtp-q2_0.gguf` (architecture
`qwen4exp-mtp`) works.

## What this run changed in Easy-Ares

Found by these runs and fixed (not yet committed at the time of writing):

- The context search fell back to halving when Ares' figure came out below
  what had already loaded (Ares' figure is its estimate for the failed
  plan).
- A tuning job waits until the GPU has given back a candidate's VRAM (Ares
  can take 30 s) before the next load and before it reports done; a
  recommendation right after a job had seen 788 MiB of room.
- Every candidate reads the same test texts, each with a prompt cache of its
  own, so candidates compare fairly.
- The ranking counts a configuration without a context by the context Ares
  chose.
- A drafter file that is not an MTP block or a DFlash drafter is refused at
  save.

Still open (in [roadmap.md](../roadmap.md)): Flash-Next recommendations do
not shorten the context when RAM is this tight (Q3_K_XL), and Ares' load log
of Flash-Next is not read into the measured loads.
