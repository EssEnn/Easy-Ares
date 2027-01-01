# Memory estimate

The configuration editor shows, while you edit, how much VRAM and RAM the
configuration needs on this machine, what the memory is for, and whether
Ares can load it. The code is `src/memory.rs`. How to read the panel is in the
[dashboard guide](dashboard.md#memory-fit).

![The memory fit panel](assets/memory-fit.jpg)

## Where the numbers come from

Best first:

1. **Measured.** Every time Ares loads a model it logs its own figures:
   the weights it placed, K and V per 1000 tokens, recurrent state per
   sequence, the image tower, what it took in total, and its RAM plan.
   `LoadRecorder` follows Ares' log (json or text format) and keeps each
   complete load per model file in `state/memory-profiles.json`; with a
   DFlash drafter also the drafter's reservations from the ledger line
   after the device's account (below).
2. **Estimated.** Without a measurement the estimate works from the GGUF
   file: exact tensor sizes (from the distances between tensor offsets, so
   no table of quantization types is needed), layer and head counts, and the
   recurrent-state shape.

A measured load calibrates the formula part by part (the difference between
what Ares took and what the formula gives for the same settings), so the
estimate still moves as you change context, parallel requests, K/V format,
drafters or the image settings. The panel says which source it rests on.
Mixtures of experts (Flash-Next, Qwen4-35B-A3B) are worked out from Ares'
placement rules instead, checked against six real loads on Ares `e67c0cd`
([research/memory-measurements.md](research/memory-measurements.md)) and
marked *rough*. For a mixture the recorder keeps Ares' plan (dense weights,
K/V per 1000 tokens, the room for expert slots, the step rows) when Ares says
the model loaded, and then the slots Ares made and the bytes they take. A later
estimate with the same K/V format, parallel requests, drafter and step rows
takes those slots, moved by the change in the VRAM budget
("a plan may take") and in the context's share of VRAM, and is marked
*measured*; see below.

## Mixtures of experts (Flash-Next, Qwen4-35B-A3B)

A mixture of experts does not have to fit in VRAM. Ares places it by these
rules (Ares `docs/dev/architecture/flash-next.md`, `host-memory.md`,
`docs/user/hardware.md`, prometheion/ares#201), and the estimate follows
them (Mistral 5 Nano differs, [below](#mistral-5-nano)):

| Part | Where |
|---|---|
| Dense layers (attention, routers, shared experts, token table, output) | VRAM |
| Drafter (an MTP block file, or the model's own block such as Qwen4-35B-A3B's layer 40, and the head rows it drafts from); its experts take slots of their own. The DFlash drafter Ares downloads (`drafters = dflash`) is not counted, as its size is known only once it is there, and a drafter on a GPU of its own (`draft-device`) is counted on neither GPU; the panel's notes say so | VRAM |
| Indexer keys of every page of context, the model's and its MTP block's: one key of 128 values per 4 tokens, in `f16` whatever the K/V format | VRAM |
| K and V of page 0 (128 tokens), and of as many pages after it as Ares' timing at the load says pay | VRAM |
| K and V of every other page, the model's and its MTP block's | RAM, booked before the expert tier (the estimate books all but page 0) |
| Step buffers: a base that grows with the model's width, for at most 512 rows (a larger `ubatch-size` borrows from the expert slots while a prompt is read), and 256 bytes per token of context | VRAM |
| Expert tier floor: the experts a decode step can pick (8 rows of a row's picks, and 8 free slots a layer) that the VRAM slots do not hold | RAM, never given back (Ares `expert_store::Floors`); on a 12 GB card 6 to 8 GiB |
| Experts | VRAM slots of an average expert each with what the GPU has left, then the RAM tier with what the RAM budget has left, then read from the model file on the SSD while it runs |
| N-gram embedding table (`per_layer_token_embd`, 26.8 GiB for Flash-Next IQ4_XS) | read from the SSD row by row through a cache; neither VRAM nor locked RAM |

Without a context Ares takes the model's own (from 0.2 on at most 262,144
tokens for Qwen4-35B-A3B, or 65,536 for each parallel request set), as far as its indexer keys
fit in half of the VRAM above the slots a step needs, in whole thousands of
tokens; when that is fewer than 8,192 tokens it refuses to load, and so
does the estimate. A context that is named is taken as it is.

The panel shows how the experts divide between VRAM, RAM and the SSD,
which is what decides the speed: *fits* when no expert is read from the
SSD, *tight* (it loads, slower) when some are, and *won't load* when the
GPU has no room left for the experts one step needs, or the RAM budget
cannot hold what the engine needs, the expert tier's floor and the context's
K and V. The context costs little VRAM (Qwen4-35B-A3B: 0.63 GiB of keys for
1,048,576 tokens) but RAM: every token of K and V in RAM is one less for
experts. On a small card the floor is large: few slots fit in VRAM, so RAM
keeps the rest of what a step can pick. Without it the estimate let
UD-IQ3_XXS and UD-Q3_K_XL run with a 9G budget on a 12 GB card, where Ares
refused long prompts (507, "the tier of experts as small as it goes").

Checked on six real loads on Ares `e67c0cd` (Flash-Next UD-IQ3_XXS and
Qwen4-35B-A3B UD-Q4_K_M, 90,112 to 1,048,576 tokens, with and without the
MTP block): the estimate gives the expert slots within 3.5 % and the VRAM
the context takes within 4 % of what Ares placed. A load recorded before
Ares moved K and V to RAM still calibrates: the K and V it kept in VRAM are
added back to its room for slots. The measurements are in
[research/memory-measurements.md](research/memory-measurements.md).

Checked on Ares v0.1.1 with Qwen4-35B-A3B UD-Q6_K_XL on an RTX 4080 (q8, one
request, its MTP block, the default 92 % limit), each estimate made just
before the load:

| Load | Context | Estimated slots | Ares made | Pages of K and V in VRAM |
|---|---|---|---|---|
| 1, nothing measured, no usage profile | 131,072 | 4,175 | 4,200 | 308 |
| 2 | 131,072 | 4,173 | 4,120 | 389 |
| 3, after five chats | 131,072 | 4,115 | 4,160 | 324 |
| 4 | 131,072 | 4,163 | 4,360 | 36 |
| 5 | 262,144 | 4,323 | 4,040 | 453 |

At each load Ares times how much slower K and V are to read from RAM, and
keeps more or fewer pages in VRAM for it; the slots get the rest. Load 4 read
1.9 ns where the others read 48 to 70, so it kept few pages and made more
slots, and the estimate for load 5 started from it (from the records of loads
1 to 3 it would have been 0.9 to 2.1 % too high). This cannot be known
before a load, so an estimate may be off by several percent after such a
reading. Once a load is measured, the panel shows the K and V it kept in VRAM.

Checked on an RTX 4080 with Qwen3.8 27B IQ3_XXS, 90,112 tokens of q8
context, MTP drafter and image projector: the formula alone came within
30 MiB of what Ares measured (13.54 GiB taken).

## What is counted

VRAM, against the budget:

| Part | Formula |
|---|---|
| Model weights | tensor bytes − token table (kept in RAM) − MTP block − experts |
| Drafter | MTP block + MTP drafter files + the rows of the token table the block drafts from (`draft-vocab`); a DFlash drafter file as Ares sizes it, in the form it loads it in (below) |
| Context (K/V cache) | attention layers × K/V heads × (key + value length) × bytes per element of the K/V format × tokens; a sliding model's ringed layers are left out (below) |
| Per-request state | recurrent layers × (value heads × state × head size × 4 + conv state) × parallel; for a sliding model, its ring (below) × parallel |
| Images | tower scratch for `image-max-tokens`, plus the projector when it stays in VRAM |
| Working buffers | step scratch for `ubatch-size` rows, draft-window rows, small buffers |

RAM: the token table, the image projector (when kept in RAM), checkpoints in
transit to the prompt cache, step buffers; the prompt cache takes what is
left of the RAM budget.

### Mistral 5 Nano

Mistral 5 Nano (`nemochonk`, from Ares 0.2 on) is a mixture with 8 attention
layers of 40. What differs from the table above:

- its indexer has a key for every token, not for every 4: 2 KiB of VRAM a token
  in all, so its full context of 1,048,576 tokens takes 2 GiB of keys;
- K and V have one head: about 4.2 KiB of RAM a token in q8;
- its step buffers are smaller than its width suggests: 380 MiB and 256 bytes
  a token;
- its MTP block is one more attention layer with experts. The file also holds
  copies of the model's embedding and head, which Ares leaves and the estimate
  does not count.

These figures are the ones Ares' developers measured on an RTX 5060 Ti (Ares
`docs/dev/experiments/mistral-5-nano.md`); dense weights, state, keys and step
buffers agree with them within 1 %. The expert slots are not checked, and the
image tower's scratch is known at one size only (684 MiB at 3,025 tokens).
Easy-Ares has not loaded this model on a GPU yet.

### Sliding-window models (Muse Glimmer)

Muse Glimmer 1.5 30B (`muse-glimmer`) has 52 attention layers:
13 global ones and 39 that attend only to the newest 2048 cells
(`attention.sliding_window`, `attention.sliding_window_pattern`). Under a K/V
format without a tile mean (`f16`, `q8`) Ares keeps a sliding layer's K and
V in a per-request ring instead of the full-context pages (Ares
`Shape::ring_layer`): the window's pages, the pages a step of `ubatch-size`
rows spans, and one guard page, of 128 cells each (21 pages at Ares'
defaults). So only the global layers grow with the context, about 6.9 MB
per 1000 tokens at q8, and each request keeps its ring (about 53 MiB at q8)
as per-request state, which Ares logs and Easy-Ares calibrates like
recurrent state. Under `q7` to `q4` there is no ring and every layer keeps
the full context, which costs more than `q8`: the estimate does not suggest
fewer bits for such a model.

Measured on an RTX 4080 with the UD-IQ3_M file (Ares
`b1d142c5`, q8, one request, no context set): weights 11.72 GiB, a ring of
54.4 MiB and 6.7 MiB per 1000 tokens, as estimated; Ares chose 225,280
tokens with 13.97 GiB to plan on, and the calibrated estimate comes within
1% of that.

### DFlash drafters (Muse Glimmer)

A dense model drafts with a DFlash drafter file named in `drafters`. Ares
does not refuse one that does not fit (Ares `load/drafters.rs`, `decide`;
`crates/model/src/drafters.rs`): of every drafter it writes two smaller
files into its models folder, one with every matrix in 4 bits (Q4_K, or
Q4_0 where the rows are no whole blocks of it) and one in 2 bits (Q2_K or
Q2_0), each only where it is a tenth smaller than the one before and only
for matrices of more bits. Since Ares `b85c4346` the selector's tables and
gate and the convolutions' projections, which steer the draft picks, are
written in Q8_0 at most in both (their own type where narrower, or where a
row is no whole number of Q8_0 blocks). It loads the drafter as it is when that fits;
else the larger of the written forms that fits; else the model without the
drafter. A form fits when Ares' plan leaves room for the context named, or
without one for a page more than a page a sequence. The estimate decides the
same way: the drafter segment says which form, and a note says when the
drafter as it is does not fit. When it does fit, Ares measures it at the
first load against the smaller forms and keeps the smallest that drafts as
well; the estimate counts it as it is, the most it can take.

The drafter is sized as Ares sizes it (Ares `dflash::bytes_of`), from the
file's header: the weights of the form (each tensor at a multiple of 256
bytes), the K and V of its last window in f16 for each request (the
window and a block's rows, or the draft window when longer, for every
layer), its scratch (a block of rows a request, the logits of the drafts
over the model's head, a step's rows and their activations) and its step
records. It takes no rows of the token table: it drafts from the model's
own head. Ares' plan adds a 64th of its weights and, for every request, a
second request's share of the scratch; the estimate adds the same to the
plan's margin. Ares' plan counts a dense model's draft windows by their
logits alone, so the margin also moves when a configuration drafts and the
measured load did not, or the other way round.

Ares logs the drafter in the device's ledger, not in its weights ("device
0: the ledger holds … dflash drafter: weights 1.55 GiB; dflash drafter:
keys and values of the last window 40.3 MiB; dflash drafter: scratch 145.5
MiB; dflash drafter: step records 421.2 KiB; …", right after the device's
account). The recorder keeps those reservations with the load; they
calibrate the drafter (against the formula for the same form and settings)
and are kept out of the model's step buffers. A load with a DFlash
drafter recorded without them calibrates nothing.

Measured on an RTX 4080 with the UD-IQ3_M file and
`dflash-Muse-Glimmer-1.5-30B-Q4_K_M.gguf` (1.74 GiB of tensors; Ares
`b1d142c5`, q8, one request, no context set): as it is, Ares' plan came to
14.21 GiB against the 13.91 GiB it may take; it wrote Q4 (1.45 GiB) and Q2
(869 MiB), and loaded Q2 with 53,248 tokens (the first load took 78 s,
later ones 6 s). The formula gives Ares' ledger to the byte, and the sizes
of the files Ares wrote; the estimate, calibrated by the load without the
drafter or by the load with it, gives 52,224 tokens: Ares' plan filled the
room exactly, and the log's two decimals put the estimate a step of 1,024
tokens below.

Ares `b85c4346` writes larger copies of the same drafter: Q4 1.55 GiB and Q2
1020 MiB of tensors (1,668,488,192 and 1,069,448,192 bytes, the estimate's
figures to the byte). Its own measurement on Muse Glimmer IQ3_XXS gave
1.94, 1.92 and 1.82 right drafts of three for the drafter as it is, Q4 and
Q2 (Ares `b1d142c5`'s copies: 0.97 to 1.00 and 0.16 to 0.19). With the
IQ3_M file and 14.37 GiB to plan on, it loaded the Q4 copy with 14,336
tokens; the estimate, calibrated by that load, gives 13,312, a step below.

New configurations take the DFlash drafter made for a dense model without
an MTP block, with the context sized for the smallest form Ares writes of
it, 512 MiB to spare: named, that context leaves the larger forms no room,
and Ares loads the smallest. Where that leaves less than 8,192 tokens the
drafter is left out, and the reason says so; on a 16 GB card with Muse
Glimmer and other programs holding 1.4 GiB it is.

When the drafter as it is did not fit, Ares keeps the form that loaded for
the devices and options of that load, and later loads with them take it
without trying again (the first load after the server starts tries again):
a later load may run the smaller form where the drafter as it is would now
fit. The DFlash drafter Ares downloads (`drafters =
dflash`) is not counted, as its size is known only once it is there, and a
mixture's DFlash drafter file is counted as the file.

## The budget

The budget follows Ares' own rules (Ares `docs/user/hardware.md#vram`), from
`nvidia-smi`:

- what CUDA can use: total − the driver's reserve;
- less what other programs hold: `nvidia-smi`'s used memory, which leaves
  the reserve out already (total = reserve + used + free), less what the
  running Ares holds (a new plan replaces it), and what the engine's context holds (~240 MiB, measured
  when available);
- with a cap (`vram` in Settings, else 92% of each GPU when Settings leaves
  it empty, or the configuration's exclusive VRAM limit): the lower of that
  and the cap; without one (the Vulkan backend with no limit set, or no GPU reading at
  launch), less a sixteenth of the card for a display and up to a sixteenth
  for other programs;
- less the 256 MiB Ares leaves unreserved.
- for a dense model, less what Ares' plan came above what the load then
  took when it last loaded the file ("with this plan" against "taken"; 184
  MiB for Muse Glimmer), else 112 MiB: Ares decides whether a context fits
  by its own plan (Flash-Next's plan keeps no 256 MiB and no margin).

The panel names the limit and where it is set (Settings, the default of 92%
of each GPU, or the configuration's exclusive VRAM limit), and says when other programs leave
less than the limit. The largest context that fits, the starting-point
cards and the "fits up to" marker under the context slider all use this
budget.

RAM: the configuration's `ram`, else the server's RAM limit, else what the
machine has available (plus what the running Ares holds of its own, not the
model file in the page cache), less Ares' starting headroom: the kernel's
reserve plus 307 MiB, at most a sixteenth of RAM.

Status: *fits*; *tight* below 512 MiB to spare; *won't load* when the parts
exceed the budget, with the largest context that fits and other ways to
free memory. Without a context set, Ares fills the free VRAM, and the panel
shows about how many tokens that is.

## API

- `POST /_easy/api/v1/configs/estimate` with `{ "model", "options",
  "exclusive_vram" }` (an unsaved draft)
- `GET /_easy/api/v1/configs/{id}/estimate` (a saved configuration)
- `GET /_easy/api/v1/memory/measured` (the recorded loads)
- MCP tool `estimate_memory`

`easy-ares model-info <file.gguf>` prints the metadata and tensor sizes the
estimate reads.

## Limits

- Ares plans for itself at load; this is a forecast, and Ares' own log has
  the final word. Every load refreshes the measurement.
- The overhead of the q7–q4 K/V formats is estimated until a load in that
  format has been measured.
- Multi-GPU splits add the budgets of the chosen devices; how Ares divides a
  model between them is not modelled.
- Other loaded models are assumed to be unloaded when this one needs room,
  as Ares does.
