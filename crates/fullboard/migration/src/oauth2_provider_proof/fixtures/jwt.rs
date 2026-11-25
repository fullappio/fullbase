use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rsa::{
    BigUint, RsaPrivateKey, RsaPublicKey,
    pkcs1v15::{Signature, SigningKey, VerifyingKey},
    pkcs8::DecodePrivateKey,
    signature::{SignatureEncoding, Signer, Verifier},
    traits::PublicKeyParts,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;

use super::Case;

const KEY: &[u8] = include_bytes!("../../../fixtures/synthetic-passkey-rs256.pk8");
const LIFETIME: i64 = 300;
const CLOCK_SKEW: i64 = 60;

fn private_key() -> Result<RsaPrivateKey> {
    RsaPrivateKey::from_pkcs8_der(KEY).map_err(|_| "invalid local JWT signing key".into())
}

fn key_id(key: &RsaPrivateKey) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(key.n().to_bytes_be()))
}

fn encode(value: &Value) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(value)?))
}

// Publishes the same RSA key the fixture signs id_tokens with. A verifier only needs this document.
pub(super) fn jwks() -> Result<Value> {
    let key = private_key()?;
    Ok(json!({
        "keys":[{
            "kty":"RSA","use":"sig","alg":"RS256","kid":key_id(&key),
            "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
        }],
    }))
}

// Mints an OpenID Connect id_token bound to the state nonce and the fixture client.
pub(super) fn sign(case: &Case, nonce: &str, now: i64) -> Result<String> {
    let key = private_key()?;
    let header = json!({"alg":"RS256","typ":"JWT","kid":key_id(&key)});
    let claims = json!({
        "iss":case.issuer(),
        "sub":case.subject(),
        "aud":case.client(),
        "iat":now,
        "exp":now + LIFETIME,
        "auth_time":now,
        "nonce":nonce,
        "email":case.email(),
        "email_verified":case.verifies_email(),
    });
    let message = format!("{}.{}", encode(&header)?, encode(&claims)?);
    let signature =
        SigningKey::<Sha256>::new(key).try_sign(message.as_bytes()).map_err(|_| "RS256 id_token signing failed")?;
    Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature.to_vec())))
}

// Verifies the id_token the way an OpenID client would: signature against the published JWKS,
// then issuer, audience, nonce and lifetime. The fixture calls this on every token it mints.
pub(super) fn verify(token: &str, jwks: &Value, case: &Case, nonce: &str, now: i64) -> Result<()> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("id_token is not one compact JWS".into());
    };
    if header.is_empty() || payload.is_empty() || signature.is_empty() {
        return Err("id_token has an empty JWS segment".into());
    }
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header)?)?;
    if header["alg"] != "RS256" || header["typ"] != "JWT" {
        return Err("id_token is not an RS256 JWT".into());
    }
    let kid = header["kid"].as_str().ok_or("id_token is missing its key id")?;
    let keys = jwks["keys"].as_array().ok_or("JWKS has no keys")?;
    let key =
        keys.iter().find(|key| key["kid"].as_str() == Some(kid)).ok_or("JWKS does not publish the id_token key")?;
    if key["kty"] != "RSA" || key["alg"] != "RS256" {
        return Err("JWKS key is not an RS256 RSA key".into());
    }
    let n = URL_SAFE_NO_PAD.decode(key["n"].as_str().ok_or("JWKS key has no modulus")?)?;
    let e = URL_SAFE_NO_PAD.decode(key["e"].as_str().ok_or("JWKS key has no exponent")?)?;
    let public = RsaPublicKey::new(BigUint::from_bytes_be(&n), BigUint::from_bytes_be(&e))?;
    let signature = Signature::try_from(URL_SAFE_NO_PAD.decode(signature)?.as_slice())?;
    VerifyingKey::<Sha256>::new(public)
        .verify(format!("{header}.{payload}").as_bytes(), &signature)
        .map_err(|_| "id_token signature did not verify against the JWKS")?;

    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    if claims["iss"].as_str() != Some(case.issuer().as_str())
        || claims["aud"].as_str() != Some(case.client().as_str())
        || claims["sub"].as_str() != Some(case.subject().as_str())
    {
        return Err("id_token issuer, audience or subject did not match the fixture".into());
    }
    if claims["nonce"].as_str() != Some(nonce) {
        return Err("id_token nonce did not match the authorization request".into());
    }
    let exp = claims["exp"].as_i64().ok_or("id_token has no expiry")?;
    let iat = claims["iat"].as_i64().ok_or("id_token has no issued-at")?;
    if exp <= now || iat > now + CLOCK_SKEW {
        return Err("id_token is outside its lifetime".into());
    }
    Ok(())
}
