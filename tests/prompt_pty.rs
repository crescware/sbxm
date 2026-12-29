//! 端末がなければ確かめられないpromptの契約。
//!
//! promptは自分で端末を組み立て、TTYでない実行では打鍵を読まない。端末を持たない
//! processから呼ぶと`read_key`は常に同じ値を返し、確定も取り消しも起こらない。
//! よってここではPTYを開き、その両端をsbxmのstdin・stdout・stderrへ渡して、実際の
//! byteを打鍵として書き込む。
//!
//! 検査するのは端末が受け取ったescape sequenceではなく、打鍵の結果である。どの言語で
//! 続きを訊いたか、何が保存されたか、取り消しが何も残さなかったか、を見る。
//!
//! testは止まらないことを優先する。打鍵はpromptを終わらせる分だけ必ず先に書き込み、
//! 画面も終了も`wait_until`で待ち、上限を置く。上限に達した実行も途中で失敗した実行も、
//! 子processを終わらせてから失敗とする。Ctrl-Cは打鍵として送らない。端末crateはこれを
//! 自分自身へのSIGINTへ変えるため、子processがsignalで終わり、exit codeもcoverageも
//! 残らない。

mod fake_tool;
mod outcome;
mod temp_home;
mod wait_until;

use fake_tool::install_fake_tool;
use outcome::{Checked, Required, Unmet};
use temp_home::{TempHome, temp_home};
use wait_until::wait_until;

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use rustix::fs::{Mode, OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{OptionalActions, Winsize, tcgetattr, tcsetattr, tcsetwinsize};

/// 端末が送るbyteとしての打鍵。
const ARROW_DOWN: &str = "\u{1b}[B";
const ESCAPE: &str = "\u{1b}";
const BACKSPACE: &str = "\u{7f}";
const TAB: &str = "\t";
const ENTER: &str = "\n";
const SPACE: &str = " ";

/// 端末の大きさ。値を固定して、折り返しと一覧の高さを実行環境から切り離す。
const ROWS: u16 = 40;
const COLUMNS: u16 = 120;

/// PTYの上で動く1実行。
struct Session {
    /// 打鍵を書き込む側。
    keyboard: File,
    /// 端末へ現れたbyteを読む側。`keyboard`と同じ親側であり、待たずに読む。
    screen: File,
    child: Child,
    seen: String,
}

/// 終わった実行。
struct Ended {
    lines: Vec<String>,
    code: i32,
}

impl Ended {
    /// 端末に現れた文字列。
    fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// 末尾がその文字列と一致する行の数。
    fn lines_ending_with(&self, tail: &str) -> usize {
        self.lines
            .iter()
            .filter(|line| line.trim().ends_with(tail))
            .count()
    }
}

impl Session {
    /// PTYを1つ開き、その端末側をsbxmの3 streamとして実行を始める。
    ///
    /// 両端をCLOEXECにする。testは並行に走り、別のtestの子processがこの端末側を受け継ぐと、
    /// sbxmが終わってもその子processが終わるまで端末は閉じたことにならない。親側は
    /// openptの引数では指定しない。`posix_openpt`はCLOEXECを受け取らず、rustixが引数として
    /// 通すのはLinuxとFreeBSDとNetBSDだけである。開いてからfcntlで立てる。
    fn start(home: &Path, cwd: &Path, path: &Path, arguments: &[&str]) -> Checked<Session> {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
            .required_because("a pseudo terminal is available")?;
        fcntl_setfd(&controller, FdFlags::CLOEXEC)
            .required_because("the controller is not inherited")?;
        grantpt(&controller).required_because("the terminal side is usable")?;
        unlockpt(&controller).required_because("the terminal side is unlocked")?;
        let name = ptsname(&controller, Vec::new()).required_because("the terminal has a name")?;
        // 制御端末として奪わない。testを動かしているprocessのsessionへ結び付けない。
        let terminal = File::from(
            rustix::fs::open(
                &name,
                OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .required_because("the terminal side opens")?,
        );

        // 端末側をrawにする。echoと行編集は端末の機能であり、promptが読む打鍵では
        // ない。残したままだと、書き込んだbyteが読む前に加工される。
        let mut settings = tcgetattr(&terminal).required_because("the terminal settings")?;
        settings.make_raw();
        tcsetattr(&terminal, OptionalActions::Now, &settings)
            .required_because("the terminal takes the settings")?;
        tcsetwinsize(
            &controller,
            Winsize {
                ws_row: ROWS,
                ws_col: COLUMNS,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .required_because("the terminal takes its size")?;

        let child = Command::new(env!("CARGO_BIN_EXE_sbxm"))
            .args(arguments)
            .current_dir(cwd)
            .env("HOME", home)
            // locale決定をtest環境のlocaleへ依存させない。
            .env("LC_ALL", "C")
            .env_remove("LC_MESSAGES")
            .env_remove("LANG")
            // 用意したhost toolだけを見せる。
            .env("PATH", path)
            // 色の有無で表示文字列が変わらないようにする。
            .env("NO_COLOR", "1")
            .env_remove("TERM")
            .stdin(Stdio::from(
                terminal
                    .try_clone()
                    .required_because("the terminal is the input")?,
            ))
            .stdout(Stdio::from(
                terminal
                    .try_clone()
                    .required_because("the terminal is the output")?,
            ))
            .stderr(Stdio::from(
                terminal
                    .try_clone()
                    .required_because("the terminal is the diagnostics stream")?,
            ))
            .spawn()
            .required_because("sbxm runs")?;
        // 端末側を親が持ち続けると、子が終わっても読み取りが終わらない。
        drop(terminal);

        // 読み取りは待たずに戻す。待つのは`wait_until`であり、読み取りそのものではない。
        // 打鍵も同じ親側へ書くため待たずに書くが、1度に書くのはPTYの入力bufferより十分に
        // 短い。
        let screen = File::from(controller);
        let flags = fcntl_getfl(&screen).required_because("the controller flags are readable")?;
        fcntl_setfl(&screen, flags | OFlags::NONBLOCK)
            .required_because("the controller does not block")?;
        let keyboard = screen
            .try_clone()
            .required_because("the same terminal takes the keystrokes")?;

        Ok(Session {
            keyboard,
            screen,
            child,
            seen: String::new(),
        })
    }

    /// 打鍵を端末へ書き込む。
    fn press(&mut self, keys: &str) -> Checked<()> {
        self.keyboard
            .write_all(keys.as_bytes())
            .required_because("the keystrokes reach the terminal")?;
        self.keyboard
            .flush()
            .required_because("the keystrokes are not held back")
    }

    /// その文字列が端末へ現れるまで読む。
    ///
    /// 答えがpromptの表示に依る場合だけ使う。現れないまま子processが終われば、
    /// 待ち続けずに失敗として返す。
    fn wait_for(&mut self, shown: &str) -> Checked<()> {
        let Session { screen, seen, .. } = self;
        wait_until(&format!("{shown:?} to appear"), || {
            if visible(seen).join("\n").contains(shown) {
                return Ok(Some(()));
            }
            match read_now(screen) {
                Screen::Said(chunk) => {
                    seen.push_str(&String::from_utf8_lossy(&chunk));
                    Ok(None)
                }
                Screen::Quiet => Ok(None),
                Screen::Gone => Err(Unmet::new(format!(
                    "the run ended before {shown:?} appeared"
                ))),
            }
        })
    }

    /// 実行が終わるまで読み、終了codeとともに返す。
    ///
    /// 端末が閉じるまで読み切ってから、終了を待つ。
    fn finish(mut self) -> Checked<Ended> {
        let Session {
            screen,
            seen,
            child,
            ..
        } = &mut self;
        wait_until("the terminal to close", || match read_now(screen) {
            Screen::Said(chunk) => {
                seen.push_str(&String::from_utf8_lossy(&chunk));
                Ok(None)
            }
            Screen::Quiet => Ok(None),
            Screen::Gone => Ok(Some(())),
        })?;
        let status = wait_until("sbxm to end", || {
            child.try_wait().required_because("the process is reaped")
        })?;
        Ok(Ended {
            lines: visible(seen),
            code: status
                .code()
                .required_because("the process exits by itself")?,
        })
    }
}

impl Drop for Session {
    /// 途中で失敗した実行も、子processを残さない。
    ///
    /// 終わりを見届けた子へは何も送らない。刈り取った子への`kill`は、signalを送らずに戻る。
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 端末に届いたbyteを、待たずに1度だけ読んだ結果。
enum Screen {
    /// 届いたbyte。
    Said(Vec<u8>),
    /// まだ何も届いていない。
    Quiet,
    /// 端末側がすべて閉じた。
    Gone,
}

/// 端末に届いたbyteを、待たずに1度だけ読む。
///
/// 端末側がすべて閉じると、Linuxは残りを読ませたあとEIOで答える。`0`で答えるplatformも
/// ありうるため、`0`も、待てば読めるのではない失敗も、閉じたこととして扱う。
fn read_now(screen: &mut File) -> Screen {
    let mut chunk = [0u8; 4096];
    match screen.read(&mut chunk) {
        Ok(0) => Screen::Gone,
        Ok(size) => Screen::Said(chunk[..size].to_vec()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) =>
        {
            Screen::Quiet
        }
        Err(_) => Screen::Gone,
    }
}

/// 端末が画面へ反映するcontrol sequenceを落とし、残る文字を行へ分ける。
///
/// 何をどう消したかは端末crateの実装である。期待値として書き直さず、promptが残した
/// 文字だけを読む。
fn visible(raw: &str) -> Vec<String> {
    let mut shown = String::new();
    let mut characters = raw.chars();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            shown.push(character);
            continue;
        }
        if characters.next() == Some('[') {
            for tail in characters.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&tail) {
                    break;
                }
            }
        }
    }
    shown
        .split(['\r', '\n'])
        .map(|line| line.trim_end().to_string())
        .collect()
}

/// 案件を置く親directory。
fn projects(home: &Path) -> Checked<PathBuf> {
    let base = home.join("Projects");
    std::fs::create_dir_all(&base).required_because("the fixture directory is created")?;
    Ok(base)
}

/// 利用者だけが読める配置でconfigを置く。
fn write_config(home: &Path, language: &str) -> Checked {
    let dir = home.join(".sbxm");
    std::fs::create_dir_all(&dir).required_because("the configuration directory is created")?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .required_because("the configuration directory is private")?;
    let path = dir.join("config.yaml");
    std::fs::write(&path, format!("version: 1\nlanguage: {language}\n"))
        .required_because("the configuration is written")?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .required_because("the configuration is private")
}

fn read_config(home: &Path) -> Checked<String> {
    std::fs::read_to_string(home.join(".sbxm").join("config.yaml"))
        .required_because("the configuration sbxm wrote is readable")
}

/// hostのGit identityだけに答える`git`を置いたPATHを返す。
///
/// hostの値はpromptへ置く候補にしかならない。cloneには答えないため、実行はcloneで止まる。
fn host_tools(home: &Path) -> Checked<PathBuf> {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).required_because("the fake bin directory is created")?;
    install_fake_tool(
        &bin,
        "git",
        "case \"$1 $2 $3 $4\" in\n\
         \"config --global --get-all user.name\") echo 'Example User'; exit 0;;\n\
         \"config --global --get-all user.email\") echo 'user@example.com'; exit 0;;\n\
         esac\n\
         exit 1\n",
    )?;
    Ok(bin)
}

/// Sandboxが1つも無いhostとして答える`sbx`を足す。
fn without_sandboxes(bin: &Path) -> Checked<()> {
    install_fake_tool(
        bin,
        "sbx",
        "case \"$1 $2\" in\n\
         \"ls --json\") echo '[]'; exit 0;;\n\
         \"secret ls\") echo '{\"custom_secrets\":[]}'; exit 0;;\n\
         esac\n\
         exit 1\n",
    )
}

/// Docker Engineの疎通の確認にだけ答える`docker`を置く。
fn with_docker_engine(bin: &Path) -> Checked<()> {
    install_fake_tool(
        bin,
        "docker",
        r#"if [ "$*" = "version --format {{.Server.Version}}" ]; then
    printf '27.0.3\n'
    exit 0
fi
printf 'docker is not available to this test\n' >&2
exit 1
"#,
    )
}

/// global scopeにGitHub custom secretが1件あるhostとして答える`sbx`を足す。
fn with_global_github_secret(bin: &Path) -> Checked<()> {
    install_fake_tool(
        bin,
        "sbx",
        "case \"$1 $2\" in\n\
         \"ls --json\") echo '[]'; exit 0;;\n\
         \"secret ls\")\n\
           echo '{\"custom_secrets\":[{\"scope\":\"(global)\",\"targets\":[\"github.com\",\"**.github.com\",\"**.githubusercontent.com\",\"ghcr.io\"],\"env\":\"GH_TOKEN\",\"placeholder\":\"sbx-cs-example\"}]}'\n\
           exit 0;;\n\
         esac\n\
         exit 1\n",
    )
}

/// 案件を1件登録したHOMEを作る。
///
/// `add`はcloneで止まるが、登録そのものは終わっている。端末を要さないため、
/// 打鍵ではなく宣言で名義を渡す。
fn home_with_project() -> Checked<(TempHome, PathBuf, PathBuf)> {
    let home = temp_home()?;
    let base = projects(home.path())?;
    let bin = host_tools(home.path())?;
    write_config(home.path(), "en")?;
    register(&home, &base, &bin, "git@github.com:owner/repo.git")?;
    Ok((home, base, bin))
}

/// 案件を2件登録したHOMEを作る。絞り込みが一方だけを残すことを確かめるために使う。
fn home_with_two_projects() -> Checked<(TempHome, PathBuf, PathBuf)> {
    let (home, base, bin) = home_with_project()?;
    register(&home, &base, &bin, "git@github.com:other/tools.git")?;
    Ok((home, base, bin))
}

/// 1案件を登録する。cloneで止まるが、登録そのものは終わっている。
fn register(home: &TempHome, base: &Path, bin: &Path, url: &str) -> Checked {
    let status = Command::new(env!("CARGO_BIN_EXE_sbxm"))
        .args([
            "add",
            url,
            "--git-user-name",
            "Example User",
            "--git-user-email",
            "user@example.com",
        ])
        .current_dir(base)
        .env("HOME", home.path())
        .env("LC_ALL", "C")
        .env_remove("LC_MESSAGES")
        .env_remove("LANG")
        .env("PATH", bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .required_because("sbxm runs")?;
    assert_eq!(
        status.code(),
        Some(1),
        "the fixture registers the project and stops at the clone"
    );
    Ok(())
}

#[test]
fn the_language_chosen_at_the_prompt_decides_what_the_next_prompt_speaks() -> Checked {
    let home = temp_home()?;
    let base = projects(home.path())?;
    let bin = host_tools(home.path())?;

    let mut session = Session::start(
        home.path(),
        &base,
        &bin,
        &["add", "git@github.com:Example-Org/Example-Repo.git"],
    )?;
    // 言語: 推測した先頭から1つ下へ動かして確定する。
    session.press(ARROW_DOWN)?;
    session.press(ENTER)?;
    // 名前: 候補の末尾を消して打ち直す。行編集を求める打鍵は受け付けない。
    session.press(&BACKSPACE.repeat(4))?;
    session.press(TAB)?;
    session.press("Tester")?;
    session.press(ENTER)?;
    // mail address: 候補のまま確定する。
    session.press(ENTER)?;
    let ended = session.finish()?;

    let configured = read_config(home.path())?;
    assert!(configured.contains("language: ja"), "{configured}");
    // backspaceは候補の末尾を消し、打ち直した文字が名義になる。
    assert!(configured.contains("Example Tester"), "{configured}");
    assert!(configured.contains("user@example.com"), "{configured}");

    // 選んだ言語で残りを訊く。promptを作った時点の言語では訊かない。
    assert!(
        ended
            .text()
            .contains("この案件のcommitに使う名前を入力してください"),
        "{}",
        ended.text()
    );
    // 答えは一行の結果として一度だけ残る。promptと答えを一行へ潰さない。
    assert_eq!(
        ended.lines_ending_with("Selected 日本語 / Japanese"),
        1,
        "{}",
        ended.text()
    );
    // 名義が決まったため、実行は登録まで進んでcloneで止まる。
    assert_eq!(ended.code, 1, "{}", ended.text());
    assert!(
        base.join("example-repo.project")
            .join(".sbxm")
            .join("project.yaml")
            .is_file(),
        "the run went past both prompts: {}",
        ended.text()
    );
    Ok(())
}

#[test]
fn escape_at_the_language_prompt_saves_nothing_and_ends_as_a_cancel() -> Checked {
    let home = temp_home()?;
    let base = projects(home.path())?;
    let bin = host_tools(home.path())?;

    let mut session = Session::start(
        home.path(),
        &base,
        &bin,
        &["add", "git@github.com:Example-Org/Example-Repo.git"],
    )?;
    session.press(ESCAPE)?;
    let ended = session.finish()?;

    assert_eq!(ended.code, 130, "{}", ended.text());
    assert!(
        !home.path().join(".sbxm").join("config.yaml").exists(),
        "a cancelled prompt chooses no language"
    );
    assert!(
        !base.join("example-repo.project").exists(),
        "a cancelled prompt registers nothing"
    );
    assert_eq!(
        ended.lines_ending_with("Selected English"),
        0,
        "a cancel leaves no answer behind: {}",
        ended.text()
    );
    Ok(())
}

#[test]
fn escape_at_the_identity_prompt_keeps_the_language_and_registers_nothing() -> Checked {
    let home = temp_home()?;
    let base = projects(home.path())?;
    let bin = host_tools(home.path())?;

    let mut session = Session::start(
        home.path(),
        &base,
        &bin,
        &["add", "git@github.com:Example-Org/Example-Repo.git"],
    )?;
    // 言語は推測したまま確定し、名義のpromptを取り消す。
    session.press(ENTER)?;
    session.press(ESCAPE)?;
    let ended = session.finish()?;

    assert_eq!(ended.code, 130, "{}", ended.text());
    // 言語の保存はproject mutationではない。名義を取り消してもrollbackしない。
    let configured = read_config(home.path())?;
    assert!(configured.contains("language: en"), "{configured}");
    assert!(
        !configured.contains("user_name"),
        "a cancelled identity is not saved: {configured}"
    );
    assert!(
        !base.join("example-repo.project").exists(),
        "a cancelled identity registers nothing"
    );
    Ok(())
}

#[test]
fn a_multiple_selection_takes_nothing_until_the_space_key_marks_it() -> Checked {
    let (home, base, bin) = home_with_project()?;
    without_sandboxes(&bin)?;

    let mut session = Session::start(home.path(), &base, &bin, &["stop"])?;
    // 未選択のまま確定しようとしても、promptは終わらない。
    session.press(ENTER)?;
    session.press(SPACE)?;
    session.press(ENTER)?;
    let ended = session.finish()?;

    assert!(
        ended.text().contains("Select at least one"),
        "an empty confirmation is explained rather than accepted: {}",
        ended.text()
    );
    assert_eq!(
        ended.lines_ending_with("Selected owner/repo"),
        1,
        "{}",
        ended.text()
    );
    // 認証と選択を通過し、Sandboxが無い案件の停止は何も変えず成功する。
    assert_eq!(ended.code, 0, "{}", ended.text());
    Ok(())
}

#[test]
fn guide_selects_the_topic_then_the_project_before_showing_the_steps() -> Checked {
    let (home, base, bin) = home_with_project()?;
    with_global_github_secret(&bin)?;

    let mut session = Session::start(home.path(), &base, &bin, &["guide"])?;
    session.wait_for("What do you need guidance for?")?;
    session.press(ENTER)?;
    session.wait_for("Which project is this guidance for?")?;
    session.press(ENTER)?;
    let ended = session.finish()?;
    let text = ended.text();

    assert_eq!(ended.code, 0, "{text}");
    let topic_at = text
        .find("What do you need guidance for?")
        .required_because("the topic prompt is shown")?;
    let project_at = text
        .find("Which project is this guidance for?")
        .required_because("the project prompt is shown")?;
    let guidance_at = text
        .find("GitHub credential rotation guidance for owner/repo")
        .required_because("the selected guide is shown")?;
    assert!(topic_at < project_at && project_at < guidance_at, "{text}");
    assert!(
        text.contains(
            "sbx secret set-custom --host 'github.com' --host '**.github.com' --host '**.githubusercontent.com' --host 'ghcr.io' --placeholder sbx-cs-example --env GH_TOKEN --value <token>"
        ),
        "{text}"
    );
    assert!(
        !text.contains("ghp_example"),
        "the credential value never reaches the guide output: {text}"
    );
    Ok(())
}

#[test]
fn missing_login_is_reported_without_waiting_for_a_project_selection() -> Checked {
    let (home, base, bin) = home_with_project()?;
    install_fake_tool(
        &bin,
        "sbx",
        "printf '%s\\n' 'ERROR: list sandboxes: list local runtimes: list runtimes: request failed: 401 Unauthorized: user is not authenticated to Docker: secret not found' >&2\n\
         printf '%s\\n' 'no valid user session found, please sign in to Docker to proceed' >&2\n\
         printf '\\nSign in with: sbx login\\n' >&2\n\
         exit 1\n",
    )?;
    for args in [
        vec!["open"],
        vec!["open", "--index", "0"],
        vec!["apply", "--files"],
        vec!["repair"],
        vec!["rebuild"],
        vec!["stop"],
        vec!["destroy"],
        vec!["ls"],
        vec!["status"],
        vec!["guide"],
    ] {
        // 入力を1文字も送らない。未loginを検出したcommandはpromptで待たず終了する。
        let ended = Session::start(home.path(), &base, &bin, &args)?.finish()?;
        let text = ended.text();
        assert_eq!(ended.code, 1, "{args:?}: {text}");
        assert!(text.contains("sbx-login-missing"), "{args:?}: {text}");
        assert!(text.contains("sbx login"), "{args:?}: {text}");
        assert!(
            !text.contains("external-command-failed"),
            "{args:?}: {text}"
        );
        assert!(
            !text.contains("owner/repo"),
            "{args:?}: no project prompt: {text}"
        );
    }
    Ok(())
}

#[test]
fn an_answer_that_names_nothing_destroys_nothing_even_after_being_asked_again() -> Checked {
    let (home, base, bin) = home_with_project()?;
    without_sandboxes(&bin)?;

    let mut session = Session::start(home.path(), &base, &bin, &["destroy", "owner/repo"])?;
    // 確認は空欄で始まる。消すものが無い打鍵は何も消さない。
    session.press(BACKSPACE)?;
    session.press("not-the-project")?;
    session.press(ENTER)?;
    // 打ち間違いは計画からのやり直しではなく、同じ計画のまま訊き直す。
    session.wait_for("That is not owner/repo")?;
    session.press("still-not-the-project")?;
    session.press(ENTER)?;
    session.press("nor-this")?;
    session.press(ENTER)?;
    let ended = session.finish()?;

    assert_eq!(ended.code, 1, "{}", ended.text());
    assert!(!ended.text().contains("sbxm add"), "{}", ended.text());
    assert!(
        ended.text().contains("protection-not-confirmed"),
        "{}",
        ended.text()
    );
    assert!(
        base.join("repo.project")
            .join(".sbxm")
            .join("project.yaml")
            .is_file(),
        "a near miss removes nothing"
    );
    Ok(())
}

#[test]
fn a_mistyped_answer_can_be_typed_again_without_starting_over() -> Checked {
    let (home, base, bin) = home_with_project()?;
    without_sandboxes(&bin)?;

    let mut session = Session::start(home.path(), &base, &bin, &["destroy", "owner/repo"])?;
    session.wait_for("Type owner/repo to confirm the deletion")?;
    session.press("owner/rep")?;
    session.press(ENTER)?;
    session.wait_for("That is not owner/repo")?;
    session.press("owner/repo")?;
    session.press(ENTER)?;
    let ended = session.finish()?;

    assert_eq!(ended.code, 0, "{}", ended.text());
    assert!(
        !base
            .join("repo.project")
            .join(".sbxm")
            .join("project.yaml")
            .exists(),
        "the answer typed after the miss is the one that counts"
    );
    Ok(())
}

#[test]
fn the_project_id_typed_at_the_prompt_is_what_destroys_the_project() -> Checked {
    let (home, base, bin) = home_with_project()?;
    without_sandboxes(&bin)?;

    let mut session = Session::start(home.path(), &base, &bin, &["destroy", "owner/repo"])?;
    // 確認が開いている間は再登録commandを見せず、成功後にだけ案内する。
    session.wait_for("Type owner/repo to confirm the deletion")?;
    assert!(!session.seen.contains("sbxm add"), "{}", session.seen);
    session.press("owner/repo")?;
    session.press(ENTER)?;
    let ended = session.finish()?;

    assert_eq!(ended.code, 0, "{}", ended.text());
    assert_eq!(
        ended.lines_ending_with("sbxm add git@github.com:owner/repo.git --worktrees 1"),
        1,
        "{}",
        ended.text()
    );
    assert!(
        !base
            .join("repo.project")
            .join(".sbxm")
            .join("project.yaml")
            .exists(),
        "an answer that names the project removes the managed state"
    );
    let registry = std::fs::read_to_string(home.path().join(".sbxm").join("registry.yaml"))
        .required_because("the registry is readable")?;
    assert!(
        !registry.contains("owner/repo"),
        "the entry is gone: {registry}"
    );
    Ok(())
}

#[test]
fn a_missing_project_directory_is_called_out_before_unregistering() -> Checked {
    let (home, base, bin) = home_with_project()?;
    without_sandboxes(&bin)?;
    let root = base.join("repo.project");
    std::fs::remove_dir_all(&root).required_because("simulate a missing project directory")?;
    let registry = home.path().join(".sbxm").join("registry.yaml");
    let saved = std::fs::read_to_string(&registry).required_because("read the registration")?;

    let args = ["destroy", "owner/repo"];
    let mut session = Session::start(home.path(), &base, &bin, &args)?;
    session.wait_for("The project directory was not found at its registered path")?;
    session.wait_for("Type owner/repo to remove the registration anyway")?;
    assert!(session.seen.contains("repo.project"), "{}", session.seen);
    session.press(ESCAPE)?;
    assert_eq!(session.finish()?.code, 130);
    assert_eq!(
        std::fs::read_to_string(&registry)
            .required_because("read the registration after canceling")?,
        saved
    );
    assert!(!root.exists());

    let mut session = Session::start(home.path(), &base, &bin, &args)?;
    session.wait_for("Type owner/repo to remove the registration anyway")?;
    session.press("owner/repo")?;
    session.press(ENTER)?;
    let ended = session.finish()?;
    assert_eq!(ended.code, 0, "{}", ended.text());
    assert!(
        !std::fs::read_to_string(&registry)
            .required_because("read the registry after confirming")?
            .contains("owner/repo")
    );
    assert!(!root.exists());
    register(&home, &base, &bin, "git@github.com:owner/repo.git")?;
    assert!(root.is_dir());
    Ok(())
}

#[test]
fn typing_narrows_the_open_prompt_and_only_a_matching_project_can_be_confirmed() -> Checked {
    let (home, base, bin) = home_with_two_projects()?;
    without_sandboxes(&bin)?;
    with_docker_engine(&bin)?;

    let mut session = Session::start(home.path(), &base, &bin, &["open"])?;
    session.wait_for("Which project do you want to open?")?;
    // 何にも一致しない文字のあいだは、Enterを押しても確定しない。
    session.press("zzz")?;
    session.press(ENTER)?;
    session.wait_for("Nothing matches zzz")?;
    // 消してから、2件のうち一方にだけ含まれる文字を打つ。残った案件がEnterで確定する。
    session.press(&BACKSPACE.repeat(3))?;
    session.press("tool")?;
    session.wait_for("Filter: tool  1/2")?;
    session.press(ENTER)?;
    let ended = session.finish()?;
    let text = ended.text();

    assert_eq!(
        ended.lines_ending_with("Selected other/tools, worktree index 0"),
        1,
        "{text}"
    );
    assert_eq!(
        ended.lines_ending_with("Selected owner/repo, worktree index 0"),
        0,
        "the hidden project is not what Enter confirmed: {text}"
    );
    // 接続はこのhostにsshが無いため進まない。promptが答えられたことだけを確かめる。
    assert_ne!(
        ended.code, 130,
        "the prompt was answered, not cancelled: {text}"
    );
    Ok(())
}
