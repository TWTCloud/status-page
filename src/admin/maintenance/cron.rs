//! A five-field cron expression over civil minutes.

use jiff::civil::{Date, Time};

pub(super) struct Cron {
    minute: Field,
    hour: Field,
    monthday: Field,
    month: Field,
    weekday: Field,
}

impl Cron {
    pub fn parse(expression: &str) -> Option<Self> {
        if expression.len() > 128 {
            return None;
        }
        let mut fields = expression.split_ascii_whitespace();
        let minute = Field::parse(fields.next()?, 0, 59, &[])?;
        let hour = Field::parse(fields.next()?, 0, 23, &[])?;
        let monthday = Field::parse(fields.next()?, 1, 31, &[])?;
        let month = Field::parse(
            fields.next()?,
            1,
            12,
            &[
                "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
            ],
        )?;
        let mut weekday = Field::parse(fields.next()?, 0, 7, &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"])?;
        if weekday.contains(7) {
            weekday.bits |= 1;
            weekday.bits &= !(1 << 7);
        }
        fields.next().is_none().then_some(Self {
            minute,
            hour,
            monthday,
            month,
            weekday,
        })
    }

    pub fn times(&self, date: Date) -> impl Iterator<Item = Time> + '_ {
        let monthday = self.monthday.contains(date.day() as u32);
        let weekday = self.weekday.contains(date.weekday().to_sunday_zero_offset() as u32);
        // When both day fields are restricted, standard cron matches either one.
        let day = if self.monthday.wildcard || self.weekday.wildcard {
            monthday && weekday
        } else {
            monthday || weekday
        };
        let hours = if day && self.month.contains(date.month() as u32) {
            self.hour.bits
        } else {
            0
        };
        values(hours).flat_map(|hour| {
            values(self.minute.bits).filter_map(move |minute| Time::new(hour as i8, minute as i8, 0, 0).ok())
        })
    }
}

struct Field {
    bits: u64,
    wildcard: bool,
}

impl Field {
    fn parse(source: &str, min: u32, max: u32, names: &[&str]) -> Option<Self> {
        let number = |value: &str| {
            let number = if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
                value.parse().ok()?
            } else {
                min + names.iter().position(|name| value.eq_ignore_ascii_case(name))? as u32
            };
            (min..=max).contains(&number).then_some(number)
        };

        let mut bits = 0;
        for term in source.split(',') {
            let (range, step) = match term.split_once('/') {
                Some((range, step)) => {
                    let step = step
                        .parse::<usize>()
                        .ok()
                        .filter(|step| (1..=(max - min + 1) as usize).contains(step))?;
                    (range, Some(step))
                }
                None => (term, None),
            };
            let (start, end) = match range {
                "*" => (min, max),
                _ => match range.split_once('-') {
                    Some((start, end)) => (number(start)?, number(end)?),
                    None => {
                        let start = number(range)?;
                        (start, if step.is_some() { max } else { start })
                    }
                },
            };
            if end < start {
                return None;
            }
            for value in (start..=end).step_by(step.unwrap_or(1)) {
                bits |= 1_u64 << value;
            }
        }
        Some(Self {
            bits,
            wildcard: source.starts_with('*'),
        })
    }

    fn contains(&self, value: u32) -> bool {
        self.bits & (1_u64 << value) != 0
    }
}

fn values(mut bits: u64) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let next = bits.trailing_zeros();
        bits &= bits - 1;
        Some(next)
    })
}
