use std::io::Write;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rsa::{
    RsaPrivateKey,
    pkcs8::DecodePrivateKey,
    traits::{PrivateKeyParts, PublicKeyParts},
};
use serde_json::json;

use crate::{Result, write_record};

pub fn write_key(mut output: impl Write) -> Result<()> {
    let key = include_bytes!("../fixtures/synthetic-passkey-rs256.pk8");
    let mut key = RsaPrivateKey::from_pkcs8_der(key).map_err(|_| "invalid local RSA fixture")?;
    key.precompute()?;
    let [p, q] = key.primes() else {
        return Err("the synthetic RSA fixture must have two primes".into());
    };
    let dp = key.dp().ok_or("missing synthetic RSA exponent dp")?;
    let dq = key.dq().ok_or("missing synthetic RSA exponent dq")?;
    let qi = key.qinv().and_then(|value| value.to_biguint()).ok_or("missing synthetic RSA coefficient")?;
    let encode = |value: &rsa::BigUint| URL_SAFE_NO_PAD.encode(value.to_bytes_be());
    write_record(
        &mut output,
        &json!({
            "kty":"RSA", "alg":"RS256", "use":"sig",
            "n":encode(key.n()), "e":encode(key.e()), "d":encode(key.d()),
            "p":encode(p), "q":encode(q), "dp":encode(dp), "dq":encode(dq), "qi":encode(&qi),
        }),
    )?;
    output.flush()?;
    Ok(())
}
