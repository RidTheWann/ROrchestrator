//! Clock and randomness, with per-thread freezing so ported functions can be
//! compared with the values recorded from the JS implementation.

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

/// The clock and random numbers of the recorded cases.
pub const FROZEN_NOW: i64 = 1_790_000_000_123;
pub const FROZEN_RANDOM: f64 = 0.5;

thread_local! {
    static FROZEN: Cell<bool> = const { Cell::new(false) };
    static UUID_N: Cell<u64> = const { Cell::new(0) };
}

/// Restores the real clock and RNG when dropped.
pub struct FrozenGuard {
    was: bool,
}

impl Drop for FrozenGuard {
    fn drop(&mut self) {
        FROZEN.set(self.was);
    }
}

/// Freeze this thread. `uuid_seed` is how many UUIDs were already handed out.
pub fn freeze(uuid_seed: u64) -> FrozenGuard {
    let was = FROZEN.replace(true);
    UUID_N.set(uuid_seed);
    FrozenGuard { was }
}

pub fn is_frozen() -> bool {
    FROZEN.get()
}

/// `Date.now()`
pub fn now_ms() -> i64 {
    if FROZEN.get() {
        return FROZEN_NOW;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `Math.floor(Date.now() / 1000)`
pub fn now_secs() -> i64 {
    now_ms().div_euclid(1000)
}

/// `Math.random()`
pub fn random() -> f64 {
    if FROZEN.get() {
        return FROZEN_RANDOM;
    }
    rand::random::<f64>()
}

/// `crypto.randomBytes(n)`
pub fn random_bytes(n: usize) -> Vec<u8> {
    if FROZEN.get() {
        return vec![7; n];
    }
    let mut out = vec![0u8; n];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut out);
    out
}

/// `crypto.randomUUID()`
pub fn uuid() -> String {
    if FROZEN.get() {
        let n = UUID_N.get() + 1;
        UUID_N.set(n);
        return format!("00000000-0000-4000-8000-{n:012}");
    }
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid(&b)
}

/// Lowercase hyphenated form of 16 raw bytes.
pub fn format_uuid(b: &[u8; 16]) -> String {
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}
