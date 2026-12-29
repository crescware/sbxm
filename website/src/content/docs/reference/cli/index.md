---
title: CLI reference
description: The sbxm command surface, project IDs, and lifecycle order.
---

sbxm manages a project from registration through teardown. The command surface is intentionally explicit: a command stops when it cannot establish the ownership or safety condition it needs.

Commands that use Docker Sandboxes (`open`, `apply`, `sync`, `files pull`, `repair`, `rebuild`, `stop`, `destroy`, `ls`, `guide`, and project or interactive `status`) check authentication before project selection or confirmation. If sign-in is required, they report `sbx-login-missing` and show `sbx login`. An explicit project ID or `destroy --force` also requires this check. `add` does not require Docker Sandboxes login; `status --global` reports login alongside the other host checks even when signed out.

`open` and `rebuild` also check that Docker Engine is running before project selection, including when you give an explicit project ID. If it does not answer, they report `docker-unreachable`.

## Selecting a project

In an interactive terminal, omit the project ID to choose from a list. Typing narrows the list to the project IDs that contain the typed letters, ignoring case; Backspace erases the last letter, and Enter is refused while nothing matches. In a list that accepts several projects, a selection made before narrowing stays selected. In a non-interactive terminal, provide the project ID.

## Lifecycle

| Command | Purpose |
| --- | --- |
| [`add`](./add/) | Add a GitHub repository to sbxm and clone it onto this host, or add a Git repository already on this host with `--local` |
| [`repair`](./repair/) | Explicitly recover an interrupted or incomplete initial provisioning |
| [`open`](./open/) | Open an SSH session to a project sandbox, building it on the first run and starting it if needed |
| [`ls`](./ls/) | List managed projects and unmanaged sandboxes with their states |
| [`status`](./status/) | Show host or project status without changing it |
| [`apply`](./apply/) | Apply declared files or add managed worktrees |
| [`sync`](./sync/) | Sync the host repository and the sandbox of a project added with `--local`, by Git's own rules |
| [`guide`](./guide/) | Show state-aware next steps for a maintenance goal without changing the project |
| [`files`](./files/) | Declare host files to place in every sandbox, list them, or remove a declaration |
| [`rebuild`](./rebuild/) | Rebuild a project sandbox from its Dockerfile; the old writable layer is lost |
| [`stop`](./stop/) | Stop one or more project sandboxes without deleting them |
| [`destroy`](./destroy/) | Destroy a project sandbox and stop managing the project |

Global options are documented in [Global options](./global-options/). A project ID is the `owner/repository` identifier sbxm stores when a repository is registered.
