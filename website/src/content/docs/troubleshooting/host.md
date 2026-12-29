---
title: Diagnose the host
description: Use global status to inspect the machine and Docker Sandboxes environment.
---

Run:

```sh
sbxm status --global
```

The check is read-only and covers:

- macOS version and arm64 platform
- required commands such as Docker, Git, SSH, and `sbx`
- Docker Engine reachability
- Docker Sandboxes CLI version, login, daemon state, and network policy
- Remote SSH configuration for sandbox connections

Fix the reported prerequisite, then run global status again. sbxm does not infer that an unobservable requirement is safe.

Commands that use Docker Sandboxes check sign-in before displaying the project selection prompt. If a command reports `sbx-login-missing`, run `sbx login`, then retry it. You can still run `sbxm status --global` while signed out.

`open` and `rebuild` also check Docker Engine before displaying the project selection prompt. If a command reports `docker-unreachable`, start Docker Desktop, wait until the engine is running, then retry it.

`sbx-login-unobservable` means `sbx ls --json` timed out before sbxm could check sign-in. Check your network connection and retry. If the problem persists, run `sbx diagnose`. For an `external-command-failed` error, check the accompanying output from `sbx` for the cause.

If Docker Sandboxes is temporarily unavailable after the host wakes, sbxm waits briefly when it expects to resume soon. Otherwise, it shows an approximate time to try again and exits. You can cancel the wait with Ctrl-C.

For background, see the [Docker Sandboxes v0.48.0 release notes](https://github.com/docker/sbx-releases/releases/tag/v0.48.0).
