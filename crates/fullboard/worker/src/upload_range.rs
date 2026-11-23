const CHUNK: u64 = 5 * 1024 * 1024;

pub(crate) struct ChunkRange {
    pub total: u64,
    pub length: u64,
    pub number: u16,
    pub count: u16,
}

impl ChunkRange {
    pub fn parse(value: &str) -> Option<Self> {
        let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        let start = start.parse::<u64>().ok()?;
        let end = end.parse::<u64>().ok()?;
        let total = total.parse::<u64>().ok()?;
        let count = total.div_ceil(CHUNK);
        if start >= total || start % CHUNK != 0 || count > 10_000 {
            return None;
        }
        let length = (total - start).min(CHUNK);
        // The historical request parser tolerates an inclusive endpoint equal
        // to total on the last chunk. The body still has to match its true range.
        if end != start + length - 1 && !(end == total && start + length == total) {
            return None;
        }
        Some(Self { total, length, number: (start / CHUNK + 1) as u16, count: count as u16 })
    }
}
