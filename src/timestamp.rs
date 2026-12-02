//! Dates and times, as the file systems keep them.

use std::fmt;

use crate::error::{Error, Result};

/// A date and time, to the second. OS-9 keeps files' dates to the minute (a
/// file's creation date only to the day), in years from 1900 to 2155.
///
/// ```
/// use coco_disk::Timestamp;
///
/// let when = Timestamp::new(1998, 3, 14, 16, 20, 0)?;
/// assert_eq!(when.to_string(), "1998-03-14 16:20:00");
/// assert!(Timestamp::new(1998, 2, 30, 0, 0, 0).is_err());
/// # Ok::<(), coco_disk::Error>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    /// 1900 to 2155.
    pub year: u16,
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31 (and no more than the month has).
    pub day: u8,
    /// 0 to 23.
    pub hour: u8,
    /// 0 to 59.
    pub minute: u8,
    /// 0 to 59.
    pub second: u8,
}

impl Timestamp {
    /// A date and time, or [`Error::BadDate`] if it isn't one (or is outside
    /// 1900 to 2155, which a one-byte year from 1900 can hold).
    pub fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Result<Self> {
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 0,
        };
        let ok = (1900..=2155).contains(&year)
            && (1..=days).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60;
        if !ok {
            return Err(Error::BadDate(format!(
                "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
            )));
        }
        Ok(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_checked() {
        assert!(Timestamp::new(2000, 2, 29, 23, 59, 59).is_ok());
        assert!(Timestamp::new(1900, 2, 29, 0, 0, 0).is_err()); // 1900 wasn't a leap year
        assert!(Timestamp::new(2024, 4, 31, 0, 0, 0).is_err());
        assert!(Timestamp::new(1899, 1, 1, 0, 0, 0).is_err());
        assert!(Timestamp::new(2156, 1, 1, 0, 0, 0).is_err());
        assert!(Timestamp::new(2000, 13, 1, 0, 0, 0).is_err());
        assert!(Timestamp::new(2000, 1, 1, 24, 0, 0).is_err());
        let a = Timestamp::new(2000, 1, 1, 0, 0, 0).unwrap();
        let b = Timestamp::new(2000, 1, 1, 0, 1, 0).unwrap();
        assert!(a < b);
    }
}
