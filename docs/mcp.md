# MCP server

`easy-ares mcp` lets an AI agent (Claude Code, Claude Desktop or any other MCP
client) inspect and control Easy-Ares. It speaks MCP over stdin/stdout and is
a client of the [admin API](admin-api.md) of a running `easy-ares serve`.

It never opens the store itself. Every change goes through the same handlers
as the dashboard, so validation, the apply order and rollback are identical
and the server stays the only writer.

## Setup

Easy-Ares must be running. Register the command with your client.

Claude Code:

```sh
claude mcp add easy-ares -- easy-ares mcp
```

Any client that takes a JSON server list:

```json
{
  "mcpServers": {
    "easy-ares": { "command": "easy-ares", "args": ["mcp"] }
  }
}
```

Use the full path to the binary if it is not on `PATH`, and pass
`--home <dir>` if you use a non-default data directory.

## Connection and authentication

| Source | Used for |
|---|---|
| `--url` / `EASY_ARES_URL` | base URL; default is `server.listen` from the settings file, with `0.0.0.0`/`::` mapped to loopback |
| `EASY_ARES_ADMIN_TOKEN` | admin token, always sent when set |
| settings file `admin_token` | sent only when the URL is loopback |

The settings file is read without the instance lock, so it works beside a
running server. The local token is never sent to an explicit remote `--url`;
set `EASY_ARES_ADMIN_TOKEN` for a remote Easy-Ares. Mutating calls send
`X-Easy-Ares-Request: 1` like the dashboard.

stdout carries only protocol messages. Logs go to stderr at `warn` unless
`RUST_LOG` says otherwise. The command exits when stdin closes.

## Protocol

- Newline-delimited JSON-RPC 2.0.
- Protocol versions `2025-06-18`, `2025-03-26` and `2024-11-05`. An unknown
  requested version gets the newest.
- Capabilities: `tools` only. Methods: `initialize`, `ping`, `tools/list`,
  `tools/call`. Notifications get no reply, and a request without an id never
  runs a tool.
- Requests run concurrently, so `ping` and `status` answer while `apply` is
  waiting.
- Tool results are JSON text. Admin API errors and invalid arguments are
  returned as `isError: true` with the server's message; an unknown tool or
  method is a JSON-RPC error.

## Tools

Annotations: read-only tools set `readOnlyHint`; tools that stop or restart
Ares or delete data set `destructiveHint`, so clients can ask before running
them.

| Tool | Admin API | Effect |
|---|---|---|
| `status` | `GET /status` | read |
| `stats` | `GET /stats` | read |
| `logs` `{limit}` | `GET /logs` | read |
| `doctor` | `GET /doctor` | read |
| `list_configs` | `GET /configs` | read |
| `get_config` `{id}` | `GET /configs/{id}` | read |
| `get_effective_config` `{id}` | `GET /configs/{id}/effective` | read |
| `list_options` `{scope, include_advanced, group, key}` | `GET /options` | read |
| `estimate_memory` `{id, model, options, exclusive_vram}` | `POST /configs/estimate` | read |
| `hardware` `{refresh}` | `GET /hardware`, `POST /hardware/refresh` | read |
| `recommend_config` `{model}` | `POST /configs/recommend` | read |
| `check_options` | `GET /options/check` | read |
| `scan_models` | `GET /models/scan` | read |
| `preview_preset` | `GET /preset/preview` | read |
| `get_operation` `{id}` | `GET /operations/{id}` | read |
| `get_settings` | `GET /settings` | read |
| `create_config` | `POST /configs` | draft |
| `update_config` | `GET` + `PUT /configs/{id}` | draft |
| `duplicate_config` `{id, new_id, name}` | `POST /configs/{id}/duplicate` | draft |
| `set_favorite` `{id, favorite}` | `PUT /configs/{id}/favorite` | metadata |
| `activate_config` `{id, unload_others}` | `POST /configs/{id}/activate` | loads a model |
| `load_config` / `unload_config` `{id}` | `POST /configs/{id}/load`, `/unload` | loads or frees a model |
| `update_settings` `{ui, ares, models}` | `GET` + `PUT /settings` | settings |
| `apply` `{config_id, force, wait, timeout_seconds}` | `POST /apply` + `GET /operations/{id}` | destructive |
| `delete_config` `{id}` | `DELETE /configs/{id}` (to the trash) | destructive |
| `config_history` `{id}` | `GET /configs/{id}/history` | read |
| `undo_config` `{id, revision}` | `POST /configs/{id}/undo` or `.../revisions/{revision}/restore` | draft |
| `list_trash` | `GET /trash` | read |
| `restore_from_trash` `{id}` | `POST /trash/{id}/restore` | draft |
| `applied_history` | `GET /applied/history` | read |
| `undo_apply` `{id}` | `POST /applied/{id}/restore` + `GET /operations/{id}` | destructive |
| `start_ares` | `POST /ares/start` | write |
| `stop_ares` / `restart_ares` | `POST /ares/stop`, `/restart` | destructive |
| `list_builds` | `GET /ares/builds` | read |
| `switch_build` `{id, keep?}` | `POST /ares/builds/{id}/activate` + `GET /operations/{id}` | destructive |
| `build_compat` `{id}` | `GET /ares/builds/{id}/compat` | read |
| `measured_profiles` | `GET /profiles` | read |
| `migrate_config` `{id, build?, accept}` | `POST /configs/{id}/migrate` | write |
| `sampling_templates` `{model}` | `GET /sampling/templates` | read |
| `start_tuning` `{base_config_id, candidates or search, objective (balanced, context, speed, throughput), max_loads, repeats, benchmark, fill, runs, allow_downtime, load_timeout_seconds}` | `POST /tuning/jobs` | destructive |
| `tuning_job` `{id}` | `GET /tuning/jobs/{id}`, or `/tuning/jobs` without an id | read |
| `create_tuned_config` `{job, candidate, id, name, context_margin}` | `POST /tuning/jobs/{id}/configs` | write |
| `cancel_tuning` `{id}` | `POST /tuning/jobs/{id}/cancel` | write |
| `start_test_run` `{config_ids, allow_downtime, kind (standard, custom), tests {speed, concurrent, recall, answers, challenge}, challenge_attempts, challenge_tokens, challenge_thinking_tokens, name, notes, prompt_sizes, reply_tokens, repeats, long_repeats, warm, grow, recall_sizes, recall_depths, questions, sampling, load_timeout_seconds}` | `POST /tests` | destructive |
| `test_run` `{id}` | `GET /tests/{id}`, or `/tests` without an id | read |
| `compare_test_runs` `{runs}` | `GET /tests/compare` | read |
| `cancel_test_run` `{id}` | `POST /tests/{id}/cancel` | write |

Details:

- **`list_options`** defaults to the options a configuration may set and drops
  the long `help` text; pass `key` for one option in full. `scope: "settings"`
  lists server-wide options.
- **`update_config`** changes only the fields given. `options` merge key by
  key, and a `null` value removes that option so Ares uses its default.
- **`apply`** waits for the operation (default 600 s) and returns it. A failed
  apply is a tool error with the operation, including the restored-preset
  message. With `wait: false` it returns the operation id.
- Configuration and operation ids are checked against the id rules before
  they go into a URL.

## What an agent cannot change

`update_settings` refuses, with the field names, any change to:

- the whole `server` section: listen address, admin access, admin token,
  public API key, filesystem browser, theme
- `ares.source` (the update channel, repository, branch, build arguments
  and variables), `ares.working_dir`, `ares.extra_args`, `ares.env`: they
  choose what gets built and executed
- `ares.internal_listen`, `ares.server.allowed_hosts`,
  `ares.server.cors_origins`: they decide who can reach Ares directly
- `ares.log.text` and `ares.log.file`: prompt logging stays off unless the
  user turns it on
- `tuning.heat_guard`: the heat safeguard of tuning jobs (its limit,
  `tuning.max_gpu_temp`, may be changed)

These stay dashboard-only. There is no tool to rotate the admin token or to
browse the filesystem. An agent can switch Ares between stored builds and the
program the user configured, but cannot disable or delete builds.
`create_config` and `update_config` take `ares_build`, the kept build a
configuration runs on (empty to follow Settings; left out, a new
configuration takes the build Ares runs); `activate_config` on a
configuration of another build restarts Ares on it.

## Testing

`tests/e2e.rs` drives the tools against Easy-Ares and the fake Ares
(`mcp_tools_drive_the_admin_api`) and runs the real binary over stdio
(`mcp_stdio_binary_answers_a_client_session`). Unit tests in `src/mcp.rs`
cover the protocol, schemas, id checks and the settings merge.
