const CHUNK: u64 = 5 * 1024 * 1024;
const MAX_CHUNKS: u64 = 10_000;

pub(crate) struct ChunkRange {
    pub total: u64,
    pub start: u64,
    pub length: u64,
    pub number: u16,
    pub count: u16,
}

impl ChunkRange {
    pub fn parse(value: &str) -> Option<Self> {
        // Utopia's content-range parser splits on exactly one space and
        // requires ctype_digit for every number, so a leading `+` is invalid.
        let (unit, range) = value.split_once(' ')?;
        if unit.is_empty() || range.contains(' ') {
            return None;
        }
        let (range, total) = range.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        if !digits(start) || !digits(end) || !digits(total) {
            return None;
        }
        let start = start.parse::<u64>().ok()?;
        let end = end.parse::<u64>().ok()?;
        let total = total.parse::<u64>().ok()?;
        if start >= total || end < start || end > total {
            return None;
        }
        let count = total.div_ceil(CHUNK);
        // The reference has no chunk cap or alignment check, but its storage
        // layers only accept full 5 MiB chunks. Rejecting the rest here keeps
        // a resumed upload from addressing a part that finalisation cannot use.
        if count > MAX_CHUNKS || start % CHUNK != 0 {
            return None;
        }
        let length = (total - start).min(CHUNK);
        // The historical request parser tolerates an inclusive endpoint equal
        // to total, and the final chunk may also use its exact last byte.
        if end != start + length - 1 && end != total {
            return None;
        }
        Some(Self { total, start, length, number: (start / CHUNK + 1) as u16, count: count as u16 })
    }
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}
