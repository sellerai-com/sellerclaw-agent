//! [`Cloud`](crate::cloud::Cloud) over HTTP.

use std::error::Error;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use reqwest::{Client, Method, RequestBuilder, Url, redirect};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::cloud::{Account, Cloud, CloudError, Move, Place, Poll, SignIn};
use crate::config::Config;
use crate::report::Report;
use crate::view::Os;

const TIMEOUT: Duration = Duration::from_secs(20);
/// An answer that never came leaves the owner wondering whether the agent moves.
const MOVE_TIMEOUT: Duration = Duration::from_secs(60);

pub struct HttpCloud {
    /// `Err`: the system's own encryption did not open; every request says so.
    client: Result<Client, String>,
    api: String,
    web: String,
    /// The last trouble in the log. Asked every few seconds, a lost connection is one line, not hundreds.
    trouble: Mutex<String>,
}

impl HttpCloud {
    pub fn new(config: &Config, version: &str) -> Self {
        let mut client = Client::builder()
            // The system's own encryption: it trusts what the computer trusts, the certificate of a
            // company's proxy included, and adds nothing to the download.
            .use_native_tls()
            .user_agent(format!("SellerClaw-Desktop/{version}"))
            .timeout(TIMEOUT)
            // Our addresses never redirect; a hotel's sign-in page does.
            .redirect(redirect::Policy::none())
            // After a computer has slept, a kept connection is dead and takes the whole timeout to notice.
            .pool_max_idle_per_host(0);
        if is_this_computer(&config.api_url) {
            client = client.no_proxy();
        }
        Self {
            client: client.build().map_err(|error| spell_out(&error)),
            api: config.api_url.trim_end_matches('/').to_owned(),
            web: config.web_url.clone(),
            trouble: Mutex::default(),
        }
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, CloudError> {
        let client = self.client.as_ref().map_err(|error| CloudError::Offline(error.clone()))?;
        Ok(client.request(method, format!("{}{path}", self.api)))
    }

    async fn ask(&self, request: Result<RequestBuilder, CloudError>) -> Result<Bytes, CloudError> {
        let answer = match request {
            Ok(request) => answer(request).await,
            Err(error) => Err(error),
        };
        self.note(answer.as_ref().err());
        answer
    }

    /// The window only says "no internet": what stands behind it goes to the log.
    fn note(&self, error: Option<&CloudError>) {
        let now = match error {
            Some(CloudError::Offline(reason)) => reason.as_str(),
            _ => "",
        };
        let Ok(mut before) = self.trouble.lock() else { return };
        if *before != now {
            match now {
                "" => tracing::info!("SellerClaw answers again"),
                reason => tracing::warn!(reason, "SellerClaw cannot be reached"),
            }
            now.clone_into(&mut before);
        }
    }

    /// The approval page, told who opened it. Only a page of our own website: the address goes
    /// straight into the owner's browser.
    fn approval_page(&self, address: &str) -> Option<String> {
        let mut page = Url::parse(address).ok()?;
        if page.origin() != Url::parse(&self.web).ok()?.origin() {
            return None;
        }
        page.query_pairs_mut().append_pair("from", "desktop");
        Some(page.into())
    }
}

#[derive(Deserialize)]
struct CodeAnswer {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
}

/// Either `error` or the rest.
#[derive(Deserialize)]
struct TokenAnswer {
    error: Option<String>,
    agent_token: Option<String>,
    user: Option<User>,
}

#[derive(Deserialize)]
struct User {
    id: String,
    email: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct MoveAnswer {
    status: Move,
}

#[async_trait]
impl Cloud for HttpCloud {
    async fn sign_in(&self) -> Result<SignIn, CloudError> {
        let code: CodeAnswer = read(&self.ask(self.request(Method::POST, "/agent/auth/device/code")).await?)?;
        let url = self.approval_page(&code.verification_uri).ok_or_else(|| CloudError::Refused {
            status: 200,
            message: "the approval page is not on SellerClaw's website".into(),
        })?;
        Ok(SignIn {
            device_code: code.device_code,
            user_code: code.user_code,
            url,
            expires_in_s: code.expires_in,
            interval_s: code.interval,
        })
    }

    async fn poll(&self, device_code: &str) -> Result<Poll, CloudError> {
        // The token is given to the agent, under a name the owner recognizes among their connections.
        let request = self.request(Method::POST, "/agent/auth/device/token").map(|request| {
            request
                .header("X-Client-Kind", "agent")
                .header("X-Client-Name", program_name())
                .json(&json!({ "device_code": device_code }))
        });
        // "Not yet" is a 200 as well.
        let answer: TokenAnswer = read(&self.ask(request).await?)?;
        match (answer.error.as_deref(), answer.agent_token, answer.user) {
            (Some("authorization_pending"), ..) => Ok(Poll::Waiting),
            (Some("expired_token" | "authorization_invalid" | "invalid_device_code"), ..) => {
                Ok(Poll::Expired)
            }
            (Some(error), ..) => Err(CloudError::Refused { status: 200, message: error.to_owned() }),
            (None, Some(agent_token), Some(user)) => Ok(Poll::Approved(Account {
                agent_token,
                user_id: user.id,
                user_email: user.email.unwrap_or_default(),
                user_name: user.name.unwrap_or_default(),
            })),
            (None, ..) => Err(unreadable()),
        }
    }

    async fn place(&self, token: &str) -> Result<Place, CloudError> {
        let request = self.request(Method::GET, "/agent/hosting/place").map(|r| r.bearer_auth(token));
        read(&self.ask(request).await?)
    }

    async fn move_here(&self, token: &str) -> Result<Move, CloudError> {
        let request = self
            .request(Method::POST, "/agent/hosting/move-here")
            .map(|request| request.bearer_auth(token).timeout(MOVE_TIMEOUT));
        read::<MoveAnswer>(&self.ask(request).await?).map(|answer| answer.status)
    }

    async fn cancel_move(&self, token: &str) -> Result<(), CloudError> {
        let request = self.request(Method::DELETE, "/agent/hosting/move-here").map(|r| r.bearer_auth(token));
        self.ask(request).await.map(|_| ())
    }

    async fn send_report(&self, token: &str, report: &Report) -> Result<(), CloudError> {
        let request = self
            .request(Method::POST, "/agent/support-requests/desktop-report")
            .map(|request| request.bearer_auth(token).json(report));
        self.ask(request).await.map(|_| ())
    }
}

fn program_name() -> &'static str {
    match Os::HERE {
        Os::Mac => "SellerClaw for Mac",
        Os::Win => "SellerClaw for Windows",
        Os::Linux => "SellerClaw for Linux",
    }
}

/// The developer's stack: no proxy leads there.
fn is_this_computer(address: &str) -> bool {
    Url::parse(address).is_ok_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1")))
}

async fn answer(request: RequestBuilder) -> Result<Bytes, CloudError> {
    let offline = |error: reqwest::Error| CloudError::Offline(spell_out(&error.without_url()));
    let response = request.send().await.map_err(offline)?;
    let status = response.status();
    let body = response.bytes().await.map_err(offline)?;
    if status.is_success() {
        return Ok(body);
    }
    let (code, message) = refusal(&body);
    Err(match status.as_u16() {
        401 => CloudError::SignedOut,
        409 if code == "hosting_transition_in_flight" => CloudError::Busy,
        429 => CloudError::TooOften,
        300..=399 | 500.. => CloudError::Offline(format!("the answer was {status}")),
        status => CloudError::Refused { status, message: format!("{code} {message}").trim().to_owned() },
    })
}

/// The code and the sentence of `{"detail": {"code", "message"}}`, `{"error_code", "detail"}`,
/// `{"detail": "..."}` or a list of invalid fields. Never more of the answer than that: a list of
/// invalid fields repeats what was sent.
fn refusal(body: &[u8]) -> (String, String) {
    let answer: Value = serde_json::from_slice(body).unwrap_or_default();
    let detail = &answer["detail"];
    let text =
        |options: &[&Value]| options.iter().find_map(|value| value.as_str()).unwrap_or_default().to_owned();
    (text(&[&detail["code"], &answer["error_code"]]), text(&[&detail["message"], &detail[0]["msg"], detail]))
}

/// An answer that is not ours comes from something in between, a hotel's sign-in page for example:
/// the internet is not there yet.
fn read<T: DeserializeOwned>(body: &[u8]) -> Result<T, CloudError> {
    serde_json::from_slice(body).map_err(|_| unreadable())
}

/// Without the parser's words: they quote the answer, and the answer may hold the token.
fn unreadable() -> CloudError {
    CloudError::Offline("the answer is not SellerClaw's".into())
}

/// With the causes: "error sending request" alone hides that it was the certificate.
fn spell_out(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}
