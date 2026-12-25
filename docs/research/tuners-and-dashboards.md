# How other local-inference apps tune, estimate and show memory

Research for the memory estimate, the dashboard redesign and the auto-tuner
of that time (removed 2026-12-25). Read 2026-11-29 from the installed copies of Strata
(`~/Strata`, github.com/Niko1221/Strata) and qwfnfer v0.3.0
(`~/.local/share/qwfnfer`, github.com/Apolog1ze-Dev/QwFN), and from LM
Studio's documentation. Nothing here was run: starting those engines would
compete with Ares for VRAM.

## Strata (desktop app, React)

**Memory fit.** `lib/native-fit.ts` turns catalog figures and the hardware
report into one `Fit`: VRAM use, RAM use, and what is read from the SSD.
Rules are explicit constants (dense part ~5 GB, 10 GB of RAM left for the
system, drafter 1.08 GB, K/V bytes per token per format with a measured 5.4 %
overhead). The "This computer" card (`PcFitCard.tsx`) shows two *free right
now* meters (graphics memory, RAM) and one sentence: "This version would take
about X of graphics memory and Y of RAM". A version that does not fit is said
once, under the version picker ("may run slower"), not repeated.

**Tuning.** Two separate things:

- *Auto-tune for this computer* (`AutoTune.tsx`): a short dialog that
  proposes catalog defaults for the detected hardware. It says plainly that
  speed has not been benchmarked and nothing changes until you save.
- *Tune this model* (`NativeTune.tsx`): a real benchmark job. Choices in
  plain words: *How long to spend* (Quick, about 20 minutes / Thorough, up to
  2 hours) and *What you mostly do* (Chat / Coding with long prompts), plus
  "Allow settings that change answers very slightly". It warns that the
  model is unloaded and the PC busy. Results are *saved tunings*: use,
  rename, delete, undo; a tuning goes stale when the PC or engine changes
  ("A short check takes about 2 minutes").

**Monitor.** A per-model table (generating tok/s, reading tok/s, state,
active/queued), a speed sparkline, "This computer" (CPU, RAM, per-GPU
utilization/memory/temperature/power, with the note that GPU readings include
all work on the device), and *Recent requests* (time, model, prompt,
**reused**, output, tok/s, duration). A snapshot button saves the page as an
image.

**Settings.** Engine settings are a searchable list ("Search parameters…")
grouped Speed / Sampling, where a blank value means the default; "Restore
saved" and "Default" buttons. Paths and network access stay managed by the
host. Hundreds of engine switches live in a register file, not the UI.

## qwfnfer (web console, single HTML page)

**Tiers instead of raw numbers.** The serve page offers four cards: *Chat*
(32K context), *Agentic coding* (128K), *Agentic coding+* (256K) and
*Custom* (anything saved under *Advanced settings*). Each card shows a
predicted speed, replaced by the measured one after tuning.

**The plan as one line.** Under the cards, a live line of segments:
"VRAM expert tier X GB (~N experts, Y % of lookups) · prefill batch B ·
KV + state X GB in VRAM + Y GB in RAM · dense core X GB · vision projector
X GB in RAM · predicted decode X tok/s". It recomputes as advanced fields
change.

**Auto-tune & start.** Measures the drive, plans every flag from the GPU and
RAM, starts the server, verifies it on a short chat and a 16–32K document
with a planted passphrase, sweeps CPU threads live, measures the memory the
server really needs and re-sizes the RAM tier to leave the chosen headroom,
then restarts. About five minutes, saved per model. After a run it compares
measured with predicted and says what to check when it is far off.

**Tooltips that argue.** Every advanced field has a long tooltip with the
measurement behind its default ("805 MB ran out at the first token after a
101K prefill and 1024 held"), what it costs and when to change it. A
*Memory headroom* setting (3 GB) is a machine-wide choice.

**Stats.** One-second live panel: prefill progress inside a batch with time
left, input / cached / output tokens of the running request, the last request
in full, session totals, cache hit rate, endpoint. A banner names the model,
tier and every flag in use.

## LM Studio (documentation)

- **Estimate before load.** The load dialog and `lms load --estimate-only`
  report estimated GPU memory and total memory for the chosen settings.
- **Guardrails.** A load that would exceed safe limits is stopped: "requires
  approximately 22.92 GB … would likely overload your system and cause it to
  freeze". The guardrail level is a setting; the GUI can override it.
- **Modes.** Advanced load and inference settings sit behind *Developer
  mode* (formerly separate User / Power User / Developer modes).
- **Per-model defaults and presets.** Load settings can be saved as a
  model's defaults; presets are named, shareable bundles of prompt and
  sampling parameters.
- "Limit model offload to dedicated GPU memory": when weights do not fit,
  offload less and keep the rest in RAM, instead of failing.

## What Easy-Ares takes from this

| Idea | Seen in | Easy-Ares |
|---|---|---|
| Estimate memory before loading, refuse or warn before a crash | LM Studio, Strata | Live VRAM/RAM bars in the config editor; "won't load" before Apply |
| Show *where* memory goes, as one readable line | qwfnfer | Stacked bars with labelled segments (weights, context, per-request state, drafter, images, buffers) |
| Measured beats estimated, and say which one you see | qwfnfer, Strata | Calibrate from Ares' own load log; label "measured" vs "estimated" |
| A few named starting points instead of raw numbers | qwfnfer tiers, LM Studio presets | Proposed: Chat / Coding / Long-context starting points for new configs |
| Everyday vs advanced | LM Studio modes, qwfnfer *Advanced settings*, Strata register | Already: everyday settings shown, advanced hidden unless set |
| Search the settings | Strata | Proposed: a filter box in the config editor |
| Tuning as a job with plain choices, saved results, undo, staleness | Strata, qwfnfer | Built, then removed: it changed little |
| Recent requests with cache reuse | Strata, qwfnfer | Proposed for the Overview |

Sources: [LM Studio CLI load](https://lmstudio.ai/docs/cli/load),
[per-model defaults](https://lmstudio.ai/docs/app/advanced/per-model),
[UI modes](https://lmstudio.ai/docs/app/user-interface/modes),
[presets](https://lmstudio.ai/docs/app/presets),
[0.3.14 release notes](https://lmstudio.ai/blog/lmstudio-v0.3.14),
[guardrail report](https://github.com/lmstudio-ai/lms/issues/499).
