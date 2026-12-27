//! World calendar.
//!
//! Time in the running simulation is discrete. One *tick* is 10 game
//! minutes. The calendar is deliberately simple and fixed-length so that
//! "one year from now" is always exactly [`TICKS_PER_YEAR`] ticks:
//!
//! * 1 day   = 144 ticks (24 hours × 6 ticks per hour)
//! * 1 month = 30 days
//! * 1 year  = 12 months = 360 days = 51_840 ticks
//! * 4 seasons of 90 days: months 1–3 Spring, 4–6 Summer, 7–9 Autumn,
//!   10–12 Winter. The year therefore starts in spring.

pub const TICKS_PER_HOUR: u64 = 6;
pub const HOURS_PER_DAY: u64 = 24;
pub const TICKS_PER_DAY: u64 = TICKS_PER_HOUR * HOURS_PER_DAY; // 144
pub const DAYS_PER_MONTH: u64 = 30;
pub const MONTHS_PER_YEAR: u64 = 12;
pub const DAYS_PER_YEAR: u64 = DAYS_PER_MONTH * MONTHS_PER_YEAR; // 360
pub const TICKS_PER_MONTH: u64 = TICKS_PER_DAY * DAYS_PER_MONTH; // 4_320
pub const TICKS_PER_YEAR: u64 = TICKS_PER_DAY * DAYS_PER_YEAR; // 51_840

/// A broken-down point in time. `month` is 1..=12, `day` is 1..=30.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
}

pub fn date_from_tick(tick: u64) -> Date {
    let day_index = tick / TICKS_PER_DAY;
    Date {
        year: (day_index / DAYS_PER_YEAR) as i32,
        month: ((day_index % DAYS_PER_YEAR) / DAYS_PER_MONTH) as u32 + 1,
        day: ((day_index % DAYS_PER_MONTH) + 1) as u32,
        hour: ((tick % TICKS_PER_DAY) / TICKS_PER_HOUR) as u32,
    }
}

/// Year containing `tick` (year 0 is the first year of the world).
pub fn year_of(tick: u64) -> i32 {
    (tick / TICKS_PER_YEAR) as i32
}

/// Absolute month index containing `tick` (0 = first month of year 0).
pub fn month_index_of(tick: u64) -> u64 {
    tick / TICKS_PER_MONTH
}

/// Month within the year, 0..=11 (0 = first month / spring start).
pub fn month_in_year(tick: u64) -> u32 {
    ((tick / TICKS_PER_MONTH) % MONTHS_PER_YEAR) as u32
}

/// Hour of day, 0..=23.
pub fn hour_of(tick: u64) -> u32 {
    ((tick % TICKS_PER_DAY) / TICKS_PER_HOUR) as u32
}

pub fn season_of_month(month_1_based: u32) -> &'static str {
    match month_1_based {
        1..=3 => "Spring",
        4..=6 => "Summer",
        7..=9 => "Autumn",
        _ => "Winter",
    }
}

/// Human readable date, e.g. `Year 123, Autumn M8 D14 06:00`.
pub fn format_date(tick: u64) -> String {
    let d = date_from_tick(tick);
    format!(
        "Year {}, {} M{} D{} {:02}:00",
        d.year,
        season_of_month(d.month),
        d.month,
        d.day,
        d.hour
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_roundtrip() {
        let d = date_from_tick(0);
        assert_eq!((d.year, d.month, d.day, d.hour), (0, 1, 1, 0));
        let d = date_from_tick(TICKS_PER_YEAR - 1);
        assert_eq!((d.year, d.month, d.day), (0, 12, 30));
        let d = date_from_tick(TICKS_PER_YEAR);
        assert_eq!((d.year, d.month, d.day), (1, 1, 1));
        assert_eq!(hour_of(6 * 13), 13);
        assert_eq!(month_index_of(TICKS_PER_MONTH * 12), 12);
    }
}
