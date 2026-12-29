---
title: '`sbxm guide`'
description: Show state-aware next steps for a maintenance goal without changing the project.
---

```text
sbxm guide [<topic>] [<project-id>]
```

`guide` starts from what you need to do, selects the affected project, and uses its current state to produce the next steps. It changes nothing. In an interactive terminal, omit the topic to choose one, then omit the project ID to choose a project. In a non-interactive terminal, both are required.

## `credential-rotation`

Use this topic when a GitHub token is expiring or has been replaced:

```sh
sbxm guide credential-rotation <project-id>
```

The credential rotation guide reads the existing registration's public scope and placeholder, then prints an `sbx secret set-custom` command that updates the same registration. sbxm never accepts or prints either the old token or its replacement: replace only `<token>` in the displayed `sbx` command. Because the placeholder stays the same, the sandbox does not need to be rebuilt.
