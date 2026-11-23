use chrono::{DateTime, Datelike, NaiveDate, Timelike, Weekday};

const MONTHS: &[&str] = &["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

#[derive(Clone, Copy)]
enum DayRule {
    LastDay(u32),
    NearestWeekday(Option<u32>),
    LastWeekday(u32),
    NthWeekday(u32, u32),
}

pub(in crate::project) struct Cron {
    minutes: u64,
    hours: u64,
    months: u64,
    dom: DayField,
    dow: DayField,
}

impl Cron {
    pub(in crate::project) fn parse(expression: &str) -> Option<Self> {
        let expression = expression.trim().to_ascii_lowercase();
        let expression = match expression.as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            expression => expression,
        };
        let fields: Vec<_> = expression.split_whitespace().collect();
        let [minute, hour, dom, month, dow] = fields.as_slice() else { return None };
        Some(Self {
            minutes: parse_field(minute, 0, 59, &[])?,
            hours: parse_field(hour, 0, 23, &[])?,
            months: parse_field(month, 1, 12, MONTHS)?,
            dom: day_field(dom, false)?,
            dow: day_field(dow, true)?,
        })
    }

    pub(in crate::project) fn next_at_or_after(&self, time_ms: i64) -> Option<i64> {
        let start = DateTime::from_timestamp_millis(time_ms.checked_add(59_999)?.div_euclid(60_000) * 60_000)?;
        let mut date = start.date_naive();
        while date.year() <= start.year() + 9 {
            if has(self.months, date.month()) && self.matches_day(date) {
                let first = if date == start.date_naive() { start.hour() * 60 + start.minute() } else { 0 };
                for hour in first / 60..24 {
                    if !has(self.hours, hour) {
                        continue;
                    }
                    let minute_start = if hour == first / 60 { first % 60 } else { 0 };
                    let candidates = self.minutes & (u64::MAX << minute_start);
                    if candidates != 0 {
                        return Some(
                            date.and_hms_opt(hour, candidates.trailing_zeros(), 0)?.and_utc().timestamp_millis(),
                        );
                    }
                }
            }
            date = date.succ_opt()?;
        }
        None
    }

    fn matches_day(&self, date: NaiveDate) -> bool {
        let day = date.day();
        let last = days_in_month(date.year(), date.month());
        let weekday = date.weekday().num_days_from_sunday();
        let a = has(self.dom.values, day) || self.dom.rules.iter().any(|rule| rule.matches(date, last));
        let b = has(self.dow.values, weekday) || self.dow.rules.iter().any(|rule| rule.matches(date, last));
        if self.dom.restricted && self.dow.restricted { a || b } else { a && b }
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if NaiveDate::from_ymd_opt(year, month, 29).is_some() => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl DayRule {
    fn matches(self, date: NaiveDate, last: u32) -> bool {
        let day = date.day();
        let weekday = date.weekday().num_days_from_sunday();
        match self {
            Self::LastDay(offset) => last.checked_sub(offset) == Some(day),
            Self::NearestWeekday(requested) => {
                let requested = requested.unwrap_or(last);
                let Some(target) = date.with_day(requested) else { return false };
                let nearest = match target.weekday() {
                    Weekday::Sat if requested == 1 => 3,
                    Weekday::Sun if requested == last => requested - 2,
                    Weekday::Sat => requested - 1,
                    Weekday::Sun => requested + 1,
                    _ => requested,
                };
                day == nearest
            }
            Self::LastWeekday(target) => weekday == target && day + 7 > last,
            Self::NthWeekday(target, occurrence) => weekday == target && (day - 1) / 7 + 1 == occurrence,
        }
    }
}

struct DayField {
    values: u64,
    rules: Vec<DayRule>,
    restricted: bool,
}

fn day_field(field: &str, weekdays: bool) -> Option<DayField> {
    let restricted = !matches!(field, "*" | "?");
    let mut values = 0;
    let mut rules = Vec::new();
    let (min, max, names): (u32, u32, &[&str]) = if weekdays { (0, 7, WEEKDAYS) } else { (1, 31, &[]) };
    for part in if restricted { field } else { "*" }.split(',') {
        let rule = if weekdays { weekday_rule(part) } else { month_day_rule(part) };
        if let Some(rule) = rule {
            rules.push(rule);
        } else {
            values |= parse_field(part, min, max, names)?;
        }
    }
    if weekdays && has(values, 7) {
        values |= 1;
    }
    Some(DayField { values, rules, restricted })
}

fn weekday_rule(part: &str) -> Option<DayRule> {
    if let Some(day) = part.strip_suffix('l') {
        let day = number(day, 0, WEEKDAYS)?;
        return (day <= 7).then_some(DayRule::LastWeekday(day % 7));
    }
    let (day, nth) = part.split_once('#')?;
    let day = number(day, 0, WEEKDAYS)?;
    let nth = number(nth, 0, &[])?;
    (day <= 7 && (1..=5).contains(&nth)).then_some(DayRule::NthWeekday(day % 7, nth))
}

fn month_day_rule(part: &str) -> Option<DayRule> {
    match part {
        "l" => return Some(DayRule::LastDay(0)),
        "lw" => return Some(DayRule::NearestWeekday(None)),
        _ => {}
    }
    if let Some(offset) = part.strip_prefix("l-") {
        let offset = number(offset, 0, &[])?;
        return (offset <= 30).then_some(DayRule::LastDay(offset));
    }
    let day = number(part.strip_suffix('w')?, 0, &[])?;
    (1..=31).contains(&day).then_some(DayRule::NearestWeekday(Some(day)))
}

fn parse_field(field: &str, min: u32, max: u32, names: &[&str]) -> Option<u64> {
    let mut values = 0;
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, number(step, 0, &[]).filter(|step| *step > 0)?),
            None => (part, 1),
        };
        let (low, high) = if range == "*" {
            (min, max)
        } else if let Some((low, high)) = range.split_once('-') {
            (number(low, min, names)?, number(high, min, names)?)
        } else if step == 1 {
            let value = number(range, min, names)?;
            (value, value)
        } else {
            return None;
        };
        if low < min || low > high || high > max {
            return None;
        }
        for value in (low..=high).step_by(step as usize) {
            values |= 1 << value;
        }
    }
    Some(values)
}

fn number(raw: &str, min: u32, names: &[&str]) -> Option<u32> {
    if !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return raw.parse().ok();
    }
    names.iter().position(|name| *name == raw).map(|position| min + position as u32)
}

fn has(values: u64, value: u32) -> bool {
    values & (1 << value) != 0
}
