//! Pure-Rust implementation of DeepSeek's `DeepSeekHashV1` PoW solver.
//!
//! `DeepSeekHashV1` is SHA3-256 (rate = 136 bytes, domain suffix = `0x06`,
//! final byte `|= 0x80`) with round 0 skipped in Keccak-f[1600] (rounds `1..=23`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::sync::Semaphore;

pub const DEEPSEEK_POW_ALGORITHM: &str = "DeepSeekHashV1";
pub const MAX_DEEPSEEK_POW_DIFFICULTY: u64 = 10_000_000;
pub const MAX_SALT_LENGTH: usize = 1024;
pub const MAX_CONCURRENT_WORKERS: usize = 2;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_TIMEOUT_MS: u64 = 30_000;

static WORKER_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_WORKERS)));

const RC: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

const ROTC: [u32; 24] = [
    1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44,
];

const PILN: [usize; 24] = [
    10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1,
];

#[inline]
pub fn keccak_f1600_from_round(state: &mut [u64; 25], start_round: usize) {
    let mut bc = [0u64; 5];
    for &rc in &RC[start_round..24] {
        for i in 0..5 {
            bc[i] = state[i] ^ state[i + 5] ^ state[i + 10] ^ state[i + 15] ^ state[i + 20];
        }
        for i in 0..5 {
            let t = bc[(i + 4) % 5] ^ bc[(i + 1) % 5].rotate_left(1);
            for j in (0..25).step_by(5) {
                state[j + i] ^= t;
            }
        }
        let mut t = state[1];
        for i in 0..24 {
            let j = PILN[i];
            let tmp = state[j];
            state[j] = t.rotate_left(ROTC[i]);
            t = tmp;
        }
        for j in (0..25).step_by(5) {
            for i in 0..5 {
                bc[i] = state[j + i];
            }
            for i in 0..5 {
                state[j + i] ^= (!bc[(i + 1) % 5]) & bc[(i + 2) % 5];
            }
        }
        state[0] ^= rc;
    }
}

pub fn sha3_256_custom(input: &[u8], start_round: usize) -> [u8; 32] {
    const RATE: usize = 136;
    let mut state = [0u64; 25];
    let mut block = [0u8; RATE];

    let mut offset = 0usize;
    while offset + RATE <= input.len() {
        for i in 0..(RATE / 8) {
            let w = u64::from_le_bytes(input[offset + i * 8..offset + i * 8 + 8].try_into().unwrap());
            state[i] ^= w;
        }
        keccak_f1600_from_round(&mut state, start_round);
        offset += RATE;
    }

    let rem = input.len() - offset;
    block[..rem].copy_from_slice(&input[offset..]);
    block[rem] = 0x06;
    block[RATE - 1] |= 0x80;

    for i in 0..(RATE / 8) {
        let w = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
        state[i] ^= w;
    }
    keccak_f1600_from_round(&mut state, start_round);

    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&state[i].to_le_bytes());
    }
    out
}

pub fn deepseek_hash_v1(input: &[u8]) -> [u8; 32] {
    sha3_256_custom(input, 1)
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let bytes = hex.as_bytes();
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = (nibble(bytes[i * 2])? << 4) | nibble(bytes[i * 2 + 1])?;
    }
    Some(out)
}

#[derive(Debug, Clone)]
pub struct ValidatedChallenge {
    pub challenge: String,
    pub prefix: String,
    pub difficulty: u64,
}

pub fn validate_challenge(
    algorithm: &str,
    challenge: &str,
    salt: &str,
    difficulty: u64,
    expire_at: u64,
) -> Result<ValidatedChallenge, String> {
    if algorithm != DEEPSEEK_POW_ALGORITHM {
        return Err(format!("Unsupported DeepSeek PoW algorithm: {algorithm}"));
    }
    if decode_hex_32(challenge).is_none() {
        return Err("DeepSeek PoW challenge must be a 64-character SHA3-256 hex digest".into());
    }
    if salt.is_empty() || salt.len() > MAX_SALT_LENGTH {
        return Err(format!("DeepSeek PoW salt must contain 1-{MAX_SALT_LENGTH} characters"));
    }
    if difficulty < 1 || difficulty > MAX_DEEPSEEK_POW_DIFFICULTY {
        return Err(format!(
            "DeepSeek PoW difficulty must be an integer from 1 to {MAX_DEEPSEEK_POW_DIFFICULTY}"
        ));
    }
    Ok(ValidatedChallenge {
        challenge: challenge.to_ascii_lowercase(),
        prefix: format!("{salt}_{expire_at}_"),
        difficulty,
    })
}

#[inline]
fn format_u64(mut n: u64, buf: &mut [u8; 20]) -> &[u8] {
    if n == 0 {
        buf[19] = b'0';
        return &buf[19..];
    }
    let mut i = 20;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[i..]
}

pub fn find_deepseek_pow_nonce(
    prefix: &str,
    challenge_hex: &str,
    difficulty: u64,
    cancel: &AtomicBool,
) -> Option<u64> {
    let target = decode_hex_32(challenge_hex)?;
    let prefix_bytes = prefix.as_bytes();
    let mut buf = Vec::with_capacity(prefix_bytes.len() + 24);
    buf.extend_from_slice(prefix_bytes);
    let prefix_len = prefix_bytes.len();
    let mut num_buf = [0u8; 20];

    for nonce in 0..=difficulty {
        if nonce & 0x3ff == 0 && cancel.load(Ordering::Relaxed) {
            return None;
        }
        buf.truncate(prefix_len);
        buf.extend_from_slice(format_u64(nonce, &mut num_buf));
        if deepseek_hash_v1(&buf) == target {
            return Some(nonce);
        }
    }
    None
}

pub async fn solve_deepseek_pow_async(
    algorithm: &str,
    challenge: &str,
    salt: &str,
    difficulty: u64,
    expire_at: u64,
    timeout_ms: Option<u64>,
) -> Result<u64, String> {
    let validated = validate_challenge(algorithm, challenge, salt, difficulty, expire_at)?;
    let timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if !(1..=MAX_TIMEOUT_MS).contains(&timeout) {
        return Err(format!(
            "DeepSeek PoW timeout must be an integer from 1 to {MAX_TIMEOUT_MS}ms"
        ));
    }
    let permit = WORKER_SEMAPHORE
        .clone()
        .try_acquire_owned()
        .map_err(|_| format!("DeepSeek PoW worker capacity reached ({MAX_CONCURRENT_WORKERS})"))?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_task = stop_flag.clone();
    let prefix = validated.prefix;
    let challenge_hex = validated.challenge;
    let diff = validated.difficulty;

    let mut handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        find_deepseek_pow_nonce(&prefix, &challenge_hex, diff, &stop_task)
    });

    match tokio::time::timeout(Duration::from_millis(timeout), &mut handle).await {
        Ok(Ok(Some(nonce))) => Ok(nonce),
        Ok(Ok(None)) => Err("PoW solver failed".into()),
        Ok(Err(e)) => Err(format!("PoW worker panicked: {e}")),
        Err(_) => {
            stop_flag.store(true, Ordering::Relaxed);
            Err(format!("DeepSeek PoW computation exceeded {timeout}ms"))
        }
    }
}
