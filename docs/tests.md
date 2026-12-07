# Tests: measure configurations and compare them

The **Tests** page (`src/testbench.rs`) loads the configurations you pick, of
any model, settings or Ares build, one after another on the real Ares. It
runs the tests you choose on each and keeps everything as a **test run**.
Runs stay until you delete them, and any of them can be compared: two
models, a setting on and off, a new Ares build against the old one, or this
week against last month.

The methods are the ones used for the measurements in
[research/](research/): a prompt with a unique first line so nothing comes
from a cache, reading speed as prompt tokens over the time to the first
token, writing speed as the tokens after the first over the time to the
last, the next turn as one more question in the same conversation, and
several repeats with the median kept.

## How a run works

1. Everything that can be refused is refused before Ares is touched. That
   covers a configuration that does not exist or is not valid, an option
   its Ares build does not take, downtime not confirmed (`allow_downtime`),
   and a tuning job or another test run already holding Ares.
2. Easy-Ares stops Ares. Clients get `503` with `Retry-After: 60`, and the
   routes that start Ares answer 409, as during a tuning job.
3. For each configuration, in the order chosen, it starts an Ares of its
   own on a free port, from that configuration's build, with a one-model
   preset in `state/tests/<run>/` and a prompt cache of its own. It waits
   for the load, runs the tests, and stops that Ares by pid.
4. It puts Ares back. The applied preset is never written, so this is
   starting Ares again, or leaving it stopped if it was stopped before.

The run is saved to `state/tests/<run>.json` after every step and sent as
a `tests` event, so the page shows progress live. A configuration that
fails to load is recorded as failed, with its error and log tail, and the
run goes on to the next one. **Cancel** stops after the current step and
keeps what was measured. The heat safeguard of Settings → Tuning stops a
run as it stops a tuning job. A run that was going when Easy-Ares stopped
is marked `interrupted` at the next start.

## The tests

Tick only the tests you need: each one takes time on every configuration.
**Load and memory are recorded on every run**, because the load happens
anyway. That covers the load time, what Ares planned and took (from its
load log), the VRAM in use after the load and the RAM the test Ares held,
and the highest GPU temperature, power, use and VRAM and Ares' highest RAM
while it ran.

| Test | What it does | What is kept |
|---|---|---|
| **Speed** | Per prompt size, a prompt of that many tokens (counted by Ares), then a reply of a set length (`ignore_eos`). Cold reads the whole prompt; warm is the conversation's next turn, from the prompt cache. Repeated, a new text each time. | Every reply's prompt tokens, cached and replayed tokens, time to the first token, reading and writing speed and drafts accepted, plus the median, lowest and highest of each |
| **Several at once** | As many requests together as the configuration's `parallel`, each with a prompt of the smallest size (cut to what one request may hold). Left out, with a note, when `parallel` is 1. | Requests completed and failed, writing speeds added up, the slowest first token, wall time |
| **Recall** | A text of each recall size with one sentence hidden in it, `the vault code is <code>`, at each depth: 0 % is the start of the notes, 100 % the end. Then it asks for the code. Each depth reads its prompt in full (`cache_prompt: false`). | Found in the reply, found only while thinking (the reply ran out of tokens or lost it), the reply, how long reading took |
| **Answers** | Each question as its own one-turn chat. | The reply and the thinking (each cut to 6,000 characters), why it stopped, tokens and speed |

A prompt size larger than a configuration's context (less the reply and a
512-token margin) is left out for that configuration, with a note. A size
at most 5 % larger is trimmed to fit, so **1M** on a 1,048,576-token context
is measured with the most tokens that context holds. Prompts from 256 to
1,048,576 tokens can be chosen.

Answer and recall replies are kept, but the prompts are Easy-Ares' own
synthetic text, so nothing a user wrote is logged. Ares' `--log-text` stays
as Settings has it.

## Standard test and your own test

The **standard test** is the same plan every time, so its runs can be
compared across models, builds and dates. Its version, `standard-v1`, is
kept with each run. Whenever the plan changes, `STANDARD_VERSION` changes
with it, and a comparison of runs from different versions says so.

`standard-v1`:

- **Speed:** 4K, 16K, 64K, 128K, 256K, 512K and 1M prompts (each only
  where the context holds it), 256-token replies, 3 repeats (1 over 128K),
  cold and warm.
- **Several at once:** prompts of the smallest size that fits.
- **Recall:** 16K, 128K and 1M prompts, at 0, 25, 50, 75 and 100 % deep,
  with 2,048 tokens for the reply.
- **Answers:** four short questions (arithmetic with a trap, a Rust
  function, a fact with a reason, following a format), each with 1,024
  tokens for the reply.
- **Sampling:** temperature 0.6, top-p 0.95, top-k 20, seed 42, as in
  [research/](research/).

You can still choose which of the four tests a standard run does.

**Your own test** lets you set everything:

- the prompt sizes, the reply length, and the repeats (with a separate count
  over 128K);
- cold only, or cold and warm;
- the recall sizes, depths and reply room, and the questions;
- the sampling: **fixed** (values you set), **each configuration's own**
  (what you would get when chatting), or **greedy**, as auto-tune uses.

Writing speed with a drafter depends on sampling, so a comparison of runs
that sampled differently says so.

A long prompt takes minutes: 1M tokens at 2,000 tokens a second is more
than eight minutes per reply, and the recall test reads it once per depth.

## Comparing

Tick one or more runs:

- **Speed table:** one row per configuration and prompt size, with the
  middle of the repeats and their range when it is wide, bars for the
  speeds, and the best of each column in bold. A run without the speed
  test gives one row per configuration with its load and memory.
- **Recall:** a grid of prompt size by depth, ✓ or ✗ per configuration, with
  the reply on hover.
- **Answers:** each question with the configurations' replies side by side.
- **What differs:** only the settings, builds, machines, VRAM limits and
  sampling that are not the same for every configuration compared.
- **Details:** per configuration, the model, build hash, context, load,
  memory and peaks, notes, the preset and Ares command line it ran, and the
  log tail.

Warnings appear when the runs followed different plans, sampled
differently or ran on different machines or drivers.

**Export CSV** gives the speed table's rows. **Run again** fills the form
with an earlier run's plan and configurations. **Rename** changes a run's
name and notes. **Delete** removes the run and its file.

## API and MCP

Routes are in [admin-api.md](admin-api.md#test-runs). The MCP tools are
`start_test_run`, `test_run`, `compare_test_runs` and `cancel_test_run`
([mcp.md](mcp.md)).

## Storage

Each run is one JSON file, `state/tests/<run>.json`: the plan, the machine
(GPUs, driver, CPU, RAM, storage and its fingerprint), the Easy-Ares
version, the VRAM limit, and per configuration its settings as they were,
the preset and command line, the Ares build (label, SHA-256, version), every
measurement, the recall results, the answers, notes, errors and the log
tail. Deleting a configuration later does not change its runs.
