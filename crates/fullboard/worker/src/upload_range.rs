const CHUNK: u64 = 5 * 1024 * 1024;
const MAX_CHUNKS: u64 = 10_000;
const MAX_TOTAL: u64 = CHUNK * MAX_CHUNKS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChunkRange {
    pub total: u64,
    pub start: u64,
    pub length: u64,
    pub number: u16,
    pub count: u16,
}

/// Why a `Content-Range` was refused.
///
/// Callers only need the boolean, but naming the reason keeps the parser
/// testable and keeps a future diagnostic from guessing. Every variant maps to
/// the reference's single `storage_invalid_content_range` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Invalid {
    /// Missing separator, non-digit, or an empty unit.
    Malformed,
    /// `start >= total`, `end < start`, or `end > total`.
    Bounds,
    /// More than 10,000 chunks (a 50 GiB object).
    TooLarge,
    /// A start that is not 5 MiB-aligned.
    Alignment,
    /// The end does not describe this chunk or the declared total.
    Length,
}

impl ChunkRange {
    pub fn parse(value: &str) -> Option<Self> {
        Self::checked(value).ok()
    }

    pub(crate) fn checked(value: &str) -> Result<Self, Invalid> {
        // Utopia's content-range parser splits on exactly one space and
        // requires ctype_digit for every number, so a leading `+` is invalid.
        let (unit, range) = value.split_once(' ').ok_or(Invalid::Malformed)?;
        if unit.is_empty() || range.contains(' ') {
            return Err(Invalid::Malformed);
        }
        let (range, total) = range.split_once('/').ok_or(Invalid::Malformed)?;
        let (start, end) = range.split_once('-').ok_or(Invalid::Malformed)?;
        if !digits(start) || !digits(end) || !digits(total) {
            return Err(Invalid::Malformed);
        }
        let start = start.parse::<u64>().map_err(|_| Invalid::Malformed)?;
        let end = end.parse::<u64>().map_err(|_| Invalid::Malformed)?;
        let total = total.parse::<u64>().map_err(|_| Invalid::Malformed)?;
        if total == 0 || start >= total || end < start || end > total {
            return Err(Invalid::Bounds);
        }
        // The reference has no chunk cap or alignment check, but its storage
        // layers only accept full 5 MiB chunks. Rejecting the rest here keeps
        // a resumed upload from addressing a part that finalisation cannot use.
        if total > MAX_TOTAL {
            return Err(Invalid::TooLarge);
        }
        let count = total.div_ceil(CHUNK);
        if start % CHUNK != 0 {
            return Err(Invalid::Alignment);
        }
        let length = (total - start).min(CHUNK);
        // The historical request parser tolerates an inclusive endpoint equal
        // to total, and the final chunk may also use its exact last byte.
        if end != start + length - 1 && end != total {
            return Err(Invalid::Length);
        }
        Ok(Self { total, start, length, number: (start / CHUNK + 1) as u16, count: count as u16 })
    }
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(value: &str) -> ChunkRange {
        ChunkRange::checked(value).unwrap_or_else(|error| panic!("{value:?} was refused: {error:?}"))
    }

    #[test]
    fn parses_a_single_chunk() {
        let range = valid("bytes 0-9/10");
        assert_eq!((range.total, range.start, range.length), (10, 0, 10));
        assert_eq!((range.number, range.count), (1, 1));
    }

    #[test]
    fn accepts_the_inclusive_endpoint_equal_to_the_total() {
        let range = valid("bytes 0-10/10");
        assert_eq!(range.length, 10);
        assert_eq!(range.count, 1);
    }

    #[test]
    fn accepts_leading_zeroes_like_ctype_digit() {
        let range = valid("bytes 00-09/010");
        assert_eq!((range.total, range.start, range.length), (10, 0, 10));
    }

    #[test]
    fn accepts_a_non_bytes_unit() {
        // The reference reads the numbers and never compares the unit here.
        let range = valid("items 0-9/10");
        assert_eq!(range.total, 10);
    }

    #[test]
    fn splits_a_multi_chunk_upload_at_full_chunks() {
        let first = valid("bytes 0-5242879/10485760");
        assert_eq!((first.length, first.number, first.count), (CHUNK, 1, 2));

        let second = valid("bytes 5242880-10485759/10485760");
        assert_eq!((second.length, second.number, second.count), (CHUNK, 2, 2));

        let second_inclusive = valid("bytes 5242880-10485760/10485760");
        assert_eq!((second_inclusive.length, second_inclusive.number), (CHUNK, 2));
    }

    #[test]
    fn accepts_the_largest_supported_object() {
        let range = valid("bytes 0-5242879/52428800000");
        assert_eq!(range.count, MAX_CHUNKS as u16);
        assert_eq!(range.length, CHUNK);
    }

    #[test]
    fn refuses_an_object_over_the_chunk_cap() {
        let total = MAX_TOTAL + CHUNK;
        assert_eq!(ChunkRange::checked(&format!("bytes 0-{total}/{total}")), Err(Invalid::TooLarge));
    }

    #[test]
    fn refuses_a_start_that_is_not_chunk_aligned() {
        assert_eq!(ChunkRange::checked("bytes 1-1/2"), Err(Invalid::Alignment));
        assert_eq!(ChunkRange::checked("bytes 5242881-5242881/10485760"), Err(Invalid::Alignment));
    }

    #[test]
    fn refuses_bounds_errors() {
        for value in ["bytes 0-9/0", "bytes 10-10/10", "bytes 5-4/10", "bytes 0-11/10", "bytes 1-0/10"] {
            assert_eq!(ChunkRange::checked(value), Err(Invalid::Bounds), "{value:?}");
        }
    }

    #[test]
    fn refuses_a_length_that_describes_no_chunk() {
        for value in ["bytes 0-8/10", "bytes 0-5242878/10485760"] {
            assert_eq!(ChunkRange::checked(value), Err(Invalid::Length), "{value:?}");
        }
    }

    #[test]
    fn refuses_malformed_values() {
        for value in [
            "",
            "bytes",
            "bytes 0-9",
            "bytes 0-9/",
            "bytes 0-/10",
            "bytes -0/10",
            "bytes 0-9/10/2",
            "bytes  0-9/10",
            "bytes 0-9/10 ",
            "bytes +0-9/10",
            "bytes 0-+9/10",
            "bytes 0-9/+10",
            "bytes\tabc",
            " 0-9/10",
            "bytes 0-9/18446744073709551616",
            "bytes 0-9/99999999999999999999",
            "bytes 0-٩/10",
        ] {
            assert_eq!(ChunkRange::checked(value), Err(Invalid::Malformed), "{value:?}");
        }
    }

    #[test]
    fn parse_wrapper_keeps_the_boolean_contract() {
        assert!(ChunkRange::parse("bytes 0-9/10").is_some());
        assert!(ChunkRange::parse("bytes 0-8/10").is_none());
    }
}
