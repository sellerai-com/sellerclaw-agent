//! What the program asks the cloud and how it reads the answers, against a tiny server.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sellerclaw_desktop_core::cloud::{Account, Block, Cloud, CloudError, Move, Place, PlaceKind, Poll};
use sellerclaw_desktop_core::cloud_http::HttpCloud;
use sellerclaw_desktop_core::config::{Config, Profile};
use sellerclaw_desktop_core::report::Report;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "sca_test";
const CLIENT_NAME: &str = if cfg!(windows) {
    "SellerClaw for Windows"
} else if cfg!(target_os = "macos") {
    "SellerClaw for Mac"
} else {
    "SellerClaw for Linux"
};

struct Asked {
    /// `POST /agent/auth/device/code`
    what: String,
    /// In lower case, with their values as they are.
    headers: Vec<(String, String)>,
    body: String,
}

impl Asked {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

type Asks = Arc<Mutex<Vec<Asked>>>;

/// A cloud that gives these answers in turn, and everything it was asked.
async fn cloud(answers: impl IntoIterator<Item = (u16, String)>) -> (HttpCloud, Asks) {
    let answers: Vec<_> = answers.into_iter().collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asks = Asks::default();
    let seen = asks.clone();
    tokio::spawn(async move {
        for (status, body) in answers {
            let (mut stream, _) = listener.accept().await.unwrap();
            let asked = hear(&mut stream).await;
            seen.lock().unwrap().push(asked);
            let head = format!(
                "HTTP/1.1 {status} Said\r\nlocation: /elsewhere\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all((head + &body).as_bytes()).await.unwrap();
        }
    });
    (at(port), asks)
}

fn at(port: u16) -> HttpCloud {
    let mut config = Config::new(Profile::Production, "/nowhere".into());
    config.api_url = format!("http://127.0.0.1:{port}/");
    HttpCloud::new(&config, "0.1.0")
}

async fn hear(stream: &mut TcpStream) -> Asked {
    let mut bytes = Vec::new();
    loop {
        let text = String::from_utf8(bytes.clone()).unwrap();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let mut lines = head.lines();
            let what = lines.next().unwrap().trim_end_matches(" HTTP/1.1").to_owned();
            let headers: Vec<_> = lines
                .map(|line| line.split_once(": ").unwrap())
                .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
                .collect();
            let length = headers
                .iter()
                .find(|(name, _)| name == "content-length")
                .map_or(0, |(_, n)| n.parse().unwrap());
            if body.len() >= length {
                return Asked { what, headers, body: body.to_owned() };
            }
        }
        assert_ne!(stream.read_buf(&mut bytes).await.unwrap(), 0, "the request broke off");
    }
}

fn code_answer(page: &str) -> String {
    json!({
        "device_code": "the-device-code",
        "user_code": "KTRW-93PX",
        "verification_uri": page,
        "expires_in": 900,
        "interval": 5
    })
    .to_string()
}

fn refused<T: std::fmt::Debug>(answer: Result<T, CloudError>) -> (u16, String) {
    match answer {
        Err(CloudError::Refused { status, message }) => (status, message),
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn the_approval_page_knows_the_program_opened_it() {
    let (cloud, asks) =
        cloud([(200, code_answer("https://app.sellerclaw.ai/auth/device?code=KTRW-93PX"))]).await;

    let sign_in = cloud.sign_in().await.unwrap();

    assert_eq!(sign_in.url, "https://app.sellerclaw.ai/auth/device?code=KTRW-93PX&from=desktop");
    assert_eq!((sign_in.device_code.as_str(), sign_in.user_code.as_str()), ("the-device-code", "KTRW-93PX"));
    assert_eq!((sign_in.expires_in_s, sign_in.interval_s), (900, 5));
    assert_eq!(asks.lock().unwrap()[0].what, "POST /agent/auth/device/code");
}

#[tokio::test]
async fn only_a_page_of_our_own_website_is_opened() {
    for page in [
        "https://app.sellerclaw.ai.example.com/auth/device?code=KTRW-93PX",
        "https://app.sellerclaw.ai@example.com/auth/device",
        "http://app.sellerclaw.ai/auth/device",
        "file:///etc/passwd",
        "not an address",
    ] {
        let (cloud, _) = cloud([(200, code_answer(page))]).await;
        assert_eq!(refused(cloud.sign_in().await).0, 200, "{page}");
    }
}

#[tokio::test]
async fn polling_waits_ends_or_brings_the_account() {
    let error = |code: &str| (200, json!({ "error": code }).to_string());
    let approved = json!({
        "agent_token": TOKEN,
        "user": {
            "id": "7b0c6f3e-0000-4000-8000-000000000001",
            "email": "owner@example.com",
            "name": "Owner",
            "is_admin": false
        }
    });
    let (cloud, asks) = cloud([
        error("authorization_pending"),
        error("expired_token"),
        error("authorization_invalid"),
        error("invalid_device_code"),
        error("something_new"),
        (200, approved.to_string()),
    ])
    .await;

    assert_eq!(cloud.poll("the-device-code").await.unwrap(), Poll::Waiting);
    for _ in 0..3 {
        assert_eq!(cloud.poll("the-device-code").await.unwrap(), Poll::Expired);
    }
    assert_eq!(refused(cloud.poll("the-device-code").await), (200, "something_new".into()));
    let account = Account {
        agent_token: TOKEN.into(),
        user_id: "7b0c6f3e-0000-4000-8000-000000000001".into(),
        user_email: "owner@example.com".into(),
        user_name: "Owner".into(),
    };
    assert_eq!(cloud.poll("the-device-code").await.unwrap(), Poll::Approved(account));

    let asks = asks.lock().unwrap();
    assert_eq!(asks[0].what, "POST /agent/auth/device/token");
    assert_eq!(asks[0].json(), json!({ "device_code": "the-device-code" }));
    assert_eq!(asks[0].header("x-client-kind"), Some("agent"));
    assert_eq!(asks[0].header("x-client-name"), Some(CLIENT_NAME));
}

#[tokio::test]
async fn the_place_is_read_with_what_a_newer_cloud_adds() {
    let place = |place, online, blocked_by| Place { place, online, blocked_by };
    let cases = [
        (
            json!({"place": "cloud", "cloud_machine": "running", "online": true, "blocked_by": null}),
            place(PlaceKind::Cloud, true, None),
        ),
        (
            json!({"place": "moving_here", "cloud_machine": "stopped", "online": false, "blocked_by": "no_credits"}),
            place(PlaceKind::MovingHere, false, Some(Block::NoCredits)),
        ),
        (
            json!({"place": "computer", "cloud_machine": null, "online": false, "blocked_by": "stopped"}),
            place(PlaceKind::Computer, false, Some(Block::Stopped)),
        ),
        (
            json!({"place": "not_chosen", "cloud_machine": null, "online": false, "blocked_by": "no_plan"}),
            place(PlaceKind::NotChosen, false, Some(Block::NoPlan)),
        ),
        (
            json!({"place": "computer", "online": false, "blocked_by": "own_assistant"}),
            place(PlaceKind::Computer, false, Some(Block::OwnAssistant)),
        ),
        (
            json!({"place": "computer", "online": false, "blocked_by": "plan_paused"}),
            place(PlaceKind::Computer, false, Some(Block::PlanPaused)),
        ),
        (
            json!({"place": "moon", "online": true, "blocked_by": "gravity", "since": 1969}),
            place(PlaceKind::Unknown, true, Some(Block::Other)),
        ),
    ];
    let (cloud, asks) = cloud(cases.iter().map(|(answer, _)| (200, answer.to_string()))).await;

    for (answer, expected) in &cases {
        assert_eq!(&cloud.place(TOKEN).await.unwrap(), expected, "{answer}");
    }
    let asks = asks.lock().unwrap();
    assert_eq!(asks[0].what, "GET /agent/hosting/place");
    assert_eq!(asks[0].header("authorization"), Some("Bearer sca_test"));
}

#[tokio::test]
async fn the_move_is_started_and_taken_back() {
    let status = |status: &str| (200, json!({ "status": status }).to_string());
    let (cloud, asks) =
        cloud([status("moving"), status("moved"), status("already_here"), (204, String::new())]).await;

    assert_eq!(cloud.move_here(TOKEN).await.unwrap(), Move::Moving);
    assert_eq!(cloud.move_here(TOKEN).await.unwrap(), Move::Moved);
    assert_eq!(cloud.move_here(TOKEN).await.unwrap(), Move::AlreadyHere);
    cloud.cancel_move(TOKEN).await.unwrap();

    let asks = asks.lock().unwrap();
    assert_eq!(asks[0].what, "POST /agent/hosting/move-here");
    assert_eq!(asks[3].what, "DELETE /agent/hosting/move-here");
    assert!(asks.iter().all(|asked| asked.header("authorization") == Some("Bearer sca_test")));
}

#[tokio::test]
async fn a_report_travels_as_it_is() {
    let (cloud, asks) =
        cloud([(201, json!({ "id": "7b0c6f3e-0000-4000-8000-000000000001" }).to_string())]).await;
    let report = Report {
        app_version: "0.1.0".into(),
        os: "macos".into(),
        os_version: "macOS 15.2".into(),
        arch: "aarch64".into(),
        step: "installing/start".into(),
        error: "the agent did not start: exited with 1".into(),
        log: "== program ==\nstep=Install".into(),
    };

    cloud.send_report(TOKEN, &report).await.unwrap();

    let asks = asks.lock().unwrap();
    assert_eq!(asks[0].what, "POST /agent/support-requests/desktop-report");
    assert_eq!(asks[0].header("authorization"), Some("Bearer sca_test"));
    assert_eq!(
        asks[0].json(),
        json!({
            "app_version": "0.1.0",
            "os": "macos",
            "os_version": "macOS 15.2",
            "arch": "aarch64",
            "step": "installing/start",
            "error": "the agent did not start: exited with 1",
            "log": "== program ==\nstep=Install"
        })
    );
}

#[tokio::test]
async fn a_refusal_says_what_to_do_next() {
    let coded = |code: &str| json!({ "detail": { "code": code, "message": "In words." } }).to_string();
    let (cloud, _) = cloud([
        (401, json!({ "detail": "Invalid bearer token" }).to_string()),
        (409, coded("hosting_transition_in_flight")),
        (429, json!({ "error_code": "device_flow_rate_limit_exceeded", "detail": "Later." }).to_string()),
        (500, "Internal Server Error".into()),
        (503, json!({ "detail": "Not configured." }).to_string()),
        (302, String::new()),
        (200, "<html>Welcome to the hotel</html>".into()),
        (200, json!({ "agent_token": TOKEN }).to_string()),
        (409, coded("something_else")),
        (400, coded("agent_config_missing")),
        (404, json!({ "detail": "Not Found" }).to_string()),
        (422, json!({ "detail": [{ "msg": "Too long.", "input": TOKEN }] }).to_string()),
        (403, "<html>Forbidden</html>".into()),
    ])
    .await;

    assert!(matches!(cloud.move_here(TOKEN).await, Err(CloudError::SignedOut)));
    assert!(matches!(cloud.move_here(TOKEN).await, Err(CloudError::Busy)));
    assert!(matches!(cloud.move_here(TOKEN).await, Err(CloudError::TooOften)));
    for _ in 0..5 {
        let answer = cloud.move_here(TOKEN).await;
        assert!(matches!(&answer, Err(CloudError::Offline(why)) if !why.contains(TOKEN)), "{answer:?}");
    }
    let expected = [
        (409, "something_else In words."),
        (400, "agent_config_missing In words."),
        (404, "Not Found"),
        (422, "Too long."),
        (403, ""),
    ];
    for (status, message) in expected {
        assert_eq!(refused(cloud.move_here(TOKEN).await), (status, message.to_owned()));
    }
}

#[tokio::test]
async fn without_a_connection_it_is_offline() {
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let answer = at(free).place(TOKEN).await;
    assert!(matches!(&answer, Err(CloudError::Offline(why)) if why.contains("refused")), "{answer:?}");
}

/// The clock runs ahead by itself while nothing answers.
#[tokio::test(start_paused = true)]
async fn a_silent_cloud_is_given_up_in_time() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cloud = at(silent.local_addr().unwrap().port());

    let start = tokio::time::Instant::now();
    assert!(matches!(cloud.place(TOKEN).await, Err(CloudError::Offline(_))));
    let short = start.elapsed();
    assert!(matches!(cloud.move_here(TOKEN).await, Err(CloudError::Offline(_))));
    let long = start.elapsed() - short;

    let near = |time: Duration, seconds: u64| (seconds..=seconds + 1).contains(&time.as_secs());
    assert!(near(short, 20) && near(long, 60), "{short:?} {long:?}");
}
