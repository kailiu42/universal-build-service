// SPDX-License-Identifier: Apache-2.0

use super::Render;

const MONTHS: [&[u8; 3]; 12] = [
    b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec",
];
const WEEKDAYS: [&[u8; 3]; 7] = [b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat", b"Sun"];
const SECONDS_PER_DAY: i32 = 24 * 60 * 60;
const NOON: i32 = 12 * 60 * 60;
const FIRST_RPM_DAY: i32 = days_before_year(1997) + 1;
const LAST_RPM_DAY: i32 = days_before_year(3000) - 1;

#[derive(Debug)]
pub(super) struct Date {
    day: i32,
    seconds: i32,
    offset: i32,
    reference_offset: Option<i32>,
}

impl Date {
    pub(super) fn offset(&self) -> i32 {
        self.offset
    }

    pub(super) fn reference_offset(&self) -> Option<i32> {
        self.reference_offset
    }

    pub(super) fn rpm_day(&self, first_offset: i32) -> i32 {
        let shift = self.seconds - self.offset + first_offset;
        (self.day + shift.div_euclid(SECONDS_PER_DAY)).clamp(FIRST_RPM_DAY, LAST_RPM_DAY)
    }

    pub(super) fn rpm_date(&self, first_offset: i32) -> [u8; 15] {
        let days = self.rpm_day(first_offset);
        let (year, month, day) = civil_date(days);
        let mut text = *b"               ";
        text[..3].copy_from_slice(WEEKDAYS[(days % 7) as usize]);
        text[4..7].copy_from_slice(MONTHS[month]);

        if day >= 10 {
            text[8] = digit(day / 10);
        }
        text[9] = digit(day % 10);
        let mut remaining = year;
        for byte in text[11..].iter_mut().rev() {
            *byte = digit(remaining % 10);
            remaining /= 10;
        }
        text
    }
}

pub(super) fn parse_heading(line: &[u8], render: Render) -> Option<(Date, &[u8])> {
    let mut line = line.strip_prefix(b"* ").unwrap_or(line);
    if !line.first().is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let weekday = token(&mut line)?;
    let month = token(&mut line)?;
    if !weekday.iter().all(u8::is_ascii_alphabetic) || !month.iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    let line = trim_start(line);
    if !line.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }

    // OBS headings have a year before the author/address separator. A minus
    // in the timestamp isn't part of the heading grammar.
    let address = line.iter().rposition(|&byte| byte == b'@')?;
    let date_end = line[..address]
        .iter()
        .position(|&byte| byte == b'-')
        .unwrap_or(address);
    let year_at = 1 + line
        .get(1..date_end)?
        .windows(4)
        .position(|word| word.iter().all(u8::is_ascii_digit))?;
    let end = year_at + 4;
    let numeric_zone = line[year_at - 1] == b'+';
    // In this legacy heading grammar a positive HHMM offset can be the
    // first four-digit field. Date::Parse then sees a date without a year,
    // while the actual year remains in the author field.
    let (year, fields) = if numeric_zone {
        if render == Render::Spec {
            return None; // Let the extended timestamp parser use the explicit year.
        }
        (current_utc_year()?, &line[..end])
    } else {
        (decimal(&line[year_at..end])?, &line[..year_at])
    };
    let mut author = trim_start(&line[end..]);
    if let Some(rest) = author.strip_prefix(b"-") {
        author = trim_start(rest);
    }

    let mut tokens = fields.split(is_space).filter(|field| !field.is_empty());
    let day = tokens.next().and_then(decimal);
    let mut time = tokens.next();
    let mut zone = tokens.next();
    if zone.is_none() && time.is_some_and(|word| !word.contains(&b':')) {
        zone = time.take();
    }
    let modifier = tokens.next();
    let offset = match (zone, modifier) {
        (None, None) => Some(0),
        (Some(zone), None) => zone_offset(zone),
        (Some(zone), Some(dst)) if dst.eq_ignore_ascii_case(b"dst") => {
            zone_offset(zone).map(|offset| offset + 3600)
        }
        _ => None,
    };
    let reference_offset = if modifier.is_none() {
        zone.filter(|word| {
            (3..=6).contains(&word.len()) && word.iter().all(u8::is_ascii_alphabetic)
        })
        .and_then(zone_offset)
    } else {
        None
    };
    let calendar = day.and_then(|day| {
        let month = month_index(month.get(..3)?)?;
        calendar_day(year, month, day)
    });
    let has_time = fields
        .windows(3)
        .any(|part| part[0].is_ascii_digit() && part[1] == b':' && part[2].is_ascii_digit());
    let fallback = if has_time { 0 } else { NOON };
    let (seconds, offset) = match (calendar, time.map_or(Some(NOON), clock), offset) {
        (Some(_), Some(seconds), Some(offset)) => (seconds, offset),
        _ => (fallback, 0),
    };
    Some((
        Date {
            day: calendar.unwrap_or_else(|| days_before_year(year)),
            seconds,
            offset,
            reference_offset,
        },
        author,
    ))
}

pub(super) fn parse(mut line: &[u8]) -> Option<(Date, &[u8])> {
    // An indented date (including a quoted RPM entry) belongs to the body.
    line = line.strip_prefix(b"* ").unwrap_or(line);
    if !line.first().is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let first = token(&mut line)?;
    let known_weekday = WEEKDAYS.iter().any(|name| name.eq_ignore_ascii_case(first));
    let month = if known_weekday {
        month_index(token(&mut line)?)
    } else if let Some(month) = month_index(first) {
        Some(month)
    } else if (3..=4).contains(&first.len()) && first.iter().all(u8::is_ascii_alphabetic) {
        Some(month_index(token(&mut line)?)?)
    } else {
        return None;
    };
    let day_text = token(&mut line)?;
    let day = decimal(day_text)?;
    let next = token(&mut line)?;
    let (year, seconds, offset) = parse_tail(next, &mut line)?;
    let mut author = trim_start(line);
    let has_separator = author
        .strip_prefix(b"-")
        .is_some_and(|rest| rest.first().is_some_and(is_space));
    if has_separator {
        author = trim_start(&author[1..]);
    }
    let last = author.iter().rposition(|byte| !is_space(byte))?;
    let author = &author[..=last];
    // Like OBS, require @ in the author field, not in the date or time zone.
    if !author.contains(&b'@') {
        return None;
    }

    let calendar = month
        .filter(|_| day_text.len() <= 2)
        .and_then(|month| calendar_day(year, month, day));
    // If the full timestamp is invalid but the calendar fields are valid,
    // keep the calendar date rather than dropping directly to January 1.
    let (seconds, offset) = match (calendar, seconds) {
        (Some(_), Some(seconds)) => (seconds, offset),
        _ => (NOON, 0),
    };
    Some((
        Date {
            day: calendar.unwrap_or_else(|| days_before_year(year)),
            seconds,
            offset,
            reference_offset: None,
        },
        author,
    ))
}

fn parse_tail(first: &[u8], line: &mut &[u8]) -> Option<(i32, Option<i32>, i32)> {
    if let Some(year) = year(first) {
        return Some((year, Some(NOON), 0));
    }
    let second = token(line)?;
    if let Some(year) = year(second) {
        return if first.contains(&b':') {
            Some((year, clock(first), 0))
        } else if looks_like_zone(first) {
            let offset = zone_offset(first);
            Some((year, offset.map(|_| NOON), offset.unwrap_or(0)))
        } else {
            None
        };
    }
    let offset = zone_offset(second);
    if !looks_like_zone(second) || (!first.contains(&b':') && offset.is_none()) {
        return None;
    }
    Some((
        year(token(line)?)?,
        offset.and_then(|_| clock(first)),
        offset.unwrap_or(0),
    ))
}

fn year(text: &[u8]) -> Option<i32> {
    if text.len() != 4 {
        return None;
    }
    decimal(text).filter(|year| *year < 3000)
}

fn clock(text: &[u8]) -> Option<i32> {
    let mut words = text.split(|&byte| byte == b':');
    let component = |word: &[u8]| {
        (!word.is_empty() && word.len() <= 2)
            .then(|| decimal(word))
            .flatten()
    };
    let hours = component(words.next()?)?;
    let minutes = component(words.next()?)?;
    let seconds = words.next().map_or(Some(0), component)?;
    if words.next().is_some() {
        return None;
    }
    (hours < 24 && minutes < 60 && seconds <= 60).then_some(hours * 3600 + minutes * 60 + seconds)
}

fn looks_like_zone(text: &[u8]) -> bool {
    match text {
        [b'+' | b'-', rest @ ..] => !rest.is_empty() && rest.iter().all(u8::is_ascii_digit),
        [first, rest @ ..] if first.is_ascii_alphabetic() => rest
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'_' | b'/')),
        _ => false,
    }
}

fn zone_offset(text: &[u8]) -> Option<i32> {
    if let [sign @ (b'+' | b'-'), h1, h2, m1, m2] = *text {
        return match (decimal(&[h1, h2]), decimal(&[m1, m2])) {
            (Some(hours @ 0..=23), Some(minutes @ 0..=59)) => {
                let seconds = hours * 3600 + minutes * 60;
                Some(if sign == b'+' { seconds } else { -seconds })
            }
            _ => None,
        };
    }

    // Uppercase a short abbreviation without allocating or decoding the header.
    let mut abbreviation = [0; 6];
    let name = abbreviation.get_mut(..text.len())?;
    name.copy_from_slice(text);
    name.make_ascii_uppercase();
    let minutes = match &*name {
        b"HST" => -600,
        b"AKST" => -540,
        b"PST" | b"AKDT" => -480,
        b"MST" | b"PDT" => -420,
        b"CST" | b"MDT" => -360,
        b"EST" | b"CDT" => -300,
        b"AST" | b"EDT" => -240,
        b"NST" => -210,
        b"ADT" => -180,
        b"NDT" => -150,
        b"UTC" | b"UT" | b"GMT" | b"Z" | b"WET" => 0,
        b"BST" | b"CET" | b"MET" | b"WEST" => 60,
        b"CEST" | b"CETDST" | b"EET" | b"MEST" => 120,
        b"EEST" | b"MSK" => 180,
        b"IST" => 330,
        b"HKT" | b"SGT" | b"AWST" => 480,
        b"JST" | b"KST" => 540,
        b"ACST" => 570,
        b"AEST" => 600,
        b"ACDT" => 630,
        b"AEDT" => 660,
        b"NZST" => 720,
        b"NZDT" => 780,
        _ => return None,
    };
    Some(minutes * 60)
}

fn trim_start(bytes: &[u8]) -> &[u8] {
    let first = bytes
        .iter()
        .position(|byte| !is_space(byte))
        .unwrap_or(bytes.len());
    &bytes[first..]
}

fn is_space(byte: &u8) -> bool {
    matches!(byte, b'\t'..=b'\r' | b' ')
}

fn token<'a>(line: &mut &'a [u8]) -> Option<&'a [u8]> {
    let bytes = trim_start(line);
    let end = bytes.iter().position(is_space).unwrap_or(bytes.len());
    let (word, rest) = bytes.split_at(end);
    *line = rest;
    (!word.is_empty()).then_some(word)
}

fn decimal(text: &[u8]) -> Option<i32> {
    text.iter().try_fold(0_i32, |value, &byte| {
        if byte.is_ascii_digit() {
            value.checked_mul(10)?.checked_add(i32::from(byte - b'0'))
        } else {
            None
        }
    })
}

fn digit(value: i32) -> u8 {
    b'0' + value as u8
}

fn month_index(text: &[u8]) -> Option<usize> {
    MONTHS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(text))
}

// Day zero is Monday, January 1 of year 1 in the proleptic Gregorian calendar.
const fn days_before_year(year: i32) -> i32 {
    let completed = year - 1;
    completed * 365 + completed.div_euclid(4) - completed.div_euclid(100)
        + completed.div_euclid(400)
}

fn month_length(year: i32, month: usize) -> i32 {
    match month {
        1 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        1 => 28,
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}

fn calendar_day(year: i32, month: usize, day: i32) -> Option<i32> {
    (1..=month_length(year, month)).contains(&day).then(|| {
        let preceding_days: i32 = (0..month).map(|index| month_length(year, index)).sum();
        days_before_year(year) + preceding_days + day - 1
    })
}

fn current_utc_year() -> Option<i32> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let days = i32::try_from(seconds / SECONDS_PER_DAY as u64).ok()?;
    Some(civil_date(days.checked_add(days_before_year(1970))?).0)
}

fn civil_date(days: i32) -> (i32, usize, i32) {
    // Removing complete Gregorian cycles keeps the non-leap estimate at
    // most one year ahead of the correct answer.
    let mut year = days / 146_097 * 400 + (days % 146_097) / 365 + 1;
    if days_before_year(year) > days {
        year -= 1;
    }
    let mut day = days - days_before_year(year);
    let mut month = 0;
    loop {
        let length = month_length(year, month);
        if day < length {
            return (year, month, day + 1);
        }
        day -= length;
        month += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn parses_changelog_headers_and_keeps_raw_author_bytes() {
        let (date, author) = parse(b"* Tue Jan 1 2004 Gr\xfcne Name <a@b>\r").unwrap();
        assert_eq!(author, b"Gr\xfcne Name <a@b>");
        assert_eq!(date.rpm_date(0), *b"Thu Jan  1 2004");

        let (date, author) = parse(b"Feb 29 2000 - Leap Day <a@b>").unwrap();
        assert_eq!(author, b"Leap Day <a@b>");
        assert_eq!(date.rpm_date(0), *b"Tue Feb 29 2000");

        let (date, _) = parse(b"Thr Feb 29 2024 - Typo <a@b>").unwrap();
        assert_eq!(date.rpm_date(0), *b"Thu Feb 29 2024");
    }

    #[test]
    fn falls_back_only_for_recognizable_changelog_headers() {
        for header in [
            b"Wed Unknown 22 2025 - A <a@b>".as_slice(),
            b"Wed Unknown 22 10:00:00 2025 A <a@b>",
            b"Wed Feb 29 2025 - A <a@b>",
            b"Wed Mar 32 2025 A <a@b>",
        ] {
            let (date, author) = parse(header).unwrap();
            assert_eq!(author, b"A <a@b>");
            assert_eq!(date.rpm_date(0), *b"Wed Jan  1 2025");
        }
        for header in [
            b"Wed Mar 22 25:00:00 UTC 2025 - A <a@b>".as_slice(),
            b"Wed Mar 22 not-a-time UTC 2025 - A <a@b>",
        ] {
            let (date, _) = parse(header).unwrap();
            assert_eq!(date.rpm_date(0), *b"Sat Mar 22 2025");
        }
        for body in [
            b"* Fix the date in 2025 - urgent".as_slice(),
            b"Jan release notes 2025 - details",
            b"Mon Jan 12 notes on 2025 - details",
            b"Mon notes release 2025 - details",
            b"Mon Jan 12 2025 -",
            b"Mon Jan 12 2025 - Author without email",
            b" * Mon Jan 12 2025 - Quoted <a@b>",
            b"  Mon Jan 12 2025 - Quoted <a@b>",
            b"*\tMon Jan 12 2025 - Not a header <a@b>",
        ] {
            assert!(parse(body).is_none());
        }
    }

    #[test]
    fn shifts_changelog_dates_to_the_first_offset_before_clamping() {
        let (first, _) = parse(b"Sat Mar 1 00:30:00 PST 2025 First <a@b>").unwrap();
        assert_eq!(first.offset(), -8 * 3600);
        let (east, _) = parse(b"Sat Mar 1 00:30:00 CETdst 2025 - East <a@b>").unwrap();
        assert_eq!(east.offset(), 2 * 3600);
        assert_eq!(east.rpm_date(first.offset()), *b"Fri Feb 28 2025");

        let (west, _) = parse(b"Tue Dec 31 23:30:00 -0930 2024 - West <a@b>").unwrap();
        assert_eq!(west.offset(), -(9 * 3600 + 30 * 60));
        assert_eq!(west.rpm_date(first.offset()), *b"Wed Jan  1 2025");

        let (no_clock, _) = parse(b"Sun Jan 1 +1400 2023 - Noon in offset <a@b>").unwrap();
        assert_eq!(no_clock.rpm_date(0), *b"Sat Dec 31 2022");
        let (unknown, _) = parse(b"Wed Jan 1 23:00:00 XYZ 2025 Author <a@b>").unwrap();
        assert_eq!(unknown.offset(), 0);
        assert_eq!(unknown.rpm_date(3600), *b"Wed Jan  1 2025");

        let (early, _) = parse(b"Thu Jan 2 00:30:00 GMT 1997 Early <a@b>").unwrap();
        assert_eq!(early.rpm_date(first.offset()), *b"Thu Jan  2 1997");
        let (old, _) = parse(b"Jan 1 1900 - Old <a@b>").unwrap();
        assert_eq!(old.rpm_date(first.offset()), *b"Thu Jan  2 1997");
    }

    #[test]
    fn keep_changelog_time_shift_within_rpm_year_range() {
        let (date, _) = parse(b"Dec 31 23:30:00 -2300 2999 - A <a@b>").unwrap();
        assert_eq!(date.rpm_date(23 * 3600), *b"Tue Dec 31 2999");
    }
}
