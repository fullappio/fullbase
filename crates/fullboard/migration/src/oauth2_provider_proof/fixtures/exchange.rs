use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::Result;

use super::Case;

const VERIFIER_MIN: usize = 43;
const VERIFIER_MAX: usize = 128;

#[derive(Clone)]
pub(super) enum Exchange {
    Code(Code),
    Refresh(Refresh),
}

#[derive(Clone)]
pub(super) struct Code {
    value: String,
    challenge: Option<String>,
    nonce: String,
    redirect_uri: Option<String>,
}

impl Code {
    pub(super) fn issue(
        case: &Case,
        state: &str,
        challenge: Option<String>,
        redirect_uri: Option<String>,
    ) -> Result<Self> {
        let nonce = state_nonce(case, state)?;
        let value = format!("ac-{}-{}", case.name, &nonce[..16]);
        Ok(Self { value, challenge, nonce, redirect_uri })
    }

    pub(super) fn value(&self) -> &str {
        &self.value
    }

    pub(super) fn nonce(&self) -> &str {
        &self.nonce
    }

    fn check(&self, form: &mut BTreeMap<String, String>, query: &BTreeMap<String, String>) -> Result<()> {
        let code = form.get("code").or_else(|| query.get("code")).ok_or("provider did not receive its code")?;
        if code != &self.value {
            return Err("provider received a code it did not issue".into());
        }
        let verifier = form.remove("code_verifier");
        match (&self.challenge, verifier) {
            (Some(challenge), Some(verifier)) => {
                if !(VERIFIER_MIN..=VERIFIER_MAX).contains(&verifier.len())
                    || verifier == *challenge
                    || URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != *challenge
                {
                    return Err("PKCE verifier does not match the authorization challenge".into());
                }
            }
            (Some(_), None) => return Err("provider did not receive a PKCE verifier".into()),
            (None, Some(_)) => return Err("provider received a PKCE verifier it never challenged".into()),
            (None, None) => (),
        }
        if let Some(uri) = &self.redirect_uri {
            let received = form.get("redirect_uri").or_else(|| query.get("redirect_uri"));
            if received != Some(uri) {
                return Err("provider received a different redirect_uri than the authorization request".into());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn for_test(value: &str, challenge: Option<&str>, nonce: &str) -> Self {
        Self {
            value: value.to_owned(),
            challenge: challenge.map(str::to_owned),
            nonce: nonce.to_owned(),
            redirect_uri: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct Refresh {
    token: String,
    nonce: String,
}

impl Refresh {
    pub(super) fn new(token: &str, nonce: &str) -> Self {
        Self { token: token.to_owned(), nonce: nonce.to_owned() }
    }

    pub(super) fn nonce(&self) -> &str {
        &self.nonce
    }

    fn check(&self, form: &BTreeMap<String, String>, query: &BTreeMap<String, String>) -> Result<()> {
        let grant = form.get("grant_type").or_else(|| query.get("grant_type"));
        if grant != Some(&"refresh_token".to_owned()) {
            return Err("provider received a refresh exchange without grant_type=refresh_token".into());
        }
        let token = form.get("refresh_token").or_else(|| query.get("refresh_token"));
        if token != Some(&self.token) {
            return Err("provider received a refresh token it did not issue".into());
        }
        Ok(())
    }
}

// The browser state is the Worker's own JSON payload (base64url for VK and X), so the nonce can be
// echoed into the signed id_token and checked by the fixture exactly as an OpenID provider would.
pub(super) fn state_nonce(case: &Case, state: &str) -> Result<String> {
    let wire = if matches!(case.name, "x" | "vk") {
        URL_SAFE_NO_PAD.decode(state).map_err(|_| "invalid base64url OAuth2 state")?
    } else {
        state.as_bytes().to_vec()
    };
    let value: Value = serde_json::from_slice(&wire).map_err(|_| "invalid OAuth2 state payload")?;
    let nonce = value["nonce"].as_str().ok_or("OAuth2 state is missing its nonce")?;
    if nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("OAuth2 state nonce is not 32 hexadecimal characters".into());
    }
    Ok(nonce.to_owned())
}
