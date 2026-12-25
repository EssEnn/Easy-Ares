# Easy-Ares documentation

**To install and use Easy-Ares, follow [Get started](../README.md#get-started)
in the README.** It goes from opening the app to a first answer in a few steps.
This page lists the rest of the documentation.

| Document | Read it for |
|---|---|
| [Dashboard guide](dashboard.md) | How to use the Overview, Configurations, Settings and Logs pages, recommended settings and undo |
| [Architecture](architecture.md) | Components, data flow, supervisor, apply/rollback, statistics |
| [Configuration](configuration.md) | Settings and per-model configuration fields |
| [Admin API](admin-api.md) | Routes, auth, SSE, operations |
| [MCP server](mcp.md) | `easy-ares mcp` setup, tools and limits |
| [Memory estimate](memory.md) | How the VRAM/RAM fit is worked out, measured and shown |
| [Research](research/tuners-and-dashboards.md) | How Strata, qwfnfer and LM Studio tune, estimate and show memory |
| [Memory measurements](research/memory-measurements.md) | Real loads of the 27B, Flash-Next and Qwen4-35B-A3B by K/V format, context, parallel requests and RAM |
| [Defaults against tuning](research/defaults-against-tuning.md) | Recommended settings, Ares' own and the auto-tuner's on machines of 6 to 16 GB VRAM and 24 to 64 GB RAM: why the auto-tuner went |
| [Auto-tune results](research/auto-tune-results.md) | Five 27B and four Flash-Next quants tuned on real Ares: context, speed, the drafter |
| [Auto-tune on smaller machines](research/auto-tune-small-machines.md) | 6, 8 and 12 GB cards with 16 to 32 GB RAM, and what batch and micro-batch do |
| [Ares and llama.cpp](research/llama-cpp-comparison.md) | The usual 27B on both: context, reading and writing speed on the 16 GB card |
| [Flash-Next with less RAM](research/flash-next-ram-levels.md) | IQ4_XS at 90K on Ares 192928b with 64, 48, 32, 24 and 16 GB of RAM, with and without the drafter |
| [Qwen4-35B-A3B](research/qwen4-35b.md) | UD-Q4_K_M on Ares e67c0cd at 90K, 128K and 1M tokens of context: reading, writing, the MTP block, VRAM and RAM |
| [Ares compatibility](ares-compatibility.md) | Exactly what Easy-Ares depends on and how to adapt it |
| [Development](development.md) | Build, test, fake Ares, manual testing, debugging |
| [Test runs](tests.md) | The Tests page: the tests, the standard plan, storage and comparison |
| [Recommended settings and undo](recommendations.md) | What Easy-Ares picks for a model on this machine and why, what the setup does when it does not fit, and undo |
| [Ares builds and compatibility](ares-builds.md) | Build detection, per-build options, kept builds, a build per configuration and config compatibility (done) |
| [Desktop app](desktop.md) | The window and tray, Ares from GitHub (check, build, store), the AppImage, and what is next |
| [Ares updates](updates.md) | Easy-Ares owns Ares: no program path, installed from its releases, and what is next |
| [Simple Easy-Ares](simple-mode.md) | Dashboard modes (Auto, Basic, Advanced), the configuration wizard, Ares from releases |
| [Roadmap](roadmap.md) | What is built, what is left in order, and where each piece is designed |
| [Handoff](handoff.md) | Start here to take over: rules, build, test, code map, sharp edges |
| [Agent notes](../AGENTS.md) | Rules and extension points for coding agents |

Start with the [README](../README.md) if you only want to run it.
