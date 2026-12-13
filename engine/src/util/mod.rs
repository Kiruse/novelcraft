use std::borrow::{Borrow, Cow};
use std::fmt::{Display, Write};
use std::iter::Peekable;
use std::num::ParseIntError;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub mod fs;
pub mod keypath;
pub mod prompting;
pub mod json;

pub(crate) fn serialize_timestamp<S>(value: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error>
where S: Serializer
{
  serializer.serialize_str(&value.to_rfc3339())
}

pub(crate) fn deserialize_timestamp<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
where D: Deserializer<'de>
{
  let s = String::deserialize(deserializer)?;
  Ok(DateTime::parse_from_rfc3339(&s)
    .map_err(|e| serde::de::Error::custom(e.to_string()))?
    .to_utc())
}

/// Given our incrementing prefixed ID format `<prefix>-<id>`, strips the
/// `prefix` & returns the `id: usize`.
pub(crate) fn parse_prefix_id(str: &str, prefix: &str) -> Option<usize> {
  str.trim()
    .strip_prefix(prefix)
    .and_then(|s| s.strip_prefix('-'))
    .and_then(|s| s.parse().ok())
}

/// Generate a random 16-character chat session string for use with the
/// X-Chat-Session header of our API (which supports at max 16 characters).
pub(crate) fn generate_run_id() -> String {
  let mut res = String::with_capacity(16);
  for _ in 0..16 {
    res.push(rand::random_range('a'..='z'));
  }
  res
}

/// Given our incremental prefixed ID format `<prefix>-<id>`, gets the next
/// `<prefix>-<max(parse_prefix_id(iter))+1>`.
pub(crate) fn next_id<'a>(prefix: &'a str, iter: impl Iterator<Item = &'a str>) -> String {
  let last_id = iter
    .map(|s| parse_prefix_id(s, prefix).unwrap_or_default())
    .max()
    .unwrap_or_default();
  format!("{prefix}-{}", last_id + 1)
}

pub trait CowExt<T: ?Sized + ToOwned> {
  /// Create a new [Cow::Borrowed] that either clones an existing borrow,
  /// or borrows from an owned value.
  fn borrowed(&self) -> Cow<'_, T>;
}

impl<'a, T> CowExt<T> for Cow<'a, T>
where
  T: ?Sized + ToOwned<Owned: Borrow<T>>,
{
  fn borrowed(&self) -> Cow<'_, T> {
    match self {
      Cow::Borrowed(v) => Cow::Borrowed(v),
      Cow::Owned(v) => Cow::Borrowed(v.borrow()),
    }
  }
}

pub trait ConsumeUtils: Iterator where <Self as Iterator>::Item: Eq + std::fmt::Display {
  /// Consume the next item in this iterator iff it equals `reference`,
  /// otherwise bail.
  fn consume(&mut self, reference: &<Self as Iterator>::Item) -> anyhow::Result<()> {
    let item = self.next().ok_or_else(|| anyhow::anyhow!("Expected {}, got EOF", reference))?;
    if item != *reference {
      anyhow::bail!("Expected {}, got {}", reference, item);
    }
    Ok(())
  }

  /// Consume the next item in this iterator iff it equals `reference`,
  /// otherwise no-op. Only available on [Peekable] iterators.
  fn try_consume(&mut self, reference: &<Self as Iterator>::Item) -> bool;
}

impl<I: Iterator> ConsumeUtils for Peekable<I> where I::Item: Eq + std::fmt::Display {
  fn try_consume(&mut self, reference: &<Self as Iterator>::Item) -> bool {
    match self.peek() {
      Some(item) if *item == *reference => {
        self.next();
        true
      }
      _ => false,
    }
  }
}

/// Generic semantic version with an optional label, e.g. for release candidates,
/// beta/alpha releases, or hotfixes.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
  pub major: u8,
  pub minor: u8,
  pub patch: u16,
  pub label: Option<String>,
}

impl Display for Version {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_fmt(format_args!("{}.{}.{}", self.major, self.minor, self.patch))?;
    if let Some(label) = &self.label {
      f.write_char('-')?;
      f.write_str(label)?;
    }
    Ok(())
  }
}

impl FromStr for Version {
  type Err = ParseIntError;
  fn from_str(s: &str) -> Result<Self, Self::Err> {
    let mut top = s.split('-');
    let Some(ints) = top.next() else { unreachable!() };
    let mut ints = ints.split('.');

    let major = ints.next().map(|s| s.parse::<u8>()).transpose()?.unwrap(); // first one always exists
    let minor = ints.next().map(|s| s.parse::<u8>()).transpose()?.unwrap_or_default();
    let patch = ints.next().map(|s| s.parse::<u16>()).transpose()?.unwrap_or_default();

    Ok(Version {
      major,
      minor,
      patch,
      label: top.next().map(str::to_string),
    })
  }
}

impl Serialize for Version {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: Serializer
  {
    self.to_string().serialize(serializer)
  }
}

impl<'de> Deserialize<'de> for Version {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: Deserializer<'de>
  {
    String::deserialize(deserializer)?
      .parse()
      .map_err(|e: <Version as FromStr>::Err| serde::de::Error::custom(e.to_string()))
  }
}

#[macro_export]
macro_rules! v {
  ($raw:literal) => {
    $raw.parse::<Version>().expect("Invalid semver $raw")
  }
}
