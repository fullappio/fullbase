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
    let clock = Date::now().as_millis() * 1_000;
    let next = |last: u64| clock.max(last + 1);
    let last = LAST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(next(last)))
        .expect("the identifier clock always advances");
    let micros = next(last);
    let (seconds, fraction) = (micros / 1_000_000, micros % 1_000_000);
    let padding = mutation_token()?;
    Ok(format!("{seconds:08x}{fraction:05x}{}", &padding[..7]))
}
