//! Minimal MQTT 3.1.1/5 client framing for the realtime parity harness.
//!
//! Only the packets the broker contract exposes to a client are modelled: CONNECT,
//! SUBSCRIBE, PUBLISH, PUBACK, PINGREQ and DISCONNECT on the way out, and
//! CONNACK, SUBACK, UNSUBACK, PUBLISH, PUBACK, PINGRESP, DISCONNECT and AUTH on
//! the way in. Every decoded packet becomes a deterministic JSON object so the
//! reference and candidate frames can be diffed without a packet library.

use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

use crate::Result;

/// A single client frame is capped well above the broker's 64 KB packet limit so an
/// oversized packet is reported as a decoding failure instead of allocating forever.
pub const MAX_PACKET: usize = 1_048_576;

pub struct Frame {
    pub header: u8,
    pub body: Vec<u8>,
}

/// Removes the first complete packet from `buffer` and returns it.
pub fn take(buffer: &mut Vec<u8>) -> Result<Option<Frame>> {
    let Some(&header) = buffer.first() else { return Ok(None) };
    let mut size = 0usize;
    let mut digits = 0usize;
    let mut complete = false;
    for index in 0..4 {
        let Some(&byte) = buffer.get(1 + index) else { return Ok(None) };
        size |= usize::from(byte & 0x7f) << (7 * index);
        digits = index + 1;
        if byte & 0x80 == 0 {
            complete = true;
            break;
        }
    }
    if !complete {
        return Err("malformed MQTT remaining length".into());
    }
    let total = 1 + digits + size;
    if total > MAX_PACKET {
        return Err("MQTT packet exceeds the harness limit".into());
    }
    if buffer.len() < total {
        return Ok(None);
    }
    let body = buffer[1 + digits..total].to_vec();
    buffer.drain(..total);
    Ok(Some(Frame { header, body }))
}

fn push_length(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        out.push(byte | if value == 0 { 0 } else { 0x80 });
        if value == 0 {
            return;
        }
    }
}

fn push_text(out: &mut Vec<u8>, text: &str) -> Result<()> {
    let size = u16::try_from(text.len()).map_err(|_| "MQTT string is too long")?;
    out.extend(size.to_be_bytes());
    out.extend(text.as_bytes());
    Ok(())
}

fn push_binary(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let size = u16::try_from(bytes.len()).map_err(|_| "MQTT binary property is too long")?;
    out.extend(size.to_be_bytes());
    out.extend(bytes);
    Ok(())
}

fn packet(header: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    out.push(header);
    push_length(&mut out, body.len());
    out.extend(body);
    out
}

pub fn connect(
    version: u8,
    project: &str,
    client: &str,
    clean: bool,
    keep_alive: u16,
    method: &str,
    credential: &str,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    push_text(&mut body, "MQTT")?;
    body.push(version);
    body.push(if clean { 2 } else { 0 });
    body.extend(keep_alive.to_be_bytes());
    if version == 5 {
        let mut properties = Vec::new();
        properties.push(0x26);
        push_text(&mut properties, "projectId")?;
        push_text(&mut properties, project)?;
        if !method.is_empty() {
            properties.push(0x15);
            push_text(&mut properties, method)?;
        }
        if !credential.is_empty() {
            properties.push(0x16);
            push_binary(&mut properties, credential.as_bytes())?;
        }
        push_length(&mut body, properties.len());
        body.extend(properties);
    }
    push_text(&mut body, client)?;
    Ok(packet(0x10, &body))
}

pub fn subscribe(version: u8, id: u16, filters: &[(String, u8)]) -> Result<Vec<u8>> {
    let mut body = Vec::from(id.to_be_bytes());
    if version >= 5 {
        push_length(&mut body, 0);
    }
    for (filter, qos) in filters {
        push_text(&mut body, filter)?;
        body.push(*qos & 3);
    }
    Ok(packet(0x82, &body))
}

pub fn unsubscribe(version: u8, id: u16, filters: &[String]) -> Result<Vec<u8>> {
    let mut body = Vec::from(id.to_be_bytes());
    if version >= 5 {
        push_length(&mut body, 0);
    }
    for filter in filters {
        push_text(&mut body, filter)?;
    }
    Ok(packet(0xa2, &body))
}

pub fn publish(
    version: u8,
    topic: &str,
    qos: u8,
    id: Option<u16>,
    payload: &[u8],
    retain: bool,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    push_text(&mut body, topic)?;
    if let Some(id) = id {
        body.extend(id.to_be_bytes());
    }
    if version >= 5 {
        push_length(&mut body, 0);
    }
    body.extend(payload);
    Ok(packet(0x30 | (qos << 1) | u8::from(retain), &body))
}

pub fn puback(version: u8, id: u16, reason: u8) -> Vec<u8> {
    let mut body = Vec::from(id.to_be_bytes());
    if version >= 5 && reason != 0 {
        body.push(reason);
        body.push(0);
    }
    packet(0x40, &body)
}

pub fn pingreq() -> Vec<u8> {
    vec![0xc0, 0]
}

pub fn disconnect() -> Vec<u8> {
    packet(0xe0, &[])
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let (bytes, tail) = self.0.split_at_checked(size).ok_or("truncated MQTT packet")?;
        self.0 = tail;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn word(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn long(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn varint(&mut self) -> Result<usize> {
        let mut value = 0usize;
        for index in 0..4 {
            let byte = self.byte()?;
            value |= usize::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("malformed MQTT variable byte integer".into())
    }

    fn binary(&mut self) -> Result<&'a [u8]> {
        let size = usize::from(self.word()?);
        self.take(size)
    }

    fn text(&mut self) -> Result<&'a str> {
        std::str::from_utf8(self.binary()?).map_err(|_| "MQTT string is not UTF-8".into())
    }

    fn end(&self) -> Result<()> {
        self.0.is_empty().then_some(()).ok_or_else(|| "trailing bytes in MQTT packet".into())
    }
}

#[derive(Default)]
struct Properties {
    method: Option<String>,
    keep_alive: Option<u16>,
    diagnostic: Option<String>,
    maximum_qos: Option<u8>,
    retain_available: Option<u8>,
    wildcard_available: Option<u8>,
    shared_available: Option<u8>,
    subscription_identifier: Option<usize>,
    user_properties: BTreeMap<String, String>,
}

fn properties(input: &mut Reader<'_>, out: &mut Properties) -> Result<()> {
    let size = input.varint()?;
    let mut properties = Reader(input.take(size)?);
    while !properties.0.is_empty() {
        let id = properties.varint()?;
        match id {
            0x01 | 0x17 | 0x19 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2a => {
                let value = properties.byte()?;
                match id {
                    0x24 => out.maximum_qos = Some(value),
                    0x25 => out.retain_available = Some(value),
                    0x28 => out.wildcard_available = Some(value),
                    0x2a => out.shared_available = Some(value),
                    _ => {}
                }
            }
            0x02 | 0x11 | 0x18 | 0x27 => {
                properties.long()?;
            }
            0x03 | 0x08 | 0x12 | 0x15 | 0x1a | 0x1c | 0x1f => {
                let text = properties.text()?.to_owned();
                match id {
                    0x15 => out.method = Some(text),
                    0x1f => out.diagnostic = Some(text),
                    _ => {}
                }
            }
            0x09 | 0x16 => {
                properties.binary()?;
            }
            0x0b => {
                out.subscription_identifier = Some(properties.varint()?);
            }
            0x13 => {
                out.keep_alive = Some(properties.word()?);
            }
            0x21 | 0x22 | 0x23 => {
                properties.word()?;
            }
            0x26 => {
                let name = properties.text()?.to_owned();
                let value = properties.text()?.to_owned();
                out.user_properties.insert(name, value);
            }
            _ => return Err(format!("unsupported MQTT property 0x{id:02x}").into()),
        }
    }
    Ok(())
}

fn payload(bytes: &[u8]) -> (String, Value) {
    match serde_json::from_slice(bytes) {
        Ok(value) => ("payload".to_owned(), value),
        Err(_) => match std::str::from_utf8(bytes) {
            Ok(text) => ("payload".to_owned(), json!(text)),
            Err(_) => ("payload_base64".to_owned(), json!(STANDARD.encode(bytes))),
        },
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

pub fn decode(frame: &Frame, version: u8) -> Result<Value> {
    let kind = frame.header >> 4;
    let flags = frame.header & 0x0f;
    let mut input = Reader(&frame.body);
    let mut output = Map::new();
    output.insert("type".to_owned(), json!("packet"));
    output.insert("kind".to_owned(), json!(kind));
    match kind {
        2 => {
            let session_present = input.byte()? != 0;
            let reason = input.byte()?;
            let mut decoded = Properties::default();
            if version >= 5 {
                properties(&mut input, &mut decoded)?;
            }
            input.end()?;
            output.insert("type".to_owned(), json!("connack"));
            output.insert("session_present".to_owned(), json!(session_present));
            output.insert("reason".to_owned(), json!(reason));
            output.insert("method".to_owned(), json!(decoded.method));
            output.insert("keep_alive".to_owned(), json!(decoded.keep_alive));
            output.insert("diagnostic".to_owned(), json!(decoded.diagnostic));
            output.insert("maximum_qos".to_owned(), json!(decoded.maximum_qos));
            output.insert("retain_available".to_owned(), json!(decoded.retain_available));
            output.insert("wildcard_available".to_owned(), json!(decoded.wildcard_available));
            output.insert("user_properties".to_owned(), json!(decoded.user_properties));
        }
        3 => {
            let topic = input.text()?.to_owned();
            let qos = (frame.header >> 1) & 3;
            let dup = frame.header & 8 != 0;
            let retain = frame.header & 1 != 0;
            let id = if qos > 0 { Some(input.word()?) } else { None };
            if version >= 5 {
                let mut decoded = Properties::default();
                properties(&mut input, &mut decoded)?;
            }
            let (field, value) = payload(input.0);
            output.insert("type".to_owned(), json!("publish"));
            output.insert("topic".to_owned(), json!(topic));
            output.insert("qos".to_owned(), json!(qos));
            output.insert("dup".to_owned(), json!(dup));
            output.insert("retain".to_owned(), json!(retain));
            output.insert("id".to_owned(), json!(id));
            output.insert(field, value);
        }
        4 => {
            let id = input.word()?;
            let reason = if input.0.is_empty() { 0 } else { input.byte()? };
            if version >= 5 && !input.0.is_empty() {
                let mut decoded = Properties::default();
                properties(&mut input, &mut decoded)?;
            }
            input.end()?;
            output.insert("type".to_owned(), json!("puback"));
            output.insert("id".to_owned(), json!(id));
            output.insert("reason".to_owned(), json!(reason));
        }
        9 | 11 => {
            let id = input.word()?;
            let mut decoded = Properties::default();
            if version >= 5 {
                properties(&mut input, &mut decoded)?;
            }
            let reasons = input.0.to_vec();
            output.insert("type".to_owned(), json!(if kind == 9 { "suback" } else { "unsuback" }));
            output.insert("id".to_owned(), json!(id));
            output.insert("reasons".to_owned(), json!(reasons));
            output.insert("subscription_identifier".to_owned(), json!(decoded.subscription_identifier));
            output.insert("diagnostic".to_owned(), json!(decoded.diagnostic));
        }
        13 => {
            input.end()?;
            output.insert("type".to_owned(), json!("pingresp"));
        }
        14 => {
            let reason = if input.0.is_empty() { 0 } else { input.byte()? };
            let mut decoded = Properties::default();
            if !input.0.is_empty() {
                properties(&mut input, &mut decoded)?;
            }
            input.end()?;
            output.insert("type".to_owned(), json!("disconnect"));
            output.insert("reason".to_owned(), json!(reason));
            output.insert("diagnostic".to_owned(), json!(decoded.diagnostic));
        }
        15 => {
            let reason = input.byte()?;
            let mut decoded = Properties::default();
            if !input.0.is_empty() {
                properties(&mut input, &mut decoded)?;
            }
            input.end()?;
            output.insert("type".to_owned(), json!("auth"));
            output.insert("reason".to_owned(), json!(reason));
            output.insert("method".to_owned(), json!(decoded.method));
            output.insert("diagnostic".to_owned(), json!(decoded.diagnostic));
        }
        _ => {
            output.insert("flags".to_owned(), json!(flags));
            output.insert("body_hex".to_owned(), json!(hex(&frame.body)));
        }
    }
    Ok(Value::Object(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_round_trips_through_subscribe_and_publish() {
        let mut buffer = connect(5, "project", "client", true, 60, "appwrite-session", "secret").unwrap();
        buffer.extend(subscribe(5, 7, &[("topic".into(), 1)]).unwrap());
        buffer.extend(publish(5, "topic", 1, Some(3), br#"{"messageId":"one"}"#, false).unwrap());
        let frame = take(&mut buffer).unwrap().unwrap();
        assert_eq!(frame.header, 0x10);
        let frame = take(&mut buffer).unwrap().unwrap();
        assert_eq!(frame.header, 0x82);
        let frame = take(&mut buffer).unwrap().unwrap();
        let decoded = decode(&frame, 5).unwrap();
        assert_eq!(decoded["type"], json!("publish"));
        assert_eq!(decoded["payload"]["messageId"], json!("one"));
        assert!(take(&mut buffer).unwrap().is_none());
    }

    #[test]
    fn decode_connack_and_suback() {
        let decoded = decode(&Frame { header: 0x20, body: vec![0, 0, 3, 0x13, 0, 60] }, 5).unwrap();
        assert_eq!(decoded["type"], json!("connack"));
        assert_eq!(decoded["keep_alive"], json!(60));
        let decoded = decode(&Frame { header: 0x90, body: vec![0, 1, 0, 0, 1] }, 5).unwrap();
        assert_eq!(decoded["reasons"], json!([0, 1]));
    }
}