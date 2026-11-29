# Request queue and model scheduling

> **Status: proposed, not implemented.** This document is the plan for a
> request queue in Easy-Ares' gateway. The current code does not contain the
> modules, endpoints or UI described here. Statements about existing behavior
> are marked as such; everything else is planned work.

All admin routes in this document are under `/_easy/api/v1`.

## 1. Problem

Several agents share one GPU. Each agent uses its own model: one runs the 27B,
another runs Flash-Next. On the development machine (one RTX 4080, 16 GiB,
VRAM cap 14.8G) the two models do not fit together, so every change of model
is a switch: an unload (1–10 s) and a load (22–44 s for the 27B, 40–66 s for
Flash-Next, from Ares' own measurements).

Today (current behavior) `src/gateway.rs` forwards every request to Ares as
soon as it arrives. Ares loads the model a request names and makes room by
unloading the model idle the longest. It does not order requests *across*
models. Two agents that alternate requests for two models that do not fit
together make Ares switch back and forth: on every turn the GPU spends 25 to
75 s loading for perhaps 20 s of work.

Waiting is also fragile. A client that waits a minute for a load, or several
minutes behind other work, may give up before its first byte arrives, and an
agent cannot ask where its request is.

## 2. What this feature adds

1. **A scheduler in the gateway.** Requests that generate are held in
   Easy-Ares and released to Ares in an order that Easy-Ares chooses, so the
   number of switches is something Easy-Ares decides.
2. **Two modes.** `fifo` runs requests in arrival order and switches when the
   next request needs another model. `batch` runs a batch for the loaded model,
   then switches to the next model with waiting work.
3. **Fairness.** Aging and a wait limit so no model starves, and conversation
   affinity so an agent's tool-call loop is not split by a switch.
4. **No switch when models fit together**, judged from the memory estimates in
   `src/memory.rs`.
5. **Prompt state on disk across switches**, through Ares' `--cache`.
6. **Keep-alives** for waiting clients: SSE comments on OpenAI streams,
   `ping` events on Anthropic streams, and a documented, limited answer for
   requests that do not stream.
7. **An async job API** (admin routes and MCP tools) so an agent can submit
   work, see where it is and fetch the result without holding one HTTP
   request open.
8. **A queue view** on the dashboard.

## 3. Decisions

From the owner:

| Decision | Value |
|---|---|
| Arrival-order mode | Yes (`fifo`): requests run in arrival order; Easy-Ares switches models as needed |
| Batch mode | Yes (`batch`): up to N requests for the loaded model, then the next model with waiting work |
| Prompt state across switches | Kept on disk (Ares `--cache`) |
| Waiting agents must not time out | Keep-alives while queued |
| Agents can see their place in the queue | Through the MCP server, with keep-alive |

Proposed defaults, to confirm with the owner before implementation (section
23 lists them as questions):

| Question | Proposal |
|---|---|
| Is the queue on by default? | Yes, in `batch` mode, once implemented; `off` restores today's pass-through |
| Batch size | 8 requests or 300 s, whichever comes first |
| Starvation limit | 600 s: a request that has waited this long makes its model the next one |
| Affinity grace | 15 s after a conversation's request ends |
| Maximum wait | 1800 s, then the request is refused with 503 and `Retry-After` |
| Keep-alive interval | 10 s |
| Non-streaming keep-alive | Off; whitespace keep-alive only when a request asks for it |
| Job results | Kept in memory only, 30 minutes after they finish |

## 4. Non-goals

- Linking Ares crates or scheduling inside Ares (`AGENTS.md` rule 4). The
  scheduler is in Easy-Ares and talks to Ares over HTTP.
- Interrupting a running request to switch. A request that Ares has started
  always runs to its end; a switch waits for it.
- Changing what a request asks for: Easy-Ares does not rewrite bodies, except
  the keep-alive framing it adds around them.
- Running two Ares processes so two models serve at once.
- Multi-user quotas, accounts or billing.
- Persisting prompts or replies to disk (section 13.4).
- Python for anything, including load generators and test clients
  (`AGENTS.md` rule 3). Load tests use the Rust fake Ares and a Rust test
  client.

## 5. Vocabulary

| Term | Meaning |
|---|---|
| Entry | One request in the queue: a live HTTP request or a job |
| Job | An entry submitted through the job API; its result is kept to be fetched |
| Line | The waiting entries of one configuration, in order |
| Resident set | The configurations Ares has loaded, as Easy-Ares last saw them |
| Switch | Unloading one or more configurations and loading another |
| Dispatch | Sending an entry to Ares; after that it is *running* and cannot be recalled |
| Batch | The entries dispatched to one resident set between two switches |
| Conversation | Entries that belong to one agent loop (section 9.5) |
| Wait | Time from arrival to dispatch |

## 6. What Ares already does, and what Easy-Ares adds

From Ares' `docs/user/options.md` and `api.md`:

| Ares behavior | Consequence for Easy-Ares |
|---|---|
| With `--models-preset`, a request for a model that is not loaded loads it; the request waits and is not refused | Ares alone never loses a request to a switch, but it switches as often as the arrivals alternate |
| The model idle the longest makes room; a model that serves requests is never unloaded under them | A switch can only happen once the old model's running requests end |
| `POST /models/load` and `/models/unload` answer at once; an unload takes new requests away and unloads when the running ones end | Easy-Ares can drive switches explicitly and then watch for completion |
| `GET /models/sse` streams every model's status (`unloaded`, `loading`, `loaded`, `unloading`, `failed` with a reason) | The scheduler's view of the resident set comes from this stream, not from polling |
| `--parallel` sets concurrent sequences per model; `--queue N` bounds the wait for a sequence (503 with `Retry-After` beyond) | Easy-Ares dispatches no more than the config's `parallel` plus its `queue` room, so Ares never refuses what Easy-Ares sent |
| Requests have a priority (body `priority` or header `x-ares-priority`; lower first); a better one can take a worse one's device, whose state goes to the prompt cache | Inside one model Ares already orders by priority; Easy-Ares uses the same numbers to order across models |
| `--cache <DIR>` writes K/V and recurrent checkpoints to disk: texts of 2048+ tokens when they leave RAM, everything at an unload or a stop | A conversation resumes after a switch without reading its whole prompt again |
| Streams start after the first engine step or after 10 s, and send a ping after 15 s of silence (`:` comment; `ping` on Messages) | Once a request reaches Ares, Ares keeps its stream alive; Easy-Ares must do the same only while the entry waits in Easy-Ares |
| `--timeout` (600 s on the development machine) bounds slow *clients*, not slow replies | It does not affect queued entries; a reply that takes long is never cut |

What Ares does not do, and Easy-Ares adds:

- order requests across models, and batch them to cut the number of switches;
- refuse a request once it has waited too long, with an estimated
  `Retry-After`;
- tell a client where its request is;
- keep a request alive *before* it reaches Ares;
- jobs that outlive one HTTP request.

## 7. Where the scheduler sits

```text
client ──► gateway (src/gateway.rs)
              │  API key check (current behavior)
              │  classify route, read `model`, resolve alias → config id
              ▼
           scheduler (src/queue.rs)  ◄── /models/sse from Ares
              │  enqueue entry, keep-alive while waiting
              │  pick next entry / decide switch
              ▼
           dispatch ──► Ares (127.0.0.1:18000) ──► response relayed to client
```

### 7.1 Which requests are scheduled

Scheduled (they make Ares load the named model):

- `POST /v1/chat/completions`, `/v1/completions`, `/v1/messages`,
  `/v1/responses`, `/v1/systemone`;
- the counting routes `/v1/chat/completions/input_tokens`,
  `/v1/messages/count_tokens`, `/v1/responses/input_tokens`, and `/tokenize`,
  `/detokenize` when they name a model: they need its tokenizer, so they load
  it too.

Not scheduled, passed through as today: `/health`, `/v1/models`, `/metrics`,
`/props`, `/v1/chat/completions/control` (it acts on a running completion and
must never wait behind it), and every other route.

A counting route for a model that is not resident is a short entry but still
needs a switch. It is queued like any other entry; affinity (section 9.5)
usually puts it next to the generation it precedes.

### 7.2 Reading the model

The gateway already reads the whole body (up to 64 MiB, current behavior). It
parses the JSON once, reads `model`, `stream` and `priority`, and resolves
`model` against the applied configurations' ids and aliases from the store.
The body is forwarded byte for byte; it is not re-serialized.

- Unknown model, invalid JSON, or a route without a model when several
  configurations are applied: forwarded at once, so Ares answers with its own
  error (404 `model_not_found`, 400). Easy-Ares does not invent a second set
  of validation errors.
- A configuration that is not in the running preset: 404 at once, with the
  same "not in the running preset yet" reason `/v1/models` shows.
- `priority` in the body and `x-ares-priority` in the header are both read;
  when they differ the request is forwarded at once and Ares refuses it, as it
  does today.

### 7.3 Pass-through when nothing waits

When the entry's configuration is resident, no entry waits ahead of it, and
the resident model has room (fewer running than its dispatch limit), the entry
is dispatched immediately. The only cost is the JSON parse. With the queue
`off`, the gateway behaves exactly as today.

## 8. Dispatch and switching

### 8.1 Scheduler state

```text
            ┌──────────────┐  next entry needs another config
  ┌────────►│   Serving    │──────────────────────────────┐
  │         │ (resident R) │                              ▼
  │         └──────────────┘                      ┌──────────────┐
  │                ▲                              │   Draining   │ no new dispatch to R;
  │                │ target loaded                │              │ running entries finish
  │         ┌──────────────┐                      └──────┬───────┘
  │         │  Switching   │◄─────────────────────────────┘ running = 0
  │         │ unload, load │
  │         └──────┬───────┘
  │                │ load failed → entries of target fail, pick next
  └────────────────┘
  Paused: apply, Ares stopped, auto-tune, manual pause — entries wait, keep-alives continue
```

The scheduler is one task that owns all queue state and receives events on a
channel: entry arrived, entry finished, entry cancelled, model status from
`/models/sse`, apply started/finished, settings changed, tick (1 s). Handlers
in the gateway talk to it through that channel and a `oneshot` per entry.
There are no locks around scheduling decisions.

### 8.2 Dispatch limit

A resident configuration accepts up to `parallel + min(queue, run_ahead)`
dispatched entries, where `parallel` and `queue` are that configuration's
options (Ares' defaults 4 and "no limit") and `run_ahead` is a setting
(default 2). Keeping the rest in Easy-Ares costs a few milliseconds per entry
when a sequence frees up, and in return those entries can still be
reordered, counted and reported.

If Ares still answers a dispatched entry with 503 `overloaded` and sends no
body, the entry goes back to the head of its line and is retried after the
`Retry-After`. Nothing has reached the client yet except keep-alives, so the
retry is invisible.

### 8.3 Switch procedure

1. **Drain.** Stop dispatching to the configurations that will be unloaded.
   Running entries finish; they are never cut. Entries for configurations
   that stay resident (section 10) keep dispatching.
2. **Unload.** `POST /models/unload` for each configuration leaving the
   resident set. An explicit unload makes Ares write the prompt state to
   `--cache` (section 11) and lets Easy-Ares choose what leaves instead of
   Ares' idle-longest rule.
3. **Load.** `POST /models/load` for the target. Wait for `loaded` on
   `/models/sse`. A config with `exclusive_vram` needs a restart instead,
   exactly as `POST /configs/{id}/activate` does today (current behavior);
   the scheduler calls the same code path.
4. **Serve.** Dispatch the target's line.

Each switch is recorded: from, to, reason (`fifo-head`, `batch-end`,
`starvation`, `priority`, `manual`), drain, unload and load durations. The
measured load time per configuration (median of the last five) is the
switch-cost estimate used for ETAs and `Retry-After`.

### 8.4 Switch failures

| Failure | Handling |
|---|---|
| Load ends in `failed` | The target's waiting entries fail with 503 `model_load_failed` and Ares' reason; the config is marked `failed` in the queue view; the scheduler picks the next line. The next entry for that config retries the load once; two failures in a row hold its line until the user acts |
| No `loaded` within `load_timeout` (default 300 s) | Treated as a failed load; the timeout is in the reason |
| Ares exits during a switch | Paused until the supervisor has Ares back (current restart behavior); entries keep waiting |
| Unload does not finish within 60 s | Logged; the load is sent anyway, since Ares unloads idle models itself when it needs room |

## 9. Modes

### 9.1 `fifo`

Strict arrival order across configurations, ties broken by priority.

- The head of the queue decides the target. While the head's configuration
  is resident, consecutive entries for it dispatch together, up to the
  dispatch limit.
- When the head needs another configuration, dispatching stops and the
  switch starts, even if entries for the resident configuration wait behind
  the head. Nothing overtakes an older entry, except entries for a
  configuration that is resident alongside (section 10).
- Predictable and simple, and the right mode when arrivals rarely alternate
  between models, or when the owner wants "first come, first served" exactly.
- Interleaved arrivals for two models that do not fit together still switch
  on nearly every entry. That cost is shown in the queue view (time spent
  switching) so the user can see when `batch` would help.

### 9.2 `batch`

Run up to N entries for the resident set, then switch to the next
configuration with waiting work.

A batch ends when any of these holds:

1. `batch_size` entries have been dispatched since the switch (default 8);
2. `batch_max_seconds` have passed since the switch (default 300), so a few
   long requests cannot hold the GPU indefinitely;
3. a waiting entry reaches the starvation limit (section 9.4);
4. the resident configuration has no waiting entries and no conversation in
   its affinity grace (section 9.5), and another line has work.

When a batch ends the scheduler drains and switches. The next target is the
line whose best entry ranks first by (priority, arrival). If no other line has
work, the batch counters reset and the resident configuration keeps serving:
**an empty queue never causes a switch.**

Entries for the resident configuration that arrive during its batch join it,
up to the limits, even if other lines are older. That is the point of the
mode: it trades a bounded delay for other lines against fewer switches.

### 9.3 Priorities

Easy-Ares reads the same priority Ares uses (body `priority`, header
`x-ares-priority`, default 0, lower first) and passes it through unchanged.

- Inside a line, entries are ordered by (priority, arrival).
- Choosing the next line, the line with the best (priority, arrival) head
  wins.
- A better priority does not end a batch early unless it is at or below
  `urgent_priority` (default unset: priorities never cut a batch). This stops
  one client with `priority: -1` on every request from turning `batch` into
  `fifo`.
- Within the running model, Ares' own preemption still applies.

### 9.4 Fairness and aging

Two mechanisms, both visible in the queue view:

- **Aging.** For choosing the next line, an entry's effective priority is
  `priority - floor(wait / aging_step)`, with `aging_step` default 60 s. A
  request at priority 0 that has waited 5 minutes outranks a fresh request at
  priority -4. Inside a line the stored priority is unchanged; aging only
  decides which model goes next.
- **Starvation limit.** An entry that has waited `starvation_limit` (default
  600 s) ends the current batch (rule 3 in 9.2), and its configuration is the
  next target regardless of priority or affinity. This is the hard bound:
  with `batch_max_seconds` 300, a switch of at most ~75 s, and the limit at
  600 s, an entry waits at most the limit, plus the longest request still
  running, plus one switch (more only when several lines reach the limit
  together; they are then served oldest first).
- **Maximum wait.** An entry still not dispatched after `max_wait` (default
  1800 s) is refused with 503 `queue_timeout` and a `Retry-After` from the
  current ETA. With the defaults above this only happens when Ares is stopped
  or a load keeps failing, which is the right moment to give up.

In `fifo` mode aging and the starvation limit change nothing (order is
already by arrival); `max_wait` applies to both.

### 9.5 Conversation affinity

An agent's tool loop is a series of short requests: the model answers with a
tool call, the agent runs the tool (seconds to minutes), sends the result, and
the model answers again. If a batch ends between two turns, the next turn
waits for a switch away and a switch back: 50 to 150 s added to a loop that
was making progress.

**Identifying a conversation**, first match wins:

1. header `x-easy-ares-conversation` (explicit, any client can set it);
2. OpenAI `prompt_cache_key` or `user`; Anthropic `metadata.user_id` (Ares
   accepts these without effect, so they are free to use);
3. a hash of the configuration id, the system prompt and the first user
   message (the prefix every turn of one conversation shares). The hash is
   SHA-256 truncated to 16 hex digits and held in memory only; the text is
   not kept.

**Affinity grace.** When an entry of conversation C finishes on configuration
M, M is held for C for `affinity_grace` (default 15 s): rule 4 of 9.2 does
not end the batch while a grace is open, so a configuration whose line is
momentarily empty between two turns of a loop is not switched away. C's next
entry, if it arrives in time, joins the batch like any other entry for M.

Bounds, so affinity cannot starve other lines:

- a grace never extends a batch past `batch_size`, `batch_max_seconds` or the
  starvation limit; an endless agent loop is still split, at a batch end,
  not at every pause;
- a grace is not opened for a conversation whose last tool step took longer
  than the grace anyway: each conversation's recent gaps between turns are
  tracked, and the grace is skipped when its median gap exceeds it. A loop
  that runs ten-minute test suites does not hold the GPU idle.

In `fifo` mode affinity is off: strict order is the mode's promise.

### 9.6 Worked example

Two agents on the development machine. Agent A uses `qwen38-27b`, agent B uses
`flash-next`. Each turn computes for about 20 s, and each agent's tool step
takes about 5 s. Switch costs: ~35 s into the 27B, ~55 s into Flash-Next,
~5 s unload.

`fifo`, arrivals alternate A, B, A, B:

| Time (s) | Event |
|---|---|
| 0 | A1 runs (27B resident) |
| 20 | A1 done; head is B1 → switch (5 + 55 s) |
| 80 | B1 runs |
| 100 | B1 done; head is A2 → switch (5 + 35 s) |
| 140 | A2 runs |

Per pair of turns: 40 s of work, 100 s of switching.

`batch`, `batch_size` 8, affinity on:

| Time (s) | Event |
|---|---|
| 0–200 | A1…A8 run; A's tool steps (5 s) fall within the 15 s grace, so A keeps the GPU |
| 200 | batch_size reached, B1 has waited 195 s → switch (60 s) |
| 260–460 | B1…B8 run |
| 460 | switch back (40 s) |

Per 16 turns: 320 s of work, 100 s of switching. The cost is B's first wait:
about 200 s instead of 60 s. `batch_size`, `batch_max_seconds` and the
starvation limit set that trade-off, and the queue view shows both numbers
(time switching, longest wait) so the owner can tune them.

## 10. When no switch is needed

Some pairs fit together: a small helper model next to a large one, or two
small models. Then entries for both dispatch without a switch, and the
scheduler treats the resident *set*, not a single model, as what is loaded.

### 10.1 The fit check

Configurations A and B can be resident together when all of these hold:

1. neither has `exclusive_vram`;
2. both set `context` (without it Ares fills the free VRAM at load, so the
   first model loaded leaves nothing for the second; `docs/memory.md`);
3. the sum of their VRAM estimates plus `co_resident_margin` (default
   512 MiB) is within the VRAM budget, and the sum of their RAM parts is
   within the RAM budget.

The estimates are `memory::estimate` for each saved configuration, which
already prefers the measured load from `state/memory-profiles.json` and
calibrates the formula with it (current behavior). The budget is the one the
memory panel shows (`docs/memory.md`, "The budget"), computed **without**
subtracting the running Ares, since the question is what the two take
together. The engine context overhead (~240 MiB, measured when available) is
counted once per resident model, not once in total.

For a set of three or more, the same test applies to the sum. The scheduler
never plans more than `max_resident` (default 3) configurations at once.

The result is cached per (config revision, budget inputs) and recomputed when
a configuration is saved, a load is measured, or Settings → VRAM changes.

### 10.2 Using the fit

- When the target fits beside the resident set, the switch skips unloading:
  the target is loaded beside the others.
- When it does not, the scheduler unloads the smallest set of residents that
  makes room, preferring configurations with no waiting entries, then the
  ones idle the longest.
- In `fifo`, entries for any resident configuration may dispatch out of
  arrival order (they need no switch, so nothing older is delayed by them).
- In `batch`, a batch counts entries per resident set; the counters reset
  when the set changes.

### 10.3 When the estimate is wrong

Ares decides placement at load and has the final word. If a load that
Easy-Ares planned as "beside" makes Ares unload another resident (seen on
`/models/sse`) or fails for lack of memory, the pair is marked `does not
fit` until either configuration changes or a new measurement arrives, and the
event is shown in the queue view.

### 10.4 On the development machine

The 27B configuration takes 13.54 GiB of the 14.8G cap (measured), so nothing
else fits beside it, and Flash-Next places experts in VRAM, RAM and SSD as
they fit (its estimate is marked *rough*). For the owner's 27B and Flash-Next
pair, every change of model is a full switch; this section matters for small
helper models, not for that pair.

## 11. Prompt state across switches

This rests entirely on Ares' `--cache` (model-scoped option `cache`, with
`cache-size`, default 32G). Easy-Ares adds:

- **Explicit unloads** (8.3 step 2), so the state is written at a point the
  scheduler chose; Ares writes everything RAM and the devices hold at an
  unload or a stop.
- **A check.** The queue view and `GET /doctor` warn when a configuration
  that has been switched out in the last hour has no `cache` set: its
  conversations are re-read from the start after each switch. The owner's
  live configuration already sets `cache`.
- **A shared directory hint.** One directory may serve all models (Ares
  docs). The configuration editor's help for `cache` says so; Easy-Ares does
  not force one.
- **Switch cost includes the write.** An unload that writes much to the cache
  takes longer than 1–10 s. The measured unload time is part of the switch
  record and of the ETA.
- **Cache size.** `cache-size` must hold the live conversations of every
  model in rotation. The queue view shows Ares' prompt-cache-on-SSD gauges
  from `/metrics` (already parsed for statistics) next to each
  configuration, and warns when evictions from the SSD cache rise during a
  rotation.

The batch size and affinity rules exist partly because of this: the fewer
switches, the fewer times a conversation's state goes to disk and back.

## 12. Keeping waiting clients alive

The difficulty: Easy-Ares only knows the request will wait after it has read
it, and the client has sent nothing it can be told yet. What can be sent
depends on the API and on whether the client asked to stream.

### 12.1 When headers are sent

For a scheduled entry that cannot dispatch at once:

1. hold the response for `early_status_seconds` (default 5 s). If the entry
   dispatches in that time, Ares answers and the client gets Ares' real
   status code, headers and body, exactly as today;
2. after that, for a streaming request, send `200` with
   `content-type: text/event-stream`, `cache-control: no-cache`, and these
   headers:
   - `x-easy-ares-queue-id`: the entry id, for `GET /queue/entries/{id}`
   - `x-easy-ares-queue-position`: the position at that moment
3. then keep-alive frames every `keepalive_seconds` (default 10 s) until the
   entry dispatches;
4. after dispatch, relay Ares' event stream body as it arrives. Ares' own
   status line and headers are dropped, because the client already has
   Easy-Ares'. Ares then sends its own pings during prompt reading.

The default interval of 10 s is below the 15 s Ares uses and well below the
30–60 s idle timeouts common in HTTP clients and proxies.

### 12.2 Streaming OpenAI (chat, completions, Responses)

Keep-alive frames are SSE comment lines, which every SSE parser ignores
(the SSE specification; Ares sends the same `:` comments):

```text
: easy-ares queued position=3 model=flash-next state=switching eta=45s
```

The comment carries status for a human with `curl -N`. It never contains
prompt text, conversation hashes or another client's details. The Responses
API's `sequence_number` is not affected: comments are not events.

### 12.3 Streaming Anthropic (`/v1/messages`)

Keep-alive frames are Anthropic's ping event:

```text
event: ping
data: {"type": "ping"}

```

Anthropic's streaming documentation allows `ping` events anywhere in a
stream, and Ares already sends `ping` on Messages *before* `message_start`
while a request waits, so clients that work against Ares accept it. The
manual test plan (16.4) checks Claude Code against a queued stream.

### 12.4 Errors after headers were sent

Once `200` is sent, a later failure (`queue_timeout`, `model_load_failed`,
Ares' own 400 for a body it refuses, Ares unreachable) cannot change the
status. It becomes an error event in the API's shape, then the stream ends:

- OpenAI: `data: {"error": {"message", "type", "param", "code"}}` followed by
  the end of the stream (no `[DONE]`);
- Anthropic: `event: error` with
  `data: {"type": "error", "error": {"type": "overloaded_error" | "api_error" | "invalid_request_error", "message"}}`.

This is the same shape Ares uses for failures after a stream has started, and
the official OpenAI and Anthropic SDKs raise an error on it (to confirm in
16.4). Two consequences, documented in
the dashboard guide:

- an error a client would normally get as a status (400 for a too-long
  prompt) arrives as an event if the request waited more than
  `early_status_seconds`;
- clients that retry on a 503 status may not retry on an error event. The
  event carries `retry_after` seconds in the error object so a client that
  reads it can.

### 12.5 Requests that do not stream

Two kinds of client timeout exist:

| Kind | Example | Can Easy-Ares beat it? |
|---|---|---|
| Idle: time until the headers, or between two received bytes | Node's built-in `fetch` (undici): 300 s until headers, 300 s between body chunks, by default | Yes, but only by sending headers and then bytes |
| Total: time from sending the request to the end of the reply | Many SDKs and tools default to a fixed deadline (10 minutes is common); some count to the headers, some to the end, and it differs by SDK and version | No. Nothing the server sends extends it |

Options for a non-streaming request that waits, in order of preference:

1. **Hold silently (default).** No bytes until Ares answers. Works for every
   client whose timeouts are longer than the wait. If `max_wait` passes, or
   the client sent `x-easy-ares-max-wait: <seconds>` and the ETA already
   exceeds it, answer at once with 503 `queue_timeout` and `Retry-After` set
   from the ETA. A client that says how long it will wait gets a fast,
   honest refusal instead of a timeout.
2. **Whitespace keep-alive (opt-in).** With setting
   `nonstream_keepalive = "whitespace"` or the header
   `x-easy-ares-keepalive: whitespace`, Easy-Ares sends `200` with
   `content-type: application/json` after `early_status_seconds`, then one
   space every `keepalive_seconds`, then Ares' body. JSON allows leading
   whitespace (RFC 8259), so standard parsers read the result. It beats idle
   timeouts only. The cost: a later error arrives as a `200` with an
   `{"error": ...}` body, which some clients treat as a malformed success.
   That is why it is not the default.
3. **Use streaming or the job API.** The documented answer for long waits.
   Claude Code and OpenCode stream their chat requests (to verify in 16.4),
   so the owner's agents are covered by 12.2–12.3.

Rejected: HTTP `102 Processing` (deprecated, hyper does not send it from a
server, and clients ignore it) and TCP keep-alive (it keeps the connection,
not the client's timer).

## 13. Async job API

For agents and scripts that should not hold an HTTP request open while their
work waits behind a switch.

### 13.1 Routes

| Method | Path | Body / query | Answer |
|---|---|---|---|
| `POST` | `/queue/jobs` | `{ "endpoint", "body", "priority"?, "conversation"?, "label"? }` | `202` with the job record |
| `GET` | `/queue/jobs` | `?state=` | job records, no bodies |
| `GET` | `/queue/jobs/{id}` | `?wait=<s>` (0–30) | the job record; with `wait`, answers when the state or position changes or the wait ends |
| `GET` | `/queue/jobs/{id}/result` | `?wait=<s>` (0–30) | `200` with Ares' status and body when finished; `202` with the record while not |
| `DELETE` | `/queue/jobs/{id}` | | cancels; see 13.3 |
| `GET` | `/queue` | | the queue snapshot (section 15) |
| `GET` | `/queue/entries/{id}` | | one entry, live request or job (for `x-easy-ares-queue-id`) |
| `POST` | `/queue/pause`, `/queue/resume` | | stop and resume dispatching; running entries continue |

`endpoint` is one of `chat` (`/v1/chat/completions`), `completions`,
`messages`, `responses`. `body` is the request body as the client would send
it to that route; `stream` must be absent or `false` (a job is fetched whole).
The same model resolution and validation as the gateway (7.2) apply, before
the job is accepted: an unknown model is a `400` here, since there is no
client stream to relay Ares' answer to.

The long-poll cap of 30 s keeps admin requests under the MCP server's 60 s
HTTP client timeout (current behavior in `src/mcp.rs`). Admin routes keep
their auth and the `X-Easy-Ares-Request: 1` rule for `POST` and `DELETE`.

### 13.2 Job record

```json
{
  "id": "j_7f3c9a1e2b4d4c8a9e0f1a2b3c4d5e6f",
  "label": "refactor-plan",
  "config_id": "flash-next",
  "endpoint": "chat",
  "priority": 0,
  "state": "waiting",
  "position": 2,
  "ahead": { "same_model": 1, "other_models": 3 },
  "scheduler": { "resident": ["qwen38-27b"], "state": "serving", "batch_left": 5 },
  "eta_seconds": 140,
  "eta_basis": "2 entries ahead, measured switch 58 s, median request 21 s",
  "created_at": 1764412800,
  "dispatched_at": null,
  "finished_at": null,
  "http_status": null,
  "error": null
}
```

States: `waiting` → `switching` (its configuration is being loaded) →
`running` → `done` | `failed` | `cancelled` | `expired`.

The ETA is an estimate from measured switch and request durations, labelled
as such, with its basis spelled out. It is never shown as a promise.

### 13.3 Cancelling

- `waiting`: removed from its line; no work was done.
- `running`: Easy-Ares closes its connection to Ares. Assumption to verify
  with Ares (16.4): Ares ends a request whose client has gone, like a
  `--timeout` closure.
- Live HTTP requests cancel the same way when the client disconnects: a
  waiting entry is removed at once, so a client that gave up does not cost a
  switch later.

### 13.4 Privacy and retention

Job bodies and results are prompts and replies. `AGENTS.md` says no prompt
logging by default, so:

- bodies and results live in memory only, never in logs, the event stream,
  the store or `state/`;
- a finished result is kept `job_result_ttl` (default 30 min), then the job
  becomes `expired` (record kept 24 h without the result);
- total memory for bodies and results is capped (`job_memory_limit`, default
  256 MiB); beyond it new jobs are refused with 503 until results are
  fetched or expire;
- an Easy-Ares restart loses all jobs; `job_status` for an unknown id says
  so in its message, so an agent knows to resubmit;
- job ids are 128 random bits, so a job cannot be guessed, though any admin
  client may list them.

Persisting jobs across restarts is a later option (section 18), off by
default, and would need a decision from the owner.

## 14. MCP tools and progress

`easy-ares mcp` stays a client of the admin API (current behavior). New tools:

| Tool | Admin API | Effect |
|---|---|---|
| `submit_job` `{endpoint, body, priority, conversation, label}` | `POST /queue/jobs` | queues work |
| `job_status` `{id, wait_seconds}` | `GET /queue/jobs/{id}?wait=` | read |
| `job_result` `{id, wait_seconds}` | `GET /queue/jobs/{id}/result?wait=` (repeated) | read |
| `cancel_job` `{id}` | `DELETE /queue/jobs/{id}` | write |
| `list_jobs` `{state}` | `GET /queue/jobs` | read |
| `queue_status` | `GET /queue` | read |

### 14.1 Long-poll in `job_result`

`job_result` waits up to `wait_seconds` (default 50, maximum 600) by calling
the result route repeatedly with `wait=30`. It returns:

- the result when the job is done (the Ares body as JSON text, plus the HTTP
  status);
- otherwise a result that is **not** an error, whose text tells the agent
  what to do:

  ```text
  Still waiting (position 2, model flash-next is loading, about 40 s left).
  This is normal: Easy-Ares switches models in turn. Call job_result again
  with id j_7f3c… to keep waiting; do not resubmit.
  ```

  followed by the job record as JSON.

Returning before the client's own tool timeout matters more than returning
the result in one call: an MCP client that times out a tool call tends to
report failure to the model, and the model then resubmits.

### 14.2 Progress notifications

When a `tools/call` request for `job_status` or `job_result` carries
`params._meta.progressToken` (MCP 2025-03-26 and later), the MCP server sends
`notifications/progress` every `keepalive_seconds` while it waits:

```json
{ "jsonrpc": "2.0", "method": "notifications/progress",
  "params": { "progressToken": "…", "progress": 3,
              "message": "position 2, flash-next loading, ~40 s" } }
```

`progress` increases by one per notification (MCP requires it to increase);
no `total` is sent, since the length of a wait is not known. Some MCP clients
reset their tool timeout on progress, many do not, so 14.1's bounded wait is
what agents rely on; progress is for display.

This needs the MCP server to write notifications while a tool runs. Today
(current behavior) it answers requests concurrently and advertises only
`tools`; the change is a shared writer channel for stdout that tool handlers
may send notifications into. The capability set does not change (progress
needs no capability).

### 14.3 Guidance in tool descriptions

The tool descriptions say, in one sentence each, what an agent needs: that a
wait of several minutes is normal when models switch, that `job_result`
should be called again rather than the job resubmitted, and that
`queue_status` shows why. Tool descriptions are what the model reads; they
are the "you should wait" message.

## 15. Queue status and the dashboard

### 15.1 Snapshot (`GET /queue`)

```json
{
  "mode": "batch",
  "state": "serving",
  "paused": null,
  "resident": ["qwen38-27b"],
  "batch": { "config_id": "qwen38-27b", "dispatched": 3, "limit": 8,
             "started_at": 1764412700, "ends_by": 1764413000 },
  "lines": [
    { "config_id": "qwen38-27b", "waiting": 1, "running": 2, "oldest_wait_seconds": 4 },
    { "config_id": "flash-next", "waiting": 3, "running": 0, "oldest_wait_seconds": 130,
      "starvation_in_seconds": 470 }
  ],
  "entries": [ "… entry records without bodies, ordered by dispatch order …" ],
  "switches": [ "… last 20 switch records …" ],
  "totals": { "switches_last_hour": 6, "switching_seconds_last_hour": 342,
              "longest_wait_seconds_last_hour": 291 }
}
```

### 15.2 Live updates

Queue changes are carried on the existing `/events` stream as a `queue`
event (a compact snapshot, at most once per second). `docs/handoff.md`
(current behavior) explains why there must be no second always-open stream
per tab.

### 15.3 Dashboard queue view

A **Queue** section on the Overview page, and a full **Queue** page:

- **Now:** resident configuration(s), scheduler state (serving, draining,
  switching with a progress line from the measured load time, paused and
  why), batch progress (3 of 8, 2 min left).
- **Lines:** one row per configuration with waiting or running work: waiting,
  running, oldest wait, time until its starvation limit.
- **Entries:** id, configuration, source (`http`, `job`, `mcp`), label, API,
  priority, conversation (a short hash, no text), state, wait, ETA. A cancel
  button per entry (with confirmation) and pause/resume for the queue. No
  prompt or reply text, ever.
- **Switches:** the last 20, with reason and durations, and the hour's share
  of time spent switching.
- **Warnings:** configurations in rotation without `cache`; pairs marked
  "does not fit"; a line held after repeated load failures.

The settings in section 17 are on the Settings page under **Queue**, with the
mode explained in one sentence each.

## 16. Testing

All tests are Rust. No Python, no external load generator.

### 16.1 Scheduler unit tests (`src/queue.rs`)

The scheduler core is a pure state machine: `fn step(&mut self, now, event)
-> Vec<Action>`, where actions are `Dispatch(id)`, `Unload(config)`,
`Load(config)`, `Restart(config)`, `Fail(id, error)`, `KeepAlive(id)`. Tests
drive it with a fake clock and scripted model-status events, no Ares, no
sockets:

- `fifo` preserves arrival order and switches on each alternating head;
- `batch` ends at `batch_size`, at `batch_max_seconds`, on starvation, and
  on an empty resident line; never switches with an empty queue;
- aging changes the next line and not the order inside a line;
- `urgent_priority` unset: a better priority never ends a batch;
- affinity: a follow-up within the grace joins the batch; the grace is
  skipped for slow loops; batch limits and the starvation limit win;
- co-residence: fitting sets dispatch without unloads; a "does not fit"
  observation stops it;
- dispatch limit respects `parallel` and `queue`; an `overloaded` 503 puts
  the entry back at the head;
- load failure fails only the target line; two failures hold it;
- cancel and disconnect remove waiting entries without a later switch;
- `max_wait` and `x-easy-ares-max-wait` refusals carry `Retry-After`;
- a property test: random arrivals for three configurations, any mode,
  every entry is dispatched or refused exactly once, and none waits longer
  than the bound in 9.4 computed from the settings and the number of lines.

### 16.2 Fake Ares extensions (`src/bin/fake-ares.rs`)

The fake today (current behavior) serves `/health`, `/v1/models`,
`/metrics`, `/props`, `/models/load`, `/models/unload` and
`/v1/chat/completions`. Added, behind the existing `test-fixture` feature:

- `--load-ms`, `--unload-ms`, `--gen-ms`: delays per model;
- `--vram <MiB>` and per-model sizes from the preset, so the fake evicts the
  idle-longest model when a load does not fit, as Ares does;
- `/models/sse` with the same event shape as Ares;
- `/v1/messages` (whole and streamed, with `ping`);
- `--parallel` and `--queue` with 503 `overloaded`;
- `/_fake/journal`: the ordered list of loads, unloads and request starts,
  so tests can assert switch counts and order.

### 16.3 End-to-end (`tests/e2e.rs`)

Against Easy-Ares and the extended fake:

- two configurations that do not fit, interleaved requests: `fifo` switches
  each time, `batch` with size 4 switches once per four, in the journal;
- a streamed OpenAI request that waits past `early_status_seconds` gets
  `200`, comment keep-alives at the interval, then the fake's chunks and
  `[DONE]`;
- the same for `/v1/messages` with `event: ping`;
- a failed load after headers: an error event in each API's shape;
- non-streaming with `x-easy-ares-max-wait` below the ETA: an immediate 503
  with `Retry-After`; with whitespace keep-alive: leading spaces, then a body
  that parses;
- job API: submit, status long-poll returns on change, result, cancel,
  expiry, memory cap;
- MCP over stdio: `submit_job` → `job_result` with a `progressToken` receives
  increasing `notifications/progress` and then the result; a short
  `wait_seconds` returns the "still waiting" text, not an error;
- apply while entries wait: dispatching pauses, entries survive the restart
  and complete; an entry for a configuration removed by the apply fails with
  404;
- client disconnect while waiting removes the entry (journal shows no load).

Real time in these tests stays small (loads of 100–300 ms) to keep the suite
fast.

### 16.4 Manual (development machine)

- Claude Code (Anthropic stream) and OpenCode (OpenAI stream) each queued
  behind a Flash-Next switch for over 2 minutes: no client timeout, and
  their behavior on an error event.
- The non-streaming timeouts of the owner's clients, measured, recorded in
  `docs/ares-compatibility.md`.
- Two agent loops on the 27B and Flash-Next in `batch` mode for 30 minutes:
  switches per hour, longest wait, that conversations resume from `--cache`
  after a switch (Ares' prompt-cache hit counters in `/metrics`).
- Cancelling a running job: Ares ends the request (confirms 13.3's
  assumption).

## 17. Settings

A new `[queue]` section in Settings (server-wide; it is not a model option and
does not change the preset, so a change takes effect without a restart):

| Key | Default | Meaning |
|---|---|---|
| `mode` | `batch` | `off` (pass-through, today's behavior), `fifo` or `batch` |
| `batch_size` | `8` | entries per batch before switching to a line with work |
| `batch_max_seconds` | `300` | the longest a batch lasts |
| `starvation_limit` | `600` s | a wait that forces its configuration next |
| `aging_step` | `60` s | wait that counts as one priority level when choosing the next line |
| `urgent_priority` | unset | priorities at or below this end a batch early |
| `affinity_grace` | `15` s | how long a configuration is held for a conversation's next turn |
| `max_wait` | `1800` s | wait after which an entry is refused with 503 |
| `early_status_seconds` | `5` | wait before Easy-Ares sends its own headers |
| `keepalive_seconds` | `10` | interval of keep-alive frames and MCP progress |
| `nonstream_keepalive` | `off` | `off` or `whitespace` |
| `run_ahead` | `2` | entries dispatched beyond `parallel` |
| `max_resident` | `3` | most configurations planned resident at once |
| `co_resident_margin` | `512M` | VRAM kept free when planning models together |
| `load_timeout` | `300` s | a load that takes longer counts as failed |
| `job_result_ttl` | `1800` s | how long a finished job's result is kept |
| `max_entries` | `256` | most waiting entries (live requests and jobs) |
| `job_memory_limit` | `256M` | memory for job bodies and results |

All are validated with the setting name in the error (`AGENTS.md`, style).
The MCP `update_settings` tool may change `queue` (it chooses scheduling, not
what runs or who connects); the dashboard shows the same fields.

## 18. Interaction with existing features

| Feature | Behavior with the queue |
|---|---|
| Apply (`POST /apply`) | The scheduler pauses dispatching (`paused: applying`). Running entries are cut by the stop as today (current behavior). Waiting entries keep their place and keep-alives; after a successful apply the resident set is re-read from `/models/sse`. Entries for configurations no longer applied fail with 404. A failed apply that rolls back resumes the queue the same way. |
| Activate / load / unload (admin, MCP) | Take effect at once, as the owner's explicit choice. The scheduler sees the change on `/models/sse` and treats it as a `manual` switch: the batch counters reset for the new resident set. |
| `active` config | Still the configuration preloaded after apply (current behavior). The scheduler does not switch back to it when idle. |
| `idle-unload` | Ares may unload an idle configuration; the scheduler sees it and loads again on the next entry. |
| `load-on-startup` | Unchanged; the first resident set is whatever Ares loaded. |
| `exclusive_vram` | A switch into or out of it is a restart through the activate code path; same drain rule; never co-resident. |
| Ares stopped or crashed | `paused: ares-down`; entries wait (with keep-alives) until `max_wait`. |
| Auto-tune (`docs/auto-tune.md`) | A tuning job pauses the queue for its duration (`paused: tuning`), since tuning may stop Ares (locked decision). The tuning wizard shows the number of waiting entries before it starts. |
| Ares builds (`docs/ares-builds.md`) | A build switch is an apply; same as the apply row. |
| `/v1/models` | Unchanged. Each favorite's `easy_ares` block gains `queue: {waiting, running}`. |
| Statistics | Ares' `ares_request_queue_seconds` measures waits inside Ares only. Easy-Ares adds its own wait histogram per configuration and switch counters, labelled as Easy-Ares' figures. |
| Easy-Ares shutdown | Waiting entries get 503 `shutting_down` (or an error event); running entries are relayed until the existing 10 s supervisor cap. |

## 19. Code structure

| File | Change |
|---|---|
| `src/queue.rs` (new) | Entry, line, scheduler state machine (pure), the task that runs it, ETA, fit cache |
| `src/gateway.rs` | Classify route, read `model`/`stream`/`priority`, enqueue, keep-alive framing, relay after dispatch, error events |
| `src/ares.rs` | `/models/sse` subscriber (tolerant `serde_json::Value` parsing) and its reconnect |
| `src/memory.rs` | `fits_together(&[config])` over existing estimates and budget |
| `src/admin.rs` | `/queue`, `/queue/jobs…`, pause/resume; apply and activate notify the scheduler |
| `src/mcp.rs` | New tools, stdout writer channel for `notifications/progress` |
| `src/store.rs` | `QueueSettings` with validation |
| `src/state.rs` | Scheduler handle in `AppState` |
| `src/bin/fake-ares.rs` | Extensions in 16.2 |
| `web/` | Queue section, Queue page, settings |
| `docs/` | `architecture.md`, `configuration.md`, `admin-api.md`, `mcp.md`, `dashboard.md`, `ares-compatibility.md` when it lands |

Ares stays an external process; everything here is HTTP against the endpoints
listed in section 6, all of them in `src/ares.rs`.

## 20. Security

- The job API is admin-only, with the existing admin auth, cross-site header
  and no permissive CORS. `/v1` API keys do not grant job access.
- Queue status shown to `/v1` clients is limited to their own entry's
  position and state in the comment line and headers; the full queue is
  admin-only.
- No prompt text, reply text or conversation content in logs, events,
  dashboard or comment lines. Conversation hashes are truncated and in
  memory only.
- Waiting live requests hold their bodies in memory. `max_entries`
  (default 256; 503 `overloaded` with `Retry-After` beyond) and `max_wait`
  bound what a flood of requests can hold, whether it comes from a holder of
  a `/v1` key or from anyone when no key is set. The existing 64 MiB body
  limit still applies per request. `job_memory_limit` bounds jobs.

## 21. Phases

### Phase 1 — Scheduler and streaming keep-alive

Deliver: `src/queue.rs` with `off`, `fifo`, `batch`, aging, starvation
limit, `max_wait`; `/models/sse` subscriber; streaming keep-alive for OpenAI
and Anthropic; error events; `x-easy-ares-max-wait`; `GET /queue`; `queue`
SSE event; settings; fake-Ares extensions; tests 16.1–16.3 for these.

Acceptance:

- two agents on two models that do not fit: `batch` switches at most once
  per batch, and no entry waits past the starvation bound;
- a streamed request queued 3 minutes behind a switch completes without a
  client timeout in Claude Code and OpenCode;
- `mode = off` is byte-for-byte today's gateway.

### Phase 2 — Jobs and MCP

Deliver: job routes, retention, MCP tools, long-poll, progress
notifications.

Acceptance: an agent submits a job for a model that is not loaded, sees its
position while it waits, and fetches the result, all without a tool timeout.

### Phase 3 — Affinity, co-residence, dashboard

Deliver: conversation affinity, the fit check and resident sets, the Queue
page, warnings, the `cache` doctor check.

Acceptance: an agent tool loop is not split by a batch end while its turns
come within the grace; two small configurations that fit serve without
switches.

### Phase 4 — Later, if needed

Whitespace keep-alive for non-streaming clients (opt-in); an adaptive batch
size from measured switch cost; persisted jobs; a public, `/v1`-key route for
an entry's status.

## 22. Risks

| Risk | Mitigation |
|---|---|
| The queue adds latency to every request | Pass-through when nothing waits (7.3); `mode = off` |
| An error after keep-alive headers is mishandled by a client | `early_status_seconds` keeps short waits honest; error events use Ares' own shapes; manual tests with the owner's clients |
| Batch mode makes one agent wait minutes | Starvation limit, `batch_max_seconds`, visible waits; `fifo` remains available |
| Affinity holds the GPU idle for a slow loop | Grace skipped when a conversation's turn gap is longer than the grace |
| Fit estimate wrong | Ares' observed behavior overrides it ("does not fit" marking) |
| Scheduler and Ares disagree on what is loaded | `/models/sse` is the source of truth; reconnect re-reads the full state |
| Jobs hold prompts in memory | Memory cap, TTL, no persistence, no logging |
| A client that gives up still costs a switch | Disconnect removes waiting entries at once |
| Ares changes `/models/sse` or its errors | Tolerant parsing in `src/ares.rs`; fallback to polling `/v1/models` every 2 s |

## 23. Decisions for the owner to confirm

1. **Default mode.** `batch` on by default once implemented, or `off` until
   the owner turns it on?
2. **Batch limits.** 8 entries or 300 s per batch?
3. **Starvation limit.** 600 s, and `max_wait` 1800 s before a 503?
4. **Priorities across models.** Order the next line by priority with aging
   (60 s per level), and never let a priority cut a batch unless
   `urgent_priority` is set?
5. **Affinity.** On in `batch`, off in `fifo`, with a 15 s grace that only
   keeps a briefly empty line from ending a batch? And may Easy-Ares fall
   back to hashing the first messages when no conversation id is given?
6. **Explicit unloads.** Easy-Ares chooses what to unload and unloads it
   itself (so `--cache` is written at a chosen point), rather than leaving it
   to Ares' idle-longest rule?
7. **Early headers.** Send Easy-Ares' own `200` after 5 s of waiting on a
   stream, accepting that later errors arrive as error events?
8. **Non-streaming.** Hold silently and refuse at `max_wait` (or at the
   client's `x-easy-ares-max-wait`), with whitespace keep-alive opt-in only
   in a later phase?
9. **Apply with waiting work.** Apply cuts running requests as today; should
   it instead drain running requests first (with a time limit)?
10. **Jobs.** In memory only, results kept 30 minutes, 256 MiB cap, lost on
    restart?
11. **MCP settings access.** May agents change the `queue` settings through
    `update_settings`?
12. **Phase order.** Does Phase 1 here come before or after `ares-builds`
    Phase A and auto-tune Phase 1?
