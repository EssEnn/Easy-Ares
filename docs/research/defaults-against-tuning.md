# Recommended settings against tuned ones, on 6 to 16 GB cards

> Measured 2026-12-25 with the real Ares `b85c4346` on the development
> machine (RTX 4080 16 GB, 64 GB RAM, NVMe SSD) made to look smaller. This is
> why the auto-tuner was removed: one click with the recommended settings
> gives what the search gave, minutes sooner. What the machine gives to work
> with is what differs, not the tuning.

## How it was measured

- **Smaller machines.** One program held VRAM until the card had what a 6, 8
  or 12 GB card has free, another held RAM until 85 % of 24 or 32 GB was
  available. Easy-Ares and Ares were shown the smaller totals too. The real
  card's speed stays: a real 8 GB card computes slower, so compare within a
  machine, not across cards.
- **Three ways to set the same model up**, each on a fresh Easy-Ares without
  anything measured before: the **recommended** settings the setup uses;
  **Ares' own** (the options Easy-Ares picks left out: micro-batch, RAM for
  the experts, drafter and, for the 27B, Muse and the first machine, the
  context); and the
  removed **auto-tuner**'s balanced search, up to 8 loads.
- Each figure is the median of three cold runs with a prompt of 8 % of the
  context. One tok/s figure moved up to 5 % between equal runs, and more with
  the 27B and MTP, where the speed depends on how well the text is guessed.
- Models: Qwen4 35B A3B in IQ3_XXS (GSQ-RCO, 35 GB) and Q6_K_XL (49 GB),
  Qwen3.8 27B and Muse Glimmer 1.5 30B in UD-IQ3_XXS.

## Results

Written tok/s / read tok/s, then the seconds to load. Contexts are 131,072
tokens unless given.

| Card / RAM | Model | Recommended (one click) | Ares' own settings | Auto-tuner's pick | The search took |
|---|---|---|---|---|---|
| 16 / 64 GB | Qwen4 IQ3_XXS | 129 / 4,062, 11 s | does not load at its 1M context | 134 / 3,813 | 53 s |
| 16 / 64 GB | Qwen4 Q6_K_XL | 89 / 3,631, 21 s | 66 / 3,281, 260 s (1M context) | the recommended ones | 101 s |
| 16 / 64 GB | Qwen3.8 27B | 113 / 1,770, 12 s (68,608) | 105 / 1,782, 6 s (72,704) | 166 / 1,909 (74,752), see below | 225 s |
| 16 / 64 GB | Muse 30B | 41 / 1,834, 11 s (150,528) | 40 / 1,810, 10 s (210,944) | 40 / 1,818 (209,920) | 217 s |
| 16 / 32 GB | Qwen4 IQ3_XXS | 130 / 4,008, 11 s | 182 / 3,177, 61 s (MTP) | 132 / 3,738 | 56 s |
| 16 / 32 GB | Qwen4 Q6_K_XL | 87 / 3,434, 24 s | 85 / 3,030, 157 s | the recommended ones | 115 s |
| 16 / 24 GB | Qwen4 IQ3_XXS | 131 / 3,894, 12 s | 191 / 3,240, 10 s (MTP) | 139 / 3,784 | 52 s |
| 16 / 24 GB | Qwen3.8 27B | 111 / 1,745, 13 s (72,704) | 124 / 1,778, 11 s (76,800) | 125 / 1,912 (77,824), see below | 239 s |
| 12 / 64 GB | Qwen4 IQ3_XXS | 119 / 3,823, 11 s | 131 / 2,967, 84 s (MTP) | 119 / 3,593 | 65 s |
| 12 / 32 GB | Qwen4 IQ3_XXS | 119 / 3,856, 13 s | 134 / 2,794, 14 s (MTP) | the recommended ones | 64 s |
| 12 / 32 GB | Qwen4 Q6_K_XL | 69 / 3,400, 31 s | 82 / 2,804, 175 s (MTP) | 73 / 3,406 | 108 s |
| 12 / 24 GB | Qwen4 IQ3_XXS | 116 / 3,912, 13 s | 160 / 3,165, 13 s (MTP) | the recommended ones | 68 s |
| 8 / 32 GB | Qwen4 IQ3_XXS | 85 / 3,849, 15 s | 106 / 2,252, 102 s (MTP) | 98 / 3,680 | 71 s |
| 8 / 24 GB | Qwen4 IQ3_XXS | 85 / 3,870, 14 s | 89 / 1,749, 15 s (MTP) | 98 / 3,634 | 69 s |
| 6 / 32 GB | Qwen4 IQ3_XXS | 67 / 854, 13 s | not measured within 4 minutes | the recommended ones | 100 s |
| 6 / 24 GB | Qwen4 IQ3_XXS | 68 / 1,032, 13 s | 68 / 544, 11 s | the recommended ones | 90 s |

The Qwen3.8 27B and Muse do not load on a 12 GB card in any setting; the
recommendation says so before anything is tried, and the setup ends in
seconds. Qwen4 Q6_K_XL on 8 GB with 32 GB RAM loads in 28 s and answers a
short question at 39 tok/s, but part of its experts is read from the SSD: a
prompt of about 10,000 tokens was not read after 11 minutes. The setup marks
it as slow and does not suggest it.

## What the search changed

On the Qwen4 mixtures the search could only try a smaller micro-batch: 1024
instead of 2048. On the 27B it also moved the context by a few thousand
tokens. A longer context changes the test prompt, and with it the text the
drafter guesses, so those figures do not compare. Asked the same five
questions (400 tokens, greedy, two loads each, 16 / 64 GB):

| Model | Change | Writes | Reads |
|---|---|---|---|
| Qwen3.8 27B | recommended | 97 | 1,696 |
| | micro-batch 1024 (the search's pick) | 96 | 1,861 (+10 %) |
| Qwen4 IQ3_XXS | recommended | 150 | 4,899 |
| | micro-batch 1024 (the search's pick) | 154 (+3 %) | 4,513 (−8 %) |
| | **MTP drafter** | **173 (+16 %)** | 4,787 (−2 %) |

So the 27B's 166 tok/s was the text, not the settings. The one case where the
smaller micro-batch may pay is an 8 GB card (+15 % writing, −5 % reading),
measured only by the search.

## MTP on Qwen4

The table above has it off: the owner had it off because 3 of 8 loads with it
failed on Ares `e67c0cd`. On `b85c4346` every load worked (16 of 16), so it is
on since 2026-12-25. The five questions above, two loads each, at the
recommended settings:

| Card | Model | Writes, off / MTP | Reads, off / MTP |
|---|---|---|---|
| 16 GB | IQ3_XXS | 150 / 173 (+16 %) | 4,899 / 4,787 |
| 16 GB | Q6_K_XL | 89 / 96 (+8 %) | 4,679 / 4,615 |
| 12 GB | IQ3_XXS | 136 / 150 (+11 %) | 4,800 / 4,709 |
| 8 GB | IQ3_XXS | 85 / 84 | 4,632 / 4,530 |
| 6 GB | IQ3_XXS | 68 / 64 (−6 %) | 1,657 / 1,606 |

The block's experts take slots in VRAM from the model's, which a small card
misses more than drafting gains: under 10 GiB the recommendation says `none`
(`MOE_MTP_VRAM` in `src/recommend.rs`). It says so by name, since Ares, left to
decide, spends 50 to 150 s of the first load measuring whether the block pays.

## What is worth knowing

- **MTP on Qwen4 was the one real gain left**, and the setup turns it on since
  (above).
- **What Easy-Ares picks matters most for loading.** Ares' own settings took
  one to four minutes to load in six of the rows above, where the recommended
  ones took 11 to 31 s, and did not load the IQ3_XXS at 1M tokens.
  They also read prompts 10 to 55 % slower on the mixtures.
- **RAM hardly matters once the experts fit**: IQ3_XXS writes the same with 24,
  32 and 64 GB. VRAM does: 130, 118, 85 and 67 tok/s with 16, 12, 8 and 6 GB.
- **Muse could hold about 60,000 tokens more** than recommended on 16 GB at
  the same speed: the estimate and its margin are cautious for this model.
- **Shortening works** on the real Ares: a context of 200,000 for the 27B
  became 97,280 in 11 s, and one of 96,256 picked by Easy-Ares became 83,968,
  which brought the drafter back (49 to 100 tok/s).
