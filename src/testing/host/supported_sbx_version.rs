use crate::boundary::host::protocol::MINIMUM_CLI_VERSION;

/// `sbx version`へ、このbuildが求める最低versionのCLIが返す出力。
///
/// 実物と同じく、versionの後にbuildのcommitとbuild IDが続く。最低versionを上げても、
/// fakeの答えはここだけが追従する。
pub fn supported_sbx_version() -> String {
    format!(
        "sbx version v{MINIMUM_CLI_VERSION} 4e3a1998da25c1634f14e4c6ddc6ccefc9904449 (build 46441190749.1)\n"
    )
}
