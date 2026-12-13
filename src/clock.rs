//! Local dates and hours, without pulling in a time library.
//!
//! Days are counted from 1970-01-01 in the user's own time zone, so "today"
//! here is the day they are living in rather than a UTC day that turns over in
//! the middle of the afternoon. The conversions are Howard Hinnant's
//! days-from-civil and civil-from-days.

#[cfg(unix)]
use std::ffi::c_int;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Days since 1970-01-01 (local) and the hour of the day, 0-23.
pub fn now() -> (i64, i64) {
    #[cfg(unix)]
    {
        let Some(tm) = unix_tm() else {
            // A broken localtime is no reason to lose the time: fall back to UTC.
            return utc_hour();
        };

        (
            days_from_civil(
                tm.tm_year as i64 + 1900,
                tm.tm_mon as i64 + 1,
                tm.tm_mday as i64,
            ),
            tm.tm_hour as i64,
        )
    }

    #[cfg(windows)]
    {
        let time = windows_time();
        (
            days_from_civil(time.year as i64, time.month as i64, time.day as i64),
            time.hour as i64,
        )
    }
}

/// The hour and the minute of the day, local, for the stamp on a chat line.
pub fn hour_minute() -> (i64, i64) {
    #[cfg(unix)]
    {
        if let Some(tm) = unix_tm() {
            return (tm.tm_hour as i64, tm.tm_min as i64);
        }
        let (_, hour) = utc_hour();
        (hour, 0)
    }

    #[cfg(windows)]
    {
        let time = windows_time();
        (time.hour as i64, time.minute as i64)
    }
}

/// `14:05`, the way a chat line is stamped.
pub fn hhmm() -> String {
    let (hour, minute) = hour_minute();
    format!("{hour:02}:{minute:02}")
}

/// The day and hour in UTC, for when the system's own clock cannot be read.
#[cfg(unix)]
fn utc_hour() -> (i64, i64) {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    (
        seconds.div_euclid(86_400),
        seconds.rem_euclid(86_400) / 3_600,
    )
}

#[cfg(unix)]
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

#[cfg(unix)]
fn unix_tm() -> Option<Tm> {
    extern "C" {
        fn time(seconds: *mut i64) -> i64;
        fn localtime_r(seconds: *const i64, tm: *mut Tm) -> *mut Tm;
    }

    let mut seconds: i64 = 0;
    unsafe { time(&mut seconds) };

    let mut tm: Tm = unsafe { std::mem::zeroed() };
    let filled = unsafe { localtime_r(&seconds, &mut tm) };
    if filled.is_null() {
        None
    } else {
        Some(tm)
    }
}

#[cfg(windows)]
#[repr(C)]
struct WindowsTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
fn windows_time() -> WindowsTime {
    extern "system" {
        fn GetLocalTime(time: *mut WindowsTime);
    }

    let mut time: WindowsTime = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    time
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
    WEEKDAYS[weekday(day) as usize].to_string()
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
