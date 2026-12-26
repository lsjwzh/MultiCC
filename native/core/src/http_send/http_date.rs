use super::*;

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

pub(super) const MS_PER_DAY: f64 = 86_400_000.0;
pub(super) const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub(super) const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
pub(super) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
pub(super) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `Date.prototype.toUTCString`.
///
/// The argument is treated the way `new Date(ms)` would treat it (truncate,
/// then clip), so `utc_string(f64::NAN)` is `"Invalid Date"`.
pub fn utc_string(ms: f64) -> String {
    let t = time_clip(ms);
    if t.is_nan() {
        return "Invalid Date".to_string();
    }
    let days = (t / MS_PER_DAY).floor();
    let day_index = days as i64;
    let ms_of_day = t - days * MS_PER_DAY;
    let (year, month, day) = civil_from_days(day_index);
    let secs_of_day = (ms_of_day / 1000.0).floor() as i64;
    let weekday = (day_index + 4).rem_euclid(7) as usize;
    let year_text = if year < 0 {
        format!("-{:04}", -year)
    } else if year < 10_000 {
        format!("{year:04}")
    } else {
        year.to_string()
    };
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[weekday],
        day,
        MONTHS[month as usize - 1],
        year_text,
        secs_of_day / 3600,
        (secs_of_day / 60) % 60,
        secs_of_day % 60,
    )
}

/// Whitespace as the ECMAScript `\s` class sees it.
pub(super) fn js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}'
        | ' '
        | '\u{00a0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200a}'
        | '\u{2028}'
        | '\u{2029}'
        | '\u{202f}'
        | '\u{205f}'
        | '\u{3000}'
        | '\u{feff}')
}

/// `Date.parse(text)` for the forms documented on the module.
pub fn parse_http_date(text: &str) -> Option<f64> {
    if let Some(ms) = parse_iso_8601(text) {
        return Some(ms);
    }
    parse_legacy_date(text)
}

/// Reads exactly `n` ASCII digits at `*i`.
pub(super) fn read_exact_digits(chars: &[char], i: &mut usize, n: usize) -> Option<i64> {
    if *i + n > chars.len() {
        return None;
    }
    let mut value: i64 = 0;
    for _ in 0..n {
        let c = chars[*i];
        if !c.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(c as u8 - b'0');
        *i += 1;
    }
    Some(value)
}

/// Reads one or more ASCII digits at `*i`.
pub(super) fn read_digits(chars: &[char], i: &mut usize) -> Option<i64> {
    let start = *i;
    let mut value: i64 = 0;
    while *i < chars.len() && chars[*i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(chars[*i] as u8 - b'0'));
        *i += 1;
    }
    if *i == start {
        None
    } else {
        Some(value)
    }
}

/// Builds the epoch milliseconds for a wall-clock time plus a zone offset.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_time(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    milli: u32,
    offset_minutes: i64,
) -> Option<f64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, 1) + i64::from(day) - 1;
    let ms = days * 86_400_000
        + i64::from(hour) * 3_600_000
        + i64::from(minute) * 60_000
        + i64::from(second) * 1000
        + i64::from(milli)
        - offset_minutes * 60_000;
    let ms = ms as f64;
    if ms.abs() > MAX_TIME_MS {
        None
    } else {
        Some(ms)
    }
}

/// V8's `ParseES5Date`: strict, whole-string, ISO-8601-ish.
pub(super) fn parse_iso_8601(text: &str) -> Option<f64> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0usize;

    let year: i64 = if i < n && (chars[i] == '+' || chars[i] == '-') {
        let negative = chars[i] == '-';
        i += 1;
        let y = read_exact_digits(&chars, &mut i, 6)?;
        if negative {
            -y
        } else {
            y
        }
    } else {
        read_exact_digits(&chars, &mut i, 4)?
    };
    if i == n {
        return build_time(year, 1, 1, 0, 0, 0, 0, 0);
    }
    if chars[i] != '-' {
        return None;
    }
    i += 1;
    let month = read_exact_digits(&chars, &mut i, 2)? as u32;
    if i == n {
        return build_time(year, month, 1, 0, 0, 0, 0, 0);
    }
    if chars[i] != '-' {
        return None;
    }
    i += 1;
    let day = read_exact_digits(&chars, &mut i, 2)? as u32;
    if i == n {
        return build_time(year, month, day, 0, 0, 0, 0, 0);
    }
    if !matches!(chars[i], 'T' | 't' | ' ') {
        return None;
    }
    i += 1;
    let hour = read_exact_digits(&chars, &mut i, 2)? as u32;
    if i >= n || chars[i] != ':' {
        return None;
    }
    i += 1;
    let minute = read_exact_digits(&chars, &mut i, 2)? as u32;
    let mut second = 0u32;
    let mut milli = 0u32;
    if i < n && chars[i] == ':' {
        i += 1;
        second = read_exact_digits(&chars, &mut i, 2)? as u32;
        if i < n && chars[i] == '.' {
            i += 1;
            let start = i;
            while i < n && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i == start {
                return None;
            }
            let end = (start + 3).min(i);
            let mut value = 0u32;
            for c in &chars[start..end] {
                value = value * 10 + u32::from(*c as u8 - b'0');
            }
            for _ in end..start + 3 {
                value *= 10;
            }
            milli = value;
        }
    }
    let mut offset_minutes = 0i64;
    if i < n {
        if matches!(chars[i], 'Z' | 'z') {
            i += 1;
        } else if matches!(chars[i], '+' | '-') {
            let negative = chars[i] == '-';
            i += 1;
            let hh = read_exact_digits(&chars, &mut i, 2)?;
            let mut mm = 0i64;
            if i < n && chars[i] == ':' {
                i += 1;
                mm = read_exact_digits(&chars, &mut i, 2)?;
            } else if i < n && chars[i].is_ascii_digit() {
                mm = read_exact_digits(&chars, &mut i, 2)?;
            }
            let total = hh * 60 + mm;
            offset_minutes = if negative { -total } else { total };
        } else {
            return None;
        }
    }
    if i != n {
        return None;
    }
    if hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    if hour == 24 && (minute != 0 || second != 0 || milli != 0) {
        return None;
    }
    build_time(
        year,
        month,
        day,
        hour,
        minute,
        second,
        milli,
        offset_minutes,
    )
}

pub(super) fn month_from_name(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    MONTHS
        .iter()
        .position(|m| m.to_ascii_lowercase() == lower)
        .map(|p| p as u32 + 1)
}

/// Reads `HH:MM[:SS[.fff]]` at `*i` (legacy parser allows 1-2 digit fields).
pub(super) fn read_legacy_time(chars: &[char], i: &mut usize) -> Option<(u32, u32, u32, u32)> {
    let hour = read_digits(chars, i)?;
    if *i >= chars.len() || chars[*i] != ':' {
        return None;
    }
    *i += 1;
    let minute = read_digits(chars, i)?;
    let mut second = 0i64;
    let mut milli = 0i64;
    if *i < chars.len() && chars[*i] == ':' {
        *i += 1;
        let s = read_digits(chars, i)?;
        second = s;
        if *i < chars.len() && chars[*i] == '.' {
            *i += 1;
            let start = *i;
            while *i < chars.len() && chars[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i == start {
                return None;
            }
            let end = (start + 3).min(*i);
            let mut value = 0i64;
            for c in &chars[start..end] {
                value = value * 10 + i64::from(*c as u8 - b'0');
            }
            for _ in end..start + 3 {
                value *= 10;
            }
            milli = value;
        }
    }
    if hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    if hour == 24 && (minute != 0 || second != 0 || milli != 0) {
        return None;
    }
    Some((hour as u32, minute as u32, second as u32, milli as u32))
}

/// Reads an optional trailing zone (`GMT`, `UT`, `UTC`, `Z`, `[+-]HH[:]MM`).
pub(super) fn read_legacy_zone(chars: &[char], i: &mut usize) -> Option<i64> {
    if *i >= chars.len() {
        return Some(0);
    }
    let mut offset = 0i64;
    if chars[*i].is_ascii_alphabetic() {
        let start = *i;
        while *i < chars.len() && chars[*i].is_ascii_alphabetic() {
            *i += 1;
        }
        let word: String = chars[start..*i]
            .iter()
            .collect::<String>()
            .to_ascii_uppercase();
        match word.as_str() {
            "GMT" | "UT" | "UTC" | "Z" => {}
            _ => return None,
        }
    }
    if *i < chars.len() && (chars[*i] == '+' || chars[*i] == '-') {
        let negative = chars[*i] == '-';
        *i += 1;
        let hh = read_digits(chars, i)?;
        let mut mm = 0i64;
        if *i < chars.len() && chars[*i] == ':' {
            *i += 1;
            mm = read_digits(chars, i)?;
        } else if *i < chars.len() && chars[*i].is_ascii_digit() {
            mm = read_digits(chars, i)?;
        }
        let total = hh * 60 + mm;
        offset = if negative { -total } else { total };
    }
    Some(offset)
}

/// The legacy (non-ISO) `Date.parse` grammar, restricted to the HTTP date
/// shapes and the documented deviations.
pub(super) fn parse_legacy_date(text: &str) -> Option<f64> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    while i < n && js_whitespace(chars[i]) {
        i += 1;
    }
    if i >= n {
        return None;
    }

    // Optional leading weekday token (`Sun`, `Sunday`, or any word V8 skips).
    if chars[i].is_ascii_alphabetic() {
        while i < n && chars[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i < n && chars[i] == ',' {
            i += 1;
        }
        while i < n && js_whitespace(chars[i]) {
            i += 1;
        }
        if i >= n {
            return None;
        }
        if chars[i].is_ascii_alphabetic() {
            // asctime shape: `Mon D HH:MM:SS YYYY`.
            let start = i;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let month_name: String = chars[start..i].iter().collect();
            let month = month_from_name(&month_name)?;
            skip_spaces(&chars, &mut i);
            let day = read_digits(&chars, &mut i)? as u32;
            skip_spaces(&chars, &mut i);
            let (hour, minute, second, milli) = read_legacy_time(&chars, &mut i)?;
            if i >= n {
                return None;
            }
            skip_spaces(&chars, &mut i);
            let year = adjust_legacy_year(read_digits(&chars, &mut i)?);
            skip_spaces(&chars, &mut i);
            if i < n {
                let offset = read_legacy_zone(&chars, &mut i)?;
                skip_spaces(&chars, &mut i);
                if i != n {
                    return None;
                }
                return build_time(year, month, day, hour, minute, second, milli, offset);
            }
            return build_time(year, month, day, hour, minute, second, milli, 0);
        }
    }

    // Day-first shapes: `06-Nov-94 ...`, `06-Nov-1994 ...`, `6 Nov 1994 ...`.
    let day = read_digits(&chars, &mut i)? as u32;
    if i < n && chars[i] == '-' {
        i += 1;
    } else if i < n && js_whitespace(chars[i]) {
        skip_spaces(&chars, &mut i);
    } else {
        return None;
    }
    let start = i;
    while i < n && chars[i].is_ascii_alphabetic() {
        i += 1;
    }
    let month_name: String = chars[start..i].iter().collect();
    let month = month_from_name(&month_name)?;
    let hyphenated = chars.get(i) == Some(&'-');
    if hyphenated {
        i += 1;
    } else {
        skip_spaces(&chars, &mut i);
    }
    let year = adjust_legacy_year(read_digits(&chars, &mut i)?);

    let mut hour = 0u32;
    let mut minute = 0u32;
    let mut second = 0u32;
    let mut milli = 0u32;
    let had_space = chars.get(i).copied().is_some_and(js_whitespace);
    skip_spaces(&chars, &mut i);
    if i < n && chars[i].is_ascii_digit() {
        let saved = i;
        match read_legacy_time(&chars, &mut i) {
            Some(t) => (hour, minute, second, milli) = t,
            None => i = saved,
        }
    } else if hyphenated || !had_space {
        // `06-Nov-94` without a time is fine; anything else needs a time.
        if i != n {
            return None;
        }
    }
    skip_spaces(&chars, &mut i);
    if i >= n {
        return build_time(year, month, day, hour, minute, second, milli, 0);
    }
    let offset = read_legacy_zone(&chars, &mut i)?;
    skip_spaces(&chars, &mut i);
    if i != n {
        return None;
    }
    build_time(year, month, day, hour, minute, second, milli, offset)
}

pub(super) fn skip_spaces(chars: &[char], i: &mut usize) {
    while *i < chars.len() && js_whitespace(chars[*i]) {
        *i += 1;
    }
}

/// V8's legacy year rule is applied to the numeric value: `value < 100` gets the
/// 2000/1900 shift, so `94` -> 1994 and `094` -> 1994 as well.
pub(super) fn adjust_legacy_year(value: i64) -> i64 {
    if value < 100 {
        if value < 50 {
            value + 2000
        } else {
            value + 1900
        }
    } else {
        value
    }
}
