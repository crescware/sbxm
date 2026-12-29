# sbxm

<p align="center">
  <a href="https://crescware.github.io/sbxm/">
    <img src="website/src/assets/sbxm-logo-color.svg" alt="sbxm" width="180">
  </a>
</p>

<p align="center">
  <a href="https://crescware.github.io/sbxm/">Visit the official sbxm website</a>
</p>

`sbxm` gives each GitHub project its own Docker Sandbox and a predictable set of Git worktrees. It handles the host clone, sandbox image, repository setup, day-to-day connections, diagnostics, rebuilds, and teardown.

The sandbox receives the Git identity and configuration files you choose, but not your host project directory, Docker socket, or SSH agent. GitHub credentials are supplied through the Docker Sandboxes secret proxy instead of being copied into the sandbox.

日本語版: [docs/README.ja.md](docs/README.ja.md)

## Requirements

- macOS 14 or later on Apple silicon
- Docker Desktop with a running Docker Engine
- **[Docker Sandboxes CLI 0.57.0 or later](https://docs.docker.com/ai/sandboxes/get-started/)**, signed in with `sbx login`
- Git 2.36 or later, and SSH
- A GitHub personal access token for each repository you want to manage

## Installation

```sh
brew install crescware/tap/sbxm
```

## Quick start

### 1. Check the host

```sh
sbxm status --global
```

This checks the requirements above without changing anything.

### 2. Register a project

`cd` to the directory that should hold the project, then pass the SSH or HTTPS clone URL GitHub shows for the repository:

```sh
cd ~/Projects
sbxm add git@github.com:<owner>/<repository>.git
```

sbxm creates `<repository>.project/` there with a host clone and a Dockerfile. The first run also asks for the display language and the name and email your commits use.

To work on several tasks at once, ask for several independent worktrees:

```sh
sbxm add git@github.com:<owner>/<repository>.git --detach main --worktrees 3
```

### 3. Register the GitHub credential

Create a personal access token for the repository:

- a fine-grained token needs **Contents: read and write** and **Metadata: read**;
- a classic token needs the `repo` scope.

`sbxm add` prints an `sbx secret set-custom` command for the project. Replace `<token>` in it with your token and run it. The token stays with the secret proxy and never enters the sandbox.

### 4. Open the sandbox

```sh
sbxm open <owner>/<repository>
```

The first `open` builds the sandbox and connects to it over SSH. If it is interrupted, run `open` again to continue. Later runs start the sandbox if needed and connect.

## Daily use

```sh
# See every project and its state
sbxm ls

# Inspect one project and see what to do next
sbxm status <project-id>

# Connect, starting in the first managed worktree
sbxm open <project-id> -i 0

# Stop without deleting
sbxm stop <project-id>
```

In an interactive terminal, you can omit the project ID and choose from a list.

## Change a project

```sh
# Rebuild the sandbox after editing the project's Dockerfile
sbxm rebuild <project-id>

# Add worktrees without rebuilding
sbxm apply <project-id> --worktrees 4

# Place a host file in every sandbox
sbxm files add ~/.claude/CLAUDE.md

# See how to replace an expiring GitHub token
sbxm guide credential-rotation <project-id>
```

A rebuild discards everything in the old sandbox that is not in Git. sbxm stops when it finds uncommitted or unpublished work, and asks for confirmation before it deletes anything.

Keep tokens, private keys, and other credentials out of the files you place. See [Customize the sandbox image](https://crescware.github.io/sbxm/guides/custom-image/), [Place configuration files](https://crescware.github.io/sbxm/guides/configuration-files/), and [Manage disk space](https://crescware.github.io/sbxm/guides/disk-space/) for details.

## Develop without GitHub

A repository that already lives on this host can be a project too. Pass its Git directory, not its working tree:

```sh
cd ~/Projects
sbxm add --local ~/code/<repository>/.git
sbxm open local/<repository>
```

No GitHub token is needed. Run `sbxm sync local/<repository>` to exchange commits between the host repository and the sandbox. See [Develop without GitHub](https://crescware.github.io/sbxm/guides/local-repository/).

## Tear down a project

```sh
sbxm destroy <project-id>
```

This deletes the sandbox, sbxm's project metadata, and the sandbox's GitHub token registration. The host clone and Dockerfile are kept. sbxm checks for unsaved work, shows what will be removed, and asks for confirmation first.

`--force` skips those checks and the confirmation. Use it only when nothing inside the sandbox needs to be preserved. See [Tear down safely](https://crescware.github.io/sbxm/guides/teardown/).

## Learn more

- [Guides](https://crescware.github.io/sbxm/guides/daily-workflow/)
- [CLI reference](https://crescware.github.io/sbxm/reference/cli/), or `sbxm <command> --help`
- [Troubleshooting](https://crescware.github.io/sbxm/troubleshooting/)
