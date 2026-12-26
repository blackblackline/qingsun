//! Built-in dynamic variables (`{{$guid}}`, `{{$timestamp}}`, ...).
//!
//! Two families are supported:
//!
//! * Postman-compatible names, reported with `extension == false`.
//! * Project extensions, reported with `extension == true` so callers can warn
//!   when a request would break outside this client.
//!
//! The random source is pure `std`: wall-clock nanoseconds, the process id and
//! a process-wide counter are folded together through SplitMix64. No `rand`
//! crate, no `unsafe`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A resolved dynamic variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicValue {
    /// The rendered value, ready to be spliced into the request text.
    pub value: String,
    /// `true` when the name is a project extension rather than a Postman one.
    pub extension: bool,
}

/// Why a dynamic-variable lookup failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DynamicError {
    /// The `$name` is not in the registry.
    UnknownDynamic,
}

/// Monotonic counter so two resolutions in the same nanosecond still differ.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// SplitMix64 over (time, pid, counter).
fn next_u64() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut z = nanos
        ^ pid.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ counter.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Resolves `name`, with or without its leading `$`.
pub fn resolve_dynamic(name: &str) -> Result<DynamicValue, DynamicError> {
    let key = name.strip_prefix('$').unwrap_or(name);
    let value = match key {
        // Postman-compatible.
        "guid" | "randomUUID" => random_uuid_v4(),
        "timestamp" => unix_now().0.to_string(),
        "isoTimestamp" => {
            let (secs, _) = unix_now();
            iso8601_utc(secs)
        }
        "randomInt" => (next_u64() % 1001).to_string(),
        // Built from six decimal digits so the value is always `< 1.0`
        // (formatting an f64 near 1.0 could round up to "1.000000").
        "randomFloat" => format!("0.{:06}", next_u64() % 1_000_000),
        "randomString" => random_alnum(8),
        "randomEmail" => format!("{}@example.com", random_alnum(8)),
        "randomIP" => {
            let a = next_u64() % 256;
            let b = next_u64() % 256;
            format!("192.168.{a}.{b}")
        }

        // Project extensions.
        "uuid" => {
            return Ok(DynamicValue {
                value: random_uuid_v4(),
                extension: true,
            });
        }
        "timestampMs" => {
            return Ok(DynamicValue {
                value: unix_now().1.to_string(),
                extension: true,
            });
        }
        "randomPort" => {
            return Ok(DynamicValue {
                value: (1024 + next_u64() % 64512).to_string(),
                extension: true,
            });
        }
        "randomBytes" => {
            return Ok(DynamicValue {
                value: format!("{:016x}", next_u64()),
                extension: true,
            });
        }

        _ => return Err(DynamicError::UnknownDynamic),
    };
    Ok(DynamicValue {
        value,
        extension: false,
    })
}

/// `(unix seconds, unix milliseconds)` at this instant.
fn unix_now() -> (u64, u128) {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs(), d.as_millis()),
        Err(_) => (0, 0),
    }
}

/// Formats the 16 random bytes as a canonical UUID v4 string.
fn random_uuid_v4() -> String {
    let hi = next_u64().to_le_bytes();
    let lo = next_u64().to_le_bytes();
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hi);
    b[8..].copy_from_slice(&lo);
    // Version 4 and RFC 4122 variant bits.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = |slice: &[u8]| -> String { slice.iter().map(|byte| format!("{byte:02x}")).collect() };
    format!(
        "{}-{}-{}-{}-{}",
        hex(&b[0..4]),
        hex(&b[4..6]),
        hex(&b[6..8]),
        hex(&b[8..10]),
        hex(&b[10..16]),
    )
}

/// `len` lowercase alphanumeric characters.
///
/// Each character draws its own 64-bit word, so the alphabet stays uniform
/// (36 does not divide 2^64) without needing rejection sampling loops.
fn random_alnum(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        let idx = (next_u64() % ALPHABET.len() as u64) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// RFC3339 UTC, e.g. `2026-12-01T12:00:00Z`.
fn iso8601_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (y, m, d).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_epoch_is_correct() {
        assert_eq!(iso8601_utc(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn iso_leap_day_is_correct() {
        assert_eq!(iso8601_utc(1_709_164_800), "2024-02-29T00:00:00Z");
    }

    #[test]
    fn unknown_name_errors() {
        assert_eq!(resolve_dynamic("$nope"), Err(DynamicError::UnknownDynamic));
    }
}
