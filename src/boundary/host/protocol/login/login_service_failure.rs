/// 一覧取得時にDockerの認証サービスが明示した一時障害。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginServiceFailure {
    Unavailable,
    ResumeHoldoff,
}

impl LoginServiceFailure {
    /// `sbx ls --json`の失敗時にはstderrに平文が届く。CLIが省略できるHTTP 503や
    /// 呼び出し元の接頭辞には依存せず、同じ行のサービス名と理由だけを読む。
    pub fn from_stderr(stderr: &[u8]) -> Option<Self> {
        let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
        text.lines().find_map(Self::from_line)
    }

    fn from_line(line: &str) -> Option<Self> {
        let words: Vec<_> = line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        let service = ["docker", "login", "service", "unavailable"];
        let start = words
            .windows(service.len())
            .position(|part| part == service)?;
        if words[..start]
            .iter()
            .any(|word| matches!(*word, "401" | "403"))
        {
            return None;
        }
        let reason = &words[start + service.len()..];
        if reason
            .windows(4)
            .any(|part| part == ["post", "resume", "hold", "off"])
            || reason
                .windows(3)
                .any(|part| part == ["post", "resume", "holdoff"])
        {
            Some(Self::ResumeHoldoff)
        } else {
            Some(Self::Unavailable)
        }
    }
}
