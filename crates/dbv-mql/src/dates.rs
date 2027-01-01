//! Fechas en el formato ISO 8601.

const DAY: i64 = 86_400_000;

/// Milisegundos desde 1970. Sin zona horaria se toma UTC.
pub fn parse(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = match text.find(['T', 't', ' ']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let mut part = |digits: usize| number(parts.next()?, digits);
    let (year, month, day) = (part(4)?, part(2)?, part(2)?);
    if parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }
    if !(1..=days_in(year, month)).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * DAY + time.map_or(Some(0), clock)?)
}

/// `10:30`, `10:30:15.123`, con `Z` o `+02:00` detrás.
fn clock(text: &str) -> Option<i64> {
    let (time, offset) = match text.strip_suffix(['Z', 'z']) {
        Some(time) => (time, 0),
        None => match text.rfind(['+', '-']) {
            Some(at) => {
                let digits = text[at + 1..].replace(':', "");
                let hours = number(digits.get(..2)?, 2)?;
                let minutes = match &digits[2..] {
                    "" => 0,
                    minutes => number(minutes, 2)?,
                };
                let sign = if text[at..].starts_with('-') { -1 } else { 1 };
                (&text[..at], sign * (hours * 60 + minutes) * 60_000)
            }
            None => (text, 0),
        },
    };
    let (whole, fraction) = time.split_once('.').unwrap_or((time, "0"));
    let mut parts = whole.split(':');
    let hours = number(parts.next()?, 2)?;
    let minutes = number(parts.next()?, 2)?;
    let seconds = parts.next().map_or(Some(0), |text| number(text, 2))?;
    if parts.next().is_some() || hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let millis: i64 = format!("{fraction:0<3}")[..3].parse().ok()?;
    Some(((hours * 60 + minutes) * 60 + seconds) * 1000 + millis - offset)
}

fn number(text: &str, digits: usize) -> Option<i64> {
    let valid = text.len() == digits && text.bytes().all(|byte| byte.is_ascii_digit());
    valid.then(|| text.parse().ok())?
}

fn days_in(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Días desde 1970 en el calendario gregoriano, contando los años desde marzo.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// La fecha de unos milisegundos desde 1970, en UTC. Fuera de los años de cuatro cifras
/// devuelve `None`.
pub fn write(millis: i64) -> Option<String> {
    let days = millis.div_euclid(DAY) + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + i64::from(month <= 2);
    if !(0..=9999).contains(&year) {
        return None;
    }
    let rest = millis.rem_euclid(DAY);
    let (seconds, millis) = (rest / 1000, rest % 1000);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_read_in_utc() {
        for (text, expected) in [
            ("1970-01-01", 0),
            ("2024-02-29T12:30:00Z", 1_709_209_800_000),
            ("2024-02-29 12:30", 1_709_209_800_000),
            ("2024-02-29T14:30:00+02:00", 1_709_209_800_000),
            ("2024-02-29T14:30:00.5+0200", 1_709_209_800_500),
            ("1969-12-31T23:59:59.999Z", -1),
        ] {
            assert_eq!(parse(text), Some(expected), "{text}");
        }
        for text in [
            "",
            "ayer",
            "2023-02-29",
            "2024-13-01",
            "2024-01-01T25:00",
            "24-1-1",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn what_is_written_is_read_back() {
        for millis in [
            0,
            -1,
            1_709_209_800_123,
            -62_135_596_800_000,
            253_402_300_799_999,
        ] {
            assert_eq!(parse(&write(millis).unwrap()), Some(millis));
        }
        assert_eq!(write(i64::MAX), None);
    }
}
