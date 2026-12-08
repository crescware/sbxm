# Template for a Docker Sandbox managed by sbxm.
#
# sbxm writes this file once, when a project is registered. To update an
# existing sandbox, edit the project's .sbxm/Dockerfile and run
# `sbxm rebuild <project-id>`.
#
# Rules this file has to keep:
#   - the base image stays pinned by digest
#   - gh, Claude Code, Codex, and mise use the versions pinned in their ARGs
#   - no secret value is written into the image
#   - no COPY or ADD: sbxm builds with an empty build context

FROM docker.io/docker/sandbox-templates:shell-docker@sha256:b178ca62ec2e79af2a044e3ec321bdb72188690e1c15d573ea5524b397554d3d

USER root

# The fixed tool set. Being part of the base image is not treated as proof that
# a tool is installed, so every one of them is installed here.
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates \
      coreutils \
      curl \
      git \
      jq \
      openssh-client \
      wget \
 && rm -rf /var/lib/apt/lists/*

ARG GH_VERSION=2.105.0
RUN set -eux; \
    architecture="$(dpkg --print-architecture)"; \
    curl -fsSL -o /tmp/gh.tar.gz \
      "https://github.com/cli/cli/releases/download/v${GH_VERSION}/gh_${GH_VERSION}_linux_${architecture}.tar.gz"; \
    tar -xzf /tmp/gh.tar.gz -C /tmp; \
    install -m 0755 "/tmp/gh_${GH_VERSION}_linux_${architecture}/bin/gh" /usr/local/bin/gh; \
    rm -rf /tmp/gh.tar.gz "/tmp/gh_${GH_VERSION}_linux_${architecture}"; \
    gh --version

# The workspace root every managed worktree lives under.
RUN install -d -o agent -g agent -m 0755 /home/agent/work

USER agent
ENV PATH=/home/agent/.local/bin:/home/agent/.local/share/mise/shims:${PATH}

# The standalone installer lays out the daemon helpers and makes the package
# writable by the agent user for codex update.
ARG CODEX_VERSION=0.174.0
RUN set -eux; \
    curl -fsSL -o /tmp/codex-install.sh \
      "https://github.com/openai/codex/releases/download/rust-v${CODEX_VERSION}/install.sh"; \
    CODEX_NON_INTERACTIVE=1 sh /tmp/codex-install.sh --release "${CODEX_VERSION}"; \
    rm -f /tmp/codex-install.sh; \
    codex --version

ARG MISE_VERSION=v2026.11.11
RUN curl -fsSL https://mise.run | MISE_VERSION="${MISE_VERSION}" sh

# Install the native launcher and versioned binary under the agent user's home
# so claude update can switch the launcher to the updated version.
ARG CLAUDE_CODE_VERSION=2.1.339
RUN set -eux; \
    case "$(dpkg --print-architecture)" in \
      amd64) slice="linux-x64" ;; \
      arm64) slice="linux-arm64" ;; \
      *) echo "unsupported architecture: $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac; \
    claude_install_dir="$(mktemp -d)"; \
    curl -fsSL -o "${claude_install_dir}/claude.tar.gz" \
      "https://github.com/anthropics/claude-code/releases/download/v${CLAUDE_CODE_VERSION}/claude-${slice}.tar.gz"; \
    tar -xzf "${claude_install_dir}/claude.tar.gz" -C "${claude_install_dir}"; \
    "${claude_install_dir}/claude" install "${CLAUDE_CODE_VERSION}"; \
    rm -rf "${claude_install_dir}"; \
    claude --version

WORKDIR /home/agent/work
