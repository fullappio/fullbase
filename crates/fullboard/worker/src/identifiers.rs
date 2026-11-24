use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};

use worker::{Date, Result};

pub fn mutation_token() -> Result<String> {
    random_hex::<16>()
}

pub fn random_hex<const SIZE: usize>() -> Result<String> {
    let mut bytes = [0; SIZE];
    getrandom::fill(&mut bytes).map_err(|error| worker::Error::RustError(error.to_string()))?;
    let mut id = String::with_capacity(2 * SIZE);
    for byte in bytes {
        write!(&mut id, "{byte:02x}").expect("String writes cannot fail");
    }
    Ok(id)
}

pub fn unique() -> Result<String> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let clock = Date::now().as_millis().saturating_mul(1_000);
    // uniqid() gives microseconds since the epoch. Keep the cached clock at
    // least one microsecond ahead so two identifiers never share a prefix even
    // when the platform clock stands still for a millisecond.
    let previous = LAST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(clock.max(last.saturating_add(1))))
        .unwrap_or(clock);
    let micros = clock.max(previous.saturating_add(1));
    let (seconds, fraction) = (micros / 1_000_000, micros % 1_000_000);
    let padding = random_hex::<4>()?;
    Ok(format!("{seconds:08x}{fraction:05x}{}", &padding[..7]))
}
