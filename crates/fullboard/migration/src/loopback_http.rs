use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::Duration,
};

use http::Request;
use serde_json::Value;

use crate::Result;

pub fn read(stream: &mut TcpStream) -> Result<Option<Request<Vec<u8>>>> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut input = BufReader::new(stream);
    let mut first = String::new();
    if input.by_ref().take(8_192).read_line(&mut first)? == 0 {
        return Ok(None);
    }
    let mut words = first.split_ascii_whitespace();
    let (Some(method), Some(path), Some("HTTP/1.1" | "HTTP/1.0"), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Err("invalid loopback fixture request line".into());
    };
    if !path.starts_with('/') || path.starts_with("//") {
        return Err("fixture request must use a relative HTTP path".into());
    }
    let mut request = Request::builder().method(method).uri(path);
    let mut size = None;
    let mut remaining = 16_384;
    loop {
        let mut header = String::new();
        let read = input.by_ref().take(remaining).read_line(&mut header)? as u64;
        remaining -= read;
        if read == 0 || remaining == 0 || !header.ends_with("\r\n") {
            return Err("invalid loopback fixture headers".into());
        }
        if header == "\r\n" {
            break;
        }
        let Some((key, value)) = header.trim_end().split_once(':') else {
            return Err("invalid loopback fixture header".into());
        };
        if key.eq_ignore_ascii_case("content-length") && size.replace(value.trim().parse::<usize>()?).is_some() {
            return Err("duplicate fixture content length".into());
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err("unexpected transfer encoding in fixture request".into());
        }
        request = request.header(key, value.trim());
    }
    let size = size.unwrap_or(0);
    if size > 16_384 {
        return Err("fixture body exceeds size limit".into());
    }
    let mut body = vec![0; size];
    input.read_exact(&mut body)?;
    Ok(Some(request.body(body)?))
}

pub fn json(stream: &mut TcpStream, status: u16, data: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(data)?;
    respond(stream, status, "application/json", &bytes)
}

pub fn respond(stream: &mut TcpStream, status: u16, media: &str, bytes: &[u8]) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len(),
    )?;
    stream.write_all(bytes)?;
    Ok(())
}
