# sbxm

`sbxm`は、GitHubプロジェクトごとに専用のDocker Sandboxと、構成の予測できるGit worktree一式を用意します。ホスト側のclone、Sandbox image、repositoryのセットアップ、日常的な接続、診断、再構築、破棄までを扱います。

Sandboxには、指定したGit identityと設定ファイルだけが渡されます。ホスト側のプロジェクトディレクトリ、Docker socket、SSH agentは渡されません。GitHubの認証情報はSandboxへコピーせず、Docker Sandboxesのsecret proxyを通じて提供します。

English: [README.md](../README.md)

## 必要要件

- macOS 14以降を搭載したApple silicon Mac
- Docker Engineが起動しているDocker Desktop
- **[Docker Sandboxes CLI 0.57.0以降](https://docs.docker.com/ai/sandboxes/get-started/)**（`sbx login`でログイン済みであること）
- Git 2.36以降と、SSH
- 管理対象のrepositoryごとに発行したGitHub personal access token

## インストール

```sh
brew install crescware/tap/sbxm
```

## クイックスタート

### 1. ホスト環境を確認する

```sh
sbxm status --global
```

上の要件を満たしているかを、何も変更せずに確認します。

### 2. プロジェクトを登録する

プロジェクトを置きたいディレクトリへ`cd`し、GitHubが表示するSSHまたはHTTPSのclone URLを渡します。

```sh
cd ~/Projects
sbxm add git@github.com:<owner>/<repository>.git
```

その場所に`<repository>.project/`を作ります。

```text
<repository>.project/
├── <repository>/       # ホスト側のclone
└── .sbxm/
    └── Dockerfile      # Sandboxをカスタマイズするときに編集する
```

初回は、表示言語と、commitに使う名前とメールアドレスも訊きます。プロジェクトごとに別の名前とメールアドレスを使う場合は、両方のoptionを渡します。

```sh
sbxm add git@github.com:<owner>/<repository>.git \
  --git-user-name '<名前>' --git-user-email '<メールアドレス>'
```

複数の作業を並行して進める場合は、独立したworktreeを複数用意できます。

```sh
sbxm add git@github.com:<owner>/<repository>.git --detach main --worktrees 3
```

### 3. GitHubの認証情報を登録する

repository用のpersonal access tokenを発行します。

- fine-grained tokenには**Contents: read and write**と**Metadata: read**が必要です。
- classic tokenには`repo` scopeが必要です。

`sbxm add`が、プロジェクト専用の`sbx secret set-custom`コマンドを表示します。その中の`<token>`を発行したtokenに置き換えて実行してください。tokenはSandboxの中には入りません。中のツールに見えるのはplaceholderだけで、GitHubへのrequestを送るときに、外側のsecret proxyがtokenへ置き換えます。

### 4. Sandboxを開く

```sh
sbxm open <owner>/<repository>
```

最初の`open`は、Sandboxを構築してSSHで接続します。途中で中断した場合は、もう一度`open`を実行すると続きから再開します。2回目以降は、必要ならSandboxを起動して接続します。

Sandboxの中では、worktreeごとに0から番号の付いたディレクトリがあります。

```text
/home/agent/work/<repository>/<repository>.tree-0
/home/agent/work/<repository>/<repository>.tree-1
...
```

## 日常的な操作

```sh
# すべてのプロジェクトと状態を一覧する
sbxm ls

# 1つのプロジェクトを調べ、次にすることを確認する
sbxm status <project-id>

# 最初のmanaged worktree（tree-0）を起点に接続する
sbxm open <project-id> -i 0

# 削除せずに停止する
sbxm stop <project-id>
```

対話端末では、プロジェクトIDを省略して一覧から選べます。

## プロジェクトを変更する

```sh
# .sbxm/Dockerfileを編集したあと、Sandboxを作り直す
sbxm rebuild <project-id>

# 作り直さずにworktreeを増やす
sbxm apply <project-id> --worktrees 4

# すべてのSandboxへ配置するホスト側のファイルを宣言する
sbxm files add ~/.claude/CLAUDE.md

# 宣言したファイルを既存のSandboxへ配置する（ホスト側で変更したあとも同じ）
sbxm apply <project-id> --files

# 期限が近いGitHub tokenを交換する手順を見る
sbxm guide credential-rotation <project-id>
```

rebuildすると、元のSandboxにあったもののうちGitに無いものは失われます。commitやpublishをしていない作業が見つかれば、sbxmは停止します。削除の前には必ず確認を求めます。

配置するファイルに、token、private keyなどの認証情報を含めないでください。詳しくは[Sandbox imageの編集](https://crescware.github.io/sbxm/guides/custom-image/)、[設定ファイルの配置](https://crescware.github.io/sbxm/guides/configuration-files/)、[ディスク容量の管理](https://crescware.github.io/sbxm/guides/disk-space/)を参照してください（リンク先は英語です）。

## GitHubを使わずに開発する

このホストにすでにあるrepositoryも、プロジェクトにできます。working treeではなく、Git directoryを渡します。

```sh
cd ~/Projects
sbxm add --local ~/code/<repository>/.git
sbxm open local/<repository>
```

GitHub tokenは不要です。ホスト側のrepositoryとSandboxのあいだでcommitをやり取りするには、`sbxm sync local/<repository>`を実行します。詳しくは[GitHubを使わない開発](https://crescware.github.io/sbxm/guides/local-repository/)（英語）を参照してください。

## プロジェクトを破棄する

```sh
sbxm destroy <project-id>
```

Sandbox、sbxmのプロジェクトmetadata、そのSandbox向けのGitHub tokenの登録を削除します。ホスト側のcloneとDockerfileは残ります。削除の前に、保存していない作業がないかを検査し、削除するものを示して確認を求めます。

`--force`は、この検査と確認を省略します。Sandbox内に残すべきものがない場合に限って使用してください。詳しくは[安全な破棄](https://crescware.github.io/sbxm/guides/teardown/)（英語）を参照してください。

## コマンド一覧

| コマンド | 用途 |
|---|---|
| `sbxm add` | GitHub repositoryを登録する。`--local`では、このホストにあるrepositoryを登録する |
| `sbxm open` | Sandboxへ接続する。必要なら構築や起動もする |
| `sbxm stop` | Sandboxを削除せずに停止する |
| `sbxm ls` | プロジェクトとSandboxを状態とともに一覧する |
| `sbxm status` | ホストまたはプロジェクトを、変更せずに調べる |
| `sbxm guide` | tokenの交換など、保守作業の手順を示す |
| `sbxm files` | すべてのSandboxへ配置するファイルを管理する。Sandbox内での編集をホストへ取り込むこともできる |
| `sbxm apply` | 作り直さずに、宣言したファイルを配置するか、worktreeを増やす |
| `sbxm sync` | `--local`で追加したrepositoryとcommitをやり取りする |
| `sbxm repair` | 中断した構築を再開する。ディレクトリを移動または削除したプロジェクトへの接続も復旧する |
| `sbxm rebuild` | DockerfileからSandboxを作り直す |
| `sbxm destroy` | Sandboxを削除し、プロジェクトを管理対象から外す |

## さらに詳しく

公式サイトは英語です。

- [ガイド](https://crescware.github.io/sbxm/guides/daily-workflow/)
- [CLI reference](https://crescware.github.io/sbxm/reference/cli/)、または`sbxm <command> --help`
- [トラブルシューティング](https://crescware.github.io/sbxm/troubleshooting/)
