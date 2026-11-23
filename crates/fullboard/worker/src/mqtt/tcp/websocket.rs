use std::{pin::pin, time::Duration};

use futures_util::{
    SinkExt, StreamExt,
    future::{Either, select},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Error as WebSocketError, Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::{HeaderValue, StatusCode, header},
        protocol::WebSocketConfig,
    },
};
use worker::{Delay, Error, Result};

use super::{Transport, WRITE_TIMEOUT};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
type Upgraded<'a> = WebSocketStream<&'a mut worker::Socket>;

pub(super) async fn upgrade(wire: &mut worker::Socket, maximum: usize) -> Option<Upgraded<'_>> {
    let maximum = maximum * 2;
    let limits = WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(0)
        .max_message_size(Some(maximum))
        .max_frame_size(Some(maximum));

    match select(pin!(accept_hdr_async_with_config(wire, protocol, Some(limits))), pin!(Delay::from(HANDSHAKE_TIMEOUT)))
        .await
    {
        Either::Left((upgraded, _)) => upgraded.ok(),
        Either::Right(_) => None,
    }
}

fn protocol(request: &Request, mut response: Response) -> std::result::Result<Response, ErrorResponse> {
    let offers = request.headers().get_all(header::SEC_WEBSOCKET_PROTOCOL);
    if offers.iter().next().is_some() {
        let mqtt = offers
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.split(',').any(|protocol| protocol.trim() == "mqtt"));
        if !mqtt {
            let mut rejected = ErrorResponse::new(None);
            *rejected.status_mut() = StatusCode::BAD_REQUEST;
            return Err(rejected);
        }
        response.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("mqtt"));
    }
    response.headers_mut().insert(header::SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));
    Ok(response)
}

impl Transport for Upgraded<'_> {
    async fn receive(&mut self, buffer: &mut Vec<u8>) -> Result<bool> {
        loop {
            match self.next().await {
                Some(Ok(Message::Binary(data))) => {
                    buffer.extend_from_slice(&data);
                    return Ok(true);
                }
                Some(Ok(Message::Close(_)) | Err(WebSocketError::ConnectionClosed | WebSocketError::AlreadyClosed))
                | None => return Ok(false),
                Some(Ok(Message::Text(_))) => return Err(Error::RustError("MQTT requires binary frames".into())),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(as_worker_error(error)),
            }
        }
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        SinkExt::send(self, Message::binary(bytes.to_vec())).await.map_err(as_worker_error)
    }

    async fn finish(&mut self) {
        let _ = select(pin!(SinkExt::close(self)), pin!(Delay::from(WRITE_TIMEOUT))).await;
        let _ = self.get_mut().close().await;
    }
}

fn as_worker_error(error: WebSocketError) -> Error {
    match error {
        WebSocketError::Io(error) => Error::Io(error),
        _ => Error::RustError(error.to_string()),
    }
}
