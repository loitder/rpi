//! Strongly typed prefixed identifiers, string-encoded sequence numbers, and UTC timestamps.

use crate::error::{ParseIdError, ParseSequenceError, ParseTimestampError};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{
    fmt,
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};

fn validate_prefixed_id(
    value: &str,
    entity: &'static str,
    expected_prefix: &'static str,
) -> Result<(), ParseIdError> {
    let Some(suffix) = value.strip_prefix(expected_prefix) else {
        return Err(ParseIdError::InvalidPrefix {
            entity,
            expected_prefix,
        });
    };
    if suffix.is_empty() {
        return Err(ParseIdError::EmptySuffix {
            entity,
            expected_prefix,
        });
    }
    if !suffix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ParseIdError::InvalidCharacters { entity });
    }
    Ok(())
}

macro_rules! define_prefixed_id {
    (
        $(#[$meta:meta])*
        pub struct $name:ident {
            entity: $entity:literal,
            prefix: $prefix:literal,
            pattern: $pattern:literal,
            example: $example:literal,
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
        #[cfg_attr(
            feature = "openapi",
            schema(value_type = String, pattern = $pattern, example = $example)
        )]
        pub struct $name(String);

        impl $name {
            /// Required wire prefix for this identifier type.
            pub const PREFIX: &'static str = $prefix;

            /// Validates and constructs an identifier from a full prefixed string.
            ///
            /// # Errors
            ///
            /// Returns [`ParseIdError`] if the prefix is missing, the suffix is empty, or the
            /// suffix contains characters outside `[A-Za-z0-9_-]`.
            pub fn try_new(value: impl Into<String>) -> Result<Self, ParseIdError> {
                let value = value.into();
                validate_prefixed_id(&value, $entity, Self::PREFIX)?;
                Ok(Self(value))
            }

            /// Validates a suffix and prepends [`Self::PREFIX`].
            ///
            /// # Errors
            ///
            /// Returns [`ParseIdError`] if the suffix is empty or contains invalid characters.
            pub fn from_suffix(suffix: impl AsRef<str>) -> Result<Self, ParseIdError> {
                let suffix = suffix.as_ref();
                let mut full = String::with_capacity(Self::PREFIX.len() + suffix.len());
                full.push_str(Self::PREFIX);
                full.push_str(suffix);
                Self::try_new(full)
            }

            /// Borrows the full prefixed identifier string.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Borrows the non-empty suffix after [`Self::PREFIX`].
            #[must_use]
            pub fn suffix(&self) -> &str {
                self.0
                    .strip_prefix(Self::PREFIX)
                    .expect("validated prefixed id always starts with its prefix")
            }

            /// Consumes the identifier and returns the underlying string.
            #[must_use]
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = ParseIdError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_new(value)
            }
        }

        impl TryFrom<String> for $name {
            type Error = ParseIdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = ParseIdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct IdVisitor;

                impl de::Visitor<'_> for IdVisitor {
                    type Value = $name;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        write!(
                            formatter,
                            "a {} id string starting with `{}`",
                            $entity, $prefix
                        )
                    }

                    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
                    where
                        E: de::Error,
                    {
                        $name::try_new(value).map_err(E::custom)
                    }

                    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
                    where
                        E: de::Error,
                    {
                        $name::try_new(value).map_err(E::custom)
                    }
                }

                deserializer.deserialize_string(IdVisitor)
            }
        }
    };
}

define_prefixed_id! {
    /// Stable identity of a long-lived conversation container (`ses_*`).
    pub struct SessionId {
        entity: "session",
        prefix: "ses_",
        pattern: "^ses_[A-Za-z0-9_-]+$",
        example: "ses_01",
    }
}

define_prefixed_id! {
    /// Identity of a single user-submitted execution run within a session (`run_*`).
    pub struct RunId {
        entity: "run",
        prefix: "run_",
        pattern: "^run_[A-Za-z0-9_-]+$",
        example: "run_01",
    }
}

define_prefixed_id! {
    /// Identity of a single conversation history and event stream item (`itm_*`).
    pub struct ItemId {
        entity: "item",
        prefix: "itm_",
        pattern: "^itm_[A-Za-z0-9_-]+$",
        example: "itm_01",
    }
}

define_prefixed_id! {
    /// Globally unique identity of a pending or resolved tool approval request (`apr_*`).
    pub struct ApprovalId {
        entity: "approval",
        prefix: "apr_",
        pattern: "^apr_[A-Za-z0-9_-]+$",
        example: "apr_01",
    }
}

define_prefixed_id! {
    /// Session-scoped identity of an externalized binary, text, or JSON artifact (`art_*`).
    pub struct ArtifactId {
        entity: "artifact",
        prefix: "art_",
        pattern: "^art_[A-Za-z0-9_-]+$",
        example: "art_0001",
    }
}

/// Monotonic 64-bit sequence cursor (`recordSeq` or `eventSeq`), serialized strictly as a base-10 string.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(
    feature = "openapi",
    schema(value_type = String, pattern = "^[0-9]+$", example = "42")
)]
pub struct Sequence(pub u64);

impl Sequence {
    /// Zero sequence value (`"0"`).
    pub const ZERO: Self = Self(0);

    /// Creates a new sequence wrapper.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying `u64` value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Returns the next sequence number, or `None` on overflow.
    #[must_use]
    pub const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }

    /// Returns the next sequence number (`self + 1`).
    ///
    /// # Panics
    ///
    /// Panics if `self` is [`u64::MAX`].
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.checked_add(1).expect("sequence overflowed u64::MAX"))
    }
}

impl fmt::Display for Sequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl From<u64> for Sequence {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<Sequence> for u64 {
    fn from(sequence: Sequence) -> Self {
        sequence.0
    }
}

impl FromStr for Sequence {
    type Err = ParseSequenceError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() {
            return Err(ParseSequenceError::Empty);
        }
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ParseSequenceError::InvalidDigits);
        }
        let parsed = value
            .parse::<u64>()
            .map_err(|_| ParseSequenceError::Overflow)?;
        Ok(Self(parsed))
    }
}

impl Serialize for Sequence {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sequence {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SequenceVisitor;

        impl de::Visitor<'_> for SequenceVisitor {
            type Value = Sequence;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a base-10 unsigned 64-bit integer encoded as a JSON string")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                value.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(SequenceVisitor)
    }
}

/// ISO-8601 UTC timestamp string (for example `"2026-12-15T10:00:00.000Z"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(
    feature = "openapi",
    schema(value_type = String, format = DateTime, example = "2026-12-15T10:00:00.000Z")
)]
pub struct Timestamp(String);

impl Timestamp {
    /// Captures the current system wall-clock time as a millisecond-precision UTC timestamp.
    #[must_use]
    pub fn now_utc() -> Self {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self::from_unix_millis(millis)
    }

    /// Formats milliseconds since the Unix epoch (`1970-01-01T00:00:00.000Z`) as an ISO-8601 UTC string.
    #[must_use]
    pub fn from_unix_millis(unix_millis: u128) -> Self {
        const MILLIS_PER_SECOND: u128 = 1_000;
        const SECONDS_PER_DAY: u128 = 86_400;
        const MILLIS_PER_DAY: u128 = MILLIS_PER_SECOND * SECONDS_PER_DAY;
        // Clamp to 9999-12-31T23:59:59.999Z so four-digit ISO-8601 years remain valid.
        const MAX_YEAR_9999_MILLIS: u128 = 253_402_300_799_999;

        let clamped = unix_millis.min(MAX_YEAR_9999_MILLIS);
        let millis = (clamped % MILLIS_PER_SECOND) as u32;
        let total_seconds = clamped / MILLIS_PER_SECOND;
        let secs_of_day = (total_seconds % SECONDS_PER_DAY) as u32;
        let days = (clamped / MILLIS_PER_DAY) as i64;

        let hour = secs_of_day / 3_600;
        let minute = (secs_of_day % 3_600) / 60;
        let second = secs_of_day % 60;

        let (year, month, day) = civil_from_days(days);
        Self(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
        ))
    }

    /// Validates and wraps an ISO-8601 UTC timestamp string (`YYYY-MM-DDTHH:MM:SS(.f+)?Z`).
    ///
    /// # Errors
    ///
    /// Returns [`ParseTimestampError`] if the string is not a valid UTC timestamp.
    pub fn parse(value: impl Into<String>) -> Result<Self, ParseTimestampError> {
        let value = value.into();
        validate_iso8601_utc(&value)?;
        Ok(Self(value))
    }

    /// Borrows the ISO-8601 UTC string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the timestamp and returns the underlying string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl AsRef<str> for Timestamp {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Timestamp {
    type Err = ParseTimestampError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl TryFrom<String> for Timestamp {
    type Error = ParseTimestampError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl TryFrom<&str> for Timestamp {
    type Error = ParseTimestampError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<Timestamp> for String {
    fn from(ts: Timestamp) -> Self {
        ts.0
    }
}

impl Serialize for Timestamp {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TimestampVisitor;

        impl de::Visitor<'_> for TimestampVisitor {
            type Value = Timestamp;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an ISO-8601 UTC timestamp string ending in `Z`")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Timestamp::parse(value).map_err(E::custom)
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Timestamp::parse(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_string(TimestampVisitor)
    }
}

/// Howard Hinnant's proleptic Gregorian `civil_from_days` conversion (days since `1970-01-01`).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day)
}

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_fixed_digits(bytes: &[u8]) -> Result<u32, ParseTimestampError> {
    let mut acc = 0_u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(ParseTimestampError::InvalidFormat);
        }
        acc = acc * 10 + u32::from(b - b'0');
    }
    Ok(acc)
}

fn validate_iso8601_utc(value: &str) -> Result<(), ParseTimestampError> {
    let bytes = value.as_bytes();
    // Minimum length: `YYYY-MM-DDTHH:MM:SSZ` (20 bytes)
    if bytes.len() < 20 || bytes[bytes.len() - 1] != b'Z' {
        return Err(ParseTimestampError::InvalidFormat);
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(ParseTimestampError::InvalidFormat);
    }

    let year = parse_fixed_digits(&bytes[0..4])?;
    let month = parse_fixed_digits(&bytes[5..7])?;
    let day = parse_fixed_digits(&bytes[8..10])?;
    let hour = parse_fixed_digits(&bytes[11..13])?;
    let minute = parse_fixed_digits(&bytes[14..16])?;
    let second = parse_fixed_digits(&bytes[17..19])?;

    // Optional fractional seconds: `.` followed by 1..=9 ASCII digits before `Z`.
    let tail = &bytes[19..bytes.len() - 1];
    if !tail.is_empty() {
        let Some(frac) = tail.strip_prefix(b".") else {
            return Err(ParseTimestampError::InvalidFormat);
        };
        if frac.is_empty() || frac.len() > 9 || !frac.iter().all(u8::is_ascii_digit) {
            return Err(ParseTimestampError::InvalidFormat);
        }
    }

    if !(1..=12).contains(&month) {
        return Err(ParseTimestampError::OutOfRange);
    }
    if day == 0 || day > days_in_month(year, month) {
        return Err(ParseTimestampError::OutOfRange);
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(ParseTimestampError::OutOfRange);
    }
    Ok(())
}
