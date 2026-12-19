use std::{sync::Mutex, time::Duration};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::{Endpoint, Error, Io, Request, Response};

pub const SOCKET: &str = "localabstract:vnest-api";
const ADB_S: u64 = 30;
const SLACK_S: u64 = 15;

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "What `GET /v1/state` answers, and v2's state of one guest.")]
pub struct State {
    #[schemars(description = "The API's version.")]
    pub api: u32,
    #[schemars(description = "The guest's id, from v2.")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<String>,
    #[schemars(description = "The app's version.")]
    pub app: Option<String>,
    #[schemars(description = "`root` or `plain`: how the guest runs, or will at its next start.")]
    pub mode: String,
    #[schemars(description = "`stopped`, `starting`, `running` or `failed`.")]
    pub state: String,
    #[schemars(description = "Why it failed, when it did.")]
    pub why: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "What `POST /v1/run` answers.")]
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    #[schemars(description = "The app kept only the first 8 MB of an output.")]
    pub truncated: bool,
}

#[derive(Deserialize)]
struct Refusal {
    error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    Adb,
    Wifi(String),
}

pub struct Phone<I> {
    io: I,
    pub way: Way,
    port: Mutex<Option<u16>>,
}

impl<I: Io> Phone<I> {
    pub fn new(io: I, way: Way) -> Self {
        Self { io, way, port: Mutex::new(None) }
    }

    pub async fn adb(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        self.io.adb(args.iter().map(|&a| a.to_owned()).collect(), Duration::from_secs(ADB_S)).await
    }

    async fn forward(&self) -> Result<u16, Error> {
        let serial = String::from_utf8_lossy(&self.adb(&["get-serialno"]).await?).trim().to_owned();
        let list = String::from_utf8_lossy(&self.adb(&["forward", "--list"]).await?).into_owned();
        let kept =
            list.lines().find_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                [owner, local, remote] if owner == serial && remote == SOCKET => {
                    local.strip_prefix("tcp:")?.parse().ok()
                }
                _ => None,
            });
        let port = match kept {
            Some(port) => port,
            None => {
                let said = self.adb(&["forward", "tcp:0", SOCKET]).await?;
                let said = String::from_utf8_lossy(&said);
                said.trim()
                    .parse()
                    .map_err(|_| Error::Adb(format!("forward gave no port: {said}")))?
            }
        };
        *self.port.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
        Ok(port)
    }

    pub async fn call(&self, request: Request) -> Result<Vec<u8>, Error> {
        if let Way::Wifi(_) = self.way {
            return answer(self.io.http(Endpoint::Wifi, request).await?);
        }
        let cached = *self.port.lock().unwrap_or_else(|e| e.into_inner());
        let port = match cached {
            Some(port) => port,
            None => self.forward().await?,
        };
        let response = match self.io.http(Endpoint::Forward(port), request.clone()).await {
            Err(Error::Refused(_)) => {
                self.io.http(Endpoint::Forward(self.forward().await?), request).await?
            }
            other => other?,
        };
        answer(response)
    }

    pub async fn json<T: DeserializeOwned>(&self, request: Request) -> Result<T, Error> {
        let body = self.call(request).await?;
        serde_json::from_slice(&body)
            .map_err(|e| Error::Transport(format!("the app answered nonsense: {e}")))
    }

    pub async fn state(&self, guest: Option<&str>) -> Result<State, Error> {
        self.json(Request::new("GET", route(guest, "/state"))).await
    }

    pub async fn run(
        &self,
        guest: Option<&str>,
        user: Option<&str>,
        argv: &[&str],
        stdin: Option<&str>,
        timeout: u64,
    ) -> Result<Ran, Error> {
        let user =
            user.map(|user| user.parse::<u32>().map_or_else(|_| json!(user), |uid| json!(uid)));
        let body =
            json!({"argv": argv, "stdin": stdin, "timeout": timeout, "as": user}).to_string();
        self.json(
            Request::new("POST", route(guest, "/run"))
                .body(body)
                .timeout(Duration::from_secs(timeout + SLACK_S)),
        )
        .await
    }

    pub async fn said(
        &self,
        guest: Option<&str>,
        argv: &[&str],
        timeout: u64,
    ) -> Result<String, Error> {
        let ran = self.run(guest, None, argv, None, timeout).await?;
        if ran.code != 0 {
            let said = format!("{}{}", ran.stderr, ran.stdout);
            return Err(Error::Program(format!(
                "{} exited {}: {}",
                argv[0],
                ran.code,
                said.trim()
            )));
        }
        Ok(ran.stdout)
    }
}

pub fn route(guest: Option<&str>, rest: &str) -> String {
    match guest {
        Some(guest) => format!("/v2/guests/{}{rest}", encode(guest).replace('/', "%2F")),
        None => format!("/v1{rest}"),
    }
}

pub fn long(seconds: u64) -> Duration {
    Duration::from_secs(seconds + SLACK_S)
}

fn answer(response: Response) -> Result<Vec<u8>, Error> {
    if (200..300).contains(&response.status) {
        return Ok(response.body);
    }
    let message = serde_json::from_slice::<Refusal>(&response.body)
        .map(|r| r.error)
        .unwrap_or_else(|_| String::from_utf8_lossy(&response.body).chars().take(300).collect());
    Err(Error::Api { status: response.status, message })
}

pub fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_reserved() {
        assert_eq!(encode("/sdcard/a b&c=d%é"), "/sdcard/a%20b%26c%3Dd%25%C3%A9");
    }

    #[test]
    fn routes_by_guest() {
        assert_eq!(route(None, "/run"), "/v1/run");
        assert_eq!(route(Some("f2"), "/run"), "/v2/guests/f2/run");
        assert_eq!(route(Some("My phone/2"), ""), "/v2/guests/My%20phone%2F2");
    }

    #[test]
    fn reads_refusal() {
        let refused =
            answer(Response { status: 409, body: br#"{"error":"the guest is stopped"}"#.to_vec() });
        assert_eq!(
            refused,
            Err(Error::Api { status: 409, message: "the guest is stopped".into() })
        );
    }

    #[test]
    fn keeps_plain_refusal() {
        let refused = answer(Response { status: 502, body: b"bad gateway".to_vec() });
        assert_eq!(refused, Err(Error::Api { status: 502, message: "bad gateway".into() }));
    }
}
