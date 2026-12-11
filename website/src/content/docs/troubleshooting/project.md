---
title: Diagnose a project
description: Use project status to inspect registered artifacts and sandbox state.
---

Run:

```sh
sbxm status <project-id>
```

Project status checks the registration and its path, project metadata, host clone and origin, Dockerfile and image, sandbox identity and location, custom secret, repository inside the sandbox, and managed worktrees.

When `sbxm status` reports a `missing` workspace, the sandbox record points to a [neutral workspace directory](../../reference/filesystem/#neutral-workspace) that has disappeared from the host. `sbxm open <project-id>` recreates the empty mount point if the sandbox is stopped or the runtime refuses to execute commands while it is running. It reports the restored path before connecting.

When a project is reported as `missing`, check the registered path. If the directory was deleted accidentally, restore it before continuing. To clear a stale registration so you can use the same project ID again, run [`sbxm destroy <project-id>`](../../reference/cli/destroy/) and review the missing path before confirming. When a secret or repository check fails, follow the credential command printed by `add` and confirm the secret was registered before the sandbox was created.


If you moved the registered project directory, run `sbxm repair <project-id> --relocate-to <moved-project-root>` in a terminal. Repair finds the project metadata there and only switches the registered path.

If you deleted the registered project directory and want to keep working in its sandbox, run `sbxm repair <project-id> --relocate-to <new-project-root>` in a terminal. Choose a new path or the project directory containing the matching host clone, outside other managed projects. After confirming the sandbox and worktrees, use `sbxm open <project-id> -i 0` to return to worktree 0.
