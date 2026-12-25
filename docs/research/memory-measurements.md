# Memory measurements: Qwen3.8 27B and Flash-Next

Real loads on the development machine, run on 2026-11-29 to calibrate the
memory estimate (`src/memory.rs`) and as input for the auto-tuner
of that time (removed 2026-12-25). Every number comes from Ares' own load log, `nvidia-smi`
or `/proc/<pid>/status`.

**Machine:** RTX 4080 (16 GiB, 15.62 GiB usable by CUDA, display attached),
62.6 GiB RAM, Ares `0a8ffef`, VRAM limit `--vram 14.8G`.

**Method:** one temporary configuration per variant (not favorites), applied
together, then loaded one after the other with `POST /configs/{id}/load`.
Ares unloads the previous model to make room.

## Qwen3.8 27B (dense)

`Qwen3.8-27B-UD-IQ3_XXS`, MTP drafter (draft vocabulary of 57,903 rows,
windows of 8), image projector in RAM with 1,024 tokens per image, `--ram 16G`.
Ares could plan 14.26 GiB of the device; 190.9 MiB of that is held back
for the image tower, so its plan names 14.08 GiB.

| Variant | Context | Parallel | K/V | K/V per 1000 tokens | Taken | Free | Outcome |
|---|---|---|---|---|---|---|---|
| base | 90,112 | 1 | q8 | 34.3 MiB | 13.57 GiB | 707 MiB | loaded |
| | 32,768 | 1 | q8 | 34.3 MiB | 11.61 GiB | 2.65 GiB | loaded |
| | 65,536 | 1 | q8 | 34.3 MiB | 12.71 GiB | 1.55 GiB | loaded |
| | 110,592 | 1 | q8 | | | | refused: holds about 99,968 |
| | 90,112 | 1 | q6 | 27.0 MiB | 13.00 GiB | 1.27 GiB | loaded |
| | 90,112 | 1 | q4 | 19.2 MiB | 12.29 GiB | 1.95 GiB | loaded |
| | 32,768 | 1 | f16 | 63.6 MiB | 12.55 GiB | 1.71 GiB | loaded |
| | 90,112 | 2 | q8 | 34.3 MiB | 13.74 GiB | 537 MiB | loaded |
| | 90,112 | 4 | q8 | | | | refused: holds about 84,608 |
| | 65,536 | 8 | q8 | | | | refused: holds about 64,000 |

Parts that change with the settings:

| Part | Measured |
|---|---|
| Weights | 9.88 GiB, of which the MTP block 334.7 MiB; 57,903 vocabulary rows 92.8 MiB |
| Recurrent state | 149.6 MiB per sequence |
| Step scratch | 244.5 MiB (q8, f16), 281.0 MiB (q6, q4), 264.0 MiB with 2 sequences |
| Draft window inputs | 27.1 MiB per sequence |
| Exact K/V entries | 5.0 MiB (q8, f16), 77.0 MiB (q6), 85.0 MiB (q4) |
| Image tower | 190.9 MiB at 1,024 tokens per image |
| Ares' "model without K and V" | 10.47 GiB with 1 sequence, 10.97 with 4, 11.64 with 8: 171 MiB per sequence |

How Ares decides a context fits: its plan for the model without K and V
plus K and V, against what it may plan less the image tower's share and the
256 MiB it leaves unreserved. That plan is about 100 MiB above what the load
then takes, so a context that the measured parts would allow can still be
refused (110,592 tokens here).

**RAM** (every variant): 10.8 MiB of step buffers, 398.7 MiB locked for the
token embedding table, up to 448.9 MiB for checkpoints in transit to the
prompt cache, 885.6 MiB of page-locked RAM for the image projector; the
prompt cache takes the rest. The process held 1.35 GiB of page-locked memory
(`RssShmem`) and 11.1 GiB of the model file in the page cache (`RssFile`,
reclaimable).

**Load time:** 7.6 to 17.3 s; one decode step of one row 21.3 to 21.9 ms.

## Qwen3.8 Flash-Next (mixture of experts)

`Qwen3.8-Flash-Next-UD-IQ4_XS` (four files, 93.7 GB): 512 experts in each
of 48 layers, 10 used per token, 56.24 GiB of experts (2.34 MiB each on
average, 1.44 to 2.73 MiB by layer), a 26.8 GiB n-gram table. MTP drafter
from its own file (`mtp-q2_0.gguf`, 848 MiB, of which 675 MiB experts).
Context 131,072 tokens, 1 sequence and `--ram 50G` unless named.

| Variant | Plan may take | Room for slots | Context in VRAM | K/V tokens in VRAM | Context in RAM | Step buffers | Slots (GiB) | RAM tier |
|---|---|---|---|---|---|---|---|---|
| q8 | 14.37 GiB | 9.69 GiB | 501.4 MiB | 24,704 | 1.29 GiB | 495.7 MiB | 3,168 (7.91) | 48.02 GiB |
| q8, again | 14.28 | 9.59 | 498.2 | 24,448 | 1.30 | 495.7 | 3,120 (7.80) | 48.65 |
| q4 | 14.25 | 9.50 | 495.7 | 44,672 | 0.57 | 1,012.0 | 2,880 (7.25) | 48.59 |
| f16 | 14.42 | 9.74 | 501.2 | 13,056 | 2.70 | 495.7 | 3,168 (7.91) | 49.46 |
| 32,768 tokens | 14.39 | 9.71 | 357.4 | 24,832 | 0.10 | 471.7 | 3,264 (8.13) | 49.47 |
| `--ram 20G` | 14.25 | 9.57 | 498.2 | 24,576 | 1.30 | 495.7 | 3,120 (7.80) | 19.47 |
| 4 sequences | 14.27 | 9.25 | 487.6 | 23,680 | 1.31 | 497.2 | 2,976 (7.47) | 49.36 |
| 8 sequences | 14.24 | 8.78 | 474.0 | 22,528 | 1.33 | 499.1 | 2,736 (6.92) | 49.47 |

Fixed parts: dense weights 3.85 GiB; recurrent state 112.6 MiB per
sequence; the MTP block's dense weights 175.3 MiB, its K, V and keys 90.1 MiB
at 131,072 tokens (22.6 MiB at 32,768), its buffers 41.9 MiB (56.4 with 4
sequences, 75.7 with 8), its 512 experts in VRAM slots of their own.

What follows from the table:

- **Room for slots** is what the plan may take less about 4.69 GiB (dense
  weights, 480.7 MiB of base step buffers, the recurrent state, the MTP
  block's dense part, K, V and buffers). Each further sequence takes its
  112.6 MiB of recurrent state out of it.
- **The context's first pages** get a thirty-second of that room; the
  indexer's keys of every page come out of it too. K/V per token: 12.7 KB in
  q8, 7.1 KB in q4, 24.6 KB in f16 (the same bytes per element as the 27B,
  except f16 at 2.0). The rest of the context goes to page-locked RAM as
  sequences grow into it.
- **The slots** took 1.28 GiB less than the room the plan named: the MTP
  block's experts (0.66 GiB) and about 0.62 GiB more. A slot holds 2.56 MiB,
  9.3 % above the average expert.
- **q4 K/V** doubles the step buffers (1,012 MiB on the GPU, 225.5 MiB in
  RAM against 47.4), which costs about 290 slots; q4 still keeps the most
  context in VRAM.
- **The RAM tier** fills to the RAM limit less the step buffers, checkpoints
  in transit (337.9 MiB) and the 145.4 MiB the prompt cache always keeps. The
  context beyond VRAM is taken from the tier as conversations grow.

**Load time:** 11.9 to 36.2 s after the first load; the first fill of the
tiers from the expert profile read 49.18 GiB in 20.6 s. One decode step of
one row 15.6 to 16.6 ms once the tiers were filled (24.5 ms on the first
load).

## Mixtures on Ares e67c0cd: K and V in RAM (2026-12-06)

Ares `e67c0cd` (prometheion/ares#201) keeps a mixture's K and V in RAM and
only page 0's and the indexer keys of every page in VRAM; the MTP block's K
and V go to RAM too. The table above was measured before that, on
`192928b`. Six loads on the RTX 4080 under the 14.8G cap, K/V in q8, one
sequence, from Ares' own lines (`estimate, device 0` and the load's device
line):

| Model | Context | MTP | Images | Plan may take | Room for slots | Context in VRAM | Step buffers | Slots (GiB) | Estimate |
|---|---|---|---|---|---|---|---|---|---|
| Qwen4-35B-A3B UD-Q4_K_M | 90,112 | no | yes | 14.54 GiB | 11.37 GiB | 111.5 MiB | 352.5 MiB | 6,000 (11.00) | 5,989 |
| Qwen4-35B-A3B UD-Q4_K_M | 131,072 | no | yes | 14.31 | 11.26 | 161.5 | 362.5 | 5,960 (10.92) | 5,831 |
| Qwen4-35B-A3B UD-Q4_K_M | 131,072 | yes | yes | 14.32 | 10.25 | 161.5 | 389.5 | 5,440 (10.48) | 5,504 |
| Qwen4-35B-A3B UD-Q4_K_M | 262,144 | no | no | 14.53 | 11.12 | 321.5 | 394.5 | 5,960 (10.92) | 5,947 |
| Qwen4-35B-A3B UD-Q4_K_M | 1,048,576 | no | yes | 14.05 | 9.69 | 1,280 | 586.5 | 5,120 (9.38) | 4,953 |
| Flash-Next UD-IQ3_XXS | 131,072 | no | no | 14.34 | 9.63 | 193.8 | 458.0 | 4,752 (9.06) | 4,869 |

What follows for the estimate:

- **A slot holds an average expert.** 10.92 GiB for 5,960 slots is 1.967 MB
  a slot, the 35B's average expert; 9.06 GiB for 4,752 is 2.047 MB,
  Flash-Next IQ3_XXS's average (its largest layer's experts are 2.66 MB).
  On `192928b` a Flash-Next IQ4_XS slot held 9.3 % more than its average.
- **Step buffers** grow by 256 bytes a token of context (Flash-Next: 471.7
  MiB at 32,768 tokens and 495.7 at 131,072 on `192928b`; the 35B: 362.5 to
  586.5 MiB from 131,072 to 1,048,576) and otherwise with the model's width
  (458 MiB for Flash-Next, 2,560 wide, and 330 for the 35B, 2,048 wide, at
  131,072 tokens less the context's share).
- **The context costs VRAM only for its keys:** 1.25 GiB for 1,048,576
  tokens of the 35B, which leaves it 5,120 slots against 5,960 at 131,072.
- **The 35B's MTP block is its layer 40.** Its 528 MiB of experts are the
  drafter's, not the model's: Ares counts 18.77 GiB of experts and 2.38 GiB
  of dense weights, and so does the estimate now.
- **The plan's overhead** (room for slots the slots do not take) is 0.2 to
  0.57 GiB; the estimate takes 0.58 GiB at Flash-Next's width, scaled like
  the step buffers.

RAM, from the 35B runs: Ares held 25.3 to 26.7 GiB after 120,000-token
prompts at 131,072 tokens with `ram 26G`, and 27.5 GiB (36.0 at its peak)
after 255,683-token prompts at 1,048,576 tokens with `ram 36G`.

## RAM headroom

Ares leaves the machine a headroom below its RAM limit (Ares
`crates/runtime/src/ram/machine.rs`): the kernel's reserve (the high
watermarks in `/proc/zoneinfo`, 193.9 MiB here) plus 2 GiB/s × 150 ms
(307.2 MiB). That is 501.1 MiB on a fresh start. It grows as Ares sees
other programs grow, up to a sixteenth of RAM (3.91 GiB here). Measured
during these runs: 1.84 to 3.91 GiB.

## For the auto-tuner

- A dense model's context is bounded by Ares' own plan, not by what it
  takes; leave about 100 MiB more than the measured parts.
- Each sequence costs the 27B about 171 MiB of VRAM before context, and
  Flash-Next 112.6 MiB of expert-slot room (about 45 slots).
- Fewer K/V bits buy context on the 27B (q4: 19.2 MiB per 1000 tokens against
  34.3); on Flash-Next they mostly move context between VRAM and RAM, and q4
  costs slots through its larger step buffers.
- Flash-Next's speed depends on how many experts are in VRAM and RAM; a RAM
  budget below the experts' 56.24 GiB plus about 2 GiB sends the rest to the
  SSD.

## A recommended configuration on the real Ares (2026-11-29)

Flash-Next IQ4_XS with the settings `POST /configs/recommend` gave (context
131,072 q8, MTP drafter `mtp-q2_0.gguf`, image projector in RAM with 1,024
tokens per image, `ram 41G`), loaded and timed against the owner's own
configuration (`ram 50G`, no images). Four replies of 400 tokens each; the
speeds are the last three, after the tiers had filled.

| | Expert slots in VRAM | RAM tier | Experts on the SSD | Generation | Drafts accepted |
|---|---|---|---|---|---|
| Estimate for the recommendation | ~3,140 | 38.4 GiB | 19 % | | |
| Recommended, as Ares placed it | 3,024 | 39.6 GiB | 18.5 % | 19.1 tok/s | 79–94 % |
| Owner's, `ram 50G` | 3,120 | 48.2 GiB | 2 % | 21.5 tok/s | 77–90 % |

The 41G came from holding back 15 % of RAM for other programs. Ares itself
keeps at most a sixteenth free and gives expert memory back on demand, so the
recommendation now holds back what Ares does (about 47G on this machine).
