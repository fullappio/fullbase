//! Correlation: request ids, trace ids, span ids, timers and head sampling.
//!
//! A request id is a public correlation token. It is echoed on the response,
//! written into every structured line and hashed into the trace id, so a log
//! line, a trace and a client report all agree on one value.
//!
//! The clock is supplied by the caller (`worker::Date::now().as_millis()`)
//! because `std::time::Instant` is not available in the Workers runtime.
//! Sampling is deterministic on the id, not random per span, so every span of
//! one request makes the same decision and a retry of the same request does
//! too.

use std::fmt::Write;

/// Legacy correlation header read and written by the frozen `lib.rs`/`http.rs`
/// wiring. `cors.rs` allows and exposes the same name.
pub const REQUEST_ID_HEADER: &str = "x-request-id";
/// Product alias for the correlation header. A pipeline that can read a second
/// request header should pass it to [`request_id_from`] before the legacy one.
pub const APPWRITE_REQUEST_ID_HEADER: &str = "x-appwrite-request-id";
/// The legacy header name as a distinct constant, for call sites that accept
/// both the product alias and the historical name.
pub const LEGACY_REQUEST_ID_HEADER: &str = "x-request-id";
/// Cloudflare edge request identifier, used when the client sent no safe id.
pub const CF_RAY_HEADER: &str = "cf-ray";
/// Fallback used when no safe incoming id exists and generation fails.
pub const UNKNOWN_REQUEST_ID: &str = "req_unknown";
/// Prefix of a generated correlation id.
pub const REQUEST_ID_PREFIX: &str = "req_";

/// Shortest accepted client id. A single log-safe character is still safe to
/// echo; validity is about characters and bounds, not entropy.
pub const REQUEST_ID_MIN_LEN: usize = 1;
/// Longest accepted client id, in bytes.
pub const REQUEST_ID_MAX_LEN: usize = 128;

const GENERATED_REQUEST_ID_BYTES: usize = 16;
const TRACE_ID_HEX_LEN: usize = 32;
const SPAN_ID_HEX_LEN: usize = 16;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const FNV_SECOND_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const SAMPLE_BUCKETS: u64 = 10_000;

/// A request id preferred in this order: product alias, legacy header, edge
/// ray, then a fresh generated id. Each candidate must pass its own shape check;
/// an invalid value is skipped, never sanitized into something that looks
/// trusted.
pub fn request_id_from(product: Option<&str>, legacy: Option<&str>, cf_ray: Option<&str>) -> String {
    incoming_request_id_from(product, legacy, cf_ray).unwrap_or_else(new_request_id)
}

/// Returns the first safe incoming correlation id.
///
/// [`APPWRITE_REQUEST_ID_HEADER`] wins over [`LEGACY_REQUEST_ID_HEADER`] because
/// it is the product name; `CF-Ray` is the fallback because Cloudflare assigns
/// it at the edge and it is already shown in Workers Logs.
pub fn incoming_request_id_from(
    product: Option<&str>,
    legacy: Option<&str>,
    cf_ray: Option<&str>,
) -> Option<String> {
    if let Some(value) = product.map(str::trim).filter(|value| is_safe_request_id(value)) {
        return Some(value.to_owned());
    }
    if let Some(value) = legacy.map(str::trim).filter(|value| is_safe_request_id(value)) {
        return Some(value.to_owned());
    }
    cf_ray.map(str::trim).filter(|value| is_safe_cf_ray(value)).map(str::to_owned)
}

/// Read-only variant over the header the frozen wiring reads.
pub fn incoming_request_id(x_request_id: Option<&str>, cf_ray: Option<&str>) -> Option<String> {
    incoming_request_id_from(None, x_request_id, cf_ray)
}

/// Resolves a request id from incoming headers, generating one when neither is
/// safe. This is the function a fetch handler calls once per request.
pub fn request_id(x_request_id: Option<&str>, cf_ray: Option<&str>) -> String {
    request_id_from(None, x_request_id, cf_ray)
}

/// A client-supplied id is accepted only when it is a bounded, log-safe token.
///
/// The allowed alphabet is ASCII alphanumeric plus `-`, `_`, `.` and `:`. That
/// excludes whitespace, quotes, control characters, slashes, `%`, `=` and `&`,
/// so an id cannot forge a JSON field or smuggle a query fragment into a log.
pub fn is_safe_request_id(value: &str) -> bool {
    (REQUEST_ID_MIN_LEN..=REQUEST_ID_MAX_LEN).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

/// Accepts a Cloudflare `CF-Ray` value (`16 hex digits`, `-`, `3 uppercase
/// alphanumeric colo characters`). Anything else is ignored rather than logged.
pub fn is_safe_cf_ray(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 20
        && bytes[16] == b'-'
        && bytes[..16].iter().all(u8::is_ascii_hexdigit)
        && bytes[17..].iter().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// Generates a correlation id with 128 bits of entropy from the runtime CSPRNG.
///
/// `getrandom` uses the Workers Web Crypto backend through the crate's
/// `wasm_js` feature. A CSPRNG failure is not actionable in the request path, so
/// it degrades to a constant id instead of panicking or failing the request;
/// correlation is lost, but the response is still served and the error line
/// still says which request could not be correlated.
pub fn new_request_id() -> String {
    let mut bytes = [0u8; GENERATED_REQUEST_ID_BYTES];
    if getrandom::fill(&mut bytes).is_err() {
        return UNKNOWN_REQUEST_ID.to_owned();
    }
    let mut id = String::with_capacity(REQUEST_ID_PREFIX.len() + GENERATED_REQUEST_ID_BYTES * 2);
    id.push_str(REQUEST_ID_PREFIX);
    for byte in bytes {
        write!(&mut id, "{byte:02x}").expect("String writes cannot fail");
    }
    id
}

/// Wall-clock timer expressed in milliseconds since the Unix epoch.
///
/// The subtraction saturates: a clock that moves backwards reports `0`, never a
/// huge unsigned duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timer {
    started_ms: u64,
}

impl Timer {
    /// Starts a timer at an absolute epoch millisecond value.
    pub const fn start(started_ms: u64) -> Self {
        Self { started_ms }
    }

    /// Milliseconds elapsed up to `now_ms`, saturating at `0`.
    pub const fn elapsed_ms(self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.started_ms)
    }

    /// The absolute start value, for a span record that must match the timer.
    pub const fn started_ms(self) -> u64 {
        self.started_ms
    }
}

/// Everything one request needs for correlation and sampling.
#[derive(Clone, Debug)]
pub struct RequestContext {
    request_id: String,
    trace: Trace,
    timer: Timer,
}

impl RequestContext {
    /// Resolves the id, derives the trace and decides head sampling once.
    pub fn start(
        now_ms: u64,
        product_header: Option<&str>,
        legacy_header: Option<&str>,
        cf_ray: Option<&str>,
        sampler: Sampler,
    ) -> Self {
        let request_id = request_id_from(product_header, legacy_header, cf_ray);
        let trace = Trace::root(&request_id, sampler);
        Self { request_id, trace, timer: Timer::start(now_ms) }
    }

    /// Correlation id echoed on the response and written into every line.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Root trace context for this request.
    pub const fn trace(&self) -> &Trace {
        &self.trace
    }

    /// Milliseconds elapsed up to `now_ms`.
    pub const fn duration_ms(&self, now_ms: u64) -> u64 {
        self.timer.elapsed_ms(now_ms)
    }

    /// The timer, for a caller that already passes it to `error_log`-style APIs.
    pub const fn timer(&self) -> Timer {
        self.timer
    }
}

/// A trace and span identity. `sampled` is decided once per root and inherited
/// by children, so a collector never sees half a trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trace {
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    sampled: bool,
}

impl Trace {
    /// Root context for a request. A 32-hex request id is reused as the trace id
    /// (the generated form is exactly that); any other id is hashed to 128 bits
    /// so the trace id keeps a fixed shape and never contains caller-chosen
    /// characters.
    pub fn root(request_id: &str, sampler: Sampler) -> Self {
        let trace_id = trace_id(request_id);
        let span_id = span_id(&format!("{trace_id}/root"));
        let sampled = sampler.should_sample(&trace_id);
        Self { trace_id, span_id, parent_span_id: None, sampled }
    }

    /// A child span under this one. The id is deterministic on the parent and
    /// the operation name, so repeating an operation in one trace is visible as
    /// distinct spans only when the caller derives distinct names.
    pub fn child(&self, name: &str) -> Self {
        let seed = format!("{}/{}/{}", self.trace_id, self.span_id, name);
        Self {
            trace_id: self.trace_id.clone(),
            span_id: span_id(&seed),
            parent_span_id: Some(self.span_id.clone()),
            sampled: self.sampled,
        }
    }

    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    pub fn span_id(&self) -> &str {
        &self.span_id
    }

    pub fn parent_span_id(&self) -> Option<&str> {
        self.parent_span_id.as_deref()
    }

    /// False when the collector should drop every span of this trace.
    pub const fn sampled(&self) -> bool {
        self.sampled
    }
}

/// The trace id for a request id: 32 lowercase hex characters.
pub fn trace_id(request_id: &str) -> String {
    let value = request_id.trim();
    if value.len() == TRACE_ID_HEX_LEN && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return value.to_ascii_lowercase();
    }
    let bytes = value.as_bytes();
    format!(
        "{:016x}{:016x}",
        fnv1a64(FNV_OFFSET, bytes),
        fnv1a64(FNV_OFFSET ^ FNV_SECOND_SEED, bytes)
    )
}

/// A 16-hex-character span id derived from a seed.
pub fn span_id(seed: &str) -> String {
    let value = fnv1a64(FNV_OFFSET ^ FNV_SECOND_SEED, seed.as_bytes());
    format!("{value:0width$x}", width = SPAN_ID_HEX_LEN)
}

/// Deterministic head sampling on a per-request key.
///
/// The rate is stored in basis points (1 bp = 0.01 %) so a configuration such as
/// `0.1` (the 10 % trace rate in `wrangler.toml`) is exact and reproducible
/// without floating point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sampler {
    basis_points: u16,
}

impl Sampler {
    /// Sample every trace.
    pub const ALWAYS: Self = Self { basis_points: 10_000 };
    /// Sample no trace.
    pub const NEVER: Self = Self { basis_points: 0 };
    /// 10 %, matching `[observability.traces] head_sampling_rate = 0.1`.
    pub const DEFAULT_HEAD: Self = Self { basis_points: 1_000 };

    /// Clamps to the valid 0–100 % range.
    pub const fn from_basis_points(basis_points: u16) -> Self {
        if basis_points > 10_000 { Self::ALWAYS } else { Self { basis_points } }
    }

    /// Parses a percentage such as `0.1`, `10` or `100`. At most two decimal
    /// places are accepted; anything else is rejected rather than rounded.
    pub fn from_percent(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        let (whole, fraction) = match value.split_once('.') {
            Some((whole, fraction)) => (whole, fraction),
            None => (value, ""),
        };
        if whole.is_empty() && fraction.is_empty() {
            return None;
        }
        if !whole.bytes().all(|byte| byte.is_ascii_digit()) || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if fraction.len() > 2 || whole.len() > 3 {
            return None;
        }
        let whole: u32 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
        let mut padded = fraction.to_owned();
        while padded.len() < 2 {
            padded.push('0');
        }
        let fraction: u32 = if padded.is_empty() { 0 } else { padded.parse().ok()? };
        let basis_points = whole.checked_mul(100)?.checked_add(fraction)?;
        u16::try_from(basis_points).ok().filter(|value| *value <= 10_000).map(Self::from_basis_points)
    }

    pub const fn basis_points(self) -> u16 {
        self.basis_points
    }

    /// Deterministic decision on `key`. The same key and rate always agree, in
    /// every isolate and across retries.
    pub fn should_sample(self, key: &str) -> bool {
        match self.basis_points {
            0 => false,
            10_000 => true,
            basis_points => fnv1a64(FNV_SECOND_SEED, key.as_bytes()) % SAMPLE_BUCKETS < u64::from(basis_points),
        }
    }
}

impl Default for Sampler {
    fn default() -> Self {
        Self::DEFAULT_HEAD
    }
}

fn fnv1a64(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = seed;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "req_0123456789abcdef0123456789abcdef";

    #[test]
    fn accepts_safe_request_ids() {
        let longest = "a".repeat(REQUEST_ID_MAX_LEN);
        for value in ["a", "req_0123456789abcdef", "abc-123.def:456", "9f1c2d3e4b5a6978", longest.as_str()] {
            assert!(is_safe_request_id(value), "{value:?}");
        }
    }

    #[test]
    fn rejects_unsafe_request_ids() {
        let too_long = "a".repeat(REQUEST_ID_MAX_LEN + 1);
        for value in [
            "",
            "has space",
            "line\nbreak",
            "quote\"value",
            "back\\slash",
            "query?value",
            "percent%20value",
            "token=value",
            "caf\u{e9}",
            too_long.as_str(),
        ] {
            assert!(!is_safe_request_id(value), "{value:?}");
        }
    }

    #[test]
    fn accepts_only_well_formed_cf_rays() {
        assert!(is_safe_cf_ray("8c1f2a3b4c5d6e7f-CDG"));
        assert!(is_safe_cf_ray("0000000000000000-IAD"));
        for value in [
            "",
            "8c1f2a3b4c5d6e7f",
            "8c1f2a3b4c5d6e7f-cdg",
            "8c1f2a3b4c5d6e7f-CDG-extra",
            "zc1f2a3b4c5d6e7f-CDG",
            "8c1f2a3b4c5d6e7f-C",
            "8c1f2a3b4c5d6e7f-CDG1",
        ] {
            assert!(!is_safe_cf_ray(value), "{value:?}");
        }
    }

    #[test]
    fn incoming_ids_prefer_x_request_id_then_cf_ray() {
        assert_eq!(incoming_request_id(Some(ID), Some("8c1f2a3b4c5d6e7f-CDG")), Some(ID.to_owned()));
        assert_eq!(
            incoming_request_id(Some("bad id"), Some("8c1f2a3b4c5d6e7f-CDG")),
            Some("8c1f2a3b4c5d6e7f-CDG".to_owned())
        );
        assert_eq!(incoming_request_id(Some("bad id"), Some("bad-ray")), None);
        assert_eq!(incoming_request_id(None, None), None);
        assert_eq!(incoming_request_id(Some("  abc12345  "), None), Some("abc12345".to_owned()));
    }

    #[test]
    fn incoming_ids_prefer_the_product_alias_over_the_legacy_name() {
        assert_eq!(
            incoming_request_id_from(Some("product-1"), Some("legacy-1"), Some("8c1f2a3b4c5d6e7f-CDG")),
            Some("product-1".to_owned())
        );
        assert_eq!(
            incoming_request_id_from(Some("bad id"), Some("legacy-1"), Some("8c1f2a3b4c5d6e7f-CDG")),
            Some("legacy-1".to_owned())
        );
        assert_eq!(
            incoming_request_id_from(None, Some("bad id"), Some("8c1f2a3b4c5d6e7f-CDG")),
            Some("8c1f2a3b4c5d6e7f-CDG".to_owned())
        );
    }

    #[test]
    fn request_id_falls_back_to_generated_value() {
        let generated = request_id(Some("bad id"), Some("bad-ray"));
        assert!(is_safe_request_id(&generated), "{generated}");
        assert!(generated.starts_with(REQUEST_ID_PREFIX));
        assert_eq!(generated.len(), REQUEST_ID_PREFIX.len() + GENERATED_REQUEST_ID_BYTES * 2);
        assert_ne!(generated, new_request_id());
    }

    #[test]
    fn request_context_carries_the_id_trace_and_timer() {
        let context = RequestContext::start(
            1_000,
            Some("product-1"),
            Some("legacy-1"),
            Some("8c1f2a3b4c5d6e7f-CDG"),
            Sampler::ALWAYS,
        );
        assert_eq!(context.request_id(), "product-1");
        assert!(context.trace().sampled());
        assert_eq!(context.duration_ms(1_042), 42);
        assert_eq!(context.duration_ms(999), 0);
        assert_eq!(context.timer(), Timer::start(1_000));
    }

    #[test]
    fn timer_saturates_and_ignores_backwards_clock() {
        let timer = Timer::start(1_000);
        assert_eq!(timer.elapsed_ms(1_042), 42);
        assert_eq!(timer.elapsed_ms(1_000), 0);
        assert_eq!(timer.elapsed_ms(999), 0);
        assert_eq!(Timer::start(0).elapsed_ms(u64::MAX), u64::MAX);
        assert_eq!(timer.started_ms(), 1_000);
    }

    #[test]
    fn trace_ids_are_fixed_shape_and_never_reuse_caller_text() {
        let hex = "0123456789abcdef0123456789abcdef";
        assert_eq!(trace_id(hex), hex);
        assert_eq!(trace_id("0123456789ABCDEF0123456789ABCDEF"), hex);
        for request in ["product-1", "req_0123456789abcdef0123456789abcdef", "abc-123.def:456"] {
            let trace = trace_id(request);
            assert_eq!(trace.len(), TRACE_ID_HEX_LEN);
            assert!(trace.bytes().all(|byte| byte.is_ascii_hexdigit()), "{trace}");
            assert_eq!(trace, trace_id(request));
            if request != hex {
                assert_ne!(trace, request);
            }
        }
        assert_ne!(trace_id("a"), trace_id("b"));
    }

    #[test]
    fn span_ids_are_16_hex_and_form_a_parent_chain() {
        let root = Trace::root(ID, Sampler::ALWAYS);
        assert_eq!(root.trace_id().len(), TRACE_ID_HEX_LEN);
        assert_eq!(root.span_id().len(), SPAN_ID_HEX_LEN);
        assert!(root.parent_span_id().is_none());
        let child = root.child("queue.consume");
        assert_eq!(child.trace_id(), root.trace_id());
        assert_eq!(child.parent_span_id(), Some(root.span_id()));
        assert_ne!(child.span_id(), root.span_id());
        assert_eq!(child.span_id().len(), SPAN_ID_HEX_LEN);
        assert_eq!(child.child("nested").parent_span_id(), Some(child.span_id()));
        assert!(child.sampled());
    }

    #[test]
    fn a_trace_inherits_the_sampling_decision() {
        let root = Trace::root(ID, Sampler::NEVER);
        assert!(!root.child("a").sampled());
        assert!(!root.child("b").child("c").sampled());
    }

    #[test]
    fn parses_percent_rates() {
        for (value, basis_points) in [
            ("0", 0),
            ("0.1", 10),
            ("0.05", 5),
            (".5", 50),
            ("10", 1_000),
            ("12.34", 1_234),
            ("100", 10_000),
            (" 25 ", 2_500),
        ] {
            assert_eq!(Sampler::from_percent(value).map(Sampler::basis_points), Some(basis_points), "{value}");
        }
        for value in ["", "abc", "-1", "100.01", "101", "1.234", "1e2", "1,5", "1000"] {
            assert_eq!(Sampler::from_percent(value), None, "{value}");
        }
    }

    #[test]
    fn sampling_is_deterministic_and_bounded() {
        assert!(!Sampler::NEVER.should_sample(ID));
        assert!(Sampler::ALWAYS.should_sample(ID));
        let ten = Sampler::from_basis_points(1_000);
        assert_eq!(ten.should_sample(ID), ten.should_sample(ID));
        let sampled = (0..1_000).filter(|index| ten.should_sample(&format!("req_{index}"))).count();
        assert!((80..=120).contains(&sampled), "{sampled}");
        assert_eq!(Sampler::from_basis_points(20_000), Sampler::ALWAYS);
    }

    #[test]
    fn all_defaults_match_the_deployed_configuration() {
        assert_eq!(Sampler::default(), Sampler::DEFAULT_HEAD);
        assert_eq!(Sampler::DEFAULT_HEAD.basis_points(), 1_000);
    }
}