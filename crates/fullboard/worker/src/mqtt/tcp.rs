use std::{pin::pin, time::Duration};

use futures_util::future::{Either, select};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use worker::{Date, Delay, Env, Result, d1::D1Database};

use crate::identifiers;

use super::{CHECK_INTERVAL, Socket, auth, handle_packet, maintain, maximum_packet, packet, subscriptions};

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn accept(mut wire: worker::Socket, env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let id = identifiers::mutation_token()?;
    let result = serve(&mut wire, env, &db, &id).await;
    if let Ok(Some(reason)) = result
        && reason != 0
    {
        let _ = write(&mut wire, &packet::close_packet(reason)).await;
    }
    let _ = wire.close().await;
    let released = auth::release(&db, &id).await;
    result?;
    released
}

async fn serve(wire: &mut worker::Socket, env: &Env, db: &D1Database, id: &str) -> Result<Option<u8>> {
    let mut socket = Socket { last_active: Date::now().as_millis(), ..Socket::default() };
    let maximum = maximum_packet(env);
    let interval = CHECK_INTERVAL.as_millis() as u64;
    let mut next_check = socket.last_active + interval;
    let mut chunk = [0; 4096];
    let mut buffer = Vec::new();

    loop {
        let now = Date::now().as_millis();
        if now >= next_check {
            if let Some(reason) = maintain(db, id, &mut socket, now).await? {
                return Ok(Some(reason));
            }
            let mut send = async |bytes: &[u8]| write(wire, bytes).await;
            if let Some(reason) = subscriptions::flush(db, &mut send, &mut socket, None).await? {
                return Ok(Some(reason));
            }
            next_check = now + interval;
        }

        // The SDK keeps any pending JS stream read inside the socket when the timer wins.
        let delay = Delay::from(Duration::from_millis(next_check.saturating_sub(Date::now().as_millis())));
        let read = match select(pin!(wire.read(&mut chunk)), pin!(delay)).await {
            Either::Left((read, _)) => read?,
            Either::Right(_) => continue,
        };
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
        let mut send = async |bytes: &[u8]| write(wire, bytes).await;
        let mut consumed = 0;
        while consumed < buffer.len() {
            let (len, header, body) = match packet::frame(&buffer[consumed..], maximum) {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(_) => return Ok(Some(0x81)),
            };
            if let Some(reason) = handle_packet(env, db, &mut send, id, &mut socket, header, body).await? {
                return Ok(Some(reason));
            }
            socket.last_active = Date::now().as_millis();
            consumed += len;
        }
        buffer.drain(..consumed);
        if consumed != 0
            && let Some(reason) = subscriptions::flush(db, &mut send, &mut socket, None).await?
        {
            return Ok(Some(reason));
        }
    }
}

async fn write(wire: &mut worker::Socket, bytes: &[u8]) -> Result<()> {
    match select(pin!(wire.write_all(bytes)), pin!(Delay::from(WRITE_TIMEOUT))).await {
        Either::Left((written, _)) => Ok(written?),
        Either::Right(_) => Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
    }
}
