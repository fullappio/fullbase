//! The pieces of phpass (Openwall's Portable PHP password hashing framework 0.5) that
//! `Utopia\Auth\Hashes\PHPass` implements in PHP: its base64 variant, its blowfish salt and
//! the MD5 rounds of its portable (`$P$`, phpBB's `$H$`) hashes.
//!
//! PHP reads a string offset past the end as `""` with the warning
//! `Uninitialized string offset N`; these functions read it the same way and report each such
//! offset to `warn`, in the order PHP raises them.

use md5::{Digest, Md5};

/// The alphabet of phpass's base64 (`PHPass::$itoa64`).
pub const ITOA64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// crypt_blowfish's alphabet, which `gensaltBlowfish()` encodes the salt in.
const BLOWFISH_ITOA64: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// `ord($input[$i])`: 0 for an offset past the end, which is reported.
fn ord(input: &[u8], i: usize, warn: &mut dyn FnMut(usize)) -> u32 {
    input.get(i).map_or_else(
        || {
            warn(i);
            0
        },
        |b| u32::from(*b),
    )
}

/// `$output .= $alphabet[$i]`: nothing for an offset past the end, which is reported.
fn push(output: &mut Vec<u8>, alphabet: &[u8], i: u32, warn: &mut dyn FnMut(usize)) {
    let i = i as usize;
    match alphabet.get(i) {
        Some(c) => output.push(*c),
        None => warn(i),
    }
}

/// `PHPass::encode64($input, $count)` with `$this->itoa64` as `itoa64`, for `count` of at
/// least 1 (the method throws below that). Offsets past the end of `input` are reported to
/// `warn_input`, past the end of `itoa64` to `warn_itoa64`.
pub fn encode64(
    itoa64: &[u8],
    input: &[u8],
    count: usize,
    warn_input: &mut dyn FnMut(usize),
    warn_itoa64: &mut dyn FnMut(usize),
) -> Vec<u8> {
    let mut output = Vec::with_capacity(count.div_ceil(3) * 4);
    let mut i = 0;
    loop {
        let mut value = ord(input, i, warn_input);
        i += 1;
        push(&mut output, itoa64, value & 0x3F, warn_itoa64);
        if i < count {
            value |= ord(input, i, warn_input) << 8;
        }
        push(&mut output, itoa64, (value >> 6) & 0x3F, warn_itoa64);
        let at = i;
        i += 1;
        if at >= count {
            break;
        }
        if i < count {
            value |= ord(input, i, warn_input) << 16;
        }
        push(&mut output, itoa64, (value >> 12) & 0x3F, warn_itoa64);
        let at = i;
        i += 1;
        if at >= count {
            break;
        }
        push(&mut output, itoa64, (value >> 18) & 0x3F, warn_itoa64);
        if i >= count {
            break;
        }
    }
    output
}

/// The salt characters `gensaltBlowfish()` appends after `$2a$NN$`: 16 bytes of `input` in
/// crypt_blowfish's base64 (22 characters). Offsets past the end of `input` are reported.
pub fn blowfish_salt(input: &[u8], warn: &mut dyn FnMut(usize)) -> Vec<u8> {
    let mut output = Vec::with_capacity(22);
    let mut i = 0;
    loop {
        let mut c1 = ord(input, i, warn);
        i += 1;
        output.push(BLOWFISH_ITOA64[(c1 >> 2) as usize]);
        c1 = (c1 & 0x03) << 4;
        if i >= 16 {
            output.push(BLOWFISH_ITOA64[c1 as usize]);
            break;
        }
        let mut c2 = ord(input, i, warn);
        i += 1;
        c1 |= c2 >> 4;
        output.push(BLOWFISH_ITOA64[c1 as usize]);
        c1 = (c2 & 0x0F) << 2;
        c2 = ord(input, i, warn);
        i += 1;
        c1 |= c2 >> 6;
        output.push(BLOWFISH_ITOA64[c1 as usize]);
        output.push(BLOWFISH_ITOA64[(c2 & 0x3F) as usize]);
    }
    output
}

/// `md5($data, true)`.
#[must_use]
pub fn md5_raw(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

/// The MD5 rounds of a portable hash: `md5($salt . $password, true)`, then `count` times
/// `md5($hash . $password, true)`.
#[must_use]
pub fn md5_rounds(salt: &[u8], password: &[u8], count: u64) -> [u8; 16] {
    let mut hash: [u8; 16] = Md5::new().chain_update(salt).chain_update(password).finalize().into();
    for _ in 0..count {
        hash = Md5::new().chain_update(hash).chain_update(password).finalize().into();
    }
    hash
}

/// `PHPass::cryptPrivate($password, $setting)` for a portable (`$P$`, phpBB's `$H$`)
/// setting: the first 12 characters of the setting followed by the phpass base64 of
/// the MD5 rounds, compared with `hash_equals()`.
///
/// `None` when `setting` is not a portable hash the reference accepts: not `$P$` or
/// `$H$`, not 34 bytes, a count character outside `itoa64[7..=30]`, or no 8-byte
/// salt. Those settings fall back to `crypt()` in `PHPass::verify()`; this crate does
/// not implement `crypt()`, so the caller does.
///
/// The count character indexes `itoa64`, not a decimal digit: `7` (the character
/// `5`) through `30` (the character `u`) execute `1 << 7` to `1 << 30` MD5 rounds, as
/// the reference does. A stored setting with the largest counts is expensive to
/// verify, so callers should only pass stored hashes, as Appwrite does.
#[must_use]
pub fn verify(password: &[u8], setting: &[u8]) -> Option<bool> {
    let (count_log2, salt) = portable_setting(setting)?;
    let hash = md5_rounds(salt, password, 1u64 << count_log2);
    let mut expected = setting[..12].to_vec();
    expected.extend(encode64(ITOA64, &hash, 16, &mut |_| {}, &mut |_| {}));
    Some(crate::hash_equals(setting, &expected))
}

/// `PHPass::HashPassword()` with portable hashes enabled: `'$P$'`, the count
/// character for `iteration_count_log2`, six random bytes in phpass base64, then
/// the MD5 rounds of the password under that salt.
///
/// `PHPass::hash()` with the reference default (`portable_hashes = false`) emits a
/// bcrypt `$2a$` hash through `crypt()`, which this crate does not implement; the
/// Worker verifies those stored hashes with the `bcrypt` crate.
///
/// `None` when `iteration_count_log2` is outside `4..=31` (the range the reference
/// constructor and setter accept).
#[must_use]
pub fn portable_hash(password: &[u8], iteration_count_log2: usize) -> Option<String> {
    if !(4..=31).contains(&iteration_count_log2) {
        return None;
    }
    let count = ITOA64.get((iteration_count_log2 + 5).min(30)).copied()?;
    let random = crate::random_bytes(6);
    let mut setting = b"$P$".to_vec();
    setting.push(count);
    setting.extend(encode64(ITOA64, &random, 6, &mut |_| {}, &mut |_| {}));
    // cryptPrivate() reads the count back from the character gensaltPrivate() wrote,
    // which is min(iteration_count_log2 + 5, 30): the configured value is an offset.
    let count_log2 = ITOA64.iter().position(|character| *character == count)?;
    let hash = md5_rounds(&setting[4..12], password, 1u64 << count_log2);
    setting.extend(encode64(ITOA64, &hash, 16, &mut |_| {}, &mut |_| {}));
    String::from_utf8(setting).ok()
}

/// The count log2 and 8-byte salt of a portable setting, as `cryptPrivate()` reads
/// them (after its `$P$`/`$H$` check).
fn portable_setting(setting: &[u8]) -> Option<(usize, &[u8])> {
    if setting.len() != 34 || !matches!(&setting[..3], b"$P$" | b"$H$") {
        return None;
    }
    let count_log2 = ITOA64.iter().position(|character| *character == setting[3])?;
    if !(7..=30).contains(&count_log2) {
        return None;
    }
    Some((count_log2, &setting[4..12]))
}

#[cfg(test)]
mod tests {
    use super::{ITOA64, blowfish_salt, encode64, md5_rounds, portable_hash, verify};

    fn none(_: usize) {
        panic!("no offset past the end");
    }

    /// A known portable hash for "password", computed with Openwall's algorithm:
    /// `$P$` + `5` (`itoa64[7]`, 128 rounds) + salt `abcdefgh` + `encode64` of the
    /// final MD5. The previous version of this test only checked the length, which
    /// let an `encode64` that dropped its last character pass.
    #[test]
    fn portable_hash_known_answer() {
        let setting = b"$P$5abcdefgh";
        let count_log2 = ITOA64.iter().position(|c| *c == setting[3]).unwrap();
        assert_eq!(count_log2, 7);
        let hash = md5_rounds(&setting[4..12], b"password", 1 << count_log2);
        let mut out = setting.to_vec();
        out.extend(encode64(ITOA64, &hash, 16, &mut none, &mut none));
        assert_eq!(out, b"$P$5abcdefghTirbPJao7vjX0d/TOtGeU/");
        assert_eq!(verify(b"password", &out), Some(true));
        assert_eq!(verify(b"wrongpassword", &out), Some(false));
    }

    /// phpBB's `$H$` prefix uses the same MD5 rounds, and the reference accepts it.
    #[test]
    fn phpbb_prefix_known_answer() {
        let setting = b"$H$512345678dE48gKMku/TtfmWiAJpXn0";
        assert_eq!(verify("Hello 世界".as_bytes(), setting), Some(true));
        assert_eq!(verify(b"Hello world", setting), Some(false));
    }

    /// `cryptPrivate()`'s malformed-setting paths, none of which verify.
    #[test]
    fn malformed_settings_are_refused() {
        for setting in [
            &b""[..],
            b"$P$",
            b"$P$5abcdefg",
            b"$P$5abcdefghTirbPJao7vjX0d/TOtGe",
            b"$P$5abcdefghTirbPJao7vjX0d/TOtGeU/0",
            b"$S$5abcdefghTirbPJao7vjX0d/TOtGeU/",
            b"$P$sabcdefghTirbPJao7vjX0d/TOtGeU/", // count 4, below cryptPrivate's 7
            b"$P$!abcdefghTirbPJao7vjX0d/TOtGeU/", // not in itoa64
        ] {
            assert_eq!(verify(b"password", setting), None, "{setting:?}");
        }
        // A well-shaped setting with a wrong suffix is simply a mismatch, as in PHP.
        assert_eq!(verify(b"password", b"$P$5abcdefghTirbPJao7vjX0d/TOtGeU!"), Some(false));
    }

    /// `HashPassword()` writes `$P$`, `itoa64[min(log2 + 5, 30)]`, 8 salt characters
    /// and 22 hash characters, then verifies its own output.
    #[test]
    fn generated_hashes_verify() {
        for log2 in [4, 5, 7, 8] {
            let hashed = portable_hash(b"test123", log2).expect("valid iteration count");
            assert_eq!(hashed.len(), 34);
            assert!(hashed.starts_with("$P$"));
            assert_eq!(verify(b"test123", hashed.as_bytes()), Some(true));
            assert_eq!(verify(b"other", hashed.as_bytes()), Some(false));
        }
        assert_eq!(portable_hash(b"", 3), None);
        assert_eq!(portable_hash(b"", 32), None);
        assert_ne!(portable_hash(b"same", 8), portable_hash(b"same", 8));
    }

    #[test]
    fn short_input_reports_offsets() {
        let mut offsets = Vec::new();
        let out = encode64(ITOA64, b"ab", 6, &mut |i| offsets.push(i), &mut none);
        assert_eq!(out.len(), 8);
        assert_eq!(offsets, vec![2, 3, 4, 5]);
        let mut offsets = Vec::new();
        assert_eq!(blowfish_salt(b"", &mut |i| offsets.push(i)).len(), 22);
        assert_eq!(offsets, (0..16).collect::<Vec<_>>());
    }

    /// `gensaltBlowfish()` over the crypt_blowfish alphabet.
    #[test]
    fn blowfish_salt_known_answer() {
        let input: Vec<u8> = (0..16).collect();
        assert_eq!(blowfish_salt(&input, &mut none), b"..CA.uOD/eaGAOmJB.yMBu");
        assert_eq!(blowfish_salt(b"", &mut |_| {}), b"......................");
    }
}
