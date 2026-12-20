//! host toolが答えるところまで進む実行の契約。
//!
//! `add`、`ls`、`repair`、`open`は、対象が決まったあとhostへ問い合わせる。問い合わせ先が
//! 1つも無い実行は`tests/cli.rs`が持つ。ここでは答えるhostを置き、結果として何を見せ、
//! どのexit codeで終わるかを固定する。
//!
//! hostは`bin`へ置く4つの代役である。答えは`SBXM_FAKE`の下のfileが持ち、testはそこへ
//! 書いてhostの見せ方を決める。scriptは必ず終わる。端末を引き渡されたSSHの代役だけは、
//! testが入力を閉じるまで待つが、testが先に終わっても入力は閉じるため、取り残されない。
//! 実行のたびにHOME、案件の親directory、hostの答えを作り直すため、testの順序にも並列実行
//! にも依らない。

mod fake_tool;
mod outcome;
mod temp_home;
mod wait_until;

use fake_tool::install_fake_tool;
use outcome::{Checked, Required, Unmet};
use temp_home::{TempHome, temp_home};
use wait_until::wait_until;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};

/// 実hostのtoolの代わりに答えるscript。呼ばれた名前でどのtoolかを決める。
///
/// 答えられない起動は成功させず、非zeroで終わる。想定していない問い合わせが増えたことを、
/// 静かな成功として見逃さないためである。
const HOST_TOOL: &str = r#"PATH=/usr/bin:/bin
export PATH

fake=$SBXM_FAKE
program=${0##*/}
printf '%s %s\n' "$program" "$*" >>"$fake/log"
# sbxmが`sbx`へ付ける変数。起動ごとに、受け取った値を並べる。
if [ "$program" = sbx ]; then
	printf 'SBX_NO_TELEMETRY=%s DOCKER_SANDBOXES_DISABLE_UNLEASH=%s\n' \
		"${SBX_NO_TELEMETRY-}" "${DOCKER_SANDBOXES_DISABLE_UNLEASH-}" >>"$fake/sbx-env"
fi

# Sandboxの中のGitが答えるcommit。
COMMIT=1111111111111111111111111111111111111111
# managed repositoryのoriginとfetch refspec。`open`はintentが無い場合も観測のために
# 毎回これらを確かめる。
ORIGIN_URL="https://github.com/Example-Org/Example-Repo.git"
FETCH_REFSPEC="+refs/heads/*:refs/remotes/origin/*"
BARE_GIT_DIR="/home/agent/work/example-repo/.git"

case "$program" in
ssh)
    case "$1" in
    -G) printf 'proxycommand sbx ssh proxy %%n\n'; exit 0 ;;
    -n) exit 0 ;;
    esac
	# terminalを引き渡した先の終了status。通常の数値のほか、lifecycle test用に
	# 自分自身のsignal終了と、testが入力を閉じるまで待つ動作を受け付ける。
	mode=$(cat "$fake/ssh-exit")
	case "$mode" in
	hold)
		: >"$fake/ssh-started"
		# 入力はsbxmから引き継いだ、testが書き込み端を持つpipeである。testが先に終わっても
		# 書き込み端は閉じるため、ここで待ち続けることはない。
		cat >/dev/null
		: >"$fake/ssh-finished"
		exit 0
		;;
	signal)
		: >"$fake/ssh-started"
		kill -TERM "$$"
		;;
	*)
		exit "$mode"
		;;
	esac
	;;
docker)
	case "$1 $2" in
	"version --format")
		echo '27.0.0'
		exit 0
		;;
	"image ls")
		# 対象generationのimageはbuildしていない。不在を空の一覧で示す。
		exit 0
		;;
	esac
	exit 1
	;;
git)
	case "$1" in
	clone)
		# 進捗の指定を読み飛ばし、残りをURLと宛先として読む。
		shift
		[ "$1" = "--progress" ] && shift
		# cloneが成功したときだけworking treeができる。作れなければcloneの失敗である。
		mkdir -p "$2/.git" || exit 128
		printf '%s\n' "$1" >"$2/.sbxm-origin"
		exit 0
		;;
	esac
	case "$1 $2" in
	"rev-parse --is-bare-repository")
		echo false
		exit 0
		;;
	"rev-parse --show-toplevel")
		pwd -P
		exit 0
		;;
	"config --get-all")
		[ "$3" = remote.origin.url ] || exit 1
		cat ./.sbxm-origin
		exit 0
		;;
	esac
	exit 1
	;;
esac

case "$1" in
settings)
    if [ "$*" = "settings get platform.allowExperimentalFeatures --json" ]; then
        printf '%s\n' '{"key":"platform.allowExperimentalFeatures","value":true,"source":"default"}'
        exit 0
    fi
    [ "$*" = "settings get feature.ssh --json" ] || exit 1
    printf '%s\n' '{"key":"feature.ssh","value":{"enabled":true},"source":"default","type":"json","requires_restart":true}'
    exit 0
    ;;
ls)
	printf '['
	awk -F'\t' '{
		printf "%s{\"name\":\"%s\",\"status\":\"%s\",\"workspaces\":[\"%s\"]}", (NR > 1 ? "," : ""), $1, $2, $3
	}' "$fake/sandboxes"
	printf ']'
	exit 0
	;;
template)
	# 対象generationのimageはbuildしていないので、Templateも1つも無い。
	[ "$2" = ls ] || exit 1
	printf '[]'
	exit 0
	;;
secret)
	# 実機と同じ形の一覧。1件のcustom secretが全hostを覆う。
	[ "$2" = ls ] || exit 1
	printf '%s\n' '{"custom_secrets":[{"scope":"(global)","targets":["github.com","**.github.com","**.githubusercontent.com","ghcr.io"],"env":"GH_TOKEN","placeholder":"sbx-cs-example"}]}'
	exit 0
	;;
exec) ;;
*) exit 1 ;;
esac

# `sbx exec <name> -- <argv>`のargvを実行する。`--`の直前がSandboxの名前である。
name=
while [ $# -gt 0 ] && [ "$1" != -- ]; do name=$1; shift; done
shift

case "$1" in
printenv)
	# 実物と同じく、hostのSSH Agentは届かない。`printenv`は未設定を1で示す。
	exit 1
	;;
ssh-add)
	# agentへ接続できないことを示す終了status。
	exit 2
	;;
test)
	grep -Fxq "$3" "$fake/present"
	exit
	;;
cat)
	# login shellが読むtoken環境変数file。sbxmが書いた内容をそのまま返す。
	[ -s "$fake/token-env" ] || exit 1
	cat "$fake/token-env"
	exit 0
	;;
sh)
	# まとめた確認、installed toolの一覧、GitHubの認証確認、token環境変数fileの書き込み。
	case "$3" in
	'# sbxm inside check'*)
		# Sandboxの中のcommandを1回でまとめて読む手順。中のcommandごとに自分を呼び直し、
		# 実物のshellが並べるのと同じ形で結果を並べる。commandは空の引数で区切られている。
		# 所要時間は計らず、計らなかった印を並べる。
		shift 4
		[ "$1" != -m ] || shift
		[ "$1" != -t ] || shift
		dir=$(mktemp -d)
		i=0
		while [ $# -gt 0 ]; do
			n=0
			for a in "$@"; do [ -n "$a" ] || break; n=$((n + 1)); done
			cmd=
			j=1
			while [ $j -le $n ]; do cmd="$cmd \"\$$j\""; j=$((j + 1)); done
			eval "\"\$0\" exec \"\$name\" -- $cmd" </dev/null >"$dir/out" 2>"$dir/err"
			status=$?
			printf '%s %s %s %s -\n' "$i" "$status" "$(($(wc -c <"$dir/out")))" "$(($(wc -c <"$dir/err")))"
			cat "$dir/out" "$dir/err"
			shift $((n + 1))
			i=$((i + 1))
		done
		rm -rf "$dir"
		exit 0
		;;
	*"exec cat --"*)
		# token環境変数fileのprobeは、不在だけを専用statusで答える。
		[ -e "$fake/token-env" ] || exit 44
		cat "$fake/token-env"
		exit 0
		;;
	"GIT_TERMINAL_PROMPT=0 "*)
		# GitHubはcredentialを受け付ける。
		exit 0
		;;
	"printf "*|'# sbxm token environment write'*)
		printf '%s\n' "$5" "$6" "$7" >"$fake/token-env"
		exit 0
		;;
	"for c in "*)
		# gh等のtoolは1つも入れていない。
		exit 0
		;;
	esac
	exit 1
	;;
git) ;;
*) exit 1 ;;
esac

shift
case "$1 $2" in
"check-ref-format --branch")
	[ -n "$3" ] || exit 1
	printf '%s\n' "$3"
	exit 0
	;;
"config --global")
	if [ "$3" = --get ]; then
		case "$4" in
		user.name) file=git-user-name ;;
		user.email) file=git-user-email ;;
		credential.https://github.com.helper) file=git-credential-helper ;;
		*) exit 1 ;;
		esac
		[ -s "$fake/$file" ] || exit 1
		cat "$fake/$file"
		exit 0
	fi
	case "$3" in
	user.name) file=git-user-name ;;
	user.email) file=git-user-email ;;
	credential.https://github.com.helper) file=git-credential-helper ;;
	*) exit 1 ;;
	esac
	shift 3
	printf '%s' "$*" >"$fake/$file"
	exit 0
	;;
"--git-dir "*)
	case "$3 $4" in
	"worktree list")
		printf 'worktree %s\000bare\000\000' "${2%/.git}"
		while IFS= read -r worktree; do
			printf 'worktree %s\000HEAD %s\000detached\000\000' "$worktree" "$COMMIT"
		done <"$fake/worktrees"
		exit 0
		;;
	"show-ref --verify")
		exit 0
		;;
	"rev-parse refs/remotes/origin/main")
		echo "$COMMIT"
		exit 0
		;;
	"worktree add")
		[ "$5" = "--detach" ] || exit 1
		printf '%s\n' "$6" >>"$fake/present"
		printf '%s\n' "$6" >>"$fake/worktrees"
		exit 0
		;;
	"rev-parse --is-bare-repository")
		echo true
		exit 0
		;;
	"fsck --connectivity-only")
		exit 0
		;;
	"fetch --prune")
		exit 0
		;;
	esac
	case "$3 $4 $5" in
	"config --get-all remote.origin.url")
		printf '%s\n' "$ORIGIN_URL"
		exit 0
		;;
	"config --get-all remote.origin.fetch")
		printf '%s\n' "$FETCH_REFSPEC"
		exit 0
		;;
	esac
	exit 1
	;;
"-C "*)
	case "$3 $4" in
	"rev-parse HEAD")
		echo "$COMMIT"
		exit 0
		;;
	"rev-parse --path-format=absolute")
		[ "$5" = --git-common-dir ] || exit 1
		printf '%s\n' "$BARE_GIT_DIR"
		exit 0
		;;
	esac
	exit 1
	;;
esac
exit 1
"#;

/// 登録に使うclone URLと、そこから決まる表示ID。
const CLONE_URL: &str = "git@github.com:Example-Org/Example-Repo.git";
const PROJECT: &str = "Example-Org/Example-Repo";

/// Sandboxが持つ中立Workspaceのroot。sbxmが固定で使う位置である。
const WORKSPACE_ROOT: &str = "/tmp/docker-sandboxes";

/// Sandboxの中で案件が使うbare rootと、1本目のmanaged worktree。
const BARE_ROOT: &str = "/home/agent/work/example-repo";
const WORKTREE: &str = "/home/agent/work/example-repo/example-repo.tree-0";

/// 実行結果。
struct Run {
    stdout: String,
    stderr: String,
    code: i32,
}

impl Run {
    fn from(output: &Output) -> Checked<Run> {
        Ok(Run {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            code: output
                .status
                .code()
                .required_because("the process exits by itself")?,
        })
    }
}

/// 答えるhostを持つ1実行分の環境。
struct Host {
    home: TempHome,
    /// 案件を置く親directory。`add`はここをcurrent directoryとして実行する。
    base: PathBuf,
    bin: PathBuf,
    /// hostの答えを持つdirectory。
    fake: PathBuf,
}

impl Host {
    fn new() -> Checked<Host> {
        let home = temp_home()?;
        let base = home.path().join("Projects");
        let bin = home.path().join("bin");
        let fake = home.path().join("fake");
        for directory in [&base, &bin, &fake] {
            std::fs::create_dir_all(directory)
                .required_because("the fixture directory is created")?;
        }

        // 利用者だけが読める配置でconfigを置く。言語を宣言しておくと、非対話の実行が
        // promptを持ち出さずに済む。
        let configuration = home.path().join(".sbxm");
        std::fs::create_dir_all(&configuration)
            .required_because("the configuration directory is created")?;
        std::fs::set_permissions(&configuration, std::fs::Permissions::from_mode(0o700))
            .required_because("the configuration directory is private")?;
        let path = configuration.join("config.yaml");
        std::fs::write(&path, "version: 1\nlanguage: en\n")
            .required_because("the configuration is written")?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .required_because("the configuration is private")?;

        for program in ["git", "sbx", "docker", "ssh"] {
            install_fake_tool(&bin, program, HOST_TOOL)?;
        }
        let host = Host {
            home,
            base,
            bin,
            fake,
        };
        for answer in ["log", "sandboxes", "present", "worktrees"] {
            host.answer(answer, "")?;
        }
        host.answer("ssh-exit", "0")?;
        // `open`はintentが無い場合も観測のためにSandbox内部のgit identityと
        // credential helperを毎回確かめる。`registered()`が渡す値と揃えておく。
        host.answer("git-user-name", "Example User")?;
        host.answer("git-user-email", "user@example.com")?;
        host.answer(
            "git-credential-helper",
            "!f() { echo username=x; echo password=$GH_TOKEN; }; f",
        )?;
        Ok(host)
    }

    /// hostの答えを1件置く。
    fn answer(&self, name: &str, contents: &str) -> Checked<()> {
        std::fs::write(self.fake.join(name), contents)
            .required_because("the host answer is written")
    }

    /// hostが起動されたとおりの記録。
    fn invocations(&self) -> Checked<String> {
        std::fs::read_to_string(self.fake.join("log"))
            .required_because("the host recorded what it was asked")
    }

    fn run(&self, arguments: &[&str]) -> Checked<Run> {
        let output = Command::new(env!("CARGO_BIN_EXE_sbxm"))
            .args(arguments)
            .current_dir(&self.base)
            .env("HOME", self.home.path())
            // locale決定をtest環境のlocaleへ依存させない。
            .env("LC_ALL", "C")
            .env_remove("LC_MESSAGES")
            .env_remove("LANG")
            // 用意したhost toolだけを見せる。
            .env("PATH", &self.bin)
            .env("SBXM_FAKE", &self.fake)
            .env_remove("SBX_NO_TELEMETRY")
            // 色の有無で表示文字列が変わらないようにする。
            .env("NO_COLOR", "1")
            .env_remove("TERM")
            .output()
            .required_because("sbxm runs")?;
        Run::from(&output)
    }

    /// 終了をtest側で制御するため、sbxmを待たずに起動する。
    ///
    /// stdinはpipeとし、書き込み端をtestが持つ。sbxmが端末を引き渡した子は、このpipeを
    /// 入力として受け継ぐ。
    fn spawn(&self, arguments: &[&str]) -> Checked<Child> {
        Command::new(env!("CARGO_BIN_EXE_sbxm"))
            .args(arguments)
            .current_dir(&self.base)
            .env("HOME", self.home.path())
            .env("LC_ALL", "C")
            .env_remove("LC_MESSAGES")
            .env_remove("LANG")
            .env("PATH", &self.bin)
            .env("SBXM_FAKE", &self.fake)
            .env("NO_COLOR", "1")
            .env_remove("TERM")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .required_because("sbxm runs")
    }

    /// 案件を1件登録し、表示されたSandbox名を返す。
    ///
    /// `--detach`を使うのは、起点branchが登録の時点で決まる構成にするためである。
    fn registered(&self) -> Checked<String> {
        let run = self.run(&[
            "--lang",
            "en",
            "add",
            CLONE_URL,
            "--detach",
            "main",
            "--git-user-name",
            "Example User",
            "--git-user-email",
            "user@example.com",
        ])?;
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        shown_sandbox_name(&run.stdout)
    }

    /// 案件のproject root。
    fn project_root(&self) -> PathBuf {
        self.base.join("example-repo.project")
    }

    /// `sbxm open`が保持するsession leaseのpath。
    fn session_lease(&self) -> PathBuf {
        self.project_root().join(".sbxm/session.lock")
    }

    /// 別processのexclusive leaseが取れるかを、fileを削除せずに確かめる。
    fn exclusive_session_lease_available(&self) -> Checked<bool> {
        let path = self.session_lease();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .required_because("the session lease file exists")?;
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(error) => Err(Unmet::new(format!(
                "the session lease probe failed: {error}"
            ))),
        }
    }

    /// この案件のSandboxが動いていることにする。
    fn sandbox_is_running(&self, name: &str) -> Checked<()> {
        self.answer(
            "sandboxes",
            &format!("{name}\trunning\t{WORKSPACE_ROOT}/{name}\n"),
        )
    }

    /// managed worktreeがSandboxの中に揃っていることにする。
    fn worktree_is_present(&self) -> Checked<()> {
        self.answer(
            "present",
            &format!("{BARE_ROOT}\n{BARE_ROOT}/.git\n{WORKTREE}\n"),
        )?;
        self.answer("worktrees", &format!("{WORKTREE}\n"))
    }
}

/// 表示されたSandbox名。
///
/// 名前はsbxmが案件から導く値である。testが同じ導出を書き直すと、導出そのものを
/// 確かめられない。画面に現れた値をそのまま使う。
fn shown_sandbox_name(text: &str) -> Checked<String> {
    let start = text
        .find("sbxm-")
        .required_because("the result shows the sandbox name")?;
    Ok(text[start..]
        .chars()
        .take_while(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || *character == '-'
        })
        .collect())
}

/// 表の1列目が一致する行。
fn row<'a>(table: &'a str, item: &str) -> Checked<&'a str> {
    table
        .lines()
        .find(|line| line.split("  ").next().is_some_and(|cell| cell == item))
        .required_because("the row is printed")
}

/// 表の1行が持つ値。列の幅は表全体で決まるため、桁ではなく区切りで読む。
fn value<'a>(table: &'a str, item: &str) -> Checked<&'a str> {
    row(table, item)?
        .split("  ")
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .nth(1)
        .required_because("the row carries a value")
}

#[test]
fn add_reports_the_project_it_registered_and_the_clone_it_made() -> Checked {
    let host = Host::new()?;

    let run = host.run(&[
        "--lang",
        "en",
        "add",
        CLONE_URL,
        "--detach",
        "main",
        "--git-user-name",
        "Example User",
        "--git-user-email",
        "user@example.com",
    ])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains(PROJECT), "{}", run.stdout);
    assert!(
        run.stdout.contains("is now managed"),
        "the summary states what changed: {}",
        run.stdout
    );

    // 結果は、次に使う値をそのまま読める形で示す。
    let clone = host.project_root().join("example-repo");
    assert!(
        run.stdout.contains(&clone.display().to_string()),
        "{}",
        run.stdout
    );
    assert_eq!(value(&run.stdout, "Start branch")?, "main");
    assert_eq!(value(&run.stdout, "Project")?, PROJECT);
    assert_eq!(
        value(&run.stdout, "Sandbox")?,
        shown_sandbox_name(&run.stdout)?
    );

    // 述べたとおりのcloneがhost上にある。
    assert!(clone.join(".git").is_dir(), "the clone was made");
    assert!(
        host.home
            .path()
            .join(".sbxm")
            .join("registry.yaml")
            .is_file(),
        "the project is registered"
    );
    Ok(())
}

#[test]
fn a_working_directory_that_no_longer_exists_stops_add_before_it_registers_anything() -> Checked {
    let host = Host::new()?;
    let doomed = host.home.path().join("gone");
    std::fs::create_dir(&doomed).required_because("the fixture directory is created")?;

    // 新規登録の置き場所はcurrent directoryそのものである。そこが消えている実行は、
    // 置く先を1つも示せない。消えた瞬間を作るため、実行の直前に外させる。
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"cd "$0" && rmdir "$0" && exec "$@""#)
        .arg(&doomed)
        .arg(env!("CARGO_BIN_EXE_sbxm"))
        .args([
            "--lang",
            "en",
            "add",
            CLONE_URL,
            "--git-user-name",
            "Example User",
            "--git-user-email",
            "user@example.com",
        ])
        .env("HOME", host.home.path())
        .env("LC_ALL", "C")
        .env_remove("LC_MESSAGES")
        .env_remove("LANG")
        // 用意したhost toolを先に見せる。この拒否はhostへ触れる前に起こる。
        .env("PATH", format!("{}:/usr/bin:/bin", host.bin.display()))
        .env("SBXM_FAKE", &host.fake)
        .env("NO_COLOR", "1")
        .env_remove("TERM")
        .output()
        .required_because("sbxm runs")?;
    let run = Run::from(&output)?;

    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("working-directory-unusable"),
        "{}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert!(
        !host
            .home
            .path()
            .join(".sbxm")
            .join("registry.yaml")
            .exists(),
        "nothing is registered before the place to put it is known"
    );
    assert_eq!(
        host.invocations()?,
        "",
        "the refusal comes before any host tool is asked"
    );
    Ok(())
}

#[test]
fn ls_exits_with_zero_when_every_registered_project_is_settled() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    // 案件のSandboxはまだ無く、別のSandboxだけがhostにある。
    host.answer(
        "sandboxes",
        "sbxm-elsewhere\trunning\t/tmp/docker-sandboxes/sbxm-elsewhere\n",
    )?;

    let run = host.run(&["--lang", "en", "ls"])?;

    // 登録と成果物が一致していれば、Sandboxがまだ無くても一覧は成立している。
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let listed = row(&run.stdout, PROJECT)?;
    assert!(listed.contains(&sandbox), "{listed}");
    assert!(listed.contains("not-created"), "{listed}");
    // 管理案件の一覧は、workspaceを別列へ展開せずSTATEだけを示す。
    assert!(!listed.contains("not-applicable"), "{listed}");

    // 管理外のSandboxは、sbxmの管理状態ではなくruntimeが返した原値で並べる。
    let unmanaged = row(&run.stdout, "sbxm-elsewhere")?;
    assert!(unmanaged.contains("running"), "{unmanaged}");
    assert!(
        unmanaged.contains("/tmp/docker-sandboxes/sbxm-elsewhere"),
        "{unmanaged}"
    );
    Ok(())
}

#[test]
fn telemetry_override_is_limited_to_legacy_sbx_after_the_version_check() -> Checked {
    for (version, telemetry) in [("0.56.0", "1"), ("0.57.0", ""), ("1.0.0", "")] {
        let host = Host::new()?;
        // version確認には旧変数を渡さない。その後の起動は実際に受け取った変数を記録する。
        std::fs::write(
            host.bin.join("sbx.sh"),
            format!(
                r#"if [ "$*" = version ]; then
    [ -z "${{SBX_NO_TELEMETRY-}}" ] || exit 1
    echo 'sbx version v{version}'
    exit 0
fi
{HOST_TOOL}"#
            ),
        )
        .required_because("the selected sbx version responds")?;
        let run = host.run(&["--verbose", "--lang", "en", "ls"])?;
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        let seen = std::fs::read_to_string(host.fake.join("sbx-env"))
            .required_because("sbx recorded the environment it was given")?;
        assert!(!seen.is_empty(), "{}", host.invocations()?);
        for line in seen.lines() {
            assert_eq!(
                line,
                format!("SBX_NO_TELEMETRY={telemetry} DOCKER_SANDBOXES_DISABLE_UNLEASH=1"),
                "sbx {version}: {seen}"
            );
        }
    }
    Ok(())
}

#[test]
fn ls_shows_what_it_observed_and_still_fails_when_a_project_is_not_settled() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    // 登録したあとにproject rootが失われた案件。entryは残っている。
    std::fs::remove_dir_all(host.project_root()).required_because("the project root is removed")?;

    let run = host.run(&["--lang", "en", "ls"])?;

    // 復旧に必要なentryをすべて見せたうえで、1件でも整っていなければ失敗とする。
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let listed = row(&run.stdout, PROJECT)?;
    assert!(listed.contains(&sandbox), "{listed}");
    assert!(
        listed.contains("missing"),
        "the entry is kept rather than dropped: {listed}"
    );
    Ok(())
}

#[test]
fn ls_reports_open_blocked_for_a_stopped_sandbox_that_cannot_start() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    // recordはmount元のdirectoryを指しているが、hostにそのdirectoryは無い。workspace
    // rootの位置はsbxmが固定で持つため、testはそこへ作らず、無いことを前提として確かめる。
    host.answer(
        "sandboxes",
        &format!("{sandbox}\tstopped\t{WORKSPACE_ROOT}/{sandbox}\n"),
    )?;
    assert!(
        !PathBuf::from(WORKSPACE_ROOT).join(&sandbox).exists(),
        "the premise is that the host does not hold {WORKSPACE_ROOT}/{sandbox}"
    );

    let run = host.run(&["--lang", "en", "ls"])?;

    // openをそのまま進められない結論だけをSTATEへまとめる。
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let listed = row(&run.stdout, PROJECT)?;
    assert!(listed.contains("open-blocked"), "{listed}");
    assert!(!listed.contains("stopped"), "{listed}");
    assert!(!listed.contains("missing"), "{listed}");
    Ok(())
}

#[test]
fn repair_does_not_treat_a_running_sandbox_as_intact_when_its_workspace_is_gone() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    // runningのまま、mount元のdirectoryだけがhostから消えている。live mountにより
    // 中を見るcommandには応じるため、その事実だけではno-op成功にしてよいことに
    // ならない。`WORKSPACE_ROOT`はsbxmが固定で使う共有pathであり、testから隔離
    // できないため、ここでは作らずhostが実際には持っていないことを前提とする。
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;
    assert!(
        !PathBuf::from(WORKSPACE_ROOT).join(&sandbox).exists(),
        "the premise is that the host does not hold {WORKSPACE_ROOT}/{sandbox}"
    );

    let run = host.run(&["--lang", "en", "repair", PROJECT])?;

    assert_ne!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        !run.stdout.contains("needs no repair"),
        "the host does not hold the workspace, so this is not a no-op: {}",
        run.stdout
    );
    Ok(())
}

#[test]
fn open_reports_an_unreadable_configuration_before_asking_the_host_anything() -> Checked {
    let host = Host::new()?;
    // configを、有効なfileではなくdirectoryへ差し替える。`context.settings()`だけを
    // 壊す、登録や選択より前にある実行最初の関門である。
    let config_file = host.home.path().join(".sbxm").join("config.yaml");
    std::fs::remove_file(&config_file).required_because("the valid configuration is removed")?;
    std::fs::create_dir(&config_file)
        .required_because("the configuration path is replaced with a directory")?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    assert_ne!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("config-unreadable"), "{}", run.stderr);
    assert_eq!(
        host.invocations()?,
        "",
        "the refusal comes before any host tool is asked"
    );
    Ok(())
}

#[test]
fn open_refuses_a_project_that_was_never_registered() -> Checked {
    let host = Host::new()?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    assert_ne!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("project-not-managed"), "{}", run.stderr);
    assert_eq!(
        host.invocations()?,
        "sbx ls --json\n",
        "only authentication is checked before the target is known to be managed"
    );
    Ok(())
}

#[test]
fn open_names_the_sandbox_and_its_worktrees_before_it_hands_over_the_terminal() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    // 接続先はterminalを引き渡す前に見せる。結果ではなく実行中のfeedbackなのでstderrへ出す。
    assert!(
        run.stderr
            .contains(&format!("Connecting to {sandbox} for {PROJECT}")),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains(WORKTREE), "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{}", run.stdout);

    // 引き渡した先は、案件のSandboxのSSH hostである。
    let asked = host.invocations()?;
    assert!(
        asked.contains(&format!(
            "ssh -t {sandbox}.sbx cd '/home/agent/work/example-repo' && exec \"${{SHELL:-/bin/sh}}\" -l\n"
        )),
        "{asked}"
    );
    Ok(())
}

/// traceの合計行が数えた外部commandの回数。
fn counted_commands(total: &str) -> Checked<usize> {
    total
        .split_whitespace()
        .nth(1)
        .and_then(|count| count.parse().ok())
        .required_because("the total names how many external commands ran")
}

/// `--verbose`の`open`は、端末を渡す前にそこまでの合計を並べる。sessionは外部commandに
/// 数えず、それを含む工程も作らない。
#[test]
fn verbose_open_shows_the_total_before_the_session_and_counts_the_session_apart() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;

    let run = host.run(&["--lang", "en", "--verbose", "open", PROJECT])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let lines: Vec<&str> = run.stderr.lines().collect();
    let handed = lines
        .iter()
        .position(|line| line.starts_with("run     ssh -t "))
        .required_because("the handed over session is traced")?;
    let before = lines[handed - 1];
    assert!(before.starts_with("total   "), "{}", run.stderr);
    // 渡した端末とのあいだには、sbxmがいつも置く境界の空行だけが入る。
    assert_eq!(lines[handed + 1], "", "{}", run.stderr);
    assert!(
        lines[handed + 2].starts_with("session ssh -t "),
        "{}",
        run.stderr
    );
    let last = lines
        .last()
        .copied()
        .required_because("the trace ends with the whole total")?;
    assert!(last.starts_with("total   "), "{}", run.stderr);

    // 合計が数えた回数は、`done`と`failed`の行の数であり、sessionを含まない。
    let ended = |range: &[&str]| {
        range
            .iter()
            .filter(|line| line.starts_with("done    ") || line.starts_with("failed  "))
            .count()
    };
    assert_eq!(
        counted_commands(before)?,
        ended(&lines[..handed]),
        "{}",
        run.stderr
    );
    assert_eq!(counted_commands(last)?, ended(&lines), "{}", run.stderr);
    Ok(())
}

#[test]
fn a_successful_ssh_session_releases_the_lease_when_the_command_exits() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        host.exclusive_session_lease_available()?,
        "the successful SSH child releases the session lease"
    );
    Ok(())
}

#[test]
fn open_can_start_in_a_selected_worktree() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;

    let run = host.run(&["--lang", "en", "open", PROJECT, "-i", "0"])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let asked = host.invocations()?;
    assert!(
        asked.contains(&format!(
            "ssh -t {sandbox}.sbx cd '{WORKTREE}' && exec \"${{SHELL:-/bin/sh}}\" -l\n"
        )),
        "{asked}"
    );
    Ok(())
}

#[test]
fn open_warns_and_uses_the_repository_root_for_a_missing_worktree_index() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;

    let run = host.run(&["--lang", "en", "open", PROJECT, "-i", "1"])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr
            .contains("Managed worktree 1 was not found; opening the repository root instead."),
        "{}",
        run.stderr
    );
    let asked = host.invocations()?;
    assert!(
        asked.contains(&format!(
            "ssh -t {sandbox}.sbx cd '/home/agent/work/example-repo' && exec \"${{SHELL:-/bin/sh}}\" -l\n"
        )),
        "{asked}"
    );
    Ok(())
}

#[test]
fn a_connection_that_ends_in_failure_is_reported_without_taking_back_what_was_shown() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;
    host.answer("ssh-exit", "3")?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    // SSHの非zeroは理由を推測せず、外部commandの失敗として報告する。
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("external-command-failed"),
        "{}",
        run.stderr
    );
    // 失敗しても、引き渡す前に見せた接続先は残る。
    assert!(
        run.stderr
            .contains(&format!("Connecting to {sandbox} for {PROJECT}")),
        "{}",
        run.stderr
    );
    assert!(
        host.exclusive_session_lease_available()?,
        "a non-zero SSH child releases the session lease"
    );
    Ok(())
}

#[test]
fn an_ssh_session_ended_by_signal_releases_the_lease() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;
    host.answer("ssh-exit", "signal")?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("external-command-failed"),
        "{}",
        run.stderr
    );
    assert!(
        host.exclusive_session_lease_available()?,
        "a signal-ended SSH child releases the session lease"
    );
    Ok(())
}

#[test]
fn terminating_the_sbxm_process_releases_the_lease_without_deleting_the_file() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    host.worktree_is_present()?;
    host.answer("ssh-exit", "hold")?;

    let mut child = host.spawn(&["--lang", "en", "open", PROJECT])?;
    // fake SSHは、この書き込み端が閉じるまで終わらない。`wait`は子のstdinを閉じてから待つ
    // ため、先に取り出して持っておく。
    let release = child
        .stdin
        .take()
        .required_because("sbxm reads its input from the test")?;
    let started = host.fake.join("ssh-started");
    wait_until("the fake SSH to start", || {
        if started.exists() {
            return Ok(Some(()));
        }
        match child.try_wait().required_because("sbxm can be checked")? {
            None => Ok(None),
            Some(status) => Err(Unmet::new(format!(
                "sbxm ended before the fake SSH started: {status}"
            ))),
        }
    })?;
    assert!(
        !host.exclusive_session_lease_available()?,
        "the running SSH child holds the session lease"
    );

    child.kill().required_because("terminate sbxm")?;
    let status = child
        .wait()
        .required_because("the sbxm process is reaped")?;
    assert!(!status.success(), "the process was terminated by the test");

    // sbxm processが消えたあと、入力を閉じて孤立したfake SSHを終わらせる。lease file自体は
    // 触らない。
    drop(release);
    let finished = host.fake.join("ssh-finished");
    wait_until("the orphaned fake SSH to finish", || {
        Ok(finished.exists().then_some(()))
    })?;
    assert!(
        host.exclusive_session_lease_available()?,
        "the OS releases the session lease when sbxm exits"
    );
    Ok(())
}

#[test]
fn open_recreates_a_missing_managed_worktree_before_connecting() -> Checked {
    let host = Host::new()?;
    let sandbox = host.registered()?;
    host.sandbox_is_running(&sandbox)?;
    // Sandboxはあるが、宣言されたworktreeが1本も無い。
    host.answer("present", &format!("{BARE_ROOT}\n{BARE_ROOT}/.git\n"))?;
    host.answer("worktrees", "")?;

    let run = host.run(&["--lang", "en", "open", PROJECT])?;

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("Creating the managed worktrees"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains(WORKTREE), "{}", run.stderr);
    let asked = host.invocations()?;
    let created = asked
        .find(&format!("worktree add --detach {WORKTREE}"))
        .required_because("the missing worktree is recreated")?;
    let connected = asked
        .find(&format!("ssh -t {sandbox}.sbx"))
        .required_because("the terminal is handed over after recovery")?;
    assert!(created < connected, "{asked}");
    Ok(())
}
