//! Local dates and hours, without pulling in a time library.
//!
//! Days are counted from 1970-01-01 in the user's own time zone, so "today"
//! here is the day they are living in rather than a UTC day that turns over in
//! the middle of the afternoon. The conversions are Howard Hinnant's
//! days-from-civil and civil-from-days.

use std::ffi::c_int;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Days since 1970-01-01 (local) and the hour of the day, 0-23.
pub fn now() -> (i64, i64) {
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: c_int,
            tm_min: c_int,
            tm_hour: c_int,
            tm_mday: c_int,
            tm_mon: c_int,
            tm_year: c_int,
            tm_wday: c_int,
            tm_yday: c_int,
            tm_isdst: c_int,
            tm_gmtoff: i64,
            tm_zone: *const std::ffi::c_char,
        }

        extern "C" {
            fn time(seconds: *mut i64) -> i64;
            fn localtime_r(seconds: *const i64, tm: *mut Tm) -> *mut Tm;
        }

        let mut seconds: i64 = 0;
        unsafe { time(&mut seconds) };

        let mut tm: Tm = unsafe { std::mem::zeroed() };
        let filled = unsafe { localtime_r(&seconds, &mut tm) };

        // A broken localtime is no reason to lose the time: fall back to UTC.
        if filled.is_null() {
            return (
                seconds.div_euclid(86_400),
                seconds.rem_euclid(86_400) / 3_600,
            );
        }

        return (
            days_from_civil(tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1, tm.tm_mday as i64),
            tm.tm_hour as i64,
        );
    }

    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }

        extern "system" {
            fn GetLocalTime(time: *mut SystemTime);
        }

        let mut time: SystemTime = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut time) };

        return (
            days_from_civil(time.year as i64, time.month as i64, time.day as i64),
            time.hour as i64,
        );
    }

}

pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year =
        day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };

    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// `2025-11-30`, the key the file is written with.
pub fn day_key(day: i64) -> String {
    let (year, month, date) = civil_from_days(day);
    format!("{year:04}-{month:02}-{date:02}")
}

/// `2025-11-30T14`, the key an hour is written with.
pub fn hour_key(day: i64, hour: i64) -> String {
    format!("{}T{:02}", day_key(day), hour)
}

/// `Nov 30`, for a bar label.
pub fn label_day(day: i64) -> String {
    let (_, month, date) = civil_from_days(day);
    format!("{} {date}", MONTHS[(month - 1).clamp(0, 11) as usize])
}

/// `Nov 30`, or `Sat 30` for a week, where the weekday reads better.
pub fn label_weekday(day: i64) -> String {
    format!("{}", WEEKDAYS[weekday(day) as usize])
}

/// `Dec`, or `Dec '25` when a chart spans more than a year.
pub fn label_month(year: i64, month: i64, with_year: bool) -> String {
    let name = MONTHS[(month - 1).clamp(0, 11) as usize];
    if with_year {
        format!("{name} '{:02}", year % 100)
    } else {
        name.to_string()
    }
}

/// Monday is 0. 1970-01-01 was a Thursday.
pub fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}
