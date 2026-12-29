---
title: Configuration file
description: Configure Git identity defaults and files that sbxm places in a sandbox.
---

The global configuration lives at `~/.sbxm/config.yaml` and uses version 1:

```yaml
version: 1

files:
  - source: /Users/you/.gitconfig
    destination: .gitconfig
```

The file can also store the display language and default project Git identity chosen during the first interactive `add`. A project records the identity used when it was registered; changing the global default does not rewrite existing projects.

Destinations must be relative to the sandbox user’s home directory. sbxm rejects unsafe paths, unreadable declarations, and conflicting content instead of guessing what the declaration meant.

Use `sbxm apply <project-id> --files` to apply a later declaration change.

## Environment passed to `sbx`

For ordinary operations, sbxm sets `DOCKER_SANDBOXES_DISABLE_UNLEASH=1` to skip fetching feature flags at startup. When checking or repairing SSH settings, sbxm keeps the caller's feature flags so the SSH endpoint uses its usual defaults.

A daemon started by `sbx` may keep this variable until it restarts. Docker Sandboxes controls usage reporting. If you previously set `SBX_NO_TELEMETRY`, follow [Docker’s migration instructions](https://github.com/docker/sbx-releases/releases/tag/v0.57.0) to save your opt-out.
