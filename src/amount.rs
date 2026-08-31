use std::error::Error;
use std::fmt;
use std::str::FromStr;

const DECIMAL_PLACES: u8 = 4;
const SCALE: i128 = 10_000;
const SCALE_MAGNITUDE: u128 = SCALE.unsigned_abs();

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Amount(i128);

impl Amount {
    pub const ZERO: Self = Self(0);

    pub(crate) fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    pub(crate) fn checked_sub(self, other: Self) -> Option<Self> {
        self.0.checked_sub(other.0).map(Self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmountParseError {
    InvalidFormat,
    TooManyDecimalPlaces,
    OutOfRange,
}

impl fmt::Display for AmountParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat => write!(formatter, "expected a decimal number"),
            Self::TooManyDecimalPlaces => {
                write!(
                    formatter,
                    "expected no more than {DECIMAL_PLACES} decimal places"
                )
            }
            Self::OutOfRange => write!(formatter, "decimal number is out of range"),
        }
    }
}

impl Error for AmountParseError {}

impl FromStr for Amount {
    type Err = AmountParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (negative, unsigned) = match value.strip_prefix('-') {
            Some(unsigned) => (true, unsigned),
            None => (false, value.strip_prefix('+').unwrap_or(value)),
        };

        if unsigned.is_empty() {
            return Err(AmountParseError::InvalidFormat);
        }

        let mut scaled = 0_i128;
        let mut saw_whole_digit = false;
        let mut saw_decimal_point = false;
        let mut fractional_digits = 0_u8;

        for byte in unsigned.bytes() {
            match byte {
                b'0'..=b'9' => {
                    if saw_decimal_point {
                        if fractional_digits == DECIMAL_PLACES {
                            return Err(AmountParseError::TooManyDecimalPlaces);
                        }
                        fractional_digits += 1;
                    } else {
                        saw_whole_digit = true;
                    }

                    scaled = scaled
                        .checked_mul(10)
                        .and_then(|value| value.checked_add(i128::from(byte - b'0')))
                        .ok_or(AmountParseError::OutOfRange)?;
                }
                b'.' if saw_whole_digit && !saw_decimal_point => {
                    saw_decimal_point = true;
                }
                _ => return Err(AmountParseError::InvalidFormat),
            }
        }

        if !saw_whole_digit || saw_decimal_point && fractional_digits == 0 {
            return Err(AmountParseError::InvalidFormat);
        }

        for _ in fractional_digits..DECIMAL_PLACES {
            scaled = scaled.checked_mul(10).ok_or(AmountParseError::OutOfRange)?;
        }

        let scaled = if negative { -scaled } else { scaled };

        Ok(Self(scaled))
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = self.0.unsigned_abs();
        let whole = magnitude / SCALE_MAGNITUDE;
        let fraction = magnitude % SCALE_MAGNITUDE;
        let sign = if self.0 < 0 { "-" } else { "" };

        if fraction == 0 {
            return write!(formatter, "{sign}{whole}.0");
        }

        let (fraction, width) = if fraction % 1_000 == 0 {
            (fraction / 1_000, 1)
        } else if fraction % 100 == 0 {
            (fraction / 100, 2)
        } else if fraction % 10 == 0 {
            (fraction / 10, 3)
        } else {
            (fraction, 4)
        };

        write!(formatter, "{sign}{whole}.{fraction:0width$}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_up_to_four_decimal_places() {
        for (input, expected) in [
            ("0", "0.0"),
            ("1.0", "1.0"),
            ("1.2345", "1.2345"),
            ("12.3400", "12.34"),
            ("0.0500", "0.05"),
            ("0.0010", "0.001"),
            ("0.0001", "0.0001"),
            ("0.1010", "0.101"),
            ("-0.5", "-0.5"),
        ] {
            let amount = input.parse::<Amount>().unwrap();
            assert_eq!(amount.to_string(), expected);
        }
    }

    #[test]
    fn formats_every_fraction_without_trailing_zeroes() {
        assert_eq!(Amount::ZERO.to_string(), "0.0");

        for fraction in 1..10_000_i128 {
            let expected = format!("0.{}", format!("{fraction:04}").trim_end_matches('0'));

            assert_eq!(Amount(fraction).to_string(), expected);
            assert_eq!(Amount(-fraction).to_string(), format!("-{expected}"));
        }
    }

    #[test]
    fn rejects_non_decimal_and_over_precise_values() {
        assert_eq!(
            "1.23456".parse::<Amount>(),
            Err(AmountParseError::TooManyDecimalPlaces)
        );

        for input in ["", ".", ".5", "1.", "1e2", "one", "1.a"] {
            assert_eq!(
                input.parse::<Amount>(),
                Err(AmountParseError::InvalidFormat)
            );
        }
    }

    #[test]
    fn reports_out_of_range_values_and_formats_numeric_extremes() {
        let too_large = format!("{}0", i128::MAX);

        assert_eq!(
            too_large.parse::<Amount>(),
            Err(AmountParseError::OutOfRange)
        );
        assert_eq!(
            Amount(i128::MIN).to_string(),
            "-17014118346046923173168730371588410.5728"
        );
    }

    #[test]
    fn amount_errors_explain_the_failed_constraint() {
        assert_eq!(
            AmountParseError::InvalidFormat.to_string(),
            "expected a decimal number"
        );
        assert_eq!(
            AmountParseError::TooManyDecimalPlaces.to_string(),
            "expected no more than 4 decimal places"
        );
        assert_eq!(
            AmountParseError::OutOfRange.to_string(),
            "decimal number is out of range"
        );
    }
}
