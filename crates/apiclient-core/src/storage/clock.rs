//! Wall-clock helpers: the current time, and a UTC date for a file name.
//!
//! The project has no `chrono` dependency and does not want one for this. Every
//! timestamp is `u64` milliseconds since the epoch, and the only calendar
//! arithmetic needed is "which day does this instant fall in", which is a
//! closed-form conversion.
//!
//! [`civil_from_days`] is Howard Hinnant's algorithm. It is written out step by
//! step rather than in one expression because that is how the arithmetic reads;
//! compressing it produces a line nobody can check.

/// Milliseconds since the Unix epoch.
///
/// Returns `0` when the clock is before the epoch — a machine with a badly wrong
/// clock should get a usable timestamp, not a panic.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// The UTC date `at_ms` falls in, as `YYYY-MM-DD`.
pub fn utc_date(at_ms: u64) -> String {
    civil_from_days((at_ms / 86_400_000) as i64)
}

/// Days since 1970-01-01 to `YYYY-MM-DD`.
///
/// Howard Hinnant's `civil_from_days`. The era arithmetic has no branches on the
/// month, which is why it is used instead of a table.
pub fn civil_from_days(days_since_epoch: i64) -> String {
    let shifted = days_since_epoch + 719_468;
    let era_base = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    };
    let era = era_base / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_epoch_is_the_first_of_january_1970() {
        assert_eq!(civil_from_days(0), "1970-01-01");
    }

    #[test]
    fn a_known_date_is_converted() {
        // 2026-12-03, the day this was written.
        assert_eq!(civil_from_days(20_790), "2026-12-03");
    }

    #[test]
    fn a_leap_day_is_converted() {
        // 2024-02-29: the case a naive month table gets wrong.
        assert_eq!(civil_from_days(19_782), "2024-02-29");
    }

    #[test]
    fn the_end_of_a_year_rolls_over() {
        assert_eq!(civil_from_days(19_722), "2023-12-31");
        assert_eq!(civil_from_days(19_723), "2024-01-01");
    }

    #[test]
    fn a_date_before_the_epoch_is_still_formatted() {
        // Not a case the app hits, but the arithmetic must not panic on it.
        assert_eq!(civil_from_days(-1), "1969-12-31");
    }

    #[test]
    fn the_current_time_is_plausible() {
        let now = now_ms();
        // Somewhere after 2020 and before 2100: enough to catch a unit mistake
        // (seconds vs milliseconds) without depending on the wall clock.
        assert!(now > 1_577_836_800_000, "the clock reads before 2020");
        assert!(now < 4_102_444_800_000, "the clock reads after 2100");
    }

    #[test]
    fn a_date_is_derived_from_a_millisecond_timestamp() {
        // 2026-12-03T00:00:00Z
        assert_eq!(utc_date(1_796_256_000_000), "2026-12-03");
        // One millisecond before that is the previous day.
        assert_eq!(utc_date(1_796_255_999_999), "2026-12-02");
    }
}
