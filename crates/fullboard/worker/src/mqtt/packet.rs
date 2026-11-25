use std::collections::BTreeSet;

pub(super) const PACKET_MAX: usize = 268_435_455;
pub(super) const UNAUTHORIZED: &str = "The current user is not authorized to perform the requested action.";
pub(super) const RATE_LIMITED: &str =
    "Rate limit for the current endpoint has been exceeded. Please try again after some time.";

/// Why a control packet could not be decoded. The distinction reaches the wire: a declared
/// remaining length over the server maximum is `0x95` (packet too large), while a broken
/// variable header is `0x81` (malformed packet).
#[derive(Debug)]
pub(super) enum Invalid {
    Malformed,
    Oversize,
}

type Read<T> = Result<T, Invalid>;

pub(super) fn frame(bytes: &[u8], maximum: usize) -> Read<Option<(usize, u8, &[u8])>> {
    let Some(&header) = bytes.first() else { return Ok(None) };
    let Some((size, digits)) = length(&bytes[1..])? else { return Ok(None) };
    let end = 1 + digits + size;
    if end > maximum {
        return Err(Invalid::Oversize);
    }
    Ok(bytes.get(1 + digits..end).map(|body| (end, header, body)))
}

fn length(bytes: &[u8]) -> Read<Option<(usize, usize)>> {
    let mut result = 0;
    for index in 0..4 {
        let Some(&byte) = bytes.get(index) else { return Ok(None) };
        result |= usize::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            if index > 0 && byte == 0 {
                return Err(Invalid::Malformed);
            }
            return Ok(Some((result, index + 1)));
        }
    }
    Err(Invalid::Malformed)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, size: usize) -> Read<&'a [u8]> {
        let (bytes, tail) = self.0.split_at_checked(size).ok_or(Invalid::Malformed)?;
        self.0 = tail;
        Ok(bytes)
    }

    fn byte(&mut self) -> Read<u8> {
        Ok(self.take(1)?[0])
    }

    fn word(&mut self) -> Read<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn long(&mut self) -> Read<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn binary(&mut self) -> Read<&'a [u8]> {
        let size = usize::from(self.word()?);
        self.take(size)
    }

    fn text(&mut self) -> Read<&'a str> {
        let text = std::str::from_utf8(self.binary()?).map_err(|_| Invalid::Malformed)?;
        if text.contains('\0') {
            return Err(Invalid::Malformed);
        }
        Ok(text)
    }

    fn varint(&mut self) -> Read<usize> {
        let (size, digits) = length(self.0)?.ok_or(Invalid::Malformed)?;
        self.take(digits)?;
        Ok(size)
    }

    fn properties(&mut self) -> Read<Self> {
        let size = self.varint()?;
        Ok(Self(self.take(size)?))
    }

    fn end(&self) -> Read<()> {
        self.0.is_empty().then_some(()).ok_or(Invalid::Malformed)
    }
}

#[derive(Default)]
pub(super) struct Auth<'a> {
    pub(super) project: &'a str,
    pub(super) method: &'a str,
    pub(super) credential: &'a [u8],
    pub(super) receive_maximum: Option<u16>,
    pub(super) maximum_packet: Option<u32>,
}

pub(super) struct Connect<'a> {
    pub(super) version: u8,
    pub(super) clean: bool,
    pub(super) client: &'a str,
    pub(super) keep_alive: u16,
    pub(super) auth: Auth<'a>,
}

impl<'a> Auth<'a> {
    fn properties(mut properties: Reader<'a>, connect: bool) -> Read<Self> {
        let mut auth = Self::default();
        let mut fields = BTreeSet::new();
        while !properties.0.is_empty() {
            let property = properties.varint()?;
            if property != 0x26 && !fields.insert(property) {
                return Err(Invalid::Malformed);
            }
            match property {
                0x15 => auth.method = properties.text()?,
                0x16 => auth.credential = properties.binary()?,
                0x26 => {
                    let name = properties.text()?;
                    let value = properties.text()?;
                    if name == "projectId" {
                        auth.project = value;
                    }
                }
                0x11 if connect => {
                    properties.long()?;
                }
                0x21 if connect => {
                    let maximum = properties.word()?;
                    if maximum == 0 {
                        return Err(Invalid::Malformed);
                    }
                    auth.receive_maximum = Some(maximum);
                }
                0x27 if connect => {
                    let maximum = properties.long()?;
                    if maximum == 0 {
                        return Err(Invalid::Malformed);
                    }
                    auth.maximum_packet = Some(maximum);
                }
                0x22 if connect => {
                    properties.word()?;
                }
                0x17 | 0x19 if connect => {
                    if properties.byte()? > 1 {
                        return Err(Invalid::Malformed);
                    }
                }
                0x1f if !connect => {
                    properties.text()?;
                }
                _ => return Err(Invalid::Malformed),
            }
        }
        if !auth.credential.is_empty() && auth.method.is_empty() {
            return Err(Invalid::Malformed);
        }
        Ok(auth)
    }
}

pub(super) fn connect(body: &[u8]) -> Read<Connect<'_>> {
    let mut input = Reader(body);
    if input.text()? != "MQTT" {
        return Err(Invalid::Malformed);
    }
    let version = input.byte()?;
    let flags = input.byte()?;
    let will = flags & 4 != 0;
    // 3.1.1 §3.1.2.9 and 5.0 §3.1.2.9: the Password Flag may only be set with the User Name Flag.
    if !matches!(version, 4 | 5)
        || flags & 1 != 0
        || (!will && flags & 0x38 != 0)
        || flags & 0x18 == 0x18
        || flags & 0x40 != 0 && flags & 0x80 == 0
    {
        return Err(Invalid::Malformed);
    }
    let keep_alive = input.word()?;
    let auth = if version == 5 { Auth::properties(input.properties()?, true)? } else { Auth::default() };
    let client = input.text()?;
    if will {
        if version == 5 {
            input.properties()?;
        }
        input.text()?;
        input.binary()?;
    }
    if flags & 0x80 != 0 {
        input.text()?;
    }
    if flags & 0x40 != 0 {
        input.binary()?;
    }
    input.end()?;
    Ok(Connect { version, client, keep_alive, auth, clean: flags & 2 != 0 })
}

pub(super) fn authenticate(body: &[u8]) -> Read<Auth<'_>> {
    let mut input = Reader(body);
    if input.byte()? != 0x19 {
        return Err(Invalid::Malformed);
    }
    let auth = Auth::properties(input.properties()?, false)?;
    input.end()?;
    Ok(auth)
}

pub(super) struct Filter<'a> {
    pub(super) topic: &'a str,
    pub(super) qos: u8,
}

pub(super) fn subscribe(body: &[u8], limit: usize, version: u8) -> Read<(u16, Option<Vec<Filter<'_>>>)> {
    let mut input = Reader(body);
    let id = packet_id(&mut input)?;
    if version >= 5 {
        let mut properties = input.properties()?;
        let mut identifier = false;
        while !properties.0.is_empty() {
            match properties.varint()? {
                0x0b if !identifier => {
                    if properties.varint()? == 0 {
                        return Err(Invalid::Malformed);
                    }
                    identifier = true;
                }
                0x26 => {
                    properties.text()?;
                    properties.text()?;
                }
                _ => return Err(Invalid::Malformed),
            }
        }
    }
    if input.0.is_empty() {
        return Err(Invalid::Malformed);
    }
    let mut filters = Some(Vec::new());
    while !input.0.is_empty() {
        let topic = input.text()?;
        let options = input.byte()?;
        let qos = options & 3;
        if topic.is_empty() || qos > 2 || options & 0xc0 != 0 || (version >= 5 && (options >> 4) & 3 == 3) {
            return Err(Invalid::Malformed);
        }
        if let Some(accepted) = &mut filters {
            if accepted.len() == limit {
                filters = None;
            } else {
                accepted.push(Filter { topic, qos });
            }
        }
    }
    Ok((id, filters))
}

pub(super) fn unsubscribe(body: &[u8], version: u8) -> Read<(u16, Vec<&str>)> {
    let mut input = Reader(body);
    let id = packet_id(&mut input)?;
    if version >= 5 {
        let mut properties = input.properties()?;
        while !properties.0.is_empty() {
            if properties.varint()? != 0x26 {
                return Err(Invalid::Malformed);
            }
            properties.text()?;
            properties.text()?;
        }
    }
    let mut filters = Vec::new();
    while !input.0.is_empty() {
        let filter = input.text()?;
        if filter.is_empty() {
            return Err(Invalid::Malformed);
        }
        filters.push(filter);
    }
    if filters.is_empty() {
        return Err(Invalid::Malformed);
    }
    Ok((id, filters))
}

fn packet_id(input: &mut Reader<'_>) -> Read<u16> {
    let id = input.word()?;
    (id != 0).then_some(id).ok_or(Invalid::Malformed)
}

pub(super) fn puback(body: &[u8]) -> Read<(u16, u8)> {
    let mut input = Reader(body);
    let id = packet_id(&mut input)?;
    let reason = if input.0.is_empty() { 0 } else { input.byte()? };
    if !matches!(reason, 0 | 0x10 | 0x80 | 0x83 | 0x87 | 0x90 | 0x91 | 0x97 | 0x99) {
        return Err(Invalid::Malformed);
    }
    if !input.0.is_empty() {
        input.properties()?;
    }
    input.end()?;
    Ok((id, reason))
}

/// A client PUBLISH is accepted structurally but never routed: the broker is push-only, as in
/// the reference. The packet identifier is returned so the matching acknowledgement can carry
/// it; a QoS 2 publish is refused by the caller because the broker grants at most QoS 1.
pub(super) enum Incoming {
    Qos0,
    Qos1(u16),
    Qos2(u16),
}

pub(super) fn incoming_publish(header: u8, body: &[u8], version: u8) -> Read<Incoming> {
    let mut input = Reader(body);
    let topic = input.text()?;
    let qos = (header >> 1) & 3;
    if topic.is_empty() || qos > 2 || qos == 0 && header & 8 != 0 || header & 0x0f > 1 {
        return Err(Invalid::Malformed);
    }
    let id = if qos > 0 { Some(packet_id(&mut input)?) } else { None };
    if version >= 5 {
        input.properties()?;
    }
    // The payload follows the variable header and is intentionally not validated here.
    Ok(match id {
        None => Incoming::Qos0,
        Some(id) if qos == 1 => Incoming::Qos1(id),
        Some(id) => Incoming::Qos2(id),
    })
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

fn push_text(out: &mut Vec<u8>, text: &str) {
    let size = u16::try_from(text.len()).expect("MQTT string length validated");
    out.extend(size.to_be_bytes());
    out.extend(text.as_bytes());
}

fn packet(header: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    out.push(header);
    push_length(&mut out, body.len());
    out.extend(body);
    out
}

pub(super) fn connack(
    version: u8,
    reason: u8,
    method: &str,
    keep_alive: Option<u16>,
    diagnostic: Option<&str>,
) -> Vec<u8> {
    if version == 4 {
        return packet(0x20, &[0, if reason == 0 { 0 } else { 5 }]);
    }
    let mut properties = Vec::new();
    if !method.is_empty() {
        properties.push(0x15);
        push_text(&mut properties, method);
    }
    if let Some(value) = keep_alive {
        properties.push(0x13);
        properties.extend(value.to_be_bytes());
    }
    if let Some(diagnostic) = diagnostic {
        properties.push(0x1f);
        push_text(&mut properties, diagnostic);
    }
    let mut body = vec![0, reason];
    push_length(&mut body, properties.len());
    body.extend(properties);
    packet(0x20, &body)
}

pub(super) fn disconnect(reason: u8, diagnostic: Option<&str>, version: u8) -> Vec<u8> {
    // MQTT 3.1.1 has no server-initiated DISCONNECT: the socket is simply closed.
    if version < 5 {
        return Vec::new();
    }
    let mut properties = Vec::new();
    if let Some(diagnostic) = diagnostic {
        properties.push(0x1f);
        push_text(&mut properties, diagnostic);
    }
    let mut body = vec![reason];
    push_length(&mut body, properties.len());
    body.extend(properties);
    packet(0xe0, &body)
}

pub(super) fn close_packet(reason: u8, version: u8) -> Vec<u8> {
    let diagnostic = match reason {
        0x87 => Some(UNAUTHORIZED),
        0x96 => Some(RATE_LIMITED),
        0x9b => Some("The broker accepts at most QoS 1; QoS 2 publish is not supported."),
        _ => None,
    };
    disconnect(reason, diagnostic, version)
}

pub(super) fn acknowledgment(header: u8, id: u16, reasons: &[u8], version: u8) -> Vec<u8> {
    let mut body = Vec::from(id.to_be_bytes());
    if version >= 5 {
        body.push(0);
        body.extend(reasons);
    } else if header == 0x90 {
        // 3.1.1 SUBACK carries granted-QoS bytes, with 0x80 marking a refused filter.
        body.extend(reasons.iter().map(|reason| if *reason <= 2 { *reason } else { 0x80 }));
    }
    // 3.1.1 UNSUBACK is the packet id alone.
    packet(header, &body)
}

/// A PUBACK for an inbound QoS 1 publish. 3.1.1 has no reason code, so only the packet id is
/// echoed there; MQTT 5 carries the reason and an empty property block when it is not success.
pub(super) fn puback_reply(id: u16, reason: u8, version: u8) -> Vec<u8> {
    let mut body = Vec::from(id.to_be_bytes());
    if version >= 5 && reason != 0 {
        body.push(reason);
        body.push(0);
    }
    packet(0x40, &body)
}

pub(super) fn auth_success(method: &str) -> Vec<u8> {
    let mut properties = vec![0x15];
    push_text(&mut properties, method);
    let mut body = vec![0];
    push_length(&mut body, properties.len());
    body.extend(properties);
    packet(0xf0, &body)
}

pub(super) fn publish(topic: &str, data: &str, id: Option<u16>, dup: bool, version: u8) -> Vec<u8> {
    let mut body = Vec::new();
    push_text(&mut body, topic);
    if let Some(id) = id {
        body.extend(id.to_be_bytes());
    }
    if version >= 5 {
        body.push(0);
    }
    body.extend(data.as_bytes());
    packet(0x30 | if id.is_some() { 2 | if dup { 8 } else { 0 } } else { 0 }, &body)
}
