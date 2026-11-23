use futures_util::StreamExt;
use worker::{AbortSignal, Env, Fetch, Request, RequestInit, RequestRedirect, Url};

use crate::{oauth2_mock, origin};

const MAX_RESPONSE_BYTES: usize = 65_536;

pub(in crate::account) enum Error {
    Status(u16),
    Transport,
}

pub(in crate::account) struct Transport {
    fixture: Option<Url>,
}

impl Transport {
    pub fn for_request(request: &Request, env: &Env) -> worker::Result<Self> {
        let fixture = if let Some(value) = origin::variable(env, "APP_OAUTH2_FIXTURE_ORIGIN") {
            let url = Url::parse(&value)?;
            if !oauth2_mock::allowed(&request.url()?, env)
                || url.scheme() != "http"
                || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
                || url.port().is_none()
                || url.port() == Some(0)
                || url.path() != "/"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(worker::Error::RustError("invalid OAuth2 fixture origin".to_owned()));
            }
            Some(url)
        } else {
            None
        };
        Ok(Self { fixture })
    }

    pub fn target(&self, endpoint: &Url) -> Url {
        let Some(fixture) = &self.fixture else { return endpoint.clone() };
        let mut local = fixture.clone();
        local.set_path(&format!("/{}{}", endpoint.host_str().unwrap_or_default(), endpoint.path()));
        local.set_query(endpoint.query());
        local
    }

    pub async fn send(&self, endpoint: &Url, init: RequestInit) -> Result<Vec<u8>, Error> {
        send(&self.target(endpoint), init).await
    }
}

async fn send(url: &Url, mut init: RequestInit) -> Result<Vec<u8>, Error> {
    init.with_redirect(RequestRedirect::Manual);
    let request = Request::new_with_init(url.as_str(), &init).map_err(|_| Error::Transport)?;
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(10_000).into();
    let mut response = Fetch::Request(request).send_with_signal(&signal).await.map_err(|_| Error::Transport)?;
    if !(200..300).contains(&response.status_code()) {
        return Err(Error::Status(response.status_code()));
    }
    let mut bytes = Vec::new();
    let mut stream = response.stream().map_err(|_| Error::Transport)?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Error::Transport)?;
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(Error::Transport);
        }
        bytes.extend(chunk);
    }
    Ok(bytes)
}
