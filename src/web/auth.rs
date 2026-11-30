//! Bearer token minting, exchange codes and header checks.

use std::collections::HashMap;
use std::fmt;

use crate::web::http::hex_val;
use crate::web::http::WebError;

pub const RESUME_COOKIE_NAME: &str = "sasurahime_resume";

#[derive(Clone)]
pub struct SessionToken([u8; 32]);

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl SessionToken {
    pub fn hex(&self) -> String {
        encode_hex(&self.0)
    }
    #[cfg(test)]
    pub fn test_hex(&self) -> String {
        self.hex()
    }
}

#[derive(Clone)]
pub struct ResumeSecret([u8; 32]);

impl fmt::Debug for ResumeSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl ResumeSecret {
    pub fn hex(&self) -> String {
        encode_hex(&self.0)
    }
    #[cfg(test)]
    pub fn test_hex(&self) -> String {
        self.hex()
    }
}

pub fn generate_token() -> SessionToken {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("getrandom fill failed");
    SessionToken(bytes)
}

pub fn generate_resume_secret() -> ResumeSecret {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("getrandom fill failed");
    ResumeSecret(bytes)
}

pub fn resume_set_cookie_header(secret: &ResumeSecret) -> (String, String) {
    (
        "Set-Cookie".to_string(),
        format!(
            "{RESUME_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/api/auth/resume",
            secret.hex()
        ),
    )
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_val(bytes[i])?;
        let lo = hex_val(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

pub struct ExchangeStore {
    codes: HashMap<String, u64>,
    token: SessionToken,
}

impl ExchangeStore {
    pub fn new(token: SessionToken) -> Self {
        Self {
            codes: HashMap::new(),
            token,
        }
    }

    pub fn mint(&mut self, now_secs: u64) -> String {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("getrandom fill failed");
        let code = encode_hex(&bytes);
        self.codes.insert(code.clone(), now_secs + 180);
        code
    }

    pub fn consume(
        &mut self,
        code: &str,
        now_secs: u64,
    ) -> Result<SessionToken, crate::web::http::WebError> {
        match self.codes.remove(code) {
            Some(expiry) if now_secs <= expiry => Ok(self.token.clone()),
            _ => Err(WebError::Unauthorized {
                code: "invalid_code",
            }),
        }
    }
}

pub fn check_bearer(headers: &[(String, String)], expected: &SessionToken) -> Result<(), WebError> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("x-sasurahime-token"))
        .map(|(_, v)| v.as_str())
        .collect();
    if values.len() != 1 {
        return Err(WebError::Unauthorized {
            code: "unauthorized",
        });
    }
    let decoded = decode_hex(values[0].trim());
    match decoded {
        Some(bytes) if constant_time_eq(&bytes, &expected.0) => Ok(()),
        _ => Err(WebError::Unauthorized {
            code: "unauthorized",
        }),
    }
}

pub fn check_resume(headers: &[(String, String)], expected: &ResumeSecret) -> Result<(), WebError> {
    let intents: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("x-sasurahime-intent"))
        .map(|(_, v)| v.as_str())
        .collect();
    if intents.len() != 1 || intents[0].trim() != "resume" {
        return Err(WebError::Unauthorized {
            code: "unauthorized",
        });
    }

    let mut cookie_values = Vec::new();
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("cookie") {
            continue;
        }
        for part in v.split(';') {
            let trimmed = part.trim();
            if let Some((name, val)) = trimmed.split_once('=') {
                if name.trim() == RESUME_COOKIE_NAME {
                    cookie_values.push(val.trim());
                }
            }
        }
    }

    if cookie_values.len() != 1 {
        return Err(WebError::Unauthorized {
            code: "unauthorized",
        });
    }

    match decode_hex(cookie_values[0]) {
        Some(bytes) if constant_time_eq(&bytes, &expected.0) => Ok(()),
        _ => Err(WebError::Unauthorized {
            code: "unauthorized",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn token_debug_is_redacted() {
        let token = generate_token();
        let rendered = format!("{token:?}");
        assert_eq!(rendered, "[REDACTED]");
    }

    #[test]
    fn resume_secret_debug_is_redacted() {
        let secret = generate_resume_secret();
        let rendered = format!("{secret:?}");
        assert_eq!(rendered, "[REDACTED]");
    }

    #[test]
    fn tokens_are_unique() {
        let a = generate_token();
        let b = generate_token();
        assert!(!constant_time_eq(&a.0, &b.0));
    }

    #[test]
    fn resume_secrets_are_unique() {
        let a = generate_resume_secret();
        let b = generate_resume_secret();
        assert!(!constant_time_eq(&a.0, &b.0));
    }

    #[test]
    fn resume_set_cookie_header_attributes() {
        let secret = ResumeSecret([0xab; 32]);
        let (name, value) = resume_set_cookie_header(&secret);
        assert_eq!(name, "Set-Cookie");
        assert!(value.starts_with(&format!("{RESUME_COOKIE_NAME}={}", secret.test_hex())));
        assert!(value.contains("; HttpOnly"));
        assert!(value.contains("; SameSite=Strict"));
        assert!(value.contains("; Path=/api/auth/resume"));
        assert!(!value.contains("Secure"));
    }

    #[test]
    fn constant_time_eq_matches() {
        assert!(constant_time_eq(&[1, 2, 3], &[1, 2, 3]));
        assert!(!constant_time_eq(&[1, 2, 3], &[1, 2, 4]));
    }

    #[test]
    fn constant_time_eq_length_mismatch_is_false() {
        assert!(!constant_time_eq(&[1, 2], &[1, 2, 3]));
        assert!(!constant_time_eq(&[], &[1]));
        assert!(constant_time_eq(&[], &[]));
    }

    #[test]
    fn exchange_mint_consume_roundtrip() {
        let token = generate_token();
        let mut store = ExchangeStore::new(token);
        let code = store.mint(1000);
        assert_eq!(code.len(), 64);
        assert!(store.consume(&code, 1000).is_ok());
    }

    #[test]
    fn exchange_second_use_rejected() {
        let token = generate_token();
        let mut store = ExchangeStore::new(token);
        let code = store.mint(1000);
        assert!(store.consume(&code, 1001).is_ok());
        let err = store.consume(&code, 1002).unwrap_err();
        assert!(matches!(
            err,
            WebError::Unauthorized {
                code: "invalid_code"
            }
        ));
    }

    #[test]
    fn exchange_expired_rejected() {
        let token = generate_token();
        let mut store = ExchangeStore::new(token);
        let code = store.mint(1000);
        let err = store.consume(&code, 1181).unwrap_err();
        assert!(matches!(
            err,
            WebError::Unauthorized {
                code: "invalid_code"
            }
        ));
    }

    #[test]
    fn exchange_boundary_expiry_ok() {
        let token = generate_token();
        let mut store = ExchangeStore::new(token);
        let code = store.mint(1000);
        assert!(store.consume(&code, 1180).is_ok());
    }

    #[test]
    fn exchange_unknown_code_rejected() {
        let token = generate_token();
        let mut store = ExchangeStore::new(token);
        let err = store.consume("nope", 1000).unwrap_err();
        assert!(matches!(
            err,
            WebError::Unauthorized {
                code: "invalid_code"
            }
        ));
    }

    #[test]
    fn bearer_valid_passes() {
        let token = SessionToken([7u8; 32]);
        let hex = encode_hex(&[7u8; 32]);
        assert!(check_bearer(&headers(&[("X-Sasurahime-Token", &hex)]), &token).is_ok());
    }

    #[test]
    fn bearer_name_case_insensitive() {
        let token = SessionToken([9u8; 32]);
        let hex = encode_hex(&[9u8; 32]);
        assert!(check_bearer(&headers(&[("x-sasurahime-token", &hex)]), &token).is_ok());
    }

    #[test]
    fn bearer_invalid_rejected() {
        let token = SessionToken([7u8; 32]);
        let wrong = encode_hex(&[8u8; 32]);
        assert!(check_bearer(&headers(&[("X-Sasurahime-Token", &wrong)]), &token).is_err());
    }

    #[test]
    fn bearer_missing_or_duplicate_rejected() {
        let token = SessionToken([7u8; 32]);
        assert!(check_bearer(&headers(&[]), &token).is_err());
        let hex = encode_hex(&[7u8; 32]);
        let dup = headers(&[("X-Sasurahime-Token", &hex), ("X-Sasurahime-Token", &hex)]);
        assert!(check_bearer(&dup, &token).is_err());
    }

    #[test]
    fn bearer_malformed_hex_rejected() {
        let token = SessionToken([7u8; 32]);
        assert!(check_bearer(&headers(&[("X-Sasurahime-Token", "zzz")]), &token).is_err());
        assert!(check_bearer(&headers(&[("X-Sasurahime-Token", "abc")]), &token).is_err());
    }

    #[test]
    fn resume_valid_passes() {
        let secret = ResumeSecret([0x5a; 32]);
        let hex = secret.test_hex();
        let h = headers(&[
            (
                "cookie",
                &format!("other=1; {RESUME_COOKIE_NAME}={hex}; z=2"),
            ),
            ("x-sasurahime-intent", " resume "),
        ]);
        assert!(check_resume(&h, &secret).is_ok());
    }

    #[test]
    fn resume_missing_or_wrong_intent_rejected() {
        let secret = ResumeSecret([0x5a; 32]);
        let cookie = format!("{RESUME_COOKIE_NAME}={}", secret.test_hex());
        assert!(check_resume(&headers(&[("Cookie", &cookie)]), &secret).is_err());
        assert!(check_resume(
            &headers(&[("Cookie", &cookie), ("X-Sasurahime-Intent", "other")]),
            &secret
        )
        .is_err());
        assert!(check_resume(
            &headers(&[
                ("Cookie", &cookie),
                ("X-Sasurahime-Intent", "resume"),
                ("X-Sasurahime-Intent", "resume"),
            ]),
            &secret
        )
        .is_err());
    }

    #[test]
    fn resume_missing_invalid_or_duplicate_cookie_rejected() {
        let secret = ResumeSecret([0x5a; 32]);
        let hex = secret.test_hex();
        let wrong = encode_hex(&[0x11; 32]);

        assert!(check_resume(&headers(&[("X-Sasurahime-Intent", "resume")]), &secret).is_err());
        assert!(check_resume(
            &headers(&[
                ("X-Sasurahime-Intent", "resume"),
                ("Cookie", &format!("{RESUME_COOKIE_NAME}={wrong}")),
            ]),
            &secret
        )
        .is_err());
        assert!(check_resume(
            &headers(&[
                ("X-Sasurahime-Intent", "resume"),
                ("Cookie", &format!("{RESUME_COOKIE_NAME}=nothex")),
            ]),
            &secret
        )
        .is_err());
        assert!(check_resume(
            &headers(&[
                ("X-Sasurahime-Intent", "resume"),
                (
                    "Cookie",
                    &format!("{RESUME_COOKIE_NAME}={hex}; {RESUME_COOKIE_NAME}={hex}")
                ),
            ]),
            &secret
        )
        .is_err());
        assert!(check_resume(
            &headers(&[
                ("X-Sasurahime-Intent", "resume"),
                ("Cookie", &format!("{RESUME_COOKIE_NAME}={hex}")),
                ("Cookie", &format!("{RESUME_COOKIE_NAME}={hex}")),
            ]),
            &secret
        )
        .is_err());
    }
}
