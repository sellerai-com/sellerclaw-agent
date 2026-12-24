//! The support report: what went wrong and where, without passwords, tokens or messages.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::Serialize;

use crate::system::Facts;

/// Of the whole report. The cloud takes a log this long and not one character more.
const REPORT_CHARS: usize = 20_000;
const ERROR_CHARS: usize = 2_000;
const FACT_CHARS: usize = 64;
/// Enough for the newest [`REPORT_CHARS`], whatever the language.
const READ_BYTES: u64 = 100_000;

const HIDDEN: &str = "[hidden]";
const USER: &str = "[user]";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub app_version: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    /// Which step failed, for example `installing/start`.
    pub step: String,
    pub error: String,
    /// Tails of the program's and the agent's logs, cleaned.
    pub log: String,
}

impl Report {
    /// Cleans everything it is given; `home` is the program's folder with its own log.
    pub fn new(home: &Path, version: &str, facts: &Facts, step: &str, error: &str, agent_log: &str) -> Self {
        let user = dirs::home_dir().and_then(|dir| Some(dir.file_name()?.to_str()?.to_owned()));
        let clean = |text: &str| clean(text, user.as_deref());
        let own_log = end_of(&home.join("program.old.log")) + &end_of(&home.join("program.log"));
        let mut report = Self {
            app_version: first(version, FACT_CHARS),
            os: std::env::consts::OS.into(),
            os_version: first(&facts.os_version, FACT_CHARS),
            arch: first(&facts.arch, FACT_CHARS),
            step: first(step, FACT_CHARS),
            error: first(&clean(error), ERROR_CHARS),
            log: String::new(),
        };
        report.log = logs(&clean(&own_log), &clean(newest(agent_log, READ_BYTES as usize)), report.room());
        report
    }

    fn room(&self) -> usize {
        let Self { app_version, os, os_version, arch, step, error, log } = self;
        let taken: usize =
            [app_version, os, os_version, arch, step, error, log].map(|text| length(text)).iter().sum();
        REPORT_CHARS.saturating_sub(taken)
    }
}

/// Characters, as the cloud counts them.
fn length(text: &str) -> usize {
    text.chars().count()
}

fn first(text: &str, room: usize) -> String {
    text.chars().take(room).collect()
}

/// The newest whole lines that fit; of a line longer than that, its end.
fn newest(text: &str, room: usize) -> &str {
    let text = text.trim_end();
    let Some((at, too_much)) = text.char_indices().rev().nth(room) else { return text };
    let fits = &text[at..];
    let start = fits.find('\n').map_or(too_much.len_utf8(), |line_end| line_end + 1);
    &fits[start..]
}

/// Each log gets half of the room and what the other one leaves.
fn logs(own: &str, agent: &str, room: usize) -> String {
    const OWN: &str = "== program ==\n";
    const AGENT: &str = "\n== agent ==\n";
    let room = room.saturating_sub(OWN.len() + AGENT.len());
    let agent = newest(agent, (room / 2).max(room.saturating_sub(length(own))));
    let own = newest(own, room - length(agent));
    let part = |title: &str, log: &str| if log.is_empty() { String::new() } else { format!("{title}{log}") };
    (part(OWN, own) + &part(AGENT, agent)).trim_start().to_owned()
}

/// The end of a log file, from a whole line on. Nothing when it cannot be read.
fn end_of(path: &Path) -> String {
    let read = || {
        let mut file = File::open(path)?;
        let skipped = file.metadata()?.len().saturating_sub(READ_BYTES);
        file.seek(SeekFrom::Start(skipped))?;
        let mut bytes = Vec::new();
        file.take(READ_BYTES).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        std::io::Result::Ok(match text.split_once('\n') {
            Some((_, whole_lines)) if skipped > 0 => whole_lines.to_owned(),
            _ => text,
        })
    };
    read().unwrap_or_default()
}

type Change = fn(&Captures<'_>) -> String;

/// In this order: an address is cut before its parts can be taken for something else, and e-mail
/// addresses go before the user's name that is often in them.
static RULES: LazyLock<Vec<(Regex, Change)>> = LazyLock::new(|| {
    let rules: [(&str, Change); 10] = [
        // Colours and titles of a terminal.
        (r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?", |_| String::new()),
        // The name and password in an address, and everything after its path.
        (r#"(://)[^/\s@"']+@"#, |found| format!("{}{HIDDEN}@", &found[1])),
        (r#"(\w://[^\s"'<>?#]+)[?#][^\s"'<>]*"#, |found| format!("{}?{HIDDEN}", &found[1])),
        (r#"\?[^\s"'<>?=]+=[^\s"'<>]*"#, |_| format!("?{HIDDEN}")),
        // `Authorization: Bearer ...`, `Cookie: a=b; c=d`
        (
            r#"(?i)\b((?:set-)?cookie|(?:proxy-)?authorization)(\\?["']?[ \t]*[:=][ \t]*)(?:\\?"[^"]*"|\\?'[^']*'|[^\r\n"']+)"#,
            |found| format!("{}{}{HIDDEN}", &found[1], &found[2]),
        ),
        // `"access_token": "..."`, `password=...`
        (
            r#"(?i)((?:token|secret|password|passwd|api[_-]?key|(?:secret|private|access)[_-]?key|(?:device|user)[_-]?code)\\?["']?[ \t]*[:=][ \t]*)(?:\\?"[^"]*"|\\?'[^']*'|[^\s,;"'\\}]+)"#,
            |found| format!("{}{HIDDEN}", &found[1]),
        ),
        (r#"(?i)\b(bearer[ \t]+)[^\s"',]+"#, |found| format!("{}{HIDDEN}", &found[1])),
        // Tokens by their looks: ours, OpenAI's and Anthropic's, GitHub's, JWTs.
        (r"\b(?:sca_[\w-]+|sk-[\w-]{6,}|gh[a-z]_\w{6,}|eyJ[\w-]{6,}(?:\.[\w-]*){0,4})", |_| HIDDEN.into()),
        // Anything as long and as mixed as a key. Checksums and ids have no capital letters.
        (r"[A-Za-z0-9_-]{32,}", |found| {
            let mixed = [char::is_lowercase, char::is_uppercase, char::is_numeric];
            if mixed.iter().all(|kind| found[0].contains(*kind)) { HIDDEN.into() } else { found[0].into() }
        }),
        // One-time codes: `KTRW-93PX`. Digits alone are a year or a part of an id.
        (r"\b[A-Z0-9]{4}-[A-Z0-9]{4,5}\b", |found| {
            if found[0].contains(char::is_alphabetic) { HIDDEN.into() } else { found[0].into() }
        }),
    ];
    rules.map(|(pattern, change)| (Regex::new(pattern).expect("a fixed pattern"), change)).into()
});

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[^\s@"'<>(),;:=\[\]{}/\\|]+(?:@|%40)[\w-]+(?:\.[\w-]+)*\.[A-Za-z]{2,}\b"#)
        .expect("a fixed pattern")
});

/// The user's folder on any system. The agent's own `/home/node` says nothing about anyone.
static HOME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(/home/|/Users/|[\\/]Users[\\/]+)([^\\/\s"':;,]+)"#).expect("a fixed pattern")
});

/// `user` is the name of the user's home folder: usually their login or their own name.
fn clean(text: &str, user: Option<&str>) -> String {
    let mut text = text.to_owned();
    for (pattern, change) in RULES.iter() {
        text = pattern.replace_all(&text, *change).into_owned();
    }
    text = EMAIL.replace_all(&text, "[e-mail]").into_owned();
    if let Some(name) = user.and_then(name_pattern) {
        text = name.replace_all(&text, USER).into_owned();
    }
    text = HOME
        .replace_all(&text, |found: &Captures<'_>| match &found[2] {
            "node" => found[0].to_owned(),
            _ => format!("{}{USER}", &found[1]),
        })
        .into_owned();
    text.chars().filter(|char| matches!(char, '\n' | '\t') || !char.is_control()).collect()
}

/// The name as a whole word, wherever it is. A name of one or two letters is a word of its own too
/// often; as a folder it is found anyway.
fn name_pattern(name: &str) -> Option<Regex> {
    if length(name) < 3 {
        return None;
    }
    let edge =
        |char: Option<char>| if char.is_some_and(|c| c.is_alphanumeric() || c == '_') { r"\b" } else { "" };
    let (start, end) = (edge(name.chars().next()), edge(name.chars().last()));
    Regex::new(&format!("(?i){start}{}{end}", regex::escape(name))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            free_disk_bytes: 1,
            memory_bytes: 1,
            os_version: "Windows 11 24H2".into(),
            arch: "x86_64".into(),
        }
    }

    fn whole(report: &Report) -> usize {
        REPORT_CHARS - report.room()
    }

    /// What goes in, what comes out, for the home folder `Kamil Ivanov`.
    #[test]
    fn nothing_private_is_left() {
        let cases = [
            // Tokens by their looks.
            ("got sca_0123456789abcdef for it", "got [hidden] for it"),
            ("key sk-ant-api03-AbC_dEf-123", "key [hidden]"),
            ("Bearer abc.def-123 refused", "Bearer [hidden] refused"),
            ("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln end", "jwt [hidden] end"),
            ("poll dG9rZW5fdXJsc2FmZV8zMi1Yb0RrQnl0ZXM1Nzg5MDEyMw now", "poll [hidden] now"),
            // By their names, in JSON, in JSON inside a log line, in a command.
            (r#"{"agent_token": "a b", "ok": true}"#, r#"{"agent_token": [hidden], "ok": true}"#),
            (
                r#"body="{\"refresh_token\":\"abc\",\"n\":1}""#,
                r#"body="{\"refresh_token\":[hidden],\"n\":1}""#,
            ),
            ("-e VNC_PASSWORD=hunter2 -p 8001", "-e VNC_PASSWORD=[hidden] -p 8001"),
            ("OPENAI_API_KEY='abc def'", "OPENAI_API_KEY=[hidden]"),
            ("device_code=xyz, retry", "device_code=[hidden], retry"),
            ("Cookie: a=b; c=d\nnext", "Cookie: [hidden]\nnext"),
            ("no password:\nnext", "no password:\nnext"),
            (r#"{"Authorization": "Bearer abc", "n": 1}"#, r#"{"Authorization": [hidden], "n": 1}"#),
            // One-time codes.
            ("enter KTRW-93PX or GR7K-Q2MXA", "enter [hidden] or [hidden]"),
            // Addresses.
            ("GET https://x.example/a/b?code=1&t=2 200", "GET https://x.example/a/b?[hidden] 200"),
            ("open https://x.example/cb#access=1", "open https://x.example/cb?[hidden]"),
            ("GET /auth/device?code=KTRW-93PX", "GET /auth/device?[hidden]"),
            ("proxy http://me:pass@10.0.0.1:3128/", "proxy http://[hidden]@10.0.0.1:3128/"),
            // People.
            ("for kamil.ivanov+shop@mail.example.com.", "for [e-mail]."),
            ("for владелец@пример.com", "for [e-mail]"),
            (r"C:\Users\Kamil Ivanov\AppData\Local", r"C:\Users\[user]\AppData\Local"),
            (r"C:\\Users\\KAMILI~1\\AppData", r"C:\\Users\\[user]\\AppData"),
            ("/home/other/.sellerclaw-desktop", "/home/[user]/.sellerclaw-desktop"),
            ("no subuid ranges for user \"kamil ivanov\"", "no subuid ranges for user \"[user]\""),
            // A terminal's colours, a zero byte, a carriage return.
            ("\x1b[1;31mred\x1b[0m\0 end\r\nnext\tone", "red end\nnext\tone"),
        ];
        for (before, after) in cases {
            assert_eq!(clean(before, Some("Kamil Ivanov")), after, "{before}");
        }
    }

    #[test]
    fn what_helps_to_find_the_trouble_stays() {
        let line = "2026-12-24T13:51:07Z ERROR pull ghcr.io/sellerai-com/sellerclaw-agent@sha256:\
                    0f3c1f7e9a2b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5: 5.2.0-beta.2 max_tokens: 500 \
                    openclaw@2026.12.17 at /home/node/.openclaw/openclaw.json:12 took 1.5s \
                    id 7b0c6f3e-0000-4000-8000-000000000001 port 127.0.0.1:8001 expired_token CVE-2026-1234";
        assert_eq!(clean(line, Some("al")), line);
        // Two letters are a folder's name, not every word.
        assert_eq!(clean("/Users/al/x: al dente", Some("al")), "/Users/[user]/x: al dente");
    }

    #[test]
    fn the_newest_lines_win() {
        assert_eq!(newest("one\ntwo\nthree\n", 100), "one\ntwo\nthree");
        assert_eq!(newest("one\ntwo\nthree", 9), "two\nthree");
        assert_eq!(newest("one\ntwo\nthree", 8), "three");
        assert_eq!(newest("пять", 2), "ть");
        assert_eq!(newest("one", 0), "");
        // A short log leaves its room to the long one.
        assert_eq!(logs("a\nb", "1\n2\n3\n4\n5", 27 + 9), "== program ==\na\nb\n== agent ==\n3\n4\n5");
        assert_eq!(logs("1\n2\n3\n4\n5", "a\nb", 27 + 9), "== program ==\n3\n4\n5\n== agent ==\na\nb");
        assert_eq!(logs("", "only", 100), "== agent ==\nonly");
        assert_eq!(logs("", "", 100), "");
    }

    #[test]
    fn a_report_is_whole_and_never_too_long() {
        let home = tempfile::tempdir().unwrap();
        let line = |n: usize| format!("{n} строка for owner@example.com with sca_{n}\n");
        std::fs::write(home.path().join("program.old.log"), "the older file\n").unwrap();
        std::fs::write(home.path().join("program.log"), (0..9_000).map(line).collect::<String>()).unwrap();
        let agent_log: String = (0..9_000).map(|n| format!("agent {n}\n")).collect();
        let error = "owner@example.com ".repeat(500);

        let report = Report::new(home.path(), "0.1.0", &facts(), "installing/start", &error, &agent_log);

        assert_eq!((report.app_version.as_str(), report.step.as_str()), ("0.1.0", "installing/start"));
        assert_eq!((report.os_version.as_str(), report.arch.as_str()), ("Windows 11 24H2", "x86_64"));
        assert_eq!(report.os, std::env::consts::OS);
        assert!(length(&report.error) == ERROR_CHARS && report.error.starts_with("[e-mail] [e-mail]"));
        assert!((REPORT_CHARS - 100..=REPORT_CHARS).contains(&whole(&report)), "{}", whole(&report));
        assert!(report.log.starts_with("== program ==\n"));
        assert!(report.log.contains("\n8999 строка for [e-mail] with [hidden]\n== agent ==\n"));
        assert!(report.log.ends_with("\nagent 8999"));
        assert!(!report.log.contains("example.com") && !report.log.contains("sca_"));
    }

    #[test]
    fn a_report_without_logs_is_still_a_report() {
        let home = tempfile::tempdir().unwrap();
        let report = Report::new(home.path(), "0.1.0", &facts(), "check", "no such file", "");
        assert_eq!((report.error.as_str(), report.log.as_str()), ("no such file", ""));

        std::fs::write(home.path().join("program.old.log"), "the older file\n").unwrap();
        std::fs::write(home.path().join("program.log"), "opened\n").unwrap();
        let report = Report::new(home.path(), "0.1.0", &facts(), "check", "no such file", "");
        assert_eq!(report.log, "== program ==\nthe older file\nopened");
    }
}
