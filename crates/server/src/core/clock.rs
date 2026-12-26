// SPDX-License-Identifier: MIT
//! Unix time and its text forms, always in UTC.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn unix() -> i64 {
    unix_millis() / 1000
}

pub fn unix_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A point in time split into its calendar fields.
pub struct Utc {
    pub year: i64,
    /// 1 to 12.
    pub month: usize,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
}

impl Utc {
    pub fn at(unix: i64) -> Self {
        let (days, rest) = (unix.div_euclid(86400), unix.rem_euclid(86400));
        // The civil calendar from a day count, in eras of 400 years that start on 1 March.
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted.rem_euclid(146_097);
        let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let from_march = (5 * day_of_year + 2) / 153;
        let month = if from_march < 10 { from_march + 3 } else { from_march - 9 };
        Self {
            year: year_of_era + era * 400 + i64::from(month <= 2),
            month: month as usize,
            day: day_of_year - (153 * from_march + 2) / 5 + 1,
            hour: rest / 3600,
            minute: rest % 3600 / 60,
            second: rest % 60,
        }
    }
}

/// "17 December 2026".
pub fn long_date(unix: i64) -> String {
    let t = Utc::at(unix);
    format!("{} {} {:04}", t.day, MONTHS[t.month - 1], t.year)
}

/// "2026-12-17 09:05 UTC", or "-" for no time.
pub fn stamp(unix: i64) -> String {
    if unix == 0 {
        return "-".into();
    }
    let t = Utc::at(unix);
    format!("{:04}-{:02}-{:02} {:02}:{:02} UTC", t.year, t.month, t.day, t.hour, t.minute)
}

/// "09:05:07".
pub fn time_of_day(unix: i64) -> String {
    let t = Utc::at(unix);
    format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
}

/// "20261217-090507", for file names.
pub fn compact(unix: i64) -> String {
    let t = Utc::at(unix);
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
}

/// "2026-12-17 09:05:07,123", the start of a log line.
pub fn log_stamp(millis: i64) -> String {
    let t = Utc::at(millis.div_euclid(1000));
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        t.year,
        t.month,
        t.day,
        t.hour,
        t.minute,
        t.second,
        millis.rem_euclid(1000)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar() {
        assert_eq!(stamp(0), "-");
        assert_eq!(stamp(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(stamp(1_798_761_599), "2026-12-31 23:59 UTC");
        assert_eq!(long_date(1_772_323_200), "1 March 2026");
        assert_eq!(compact(1_798_761_599), "20261231-235959");
        assert_eq!(log_stamp(1_798_761_599_007), "2026-12-31 23:59:59,007");
        assert_eq!(time_of_day(3_723), "01:02:03");
    }
}
