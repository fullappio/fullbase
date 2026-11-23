use futures_util::StreamExt;
use worker::{AbortSignal, Fetch, Request, RequestInit, RequestRedirect, Url};

const MAX_RESPONSE_BYTES: usize = 65_536;

pub(in crate::account) enum Error {
    Status(u16),
    Transport,
}

pub(in crate::account) async fn send(url: &Url, mut init: RequestInit) -> Result<Vec<u8>, Error> {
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
