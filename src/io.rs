use std::{error::Error as _, future::Future, time::Duration};

use crate::{Error, Pairing, pair::UNPAIRED};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub target: String,
    pub body: Vec<u8>,
    pub timeout: Duration,
}

impl Request {
    pub fn new(method: &'static str, target: impl Into<String>) -> Self {
        Self { method, target: target.into(), body: Vec::new(), timeout: Duration::from_secs(30) }
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Forward(u16),
    Wifi,
}

pub trait Io: Send + Sync + 'static {
    fn http(
        &self,
        to: Endpoint,
        request: Request,
    ) -> impl Future<Output = Result<Response, Error>> + Send;

    fn adb(
        &self,
        args: Vec<String>,
        timeout: Duration,
    ) -> impl Future<Output = Result<Vec<u8>, Error>> + Send;
}

pub struct System {
    client: reqwest::Client,
    wifi: Option<(Pairing, reqwest::Client)>,
}

impl System {
    pub fn new() -> Result<Self, Error> {
        let client =
            reqwest::Client::builder().build().map_err(|e| Error::Transport(e.to_string()))?;
        Ok(Self { client, wifi: None })
    }

    pub fn paired(pairing: Pairing) -> Result<Self, Error> {
        let tls = pairing.tls().map_err(Error::Transport)?;
        let client = reqwest::Client::builder().tls_backend_preconfigured(tls).build();
        let client = client.map_err(|e| Error::Transport(e.to_string()))?;
        Ok(Self { wifi: Some((pairing, client)), ..Self::new()? })
    }
}

fn causes(error: &reqwest::Error) -> String {
    let mut said = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        said = format!("{said}: {e}");
        cause = e.source();
    }
    said
}

impl Io for System {
    async fn http(&self, to: Endpoint, request: Request) -> Result<Response, Error> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|e| Error::Transport(e.to_string()))?;
        let call = match (to, &self.wifi) {
            (Endpoint::Forward(port), _) => {
                self.client.request(method, format!("http://127.0.0.1:{port}{}", request.target))
            }
            (Endpoint::Wifi, Some((pairing, client))) => client
                .request(method, format!("https://{}{}", pairing.place(), request.target))
                .header("Authorization", pairing.bearer()),
            (Endpoint::Wifi, None) => {
                return Err(Error::Transport("no phone is paired over Wi-Fi".into()));
            }
        };
        let response =
            call.timeout(request.timeout).body(request.body).send().await.map_err(|e| {
                let refused = e.is_connect() && matches!(to, Endpoint::Forward(_));
                let said = causes(&e.without_url());
                if said.contains(UNPAIRED) {
                    Error::Unpaired
                } else if refused {
                    Error::Refused(said)
                } else {
                    Error::Transport(said)
                }
            })?;
        let status = response.status().as_u16();
        let body =
            response.bytes().await.map_err(|e| Error::Transport(causes(&e.without_url())))?;
        Ok(Response { status, body: body.into() })
    }

    async fn adb(&self, args: Vec<String>, timeout: Duration) -> Result<Vec<u8>, Error> {
        let run = tokio::process::Command::new("adb").args(&args).kill_on_drop(true).output();
        let output = tokio::time::timeout(timeout, run)
            .await
            .map_err(|_| Error::Adb(format!("no answer within {} s", timeout.as_secs())))?
            .map_err(|e| Error::Adb(e.to_string()))?;
        if !output.status.success() {
            let said = [output.stderr, output.stdout].concat();
            return Err(Error::Adb(String::from_utf8_lossy(&said).trim().to_owned()));
        }
        Ok(output.stdout)
    }
}
