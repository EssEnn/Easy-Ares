# Recommended settings and undo

How Easy-Ares picks the settings for a model on this machine, and how every
change can be taken back. There is no auto-tuner: measured on machines from
6 to 16 GB of VRAM and 24 to 64 GB of RAM, one changed little that the
recommendation had not already got right
([research/defaults-against-tuning.md](research/defaults-against-tuning.md)).

## 1. Locked decisions (owner)

- **A recommendation is what the setup uses.** One button applies it; there
  is no search for something better.
- It sets runtime, memory and performance options only, **never sampling or
  chat**. Sampling comes from the model makers' own template
  (`src/sampling.rs`).
- It **never picks the K/V format**: q8 or what the user set. Fewer bits are
  only suggested.
- More context wins over about 10 % more speed.
- Every change can be undone: drafts, saves, deletes and applies.

## 2. What it reads

- **The machine** (`src/hardware.rs`): GPUs (total and free VRAM, compute
  class, whether a display is on it), RAM, CPU features, the drives and
  their free space. NVIDIA cards through
  `nvidia-smi`; other GPUs are not read, so they get no context or VRAM figure.
- **The model** (`src/gguf.rs`, `src/memory.rs`): architecture, layers,
  experts, trained context, whether the file has an MTP block, and the
  drafters and image projectors in the model folders that fit it
  (`src/companions.rs`).
- **The Ares build** (`src/capabilities.rs`): an option the build does not
  take is left out, with the reason.
- **What Ares measured** when it last loaded the model, which corrects the
  estimate (its `confidence` is then `measured`). See [memory.md](memory.md).

## 3. What it is asked for

`POST /configs/recommend` takes the model and, optionally, the use it is
sized for:

| Field | Means | Without it |
|---|---|---|
| `parallel` | requests at a time | 1 |
| `longest` | the longest context wanted | dense models: all that fits; mixtures: 131,072, since more only takes RAM from the experts |
| `kv` | the user's K/V format | q8 |

The setup's uses are such requests: Quick chat 131,072 tokens and 1 request,
Agentic 262,144 and 2, Power user 1,048,576 and 4. Each gets as much of its
context as fits, with the other settings sized for it.

## 4. What it picks

| Setting | Value |
|---|---|
| `context` | the most that fits with 512 MiB of VRAM to spare, in steps of 1,024 tokens. Mixtures: the longest whose K and V fit the RAM budget beside the experts. None, with a warning, when less than 8,192 tokens fit |
| `kv` | `q8` |
| `drafters`, `draft-vocab` | a DFlash drafter made for the model, else its MTP block, with Ares' vocabulary for it; left out when it leaves less than 8,192 tokens of context. Naming the drafter also spares the first load the minutes Ares takes to measure them all. Qwen4 mixtures draft with the MTP block in their file on cards from 10 GiB; on smaller ones it gains nothing, so `none` |
| `ram` | mixtures only: what the experts need, within what is free less the sixteenth of RAM Ares itself keeps free |
| `ubatch-size` | mixtures on CUDA: 2,048, else 1,024, when it costs neither context nor the drafter. Left to Ares for dense models, for Mistral 5 Nano, and on Vulkan and HIP |
| `mmproj`, `mmproj-weights`, `image-max-tokens` | the projector in the model's folder; in RAM up to 16 GiB cards, in VRAM from 24 GiB; 1,024 tokens an image on 16 GiB, more on larger cards |
| `cache`, `cache-size` | one shared folder; at most 48 GiB and 40 % of the free space, leaving 20 GiB free |
| `max-tokens` | a quarter of the context |
| `parallel` | as asked for |
| `queue` | 32, or twice `parallel` |

Every value comes with its reason in plain words, shown in the editor.

The RAM reserve follows Ares: holding back more only sends experts to the
SSD. On the development machine 15 % held back gave 19 tok/s on Flash-Next
against 21.5 with Ares' own sixteenth.

An unknown GPU, architecture or missing `nvidia-smi` gives fewer
recommendations and says why; nothing is guessed.

## 5. When the estimate is wrong

The setup does not trust the estimate alone (`src/setup.rs`,
`POST /apply` with `"fit": true`). It applies the configuration and waits
until Ares reports the model **loaded**, which `/models/load` alone does not
say. Then:

- **No room for the context:** it is shortened to what Ares says it holds
  less a twentieth, or halved when Ares gives no figure, and applied again:
  at most five loads, never below 8,192 tokens.
- **Loaded, but without the drafter:** Ares leaves a drafter out, without an
  error, when the context takes its room, and then writes two to four times
  slower. A context Easy-Ares picked gives way by an eighth until the drafter
  is back; if none brings it back, the longest that loaded is put back
  ("context put back"). A context the user chose stays, and the message says
  so.
- **Ares stops by itself** while loading, twice: the setup ends and leaves
  Ares stopped, instead of loading the model again and again.
  When automatic restart is off, or its limit is reached, the first time
  ends it.
- **Anything else** ends the setup with Ares' reason.

A setup that fails puts the context and reply limit it changed back, and says
so. Only those two are ever changed: edits made to the configuration
meanwhile stay.

One setup runs at a time. Unloading its model, loading or activating another
configuration, another apply, undoing an apply or switching the Ares build
ends it. An unload asked for while Ares is still starting is done as the
setup ends; if that fails, the error says so.

A shortened context is a saved revision ("shortened to fit"), so Undo brings
the old one back, and the message says what changed.

## 6. Recommendations in the editor

Opening a configuration never changes it. In Advanced, each option shows
whether it has its recommended value, was changed or was inherited; **Use
recommended settings** shows the differences before filling them in, and
**Reset runtime to recommended** puts back every option of section 4.

## 7. Undo

| Level | How |
|---|---|
| Draft | Undo and Redo buttons, `Ctrl+Z` / `Ctrl+Shift+Z`, in the browser before saving |
| Saves | every save is a revision with what made it (edit, reset, recommended, copied, restored, shortened to fit …); the last 20 per configuration are kept, with their differences, and any can be restored. Kept in `state/config-history.jsonl` |
| Deletes | a deleted configuration goes to the trash for 30 days |
| Applies | the last 5 applied sets with their preset; restoring one runs the same safe apply, on the build that ran it |

The routes are in [admin-api.md](admin-api.md).

## 8. Still open

- Several models sharing one machine's RAM, and splits over two GPUs:
  recommended one model at a time today.
- The micro-batch for mixtures was measured on Ares `b85c4346` and earlier.
  Ares has since changed what a larger one costs (prometheion/ares#410).
