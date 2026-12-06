use std::borrow::{Borrow, Cow};
use std::iter::Peekable;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serializer};
use tokio::sync::mpsc::Sender;

pub mod fs;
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

/// A channel whose messages are silently drained in the background (e.g.
/// LLM calls whose chunks nobody consumes). The drainer runs on tokio
/// (native) or the JS microtask queue (web) — `tokio::spawn` would panic
/// on wasm, where no tokio runtime exists.
pub(crate) fn discard_channel<T: Send + 'static>() -> Sender<T> {
  let (tx, mut rx) = tokio::sync::mpsc::channel(100);
  #[cfg(not(target_arch = "wasm32"))]
  tokio::spawn(async move {
    while rx.recv().await.is_some() {}
  });
  #[cfg(target_arch = "wasm32")]
  wasm_bindgen_futures::spawn_local(async move {
    while rx.recv().await.is_some() {}
  });
  tx
}

/// Given our incrementing prefixed ID format `<prefix>-<id>`, strips the
/// `prefix` & returns the `id: usize`.
pub(crate) fn parse_prefix_id(str: &str, prefix: &str) -> Option<usize> {
  str.trim()
    .strip_prefix(prefix)
    .and_then(|s| s.strip_prefix('-'))
    .and_then(|s| s.parse().ok())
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

pub type Keypath<'a> = &'a[Cow<'a, str>];

pub trait IntoKeypath {
  /// Iterate over this collection's elements as [Cow::Borrowed] items.
  fn into_keypath(&self) -> Vec<Cow<'_, str>> {
    self.iter_keypath().collect()
  }

  /// Iterator over this collection's elements as [Cow::Borrowed] items.
  fn iter_keypath(&self) -> impl Iterator<Item = Cow<'_, str>>;
}

impl IntoKeypath for &[String] {
  fn iter_keypath(&self) -> impl Iterator<Item = Cow<'_, str>> {
    self.iter().map(|item| Cow::Borrowed(item.borrow()))
  }
}

impl IntoKeypath for Vec<String> {
  fn iter_keypath(&self) -> impl Iterator<Item = Cow<'_, str>> {
    self.iter().map(|item| Cow::Borrowed(item.borrow()))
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

#[inline]
pub fn collect_owned_keypath<'a>(keypath: impl Iterator<Item = Cow<'a, str>>) -> Vec<String> {
  keypath.map(|v| v.clone().into_owned()).collect()
}
