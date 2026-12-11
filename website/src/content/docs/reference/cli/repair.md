---
title: '`sbxm repair`'
description: Explicitly recover an interrupted or incomplete initial provisioning.
---

```text
sbxm repair [<project-id>] [--relocate-to <path>]
```

Repair is the explicit recovery workflow for a project whose initial provisioning was interrupted or left incomplete. In an interactive terminal, omit the project ID to choose a managed project. In a non-interactive terminal, an explicit project ID is required.

Before changing anything, repair shows the observed project and sandbox, the target Dockerfile generation, and the steps it may perform. When no artifact exists for an interrupted image build, it can adopt a corrected Dockerfile; once an artifact exists, it keeps the recorded generation. It refuses to evict an active session, adopt an ambiguous image or template, overwrite an artifact it cannot verify, or use a changed declared configuration file as if it were the original input.

When resuming initial provisioning, repair reads a sandbox only while it is running. Looking inside a stopped sandbox would start it, so a project whose sandbox is stopped is refused with what was observed instead of being repaired from steps that were never read. Open the project to start it, then run `repair` if a diagnostic still points to it.

A pending initial provisioning is resumed by `open` before it connects. `repair` remains an explicit connection-free entry to the same recorded recovery when you want to prepare first. A successful repair verifies the resulting sandbox and clears the initial-provisioning intent from project metadata only after that read-only verification passes.

## Register a moved project directory

If you moved a registered project directory, name its new location. The directory still holds the project metadata, so repair only switches the registered path after you confirm it. It does not read or change the sandbox, the metadata, or the host clone, and every command works as before.

```shell
mv ~/Projects/example-repo.project ~/Work/example-repo.project
sbxm repair example-org/example-repo --relocate-to ~/Work/example-repo.project
```

Repair refuses a directory whose metadata names another project.

## Recover access after deleting a project directory

If you deleted a registered project directory while its sandbox still exists, choose the destination project root. Its parent directory must exist. Use the full destination path, including the project directory name. A directory that already contains the matching host clone under the repository name can be reused. Repair checks the Git worktree root and origin before adding the connection record. It preserves local edits, the Dockerfile, and snapshots.

```shell
sbxm repair example-org/example-repo --relocate-to ~/Projects/example-repo.project
sbxm open example-org/example-repo -i 0
```

If the sandbox is stopped, repair starts it and verifies its runtime ID before inspecting Git. Repair displays the destination, sandbox ID, and existing worktrees for confirmation. Canceling at this point leaves the sandbox running and keeps the original registration. Confirming switches the registration to the new directory.

The new directory holds a connection record for this specific sandbox. Open checks the runtime ID and reads the live Git worktrees on each connection. The original Dockerfile, configuration files, and provisioning metadata cannot be recovered this way. Operations that require those files, including automatic saves to a host repository, require the original project metadata.
