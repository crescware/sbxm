---
title: Files and directories
description: Where sbxm stores project artifacts, registry state, and sandbox worktrees.
---

## Host project

Registering a repository from a parent directory creates:

```text
<parent>/<repository>.project/
├── <repository>/       # host-side clone
└── .sbxm/              # metadata, Dockerfile, lock, and cache
    └── incoming/       # copies received from the sandbox by files pull
```

`.sbxm/incoming/` is a private area that only sbxm writes. A copy received from the sandbox lands there first, never over a file of yours, and is removed once you have decided whether to adopt it.

What sbxm saves from the sandbox lives in the host-side clone under `refs/sbx/<sandbox>/`:

```text
refs/sbx/<sandbox>/
├── heads/<branch>          # the sandbox's branches
├── tags/<tag>              # the sandbox's tags
├── worktrees/<worktree>    # each worktree's HEAD
└── archive/<time>/...      # earlier tips of rewritten or deleted refs
```

sbxm writes nothing outside this namespace in your clone, and it never removes `archive/`.

A project added with `--local` has no `<repository>/` clone inside the project directory: the registered repository plays that role, and `refs/sbx/<sandbox>/` is written there.

## Global state

```text
~/.sbxm/
├── registry.yaml       # registered project IDs and locations
├── config.yaml         # identity, language, and declared files when configured
└── host-tools.yaml     # CLI and Git executables whose version check has passed
```

The registry is the only place that knows where a project lives. Moving the project directory makes `sbxm ls` report `missing`; it does not adopt a matching directory by name.

## Neutral workspace

Every sandbox mounts one directory from the host:

```text
/tmp/docker-sandboxes/<sandbox-name>/
```

The path is derived from the project ID alone, so it carries neither the project directory nor your home directory into the sandbox. It is an empty mount point: the repository and the managed worktrees live inside the sandbox, not here.

The runtime records this path when the sandbox is created, and it refuses to start a sandbox whose recorded directory is no longer on the host. This host-side `/tmp` path is volatile: it can disappear after a reboot, OS cleanup, or other external/manual removal while the sandbox record remains. It is separate from the sandbox's own `/tmp`, which is inside the writable layer and is lost when that layer is recreated.

`sbxm ls` reports the affected stopped project as `open-blocked`, and `sbxm status <project-id>` reports the directory as the `workspace` item with value `missing`. `sbxm open` recreates the empty mount point before starting the sandbox and reports the restored path before connecting.

While a sandbox is running, the runtime can refuse new commands if the host path disappears. When this happens, `sbxm open` recreates the empty mount point and continues with the same sandbox. `sbxm destroy` and `sbxm rebuild` require the directory to be present before they trust observations about what is inside the sandbox.

## Recover disk space

When a sandbox is full, use this order:

1. Delete unnecessary files inside the sandbox; the space returns immediately.
2. Understand what a rebuild discards. If recreating the writable layer is necessary, use the normal protected `sbxm rebuild` flow and review its plan.
3. Save or resolve every Layer A blocker before retrying, including unpublished commits, dirty or untracked work, in-progress Git operations, active sessions, and repository-level refs.

## Sandbox worktrees

Inside a built sandbox, managed worktrees look like:

```text
/home/agent/work/<repository>/<repository>.tree-0
/home/agent/work/<repository>/<repository>.tree-1
```

The exact count and attached/detached mode come from the project registration and later `apply` changes.

For a project added with `--local`, the sandbox's `origin` is `sbxm-host::<project-id>`. Nothing in the sandbox can reach it; the host repository writes `refs/remotes/origin/*` and tags into the sandbox over SSH, and they disappear with the sandbox.

## Commits saved from the sandbox

The host repository fetches the sandbox's branches, tags, and each worktree's `HEAD` over the same SSH connection that `sbxm open` uses, with object checks turned on, into `refs/sbx/<sandbox>/` only. Only the objects the host does not have yet are carried. Your host branches and tags are never touched. When a sandbox branch was rewritten or deleted, its previous tip is kept under `refs/sbx/<sandbox>/archive/<time>/` and is never removed automatically, so every commit that was ever saved stays reachable. The sandbox must be running; a stopped sandbox is not started. The source sandbox is read without creating temporary refs or files, including for detached worktree commits, so a full source filesystem does not prevent rescue when the host has space.

A commit saved this way outlives the sandbox, so rebuild and destroy count it as kept, the same as a commit reachable from the origin. A stash or notes commit missing from the origin is not saved this way, so it still has to be pushed or dropped.
