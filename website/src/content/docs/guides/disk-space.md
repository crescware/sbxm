---
title: Manage disk space
description: Choose the sandbox root size, understand what fills it, and recover when it is full.
---

`sbxm status <project-id>` and `sbxm open <project-id>` show the sandbox's available space. See [`sbxm status`](../../reference/cli/status/) for how to read the display.

## Choose the sandbox root size

Docker Sandboxes reads `DOCKER_SANDBOXES_ROOT_SIZE` from the environment of the process that creates a sandbox. sbxm does not interpret or rewrite this variable; it passes through whatever is set when it runs `sbx create`:

```sh
# First creation
DOCKER_SANDBOXES_ROOT_SIZE=40g sbxm open <project-id>

# Re-creation, after the sandbox already exists
DOCKER_SANDBOXES_ROOT_SIZE=40g sbxm rebuild <project-id>
```

A few things this does *not* do:

- The variable only takes effect on the sandbox being created. It is not an in-place resize of an existing sandbox's filesystem; changing the size requires recreating the sandbox, so `rebuild` still goes through the same data-protection checks as any other rebuild.
- The requested size is not reserved up front. It raises the ceiling each sandbox can grow into; actual usage across all of a host's sandboxes still adds up against the host's real disk.
- Built images and loaded templates live outside each sandbox's root filesystem and consume host space of their own, independent of this setting. The archive sbxm exports in between is a transient file removed once the load finishes; it does not accumulate.

Check the host has headroom for the size you request before running either command.

## What fills the disk

- `/home`, `/tmp`, and everything else inside the sandbox share one root filesystem — the same one sized by `DOCKER_SANDBOXES_ROOT_SIZE`. There is no separate volume for build output or temporary files.
- `/tmp` is not cleared by stopping and reopening a sandbox (`sbxm open`). There is no init system running periodic cleanup inside it; files placed there persist until the sandbox itself is destroyed or rebuilt.
- Deleting a file inside the sandbox reclaims that space immediately — the root filesystem is a normal writable layer, not a snapshot that only frees up on recreation.
- Each managed worktree builds independently, so `--worktrees N` multiplies build artifacts (for example, Rust's `target/`) by however many worktrees are configured.
- Projects that support a shared build cache directory (for example Rust's `CARGO_TARGET_DIR`) can point every worktree at the same directory via a declared file (see [Place configuration files](../configuration-files/)) to avoid that multiplication. Sharing one directory serializes what would otherwise be concurrent builds across worktrees, so treat it as an explicit trade-off, not a default.

## Recover a full sandbox

Follow the order in [Recover disk space](../../reference/filesystem/#recover-disk-space).

If the sandbox cannot allocate temporary space for the combined internal check, sbxm runs the same read-only checks individually through host-side pipes. A full disk therefore does not by itself block the checks needed to connect for cleanup; failed safety checks still stop the connection.

If repository initialization stops because the sandbox runs out of space, free space and rerun `sbxm open` or `sbxm repair`. sbxm resumes an empty repository directory or one carrying its initialization marker without deleting existing files. An unrecognized nonempty directory is left untouched.

## What status checks

`status` reports available blocks and inodes separately for host metadata, image archives, commit backups, sandbox root, and sandbox Docker data. Zero blocks or inodes is a failure even when other checks pass; probe errors retain their original command diagnostics. These checks do not write test files or start stopped sandboxes. Docker VM backing storage and user/project quotas are not exposed by these probes, and some filesystems do not provide inode counts. Positive space is an observation, not a reservation or a guarantee of successful writes.

If the additional setup and maintenance check fails, `status` keeps the results it could read, marks that check as `not-observed`, and prints the failure reason, including the exit status and stderr when available. It exits with status `1` and does not suggest a maintenance command based on an incomplete check. This includes a full disk preventing the internal check from creating temporary files.

## What rebuild checks

Before removing the old sandbox, `rebuild` checks host storage and creates a temporary sandbox from the new template to measure its free blocks, inodes, and filesystem allocation unit. The estimate rounds each file up to that unit and includes directory and index overhead, so many small files count for their allocated space. It allows twice the old bare repository allocation for transfer scratch space, the largest observed checkout multiplied by the requested worktree count, declared files, and 128 MiB of headroom. The old root being full does not itself block rebuilding. This requires room to run one temporary VM alongside the old sandbox. The temporary VM is removed before the final protection check; a failed or canceled check or cleanup leaves the old sandbox intact. If cleanup fails, the diagnostic names the temporary VM and preserved mount directory. A forced process termination can leave a `sbxm-capacity-check-...` sandbox visible in `status --global` for manual removal. These observations reserve no storage and cannot bound remote growth, checkout filters, quotas, or concurrent writes; failures after the switch retain the rebuild intent for resumption.
