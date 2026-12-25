# Using the dashboard

Easy-Ares serves its dashboard on the same address as the API, by default
<http://127.0.0.1:8080>. Its pages are listed in the sidebar:

| Page | Use it to |
|---|---|
| **Overview** | See what Ares is serving, how fast, and how much memory it uses |
| **Configurations** | Set up models with the wizard, switch between them, change them |
| **Tests** | Measure configurations and compare them (Advanced only) |
| **Settings** | The dashboard mode, Ares and its updates, model folders, access and appearance |
| **Logs** | Read the live output of Ares and Easy-Ares |

## Dashboard modes

**Settings → Dashboard mode** decides how much the dashboard shows. It
changes nothing in Ares, applies to every browser, and the command line and
MCP can still change everything ([simple-mode.md](simple-mode.md)).

| Mode | Shows |
|---|---|
| **Auto** (the default) | No settings: Easy-Ares picks them for this machine. Each configuration is a card; **New configuration** and **Change settings** open the wizard |
| **Basic** | The editor with the settings people change: context length, parallel requests, context precision, default reply limit, thinking, sampling templates, images and speculative decoding, and the memory fit. **Save & apply** saves and restarts Ares in one step. Settings adds the memory limits, start options and the admin token |
| **Advanced** | Everything this page describes: every Ares option, drafts, history, trash, test loads and auto-tune, Ares builds, the Tests page |

The sections below describe Advanced; what Auto and Basic hide is listed in
[simple-mode.md](simple-mode.md) §4. The screenshots show the dashboard
before the modes.

The card at the bottom of the sidebar always shows whether Ares is running,
which configuration is active and the Ares build. The **◐** button beside the
version switches the theme: system, light, dark.

On this machine the dashboard needs no password. From another machine it asks
for the admin token (`easy-ares token` prints it).

## First run

With no configuration yet, the dashboard opens the **setup wizard**
(`/welcome`, also on the Setup page and in the "Setup needed" banner). It
covers the whole first run in four steps, shown along the top:

1. **Ares.** **Download Ares** installs the newest official release made
   for this machine, as Settings → Ares does, with a progress bar: the
   download, unpacking, storing. **Carry on while it downloads** goes on to
   the next steps; a bar along the top keeps showing the download.
2. **Models.** The model folders, one per line, with **Browse…** (a
   read-only folder picker; it is off when Settings turns folder browsing
   off) and **Remove**. **Scan the folders** saves them as Settings → Model
   discovery does, then lists each folder (or "not found"), the models
   Ares runs, marked **compatible**, and under a fold the models it does not
   run, with their architecture.
3. **Set up.** Three presets, each marked whether it fits this machine,
   with the VRAM and RAM it takes, from the memory estimate:
   - **Quick chat**: 128K context, 1 request at a time, tuned for speed.
   - **Agentic**: 256K context, 2 requests at a time, tuned for speed.
   - **Power user**: up to 1M context, 4 requests at a time: as much as
     fits, tuned for the longest context.

   A model trained for less gets its own length. The fourth choice,
   **Custom**, asks for your own **Context length**, **Parallel requests**
   and **Context precision** (the quantization of the K/V cache), starting
   from the preset you were on; its tuning keeps the context you ask for.
   With a preset, Auto shows only the **Name** below the choices; Basic and
   Advanced always show the settings, which you can change: **Name**,
   **Model ID** (the name clients use), **Context length**, **Parallel
   requests**, **Context precision** (q8 unless you choose), **Default
   reply limit**, **Thinking** and the **Tuning goal**. Changing the context
   or the parallel requests of a preset makes it Custom, with the goal **Fastest**
   unless you chose another. The VRAM and RAM
   bars under the settings follow your changes, with a line from each colour
   to what it is and how much it takes; the RAM leaves out the
   prompt cache, which only uses what is free. Everything else is the [recommended
   settings](#recommended-settings) and the model's first [sampling
   template](#sampling-templates), as for a new configuration.
4. **Tune and start.** **Auto-tune and set up** saves the settings as
   `<id>-untuned` ("before tuning"), runs a [search](#test-loads-and-auto-tune)
   of up to eight loads with one timed reply each (about a minute per load:
   3 or 4 loads for a mixture of experts such as Flash-Next, up to eight for
   a larger dense model), makes the best result
   the configuration `<id>` (a favorite) and applies it. **Set up without
   tuning** saves `<id>` as a favorite and applies it at once. If Ares is
   still downloading, both wait for it. When nothing loads, or Ares does not
   start, the wizard says why and offers to change the settings, try again
   or set up without tuning. At the end it shows the API address, the model
   ID and a `curl` line to try.

The wizard remembers its step in the browser, so a reload or a closed
window picks it up again. **Skip setup** goes to the dashboard and the
wizard does not open by itself again in that browser; the steps below do
the same by hand.

1. **Setup → Install Ares** (or Settings → Ares). Easy-Ares downloads the
   official release for this machine; the first one becomes the one Ares
   runs. Easy-Ares runs only the Ares it installed itself, never one
   installed elsewhere on the machine.
2. **Settings → Model discovery.** List the folders that hold your GGUF files.
3. **Configurations → New configuration.** The same wizard, without the
   Ares step: choose the model, how you will use it, and tune and start it.

### The configuration wizard

**New configuration** (every mode) and **Change settings** (on a card in
Auto) open the wizard at `/configs/new` and `/configs/<id>/setup`:

- **Model**: the model folders and the models Ares runs.
- **Set up**: the three presets; in Basic and Advanced also the settings
  under them, in Auto only the name.
- **Tune and start**: **Auto-tune and set up** or **Set up without
  tuning**, as above. In Advanced, **Open in the editor** saves the
  configuration as a draft (not applied, not a favorite) and opens it in the
  editor with every setting.
- **Change settings** keeps the model, the ID and every other option of the
  configuration; one saved without a context gets the context recommended
  for this machine. **Save and apply** saves your settings and restarts Ares
  with them; **Auto-tune** saves them, tunes, and when a result beats them
  offers **Use these settings** or **Keep mine** before starting Ares.
- **Cancel** goes back to Configurations. A tuning run or an apply carries
  on if you leave; the wizard shows it again when you come back.

## Overview

![Overview](assets/dashboard.jpg)

**Now serving** names the configuration Ares has loaded and the settings that
shape it: context, parallel requests, K/V format, drafters, RAM budget, the
VRAM limit and whether images are on. That is the active configuration when it
is loaded; when a request named another one, Ares loads that one and the card
shows it, with a note naming the active configuration. A model that failed to
load is named there in red, with Ares' reason. Its buttons:

| Button | Does |
|---|---|
| **Stop** / **Start** | Stops Ares, or starts it. Requests fail while it is stopped. |
| **Restart Ares** | Stops Ares and starts it again with the same preset. |
| **Unload** | Frees the model's memory; it loads again at the next request. |
| **Edit configuration** | Opens the Configurations page. |

**Switch configuration**, on the right of the card, makes another
configuration the active one and loads it: pick it and press **Activate**. It
is the same as **Activate** on the Configurations page. Only applied
configurations can be picked; the others are listed as *not applied*. When the
configuration runs on another Ares build, Ares restarts on that build.

The tiles below it:

| Tile | Shows |
|---|---|
| **Generating** | Tokens written per second now and, on the right, the running request's average so far, or the last request's speed when none is running. Below: how many drafted tokens were accepted |
| **Reading prompts** | Prompt tokens processed per second now and, on the right, the running or last request's reading speed (the tokens not taken from the cache over the time spent reading them). Below: that request's prompt tokens and how many were cached |
| **First token** and **Reuse** | Time from a request to its first token over recent requests and, under **Reuse** on the right, the share of prompt tokens taken from the prompt cache instead of being read again |
| **Context in use** and **Requests** | Tokens the running requests hold (each one's prompt and what it wrote so far; Ares counts written tokens for all requests together, so they are shared evenly among those running), of what the model's pages hold (its context times `parallel`), and, under **Requests**, the requests running now, with the parallel slots and requests per minute |

With two or more requests running, the right-hand figures are their combined
average since the first of them was taken.

**Tokens per second** charts prompt reading (dashed, scale on the left) and
generation (solid, scale on the right); each scale grows to fit its own line,
so a slow generation is not flattened by a fast prompt read.
**This computer** splits each GPU's memory by owner (Ares, other programs, the
driver, free) and shows GPU load, temperature, power, RAM, PCIe traffic to and
from the GPU, and SSD reads and writes (all physical disks together). Ares'
RAM includes its prompt cache, which Ares gives back when other programs need
memory. **GPU busy and VRAM** charts GPU load (left scale) and VRAM in use
(right scale, up to the card's total). **PCIe and SSD** charts PCIe traffic in
and out and disk reads and writes; *out* and *write* are the fainter lines.
PCIe is the driver's short sample taken every two seconds, so it is spiky.
**Last 10 requests** averages the ten newest finished requests: writing and
reading speed, time to the first token, prompt reuse, drafts accepted, how
many failed, and the average prompt and reply length.
**Recent requests** lists the newest requests from Ares' own log, with how
many are running or waiting now: when each was taken, the model, how it
finished (`stop`, `length`, …), its prompt tokens and how many came from the
prompt cache, the time to its first token (its wait plus reading what was not
cached), writing speed, tokens generated (and how many were thinking) and
drafts accepted. A request Ares refused or that failed is listed as **failed** with its HTTP status and Ares' reason, such as `503 model_load_failed` when the model could not be loaded. Ares logs only counts and timings here, never the text.
Token counts (a client's `count_tokens`, `/tokenize`) are not listed.
While a test run or tuning job runs, a banner says so: clients get 503 until
it ends, and both request cards show the job's own test requests (**Recent
test requests**).

The **1 min / 5 min / 30 min** switch beside the title sets how much history
the charts show. The default comes from **Settings → Appearance → Chart
history**. Charts start with the last 15 minutes that Easy-Ares kept; a
longer window fills up while the page stays open.

A yellow banner appears when saved configuration changes are not applied yet;
its **Apply & restart** applies them.

## Configurations

![Configurations](assets/configurations.jpg)

### Choosing a configuration

- **Model** narrows the **Configuration** list to the configurations of one
  model file. **All models** shows every configuration. Model files whose
  architecture Ares does not run (for example `inkling2`) are listed last,
  grey and struck through, and cannot be picked.
- **New configuration** (beside the title) opens the [configuration
  wizard](#the-configuration-wizard); in Advanced its **Open in the editor**
  brings the new configuration here as a draft.
- **Filter settings** (beside the title, Advanced) shows only the settings
  whose name, description or Ares flag matches, for example `penalty` or
  `--kv`. Matching advanced settings are shown too.
- In **Auto** this page is a card per configuration instead: its model,
  context and parallel requests, whether it fits, and **Use now**,
  **☆ Favorite**, **Change settings** (the wizard) and **Delete** (which
  restarts Ares without an applied configuration, or stops Ares when it
  was the last one; Easy-Ares then does not start Ares at launch until a
  configuration is saved again).

The header names the configuration and shows its state: **applied** (Ares
runs this version), **not applied** (saved changes Ares does not have yet),
**active** (the configuration the dashboard loads first) and **favorite**.
Below the name are its id (the model name clients send), the model file and
its size.

| Button | Does | Restarts Ares |
|---|---|---|
| **Duplicate** | Copies the configuration under a new id | No |
| **Delete** | Moves it to the trash (Undo in the message brings it back); Ares keeps serving it until the next apply | No |
| **☆ Favorite** | Adds it to, or removes it from, `/v1/models` at once | No |
| **Activate** | Makes it the active configuration and loads its model now | With an exclusive VRAM limit, or when it runs on another Ares build |
| **Save draft** | Saves your changes; Ares keeps the applied version | No |
| **Apply & restart** | Saves, then restarts Ares with every saved configuration | Yes |

Changing only the name or the favorite never restarts Ares.

**Ares build** (in Identity) is the Ares build the configuration runs on: one
of the builds kept in Settings → Ares builds, or **Follow Settings**. A new
configuration stays on the build Ares ran when it was made; choose Follow
Settings for it to move with the build chosen there. Ares runs one build at
a time, the active configuration's, so activating a configuration on another
build restarts Ares on that build, with only the configurations that run on
it; the others are listed in `/v1/models` as `needs_restart` until one of
them is activated. A build a configuration runs on cannot be deleted.

### Recommended settings

**New configuration** fills the runtime settings with what suits this
machine: the most context that fits with 512 MiB to spare (with K and V in
q8, or in the format you set),
its MTP drafter (the block in the model file, else the MTP file made for
it nearest the model), or for a dense model without
an MTP block the DFlash drafter made for it (with the context sized for the
smallest form Ares writes of it, often Q2, and left out when that leaves
less than 8,192 tokens with 512 MiB to spare), with Ares' ready general
draft vocabulary for the model's tokenizer (Qwen3.5 and Qwen3.8 models, and
Muse Glimmer since Ares `b85c4346`), an image projector made for it,
the shared prompt cache, a mixture's RAM budget and micro-batch (1,024
rows for Flash-Next and 2,048 for the 35B on CUDA, which reads prompts 15–25 % faster than Ares' default), the
request queue and the reply length (a quarter of the context). Sampling comes from the model's
first [sampling template](#sampling-templates) when it has one; chat settings
stay at Ares' defaults.

![Recommended and changed settings; the ? says why](assets/recommended.jpg)

- **Context precision** (the K/V format) is q8 unless you choose another:
  fewer bits fit more context but change how the model answers, so Easy-Ares
  never picks them. When they would give a much longer context, a note says
  how much, for you to decide.
- Each such field is marked **recommended**, or **changed** once you edit
  it; its **?** says why it was recommended.
- **Reset** on a field goes back to its recommended value.
- **Reset runtime to recommended** puts them all back.
- **Recommended settings** works the recommendation out again (for an
  existing configuration too) and lists what would change before it fills
  anything in. Nothing is saved until you press **Save draft**.
- Options the installed Ares lacks are left out, with the reason above the
  settings, as are warnings such as a model too large for the card.

**This machine** (above the starting points) shows what the recommendation
worked from: the GPU, CPU, RAM, the drive the prompt cache is on and the
Ares build. **Read again** after changing hardware or Ares.

### Sampling templates

![Sampling templates of the Qwen3.8 27B](assets/templates.jpg)

For models whose makers publish recommended settings, **Templates** at the
top of the **Sampling defaults** settings offers them as buttons; they are
all Basic shows of that group. The
Qwen3.8 27B and the Qwen3.8 Flash-Next have the same two, from their model
cards:

| Template | Thinking | temperature | top-p | top-k | min-p | presence penalty | repeat penalty |
|---|---|---|---|---|---|---|---|
| **Thinking** | on | 1.0 | 0.95 | 20 | 0.0 | 0.0 | 1.0 |
| **Instruct (non-thinking)** | off | 0.7 | 0.80 | 20 | 0.0 | 1.5 | 1.0 |

- The template the settings match is marked **in use**.
- Pressing one fills in its values; **Undo** puts the previous ones back,
  and nothing is saved until you press **Save draft**.
- A new configuration starts from the first template (Thinking for both).
- Templates set sampling and thinking only, and tuning never changes them.
  Models without known recommendations show no templates.
- Flash-Next also takes a reasoning effort (xhigh, the default, medium or
  low): set **Reasoning effort** in the **Thinking** settings. The
  templates leave it to the model.

### Starting points

![Starting points](assets/starting-points.jpg)

**Chat** (32K tokens), **Coding** (128K) and **Long documents** (256K) set the
context length. Each card says whether that length fits on this GPU with the
rest of the configuration as it is now, or is longer than the model was
trained for. **Custom** is selected when you set your own length.

### Settings

**Basic** shows only what most people change:

| Group | Basic |
|---|---|
| Identity | **Model file**, **Display name**, **Favorite**, **Images**: Yes or No |
| Context and parallel requests | **Context length**, **Parallel requests**, **Context precision** (q8 unless you choose another), **Default reply limit** |
| Speculative decoding and batching | **Speculative decoding**: Auto, Yes or No |
| Thinking | **Thinking** (beside speculative decoding) |
| Sampling defaults | the model's [sampling templates](#sampling-templates) |

**Advanced** shows every setting, among them the config id,
aliases, load on startup, unload when idle, the exclusive VRAM limit, the
Ares build, the RAM
budget, the whole prompt cache (its Auto, Yes or No switch, folder and
size), the drafter files, the batch sizes, the image projector file
and its settings, GPU placement, the request queue, the chat template and
the other sampling settings. A setting the installed
Ares does not take shows in Basic too, when there is something to fix.
Empty fields use the Ares default, which the field shows in grey.

The switches stand for a few advanced settings each, and set them:

- **Auto** is the recommended value for this machine and model (without a
  recommendation, the Ares default). It is marked whenever those settings
  match the recommendation.
- **Prompt cache**: **Yes** keeps the folder set under advanced settings
  (else the recommended one, else `~/.cache/easy-ares/prompts`); **No**
  clears the folder and its size.
- **Speculative decoding**: **Yes** drafts with the MTP block in the model
  file, or a drafter made for the model; **No** sets the drafters to none.
- **Images**: **Yes** uses the image projector made for the model, with the
  recommended image settings; **No** clears the projector and its settings.

![Context and parallel requests](assets/context.jpg)

- Descriptions are in the **?** beside each setting and group: what it
  does, when to change it, its units and limits, its default, why it was
  recommended, when a change takes effect and its Ares flag.
- **restart** marks settings that take effect only when Ares restarts.
- **Reset** (shown when you point at a setting) clears it, so Ares uses its
  default.
- **Context length** has a slider and a number box. The yellow marker under
  the slider shows the longest context that fits; the slider ends at the
  model's trained length.
- **Parallel requests** has **−** and **+** buttons. Each parallel request
  costs VRAM for its state, so 1 suits a single user.
- Settings with a few short choices, such as **Context precision**, show them
  as buttons. The choice that is the Ares default is marked **default**;
  where the default is not one of the choices, a **Default** button leaves
  the setting to Ares.
- **Drafters** and **Image projector** are menus with one choice each, from
  the files in the model folders. They list only the files made for this
  model, checked the way Ares checks them when it loads the model (for a
  projector, rows as wide as the model's; for an MTP drafter, the model's
  layers and shapes), marked **made for it**. Tick **Show all** to also list
  the others, each with the reason Ares would refuse it.
  - **Drafters**: **Ares decides** (the default), **Off**, the **Built-in MTP
    block** (listed when the model file has one), the **DFlash drafter from
    Ares** (listed for Qwen3.8 27B and Flash-Next, which Ares has one of to
    download at the first load), or one drafter file. A configuration that
    names several drafters keeps them until you pick one.
  - **Image projector**: **No projector** (requests with images are refused)
    or one projector file.
  - A file the configuration names that is not in the model folders stays
    listed, unchecked.
- **Unload when idle** frees the model's VRAM and RAM after it has gone that
  many minutes without a request; the next request loads it again, which
  takes a few seconds to a minute. A new configuration starts at 10 minutes;
  tick **Never** to keep the model loaded. The Logs page says when a model
  was unloaded for being idle.

In Advanced, the bottom of the page also has **Shared
server settings**, the server-wide values that every configuration uses
(change them in Settings), **What Ares receives**, a preview of the preset
section and command line for the saved version, **History**, **Test loads
and auto-tune**, **Trash** and **Earlier applies**. Basic hides them.

### Memory fit

![Memory fit](assets/memory-fit.jpg)

In a window too narrow for the panel beside the settings (a portrait screen
or a phone), the panel moves below them and a slim strip shows the status,
VRAM and RAM. Pinned (the default), the strip stays at the bottom of the
window with the save bar; **Unpin** puts it at the top of the settings,
where it scrolls with the page, and **Pin** brings it back. Pressing the
status jumps to the full panel.

The panel beside the settings estimates, while you type, how much VRAM and
RAM the configuration needs and whether Ares can load it:


- **Status:** **Fits**, **Fits, but tight** (less than 512 MiB to spare) or
  **Won't load**, with how much is missing and what to change, for example
  a shorter context or fewer K/V bits.
- **Source:** **measured** means the estimate is calibrated by what Ares
  logged the last time it loaded this file. **estimated** works from the model
  file alone; **rough** marks a mixture-of-experts model (Flash-Next)
  worked out from Ares' placement rules and checked against real loads. A
  Flash-Next load with the same K/V format, parallel requests, drafter and
  step rows makes it **measured**: the room for expert slots Ares planned,
  moved by what the VRAM budget and context changed since.
- **Flash-Next:** an **Experts** block shows how much of the experts sit
  in VRAM slots, in the RAM tier and are read from the SSD, and the n-gram
  table that is read from the SSD. **Fits, but tight** here means it loads
  but some experts come from the SSD, which slows generation; the
  suggestions say what RAM budget would hold them all. Its context is
  limited by RAM, not VRAM.
- **VRAM bar:** one colour per use (model weights, context, per-request
  state, drafter, images, working buffers). The white line is what Ares may
  use. The sentence under the bar says how that budget is made up: the VRAM
  limit and where it is set (Settings, or this configuration's exclusive
  limit), less what the engine holds and the 256 MiB Ares keeps free. It also
  says when other programs leave less than the limit.
- **Context fits up to N tokens here:** the longest context that fits.
  **Use N** sets it.
- **RAM bar:** the token table, the image projector, checkpoints on their way
  to the prompt cache, and step buffers. The striped part is the prompt
  cache, which takes what is left of the RAM budget.

The estimate is a forecast; Ares plans for itself when it loads the model,
and its log has the final word. Every load is recorded and corrects the next
estimate. How the numbers are worked out is in [memory.md](memory.md).

### Undo

- **Undo / Redo** (beside Save draft, or Ctrl+Z / Ctrl+Shift+Z outside a
  text field) step back and forward through your unsaved changes,
  including resets and recommended settings.
- After **Save draft**, the message's **Undo** puts back the version saved
  before.
- **History** (below the settings) lists every saved version, newest
  first, with what changed; **Restore** saves one again. The last 20 are
  kept.
- **Trash** lists deleted configurations for 30 days: **Restore**, or
  **Delete for good**.
- **Earlier applies** keeps the last 5 configurations Ares ran. **Undo last
  apply** (also in the message after an apply) restarts Ares with the one
  before, with the same rollback as an apply, on the Ares build that ran
  it when that build is still kept; your saved configurations
  stay as they are.

### Auto-tune again

**Auto-tune again** (beside Activate, for a saved configuration) tunes it
anew, for when something changed: a new Ares build, a driver update, other
programs taking more VRAM. Save your changes first; it measures the saved
version. A dialog asks for the goal (the one it was last tuned for, else
Balanced) and says that Ares stops serving while it runs. It runs the same
search as **Find the best settings** below, with up to 8 loads and one timed
reply each, and shows each load under the configuration's name, with
**Stop**.

When it ends:

- If your saved settings are still the best, it says so and nothing changes.
- Otherwise it shows the best result against yours as saved, and offers:
  - **Use these settings**: the tuned settings are written into this
    configuration as a saved draft (History lists it as *auto-tuned
    settings*). **Undo** puts the previous version back; **Apply &
    restart** makes Ares use it. Clients keep the same model name.
  - **Keep as a new configuration**: this configuration stays as it is and
    a new one, `<id>-tuned`, gets the tuned settings (not a favorite, not
    applied).

For the Longest context goal, 5 % of a context the search chose is left
free, so it still loads on a day the desktop takes more VRAM.

### Test loads and auto-tune

![A balanced search on the 27B: the saved context did not fit that day, Ares' figure did, and the drafter pays](assets/autotune.jpg)

**Test loads and auto-tune** (below History) loads the saved configuration
on Ares with other settings and measures each: how long it took to load,
how much VRAM Ares took, and how fast a reply was read and written. It has
two modes:

- **Find the best settings** (auto-tune): Easy-Ares chooses what to try.
  It starts with your settings as saved, then looks for the longest context
  that loads (from the estimate, narrowed with the room Ares reports when a
  context does not fit), then tries the drafter on and off; for Flash-Next
  it tries the RAM budget that holds every expert. Ares loads a context that
  leaves the drafter no room without the drafter and without an error, and
  then writes much slower: the table marks such a result **Ares left the
  drafter out**, and the search looks for the longest context that keeps it.
  Last it tries a larger
  micro-batch, which reads prompts faster (on the 27B for some context). Pick a **Goal**:
  **Balanced** (writing speed counts most, then reading speed, context and
  steadiness), **Longest context** or **Fastest** (keeps your context).
  The number of parallel requests always stays as you set it; the Tests
  page measures several requests at once.
  **Most loads** limits how many settings it loads (12 by default, each a
  minute or two).
- **Try my list**: fill in **Context lengths** (comma-separated, at most
  16). Leave it empty to test the configuration as saved.

Both modes:

- The K/V format and sampling are never varied: they stay as the
  configuration sets them. When a context does not fit, a note says what
  fewer K/V bits would hold.
- **Repeats** times each load more than once (3 by default when finding
  the best settings) and the table shows the middle value.
- **Measure speed** sends a prompt that fills **Prompt fill** of the
  context (25 % by default) and a 128-token reply. **Cold** reads the whole
  prompt; **Cold and warm** then sends the next turn of that conversation,
  as a chat would, so the prompt comes from the prompt cache. The table
  shows the time to the first token of each, the reading rate, the share
  the cache gave (and any tokens Ares had to compute again) and the
  writing speed. Test prompts never go into your prompt cache.
- When it finishes, the results are ranked for the goal: the best is
  marked **best**, and a line says why it won and what came next.
- **New configuration** on a result makes a new configuration from it:
  your configuration with only that result's settings changed (sampling,
  chat and everything else stay yours). It is not a favorite and not
  applied; pick it in the **Configuration** list and press **Apply &
  restart** to use it. Your configuration is not changed.
- **A new configuration leaves … of the context free**: none, 5 % or 10 %
  (5 % is chosen for a Longest context run, and for a Balanced run that found
  the longest context that keeps the drafter). Such a result has no VRAM to
  spare: on a day the desktop takes more it can fail to load, or Ares leaves
  the drafter out and it writes much slower (on
  the RTX 4080 the room for the 27B moved from 100,480 to 89,984 tokens in a
  day); the margin shortens the new configuration's context by that share,
  rounded down to 1,024 tokens.
- What was measured is kept: the next **Recommended settings** for this
  model on this machine uses the room Ares reported instead of the
  estimate, and says **measured**.
- Ares stops serving while the test runs: clients get "503, try again"
  and a banner on every page says so, with **Cancel**. Afterwards Ares is
  started again with your applied configurations.
- A setting that does not load is marked **failed** with Ares' reason, and
  the test goes on with the next.
- With the **heat safeguard** on (Settings → Tuning), a test stops when the
  GPU reaches the temperature set there (85 °C by default) and puts Ares
  back; the results say which GPU reached what.

### Saving and applying

Ares reads its configurations only when it starts. **Save draft** keeps your
changes without touching Ares. **Apply & restart** saves them, stops Ares,
installs the new preset, starts Ares and waits for it to be healthy; if it does
not start, the previous preset is restored and the log tail is shown. Ares is
unavailable for the few seconds this takes. In Basic there are no drafts:
**Save & apply** does both at once.

Every apply checks the files of every configuration, so one configuration
whose model is gone stops all of them; the error names it.

### Compatibility with Ares builds

Under **Ares build**, **Compatibility** says whether that build can run the
configuration as saved: **Verified on** (it has loaded there), **Not loaded
yet on** (the build takes every option it uses), **Failed to load on** (with
Ares' reason), **Needs changes for** or **Cannot run on**. When Ares renamed
or removed an option the configuration uses, each change is listed with a
tick box, such as `old-name → new-name (renamed)` or `drop old-option
(removed)`; **Apply the ticked changes** saves them as one version, which
Undo in the history reverses. Nothing changes until you press it, and
sampling or chat options change only by a rename.

### Moved model files

When you move a model (or its image projector or drafter) to another folder,
the configurations that use it still name the old path. The Configurations
page then shows **Files moved** with each missing file and, when the model
folders hold exactly one file of that name, where it is now.
**Update paths** points those configurations at the new place, saved as a
revision each (undo it in the configuration's history). A file found in
several places, or nowhere, is listed for you to choose in the configuration
or to delete the configuration. **Refresh** checks again.

## Settings

![Settings](assets/settings.jpg)

Settings holds what every configuration shares, and how Easy-Ares itself
runs. Point at **?** beside a field for details and when a change takes
effect.

| Section | Contains | Shown in |
|---|---|---|
| **Dashboard mode** | Auto, Basic or Advanced ([above](#dashboard-modes)); saved at once | every mode |
| **Ares** | The Ares release that runs, **Check for updates**, **Install** / **Update**; in Advanced also every release and where they come from | every mode |
| **Running Ares** | The folder Ares runs in, extra arguments and environment | Advanced |
| **Ares builds** | The Ares builds kept to run and switch between | Advanced |
| **Memory limits** | The RAM and VRAM limits for Ares as a whole; in Advanced also the GPU backend (CUDA or Vulkan; empty lets Ares choose, and Vulkan takes no VRAM limit) | Basic, Advanced |
| **Ares network** | The private address Easy-Ares uses for Ares, client timeout, CORS and host names | Advanced |
| **Logging** | Ares log level, format and file; prompts and replies are not logged unless you turn it on | Advanced |
| **Ares process** | Start with Easy-Ares, load the active model; in Advanced also timeouts and crash restarts | Basic, Advanced |
| **Easy-Ares address and access** | **Who can connect** (this computer or your network) and the API key; in Basic also admin access, the admin token and the folder browser; in Advanced also the public address | every mode |
| **Model discovery** | Model folders with **Browse…**; in Advanced also search depth, symbolic links, split models | every mode |
| **Tuning** | The heat safeguard for test loads (on or off, and the highest GPU temperature), and what test loads measured | Advanced |
| **Appearance** | Theme; in Advanced also default theme, density, chart history, animations | every mode |

![Settings → Tuning](assets/settings-tuning.jpg)

**Save settings** writes them to disk. When a change needs Ares to restart,
the dashboard asks before restarting it.

The **VRAM limit** is what the memory fit uses as the budget for every
configuration without its own exclusive limit. Left empty, Ares gets 92% of
each GPU's memory, which leaves room for the desktop on a card that drives
your display; set a lower limit if other programs need more.
Other programs' VRAM varies from day to day: a context that loads with no
VRAM to spare can fail on another day (on the RTX 4080 the room for the
27B moved by about 1,000 tokens as the desktop took 200 MiB more). That is
why recommendations keep 512 MiB to spare.

### Ares

Easy-Ares installs Ares from its official releases on GitHub, only when you
ask ([updates.md](updates.md)). The card says which release Ares runs.
**Check for updates** lists the releases; **Install Ares** (nothing
installed yet) or **Update to …** downloads the file made for this machine,
checks its SHA-256 and keeps the program under **Ares builds**, with a
progress bar and **Stop**. The first release installed becomes the one Ares
runs; after **Update**, the dashboard asks before restarting Ares on the
new one, and **Switch to …** stays on the card until you do. In Advanced,
**Releases and where they come from** holds the repository, whether to
offer pre-releases, and every release with **Install**.

### Ares builds

![Settings → Ares builds](assets/builds.jpg)

Ares runs from a copy of a program Easy-Ares built and keeps, so a new
build does not change what runs until you switch.

- When a build newer than the one Ares runs is stored, a banner says so and
  **Ares builds** offers **Switch to it**. Ares keeps running its current
  build until you switch.
- Each build shows whether Ares runs it, whether it is **proven** (a
  configuration ran on it for 5 minutes, or until you stopped Ares, without
  a crash), how often it crashed, and which configurations last worked on
  it.
- **Switch to this** makes it the build for configurations that follow
  Settings and restarts Ares on it; a configuration with a build of its own
  (its **Ares build** field) stays on that build. A build that lacks an
  option those configurations use is refused before Ares stops. A build
  that fails to start stays selected so you can read why in the log;
  switch back from the same list.
- **Disable** keeps a build but stops offering it; **Delete** removes it,
  asks first when a configuration last worked on it, and is refused while a
  configuration is set to run on it.
- **Label** names a build, such as "before the K/V rework".
- **Which build runs which configuration** is a table of every configuration
  against every build (the newer build marked, when there is one): **verified** (it has loaded there), **not loaded yet** (the build
  takes every option it uses), **needs changes** (Ares renamed or removed an
  option it uses), **cannot run** (an option the build lacks with no known
  replacement) or **failed** (it failed to load there). Point at a tag for
  the options a build lacks or Ares' reason. A line above it says how many
  configurations the newer build could not run.
- **Switch** to a build that cannot run some of the configurations that
  would move to it asks first, naming them: OK keeps them on the build they
  run on now (it becomes their **Ares build**, a version you can undo) and
  switches the rest; Cancel leaves everything as it is so you can change
  them first.
- The newest 5 builds, the one Ares runs, the builds configurations are set
  to run on and each configuration's last good build are kept; older ones
  are deleted.

### What test loads measured

Under **Settings → Tuning**, **What test loads measured** lists what test
loads and **Find the best settings** found per model: the K/V format,
parallel requests and VRAM limit they ran with, the longest context that
fits (and the longest that kept the drafter) and the writing speed, with
when and which job. Recommendations for
this machine and Ares build use these instead of the estimate; one marked
**other machine or build** is not used here. **Forget** drops one that no
longer holds, for example after the desktop started taking more VRAM.

## Tests

**Tests** (Advanced only) measures configurations and keeps the results to compare later
(the full description is in [tests.md](tests.md)).

- **New test run:** choose **Standard test** (the same fixed plan every
  time, so runs compare across models, builds and dates) or **My own test**
  (prompt sizes from 1K to 1M, replies per size, cold or cold and warm, one
  growing text or each size from nothing, recall sizes and depths,
  questions, sampling). Tick the tests you need: **Speed**,
  **Several at once**, **Recall**, **Answers** and the opt-in **Coding
  challenge** (My own test also sets its attempts, 1 to 3, token room and thinking
  budget). Load time and memory are
  always recorded. Tick the configurations (drag the list's bottom corner
  to make it taller or shorter), give the run a name and press
  **Start test run**. Ares stops serving while the run goes; a banner on
  every page shows what it is doing, with **Cancel**. While it runs, a **Now** line names the test and step under way (the
  prompt size, the recall depth, the attempt) and whether Ares is reading
  or writing, and tiles show how long the run has gone, the reading and
  writing speeds, tokens written, the context in use and the GPU, live.
  The tile of the step under way turns green, and its bar fills as Ares
  reads the prompt or writes the reply; the **Context in use** bar fills as
  the request holds more. These follow the lines Ares logs for the
  request, since Ares does not answer for its figures in the middle of a
  prompt step: the reading speed is the last prompt's (this one's once it is
  read), and the Reading bar is an estimate (≈) from the time since the read
  started, fitted to the reads before it; it waits at 99 % if the read takes
  longer. The Overview's figures come from the test Ares too.
- **Runs:** every run is kept. Tick one to see its details, or several to
  compare them. **Run again** fills the form with that run's plan,
  **Rename** changes its name and notes, **Delete** removes it, and **Export
  CSV** downloads the rows of the runs ticked.
- **Comparison:** speeds with bars and their range (the best of each column
  in bold), first token cold and warm, drafts accepted, load and memory; the
  recall grid (✓ or ✗ per prompt size and depth, the reply on hover,
  and under the mark the size tested where a context does not hold the
  column's size); the
  answers side by side; the coding challenge, each attempt playing in a
  sandboxed frame with **Play**, **Larger** and **Download**, and your
  score (0 to 5), a tick per element that works and a note, saved with
  **Save**; **What differs** between the configurations
  compared; and per configuration its build, peaks, notes, preset and
  command line, and Ares log.

## Tables

Every table's columns can be sized as in a spreadsheet: drag the right
edge of a header to make its column wider or narrower, or double-click the
edge to fit the column to its widest cell. A sized table wraps its text in
the widths you set, and its last column takes the room the window leaves,
so the table still fills a wide screen. The widths are kept in this browser
for that table and page.

## Logs

The Logs page streams Ares and Easy-Ares output. **Filter** keeps the lines
that contain the text or level you type, **Pause stream** stops new lines
while you read, **Refresh** reloads the last 1000 lines and **Clear** empties
the view.

## Themes and smaller screens

![Configurations in the light theme](assets/configurations-light.jpg)

The dashboard follows your system's light or dark setting until you choose
one with **◐** or **Settings → Appearance → Theme**; that choice is kept in
this browser. **Density → Compact** fits more on screen, and **Turn off
animations** stops transitions.

On a narrow window or a phone the sidebar becomes a row of links at the top,
the memory fit moves below the settings, and the page never scrolls sideways.
