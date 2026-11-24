mod websocket;

use std::{pin::pin, time::Duration};

use futures_util::future::{Either, select};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use worker::{Date, Delay, Env, Result, d1::D1Database};

use crate::identifiers;

use super::{CHECK_INTERVAL, Socket, auth, handle_packet, maintain, maximum_packet, packet, subscriptions};

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const WEBSOCKET_PORT: u16 = 8084;

trait Transport {
    async fn receive(&mut self, buffer: &mut Vec<u8>) -> Result<bool>;
    async fn send(&mut self, bytes: &[u8]) -> Result<()>;
    async fn finish(&mut self);
}

pub(crate) async fn accept(mut wire: worker::Socket, env: &Env) -> Result<()> {
    let address = wire.opened().await?.local_address;
    let port = address.as_deref().and_then(|address| address.rsplit_once(':')).and_then(|(_, port)| port.parse().ok());
    if port == Some(WEBSOCKET_PORT) {
        if let Some(mut upgraded) = websocket::upgrade(&mut wire, maximum_packet(env)).await {
            return run(&mut upgraded, env).await;
        }
        let _ = wire.close().await;
        return Ok(());
    }
    run(&mut wire, env).await
}

async fn run(wire: &mut impl Transport, env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let id = identifiers::mutation_token()?;
    let result = serve(wire, env, &db, &id).await;
    if let Ok(Some((reason, version))) = result
        && reason != 0
    {
        let frame = packet::close_packet(reason, version);
        if !frame.is_empty() {
            let _ = write(wire, &frame).await;
        }
    }
    wire.finish().await;
    let released = auth::release(&db, &id).await;
    result?;
    released
}

async fn serve(wire: &mut impl Transport, env: &Env, db: &D1Database, id: &str) -> Result<Option<(u8, u8)>> {
    let mut socket = Socket { last_active: Date::now().as_millis(), ..Socket::default() };
    let maximum = maximum_packet(env);
    let interval = CHECK_INTERVAL.as_millis() as u64;
    let mut next_check = socket.last_active + interval;
    let mut buffer = Vec::new();

    loop {
        let now = Date::now().as_millis();
        if now >= next_check {
            if let Some(reason) = maintain(db, id, &mut socket, now).await? {
                return Ok(Some((reason, socket.version)));
            }
            let mut send = async |bytes: &[u8]| write(wire, bytes).await;
            if let Some(reason) = subscriptions::flush(db, &mut send, &mut socket, None).await? {
                return Ok(Some((reason, socket.version)));
            }
            next_check = now + interval;
        }

        let delay = Delay::from(Duration::from_millis(next_check.saturating_sub(Date::now().as_millis())));
        let received = match select(pin!(wire.receive(&mut buffer)), pin!(delay)).await {
            Either::Left((read, _)) => read?,
            Either::Right(_) => continue,
        };
        if !received {
            return Ok(None);
        }
        let mut send = async |bytes: &[u8]| write(wire, bytes).await;
        let mut consumed = 0;
        while consumed < buffer.len() {
            let (len, header, body) = match packet::frame(&buffer[consumed..], maximum) {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(packet::Invalid::Oversize) => return Ok(Some((0x95, socket.version))),
                Err(_) => return Ok(Some((0x81, socket.version))),
            };
            if let Some(reason) = handle_packet(env, db, &mut send, id, &mut socket, header, body).await? {
                return Ok(Some((reason, socket.version)));
            }
            socket.last_active = Date::now().as_millis();
            consumed += len;
        }
        buffer.drain(..consumed);
        if consumed != 0
            && let Some(reason) = subscriptions::flush(db, &mut send, &mut socket, None).await?
        {
            return Ok(Some((reason, socket.version)));
        }
    }
}

async fn write(wire: &mut impl Transport, bytes: &[u8]) -> Result<()> {
    match select(pin!(wire.send(bytes)), pin!(Delay::from(WRITE_TIMEOUT))).await {
        Either::Left((written, _)) => written,
        Either::Right(_) => Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
    }
}

impl Transport for worker::Socket {
    async fn receive(&mut self, buffer: &mut Vec<u8>) -> Result<bool> {
        // The SDK retains a pending stream read when an alarm wins the select.
        let mut chunk = [0; 4096];
        let read = self.read(&mut chunk).await?;
        buffer.extend_from_slice(&chunk[..read]);
        Ok(read != 0)
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        Ok(self.write_all(bytes).await?)
    }

    async fn finish(&mut self) {
        let _ = self.close().await;
    }
}
