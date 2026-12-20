//! Pairing codes and the secrets a paired client shows on the next connection.

use super::{Error, Result};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Failures on one listener before pairing pauses.
const MAX_FAILS: u32 = 8;
/// How long pairing stays paused after [`MAX_FAILS`].
const LOCKOUT: Duration = Duration::from_secs(5);
/// Paired clients remembered by one listener.
const MAX_TOKENS: usize = 32;
/// Bytes of randomness in a paired secret. Hex-encoded, so 64 characters.
const TOKEN_BYTES: usize = 32;

/// The code a person reads on the machine that plays, and the secrets already issued.
#[derive(Debug)]
pub struct Pairing {
    code: String,
    tokens: Mutex<Vec<String>>,
    fails: AtomicU32,
    locked_until: Mutex<Instant>,
}

impl Pairing {
    /// A listener that accepts `code`. The code is six digits.
    pub fn new(code: impl Into<String>) -> Result<Pairing> {
        let code = code.into();
        if !code_ok(&code) {
            return Err(Error::Malformed);
        }
        Ok(Pairing {
            code,
            tokens: Mutex::new(Vec::new()),
            fails: AtomicU32::new(0),
            locked_until: Mutex::new(Instant::now()),
        })
    }

    /// A listener with a fresh six-digit code.
    pub fn generate() -> Result<Pairing> {
        let mut raw = [0u8; 4];
        getrandom::getrandom(&mut raw).map_err(|_| Error::Random)?;
        let n = u32::from_le_bytes(raw) % 1_000_000;
        Pairing::new(format!("{n:06}"))
    }

    /// The code to show on the playing machine.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// `Ok` when `offered` is this listener's code. A mismatch counts toward the lockout.
    pub fn check_code(&self, offered: &str) -> Result<()> {
        if Instant::now() < *lock(&self.locked_until) {
            return Err(Error::Locked);
        }
        let matches = offered.len() == self.code.len() && ct_eq(self.code.as_bytes(), offered.as_bytes());
        if !matches {
            let n = self.fails.fetch_add(1, Ordering::Relaxed) + 1;
            if n >= MAX_FAILS {
                *lock(&self.locked_until) = Instant::now() + LOCKOUT;
                self.fails.store(0, Ordering::Relaxed);
            }
            return Err(Error::Rejected("bad pairing code".to_owned()));
        }
        self.fails.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// Remembers a new secret and returns it. The client sends it on the next connection.
    pub fn issue_token(&self) -> Result<String> {
        let mut raw = [0u8; TOKEN_BYTES];
        getrandom::getrandom(&mut raw).map_err(|_| Error::Random)?;
        let token = hex_encode(&raw);
        let mut tokens = lock(&self.tokens);
        if tokens.len() >= MAX_TOKENS {
            return Err(Error::Rejected("too many paired clients".to_owned()));
        }
        tokens.push(token.clone());
        Ok(token)
    }

    /// Whether `token` was issued by [`Self::issue_token`].
    pub fn accept_token(&self, token: &str) -> bool {
        if token.len() != TOKEN_BYTES * 2
            || !token.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return false;
        }
        lock(&self.tokens).iter().any(|known| ct_eq(known.as_bytes(), token.as_bytes()))
    }
}

fn code_ok(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_six_digits_and_a_secret_is_accepted_once_issued() {
        let pairing = Pairing::new("135790").expect("six digits");
        assert!(Pairing::new("13579").is_err());
        assert!(Pairing::new("13579a").is_err());
        assert!(pairing.check_code("135791").is_err());
        pairing.check_code("135790").expect("the code matches");
        let token = pairing.issue_token().expect("secret");
        assert_eq!(token.len(), 64);
        assert!(pairing.accept_token(&token));
        assert!(!pairing.accept_token("aa"));
        assert!(!pairing.accept_token(&"ab".repeat(32)));
    }
}
