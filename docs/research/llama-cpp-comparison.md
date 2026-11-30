# Ares and llama.cpp on the 27B

> Measured 2026-11-30 on the development machine (RTX 4080 16 GB, 62.6 GiB
> RAM, NVMe SSD): Ares `0a8ffef` through a test Easy-Ares, and llama.cpp
> build 12655 (`969d73331`, CUDA) as `llama-server`. The model is the owner's
> usual Qwen3.8 27B UD-IQ3_XXS with its MTP block, K and V in q8.

## How it was measured

- **The same client for both**: a shell script that streams
  `/v1/chat/completions` and only timestamps the lines while they arrive
  (parsing them during the run slowed the client). Reading speed is prompt
  tokens over the time to the first token, writing speed the tokens after the
  first over the time to the last, the next turn is the same conversation
  with one more short question.
- **The same prompts**: filler prose of 16,000 and 22,000 tokens (the same
  tokenizer, so the same counts within 0.3 %), with a unique first line so
  nothing is served from a cache. 256 tokens out, temperature 0.6, top-p
  0.95, top-k 20, three runs each; the tables give the median.
- **Ares** ran the owner's configuration (`qwen38-27b`): MTP and the general
  draft vocabulary, the image projector in RAM (1,024 tokens per image),
  under the 14.8G VRAM limit of Settings.
- **llama.cpp** had the whole card, every layer on the GPU, flash attention
  on, `-ctk q8_0 -ctv q8_0`, `--spec-type draft-mtp` and no image projector.
  So it had about 1.2 GiB more VRAM than Ares and no image scratch.

## Results

| | Ares | llama.cpp |
|---|---|---|
| Longest context that serves, with MTP | **90,112** (14.8G limit) | 76,800 (whole card) |
| VRAM in use at 65,536 tokens (card total, desktop 1.26 GB included) | **14,523 MiB** | 15,431 MiB |
| Reading, 16K prompt at 65,536, micro-batch 512 | 1,650 tok/s (9.7 s) | **1,889 tok/s** (8.5 s) |
| Reading, micro-batch 1,024 | 1,806 | 1,871 |
| Reading, micro-batch 2,048 | 1,829 | does not fit at 65,536 |
| Reading, micro-batch 256 | 1,467 | 1,783 |
| Reading, 22K prompt at the longest context | 1,611 (90,112) | **1,827** (76,800) |
| Writing with MTP | **111 tok/s** (107–146) | 78 tok/s (76–82); 82 with 4 drafts |
| Writing without a drafter | 44.7 tok/s | **47.1 tok/s** |
| Next turn, first token | **0.17 s** | 0.30 s |

What follows:

- **Ares writes about 40 % faster** with the drafter: 111 against 78 to 82
  tok/s. Without a drafter the two are level (llama.cpp 5 % ahead), so the
  difference is the speculation: Ares' MTP gives 2.5 times the plain speed,
  llama.cpp's 1.7 times. Ares chooses the length of each draft from the
  measured acceptance and adds its n-gram drafter; llama.cpp drafts a fixed
  number (3 by default). The draft vocabulary made no measurable difference
  (112 tok/s without it).
- **llama.cpp reads prompts 14 % faster** at the default micro-batch of 512
  (1,889 against 1,650 tok/s; 8.5 s against 9.7 s for 16K tokens). A larger
  micro-batch does not help llama.cpp, while it brings Ares within 3 to 4 %
  (1,806 at 1,024, 1,829 at 2,048).
- **Ares fits 17 % more context in less VRAM**: 90,112 tokens under a 14.8G
  limit and with the image tower's scratch, against 76,800 on the whole card.
  llama.cpp's MTP keeps a second K/V cache for the drafter over the whole
  context (352 MiB at 90,112 tokens).
- **llama.cpp's load check is not a promise.** It started at 83,968 tokens
  and then failed on the first prompt (cuBLAS could not get 40 MiB). Ares books all of its memory at load, so a load that succeeds serves.
- **The next turn starts sooner on Ares** (0.17 s against 0.30 s).

### Tuning llama.cpp

| llama.cpp setting | Reading | Writing |
|---|---|---|
| Defaults (micro-batch 512, batch 2,048, 3 drafts) | 1,889 | 78 |
| Micro-batch 1,024 | 1,871 | 84 |
| Micro-batch 256 | 1,783 | 82 |
| Batch 512 | 1,873 | 88 (82–112) |
| 2 drafts | 1,857 | 78 |
| **4 drafts** | 1,890 | **82** (82–85, the steadiest) |
| 6 drafts | 1,892 | 67 |
| 8 drafts | does not fit at 65,536 | |

Nothing moved llama.cpp's writing near Ares': 4 drafts were the steadiest,
and the spread between runs (82 to 112 with batch 512) is as large as the
differences.

## Reproducing

The scripts are outside the repository, in `~/.cache/easy-ares-test/llama`:
`run.sh` (start llama-server; `works` also serves one 2K prompt), `bench.sh`
(the client), `gen.sh` (the prompts), `llama-matrix.sh`, `llama-tune.sh`,
and `ares-matrix.sh`.

## Ares 192928b against 0a8ffef

Ares `192928b` (2026-11-30: the 27B's steps as CUDA graphs, the loop guard's
options, the self-check, Vulkan) against `0a8ffef`, run one after the other
with the owner's configuration at 90,112 tokens, the image projector loaded,
through the build store's switch:

| | 0a8ffef | 192928b |
|---|---|---|
| Reading, 22K prompt | 1,609 tok/s (13.7 s) | 1,611 tok/s (13.7 s) |
| Reading, 16K prompt | 1,610 tok/s | 1,598 tok/s |
| Writing with MTP, 22K prompt | 116 tok/s (91–120) | 119 tok/s (97–124) |
| Writing with MTP, 16K prompt | 128 tok/s (118–131) | 120 tok/s (112–129) |
| Next turn, first token | 0.14–0.24 s | 0.14–0.19 s |
| An image (1,024 tokens) and 256 tokens out | 2.50 s | 2.48 s |
| VRAM in use (card total) | 15,372 MiB | 15,414 MiB (+42) |

The new build is as fast as the old one here: every difference is inside
the spread between runs. The CUDA graphs save under 1 ms a step by Ares' own
measurement (24.8 to 23.9 ms at 1,000 cells without drafts), about 4 %,
which the drafter's variation hides; they cost about 30 MiB of VRAM, as seen.
