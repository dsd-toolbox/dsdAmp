//! Pairing codes and the secrets a paired client shows on the next connection.

use super::{Error, Result};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Failures on one listener before pairing pauses.
const MAX_FAILS: u32 = 8;
/// How long pairing stays paused after the first [`MAX_FAILS`]. Each further pause is twice as
/// long, until a client pairs.
const LOCKOUT: Duration = Duration::from_secs(5);
/// The longest pause. At 8 guesses in 5 minutes, trying all codes takes more than a year.
const LOCKOUT_MAX: Duration = Duration::from_secs(300);
/// Paired clients remembered by one listener. A further one replaces the oldest.
const MAX_TOKENS: usize = 32;
/// Bytes of randomness in a paired secret. Hex-encoded, so 64 characters.
const TOKEN_BYTES: usize = 32;

/// The code a person reads on the machine that plays, and the secrets already issued.
#[derive(Debug)]
pub struct Pairing {
    code: String,
    tokens: Mutex<VecDeque<String>>,
    guard: Mutex<Guard>,
}

/// Wrong codes so far, and the pause they led to.
#[derive(Debug)]
struct Guard {
    fails: u32,
    pause: Duration,
    locked_until: Option<Instant>,
}

impl Guard {
    fn new() -> Guard {
        Guard { fails: 0, pause: LOCKOUT, locked_until: None }
    }

    fn check(&mut self, matches: bool, now: Instant) -> Result<()> {
        if self.locked_until.is_some_and(|until| now < until) {
            return Err(Error::Locked);
        }
        if matches {
            *self = Guard::new();
            return Ok(());
        }
        self.fails += 1;
        if self.fails >= MAX_FAILS {
            self.locked_until = Some(now + self.pause);
            self.pause = (self.pause * 2).min(LOCKOUT_MAX);
            self.fails = 0;
        }
        Err(Error::Rejected("bad pairing code".to_owned()))
    }
}

impl Pairing {
    /// A listener that accepts `code`. The code is six digits.
    pub fn new(code: impl Into<String>) -> Result<Pairing> {
        let code = code.into();
        if !code_ok(&code) {
            return Err(Error::Malformed);
        }
        Ok(Pairing { code, tokens: Mutex::new(VecDeque::new()), guard: Mutex::new(Guard::new()) })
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
        let matches = offered.len() == self.code.len() && ct_eq(self.code.as_bytes(), offered.as_bytes());
        lock(&self.guard).check(matches, Instant::now())
    }

    /// Remembers a new secret and returns it. The client sends it on the next connection.
    pub fn issue_token(&self) -> Result<String> {
        let mut raw = [0u8; TOKEN_BYTES];
        getrandom::getrandom(&mut raw).map_err(|_| Error::Random)?;
        let token = hex_encode(&raw);
        let mut tokens = lock(&self.tokens);
        if tokens.len() >= MAX_TOKENS {
            tokens.pop_front();
        }
        tokens.push_back(token.clone());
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

    #[test]
    fn wrong_codes_pause_pairing_for_longer_each_time() {
        let mut guard = Guard::new();
        let mut now = Instant::now();
        let mut pauses = Vec::new();
        for _ in 0..9 {
            for _ in 0..MAX_FAILS {
                assert!(matches!(guard.check(false, now), Err(Error::Rejected(_))));
            }
            // Even the right code waits.
            assert!(matches!(guard.check(true, now), Err(Error::Locked)));
            let until = guard.locked_until.expect("a pause");
            pauses.push((until - now).as_secs());
            now = until;
        }
        assert_eq!(pauses, [5, 10, 20, 40, 80, 160, 300, 300, 300]);
        guard.check(true, now).expect("the pause is over");
        assert_eq!(guard.pause, LOCKOUT);
    }

    #[test]
    fn a_long_running_listener_forgets_the_oldest_client_not_the_newest() {
        let pairing = Pairing::new("135790").expect("six digits");
        let tokens: Vec<String> = (0..=MAX_TOKENS).map(|_| pairing.issue_token().expect("secret")).collect();
        assert!(!pairing.accept_token(&tokens[0]));
        assert!(tokens[1..].iter().all(|token| pairing.accept_token(token)));
    }
}
