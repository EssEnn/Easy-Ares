# Easy-Ares documentation

To install and use Easy-Ares, follow
[Get started](../README.md#get-started) in the README.

**Using it**

| Document | Read it for |
|---|---|
| [Dashboard guide](dashboard.md) | Every page and button |
| [Configuration](configuration.md) | The settings file and the fields of a configuration |
| [Memory estimate](memory.md) | How the VRAM and RAM fit is worked out |
| [Recommended settings and undo](recommendations.md) | What Easy-Ares picks and why, what the setup does when it does not fit, undo |
| [Tests](tests.md) | Measuring configurations and comparing them |
| [Ares updates](updates.md) | How Easy-Ares installs Ares from its releases |
| [Easy-Ares updates](self-update.md) | How Easy-Ares updates itself; publishing a release |
| [Desktop app](desktop.md) | The window, the tray and the AppImage |

**Scripts and agents**

| Document | Read it for |
|---|---|
| [Admin API](admin-api.md) | Routes, access, live events |
| [MCP server](mcp.md) | `easy-ares mcp`: setup, tools and limits |

**Working on it**

| Document | Read it for |
|---|---|
| [Agent notes](../AGENTS.md) | The rules, and where each thing is in the code |
| [Development](development.md) | Building, testing, trying it on the real Ares, pitfalls |
| [Architecture](architecture.md) | Components and data flow |
| [Ares compatibility](ares-compatibility.md) | What Easy-Ares relies on in Ares, and what to do when Ares changes |
| [Ares builds](ares-builds.md) | Kept builds, the options each takes, a build per configuration |
| [Dashboard modes and the wizard](simple-mode.md) | What Auto, Basic and Advanced show |
| [Roadmap](roadmap.md) | What is left to do |

**Measurements on real hardware**, behind the estimate and the recommendations.
Each names the Ares build it was made with; newer builds are faster in places.

| Document | About |
|---|---|
| [Memory measurements](research/memory-measurements.md) | Real loads by K/V format, context, parallel requests and RAM |
| [Defaults against tuning](research/defaults-against-tuning.md) | Recommended settings against Ares' own and a tuner's, on 6 to 16 GB cards |
| [Qwen4-35B-A3B](research/qwen4-35b.md) | 90K to 1M tokens of context: speed, the MTP block, VRAM and RAM |
