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
   complete load per model file in `state/memory-profiles.json`.
2. **Estimated.** Without a measurement the estimate works from the GGUF
   file: exact tensor sizes (from the distances between tensor offsets, so
   no table of quantization types is needed), layer and head counts, and the
   recurrent-state shape.

A measured load calibrates the formula part by part (the difference between
what Ares took and what the formula gives for the same settings), so the
estimate still moves as you change context, parallel requests, K/V format,
drafters or the image settings. The panel says which source it rests on.
Mixtures of experts (Flash-Next) are marked *rough*: Ares places experts in
VRAM, RAM and on the SSD as they fit.

Checked on an RTX 4080 with Qwen3.8 27B IQ3_XXS, 90,112 tokens of q8
context, MTP drafter and image projector: the formula alone came within
30 MiB of what Ares measured (13.54 GiB taken).

## What is counted

VRAM, against the budget:

| Part | Formula |
|---|---|
| Model weights | tensor bytes − token table (kept in RAM) − MTP block − experts |
| Drafter | MTP block + drafter files + the vocabulary rows the drafters use (`draft-vocab`) |
| Context (K/V cache) | attention layers × K/V heads × (key + value length) × bytes per element of the K/V format × tokens |
| Per-request state | recurrent layers × (value heads × state × head size × 4 + conv state) × parallel |
| Images | tower scratch for `image-max-tokens`, plus the projector when it stays in VRAM |
| Working buffers | step scratch for `ubatch-size` rows, draft-window rows, small buffers |

RAM: the token table, the image projector (when kept in RAM), checkpoints in
transit to the prompt cache, step buffers; the prompt cache takes what is
left of the RAM budget.

## The budget

The budget follows Ares' own rules (Ares `docs/user/hardware.md#vram`), from
`nvidia-smi`:

- what CUDA can use: total − the driver's reserve;
- less what other programs hold (the running Ares does not count: a new
  plan replaces it) and what the engine's context holds (~240 MiB, measured
  when available);
- with a cap (`vram` in Settings or the configuration's exclusive VRAM
  limit): the lower of that and the cap; without one, less a sixteenth of
  the card for a display and up to a sixteenth for other programs;
- less the 256 MiB Ares leaves unreserved.

The panel names the limit and where it is set (Settings, or the
configuration's exclusive VRAM limit), and says when other programs leave
less than the limit. The largest context that fits, the starting-point
cards and the "fits up to" marker under the context slider all use this
budget.

RAM: the configuration's `ram`, else the server's RAM limit, else what the
machine has available (plus what the running Ares holds), less a 512 MiB
headroom.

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
