use std::{borrow::Cow, str::FromStr};

use chumsky::prelude::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::error::EngineError;

#[derive(Debug, thiserror::Error)]
pub enum KeypathError {
  #[error("not an object")]
  NotAnObject,

  #[error("not an array")]
  NotAnArray,

  #[error("no such key")]
  NoSuchKey,

  #[error("index {0} out of bounds")]
  OutOfBounds(usize),

  #[error("keypath iterator empty")]
  Empty,
}

/// An owned keypath used for persisted manual edits (`TurnV2::edits`, the
/// GUI's sidebar paths): a full path whose first segment addresses a gameplay
/// module by ID. Newer sessions store it in its string representation (e.g.
/// `npcs.npc-1.items[1]`), older ones as decimal-indexed segment lists —
/// deserialization accepts both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPath(Vec<OwnedKeypathPart>);

impl EditPath {
  /// Map raw string path segments to keypath parts: decimal segments address
  /// array items, anything else an object field. Persisted edit paths
  /// (`TurnV2::edits`, the GUI's sidebar paths) encode array indices as
  /// decimal strings.
  pub fn from_legacy(path: Vec<impl AsRef<str>>) -> Self {
    Self(path
      .iter()
      .map(|segment| match segment.as_ref().parse::<usize>() {
        Ok(index) => OwnedKeypathPart::Index(index),
        Err(_) => OwnedKeypathPart::Field(segment.as_ref().to_owned()),
      })
      .collect()
    )
  }
}

impl<'a> From<Vec<KeypathPart<'a>>> for EditPath {
  fn from(value: Vec<KeypathPart<'a>>) -> Self {
    Self(value
      .into_iter()
      .map(|segment| segment.into())
      .collect())
  }
}

impl<'a> FromIterator<KeypathPart<'a>> for EditPath {
  fn from_iter<I: IntoIterator<Item = KeypathPart<'a>>>(iter: I) -> Self {
    Self::from(iter.into_iter().collect::<Vec<_>>())
  }
}

impl std::ops::Deref for EditPath {
  type Target = [OwnedKeypathPart];

  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

impl Serialize for EditPath {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&self.to_string())
  }
}

impl<'de> Deserialize<'de> for EditPath {
  fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawEditPath {
      Path(String),
      Legacy(Vec<String>),
    }

    match RawEditPath::deserialize(deserializer)? {
      RawEditPath::Path(path) => Self::from_str(&path).map_err(serde::de::Error::custom),
      RawEditPath::Legacy(segments) => Ok(Self::from_legacy(segments)),
    }
  }
}

impl std::fmt::Display for EditPath {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let Some(first) = self.0.first() else { return Ok(()) };
    match first {
      OwnedKeypathPart::Field(field) => {
        f.write_str(field)?;
      }
      OwnedKeypathPart::Index(index) => {
        f.write_fmt(format_args!(".[{index}]"))?;
      }
    }

    for segment in self.0.iter().skip(1) {
      match segment {
        OwnedKeypathPart::Field(field) => {
          f.write_str(".")?;
          f.write_str(field)?;
        }
        OwnedKeypathPart::Index(index) => {
          f.write_fmt(format_args!("[{index}]"))?;
        }
      }
    }
    Ok(())
  }
}

impl FromStr for EditPath {
  type Err = EngineError;
  fn from_str(s: &str) -> Result<Self, Self::Err> {
    editpath_parser()
      .parse(s)
      .into_result()
      .map(|segments| segments.into())
      .map_err(|_| EngineError::parse("invalid edit path"))
  }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedKeypathPart {
  Field(String),
  Index(usize),
}

impl OwnedKeypathPart {
  pub fn borrowed(&self) -> KeypathPart<'_> {
    match self {
      Self::Field(field) => KeypathPart::Field(field.as_str().into()),
      Self::Index(index) => KeypathPart::Index(*index),
    }
  }
}

impl<'a> From<KeypathPart<'a>> for OwnedKeypathPart {
  fn from(value: KeypathPart<'a>) -> Self {
    match value {
      KeypathPart::Field(field) => Self::Field(field.into_owned()),
      KeypathPart::Index(index) => Self::Index(index),
    }
  }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeypathPart<'a> {
  Field(Cow<'a, str>),
  Index(usize),
}

impl From<String> for KeypathPart<'_> {
  fn from(value: String) -> Self {
    Self::Field(value.into())
  }
}

impl<'a> From<&'a str> for KeypathPart<'a> {
  fn from(value: &'a str) -> Self {
    Self::Field(value.into())
  }
}

impl<'a> From<Cow<'a, str>> for KeypathPart<'a> {
  fn from(value: Cow<'a, str>) -> Self {
    Self::Field(value)
  }
}

impl From<u32> for KeypathPart<'_> {
  fn from(value: u32) -> Self {
    Self::Index(value as usize)
  }
}

impl From<usize> for KeypathPart<'_> {
  fn from(value: usize) -> Self {
    Self::Index(value)
  }
}

/// Build a [KeypathPart] array — itself a [KeypathProvider] — from segments.
/// Every segment converts into a [KeypathPart] via `Into`: strings (`&str`,
/// `String`, `Cow`) become fields, `u32`/`usize` values (annotate literal
/// suffixes, e.g. `0usize`) become indices, and existing [KeypathPart]s pass
/// through. Element types resolve by inference at the call site — e.g. when
/// handed to a `KeypathProvider`-taking state method, or (with a trailing
/// `.into_iter()`) to a deep traversal op.
///
/// ```
/// use novelcraft_engine::keypath;
/// use novelcraft_engine::util::keypath::KeypathPart;
///
/// let path: [KeypathPart<'static>; 3] = keypath!("npcs", "npc-1", "mood");
/// assert_eq!(path.len(), 3);
/// ```
#[macro_export]
macro_rules! keypath {
  ($($segment:expr),* $(,)?) => {
    [$($segment.into(),)*]
  };
}

pub trait KeypathProvider {
  /// Iterator over this collection's segments as borrowed [KeypathPart]s.
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>>;
}

impl KeypathProvider for EditPath {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    self.0.iter().map(OwnedKeypathPart::borrowed)
  }
}

impl KeypathProvider for OwnedKeypathPart {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    std::iter::once(self.borrowed())
  }
}

impl KeypathProvider for [OwnedKeypathPart] {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    self.iter().map(OwnedKeypathPart::borrowed)
  }
}

impl<'a> KeypathProvider for [KeypathPart<'a>] {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    self.iter().flat_map(KeypathPart::keypath)
  }
}

impl<'a, const N: usize> KeypathProvider for [KeypathPart<'a>; N] {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    self[..].keypath()
  }
}

impl<T: KeypathProvider + ?Sized> KeypathProvider for &T {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    (**self).keypath()
  }
}

impl KeypathProvider for KeypathPart<'_> {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    std::iter::once(match self {
      KeypathPart::Field(field) => KeypathPart::Field(Cow::Borrowed(field.as_ref())),
      KeypathPart::Index(index) => KeypathPart::Index(*index),
    })
  }
}

/// Normalized keypath traversal over object-like collections. Implementors
/// define how each [KeypathPart] addresses their elements; the provided deep
/// operations then work over any nesting of implementors — e.g. a
/// [JsonMap] whose [JsonValue]s nest objects and arrays arbitrarily.
pub trait KeypathTraversal {
  type Output;

  /// Get an immutable reference to an element by `key`.
  fn descend<'a>(&self, key: KeypathPart<'a>) -> Result<&Self::Output, KeypathError>;

  /// Get a mutable reference to an element by `key`.
  fn descend_mut<'a>(&mut self, key: KeypathPart<'a>) -> Result<&mut Self::Output, KeypathError>;

  /// Set the new `value` at `key`, returning the previous one if any.
  fn set<'a>(&mut self, key: KeypathPart<'a>, value: Self::Output) -> Result<Option<Self::Output>, KeypathError>;

  /// Insert the default value at `key`. The default is `null`: when descended
  /// into later, it materializes into the container the next keypath segment
  /// demands (see [KeypathTraversal::descend_or_insert_mut]). Note this may
  /// overwrite an existing value at `key`.
  fn set_default<'a>(&mut self, key: KeypathPart<'a>) -> Result<(), KeypathError>;

  /// Unset the element at `key`, returning its previous value if any.
  fn unset<'a>(&mut self, key: KeypathPart<'a>) -> Result<Option<Self::Output>, KeypathError>;

  /// Descend down the entire iterator, getting the object-like at the end.
  fn get_deep<'a>(
    &self,
    mut iter: impl Iterator<Item = KeypathPart<'a>>,
  ) -> Result<&Self::Output, KeypathError>
  where
    Self::Output: KeypathTraversal<Output = Self::Output>
  {
    let Some(key) = iter.next() else { return Err(KeypathError::Empty) };
    let mut res = self.descend(key)?;
    for key in iter {
      res = res.descend(key)?;
    }
    Ok(res)
  }

  /// Descend down the entire iterator, getting the object-like at the end as mutable reference.
  fn get_deep_mut<'a>(
    &mut self,
    mut iter: impl Iterator<Item = KeypathPart<'a>>,
  ) -> Result<&mut Self::Output, KeypathError>
  where
    Self::Output: KeypathTraversal<Output = Self::Output>
  {
    let Some(key) = iter.next() else { return Err(KeypathError::Empty) };
    let mut res = self.descend_mut(key)?;
    for key in iter {
      res = res.descend_mut(key)?;
    }
    Ok(res)
  }

  /// Set the element at the given path to `value`, auto-creating missing
  /// containers along the way (see [KeypathTraversal::descend_or_insert_mut]).
  /// Returns the previous value at the path if any.
  fn set_deep<'a>(
    &mut self,
    iter: impl Iterator<Item = KeypathPart<'a>>,
    value: Self::Output,
  ) -> Result<Option<Self::Output>, KeypathError>
  where
    Self::Output: KeypathTraversal<Output = Self::Output>
  {
    let mut iter = iter.peekable();
    let Some(key) = iter.next() else { return Err(KeypathError::Empty) };
    let Some(next) = iter.next() else { return self.set(key, value) };

    let mut res = self.descend_or_insert_mut(key)?;
    let mut key = next;
    while iter.peek().is_some() {
      res = res.descend_or_insert_mut(key)?;
      key = iter.next().unwrap();
    }
    res.set(key, value)
  }

  /// Remove the element at the given path. Absent keys along the path (or at
  /// its end) make this a no-op resolving to `Ok(None)`; only shape
  /// mismatches (e.g. a scalar in the path's middle) error. Returns the
  /// removed value if any.
  fn remove_deep<'a>(
    &mut self,
    iter: impl Iterator<Item = KeypathPart<'a>>
  ) -> Result<Option<Self::Output>, KeypathError>
  where
    Self::Output: KeypathTraversal<Output = Self::Output>
  {
    let mut iter = iter.peekable();
    let Some(key) = iter.next() else { return Err(KeypathError::Empty) };
    let Some(next) = iter.next() else { return self.unset(key) };

    let mut res = match self.descend_mut(key) {
      Ok(res) => res,
      Err(KeypathError::NoSuchKey | KeypathError::OutOfBounds(_)) => return Ok(None),
      Err(e) => return Err(e),
    };
    let mut key = next;
    while iter.peek().is_some() {
      res = match res.descend_mut(key) {
        Ok(res) => res,
        Err(KeypathError::NoSuchKey | KeypathError::OutOfBounds(_)) => return Ok(None),
        Err(e) => return Err(e),
      };
      key = iter.next().unwrap();
    }
    res.unset(key)
  }

  /// Descend to `key`, creating the slot when absent: missing map keys and
  /// out-of-bounds array indices materialize as `null`, which the next
  /// descent shapes into the container it demands. Errors on shape
  /// mismatches.
  fn descend_or_insert_mut<'a>(&mut self, key: KeypathPart<'a>) -> Result<&mut Self::Output, KeypathError> {
    if self.descend(key.clone()).is_ok() {
      return self.descend_mut(key);
    }

    self.set_default(key.clone())?;
    self.descend_mut(key)
  }
}

impl KeypathTraversal for JsonMap<String, JsonValue> {
  type Output = JsonValue;

  fn descend<'a>(&self, key: KeypathPart<'a>) -> Result<&Self::Output, KeypathError> {
    match key {
      KeypathPart::Field(field) => self.get(field.as_ref()).ok_or(KeypathError::NoSuchKey),
      KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
    }
  }

  fn descend_mut<'a>(&mut self, key: KeypathPart<'a>) -> Result<&mut Self::Output, KeypathError> {
    match key {
      KeypathPart::Field(field) => self.get_mut(field.as_ref()).ok_or(KeypathError::NoSuchKey),
      KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
    }
  }

  fn set<'a>(&mut self, key: KeypathPart<'a>, value: Self::Output) -> Result<Option<Self::Output>, KeypathError> {
    match key {
      KeypathPart::Field(field) => Ok(self.insert(field.to_string(), value)),
      KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
    }
  }

  fn set_default<'a>(&mut self, key: KeypathPart<'a>) -> Result<(), KeypathError> {
    match key {
      KeypathPart::Field(field) => {
        self.insert(field.to_string(), JsonValue::Null);
        Ok(())
      }
      KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
    }
  }

  fn unset<'a>(&mut self, key: KeypathPart<'a>) -> Result<Option<Self::Output>, KeypathError> {
    match key {
      KeypathPart::Field(field) => Ok(self.remove(field.as_ref())),
      KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
    }
  }
}

impl KeypathTraversal for Vec<JsonValue> {
  type Output = JsonValue;

  fn descend<'a>(&self, key: KeypathPart<'a>) -> Result<&Self::Output, KeypathError> {
    match key {
      KeypathPart::Index(index) => self.get(index).ok_or(KeypathError::OutOfBounds(index)),
      KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
    }
  }

  fn descend_mut<'a>(&mut self, key: KeypathPart<'a>) -> Result<&mut Self::Output, KeypathError> {
    match key {
      KeypathPart::Index(index) => self.get_mut(index).ok_or(KeypathError::OutOfBounds(index)),
      KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
    }
  }

  fn set<'a>(&mut self, key: KeypathPart<'a>, value: Self::Output) -> Result<Option<Self::Output>, KeypathError> {
    match key {
      KeypathPart::Index(index) => {
        if index >= self.len() {
          self.resize(index, JsonValue::Null);
          self.push(value);
          Ok(None)
        } else {
          Ok(Some(std::mem::replace(&mut self[index], value)))
        }
      }
      KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
    }
  }

  fn set_default<'a>(&mut self, key: KeypathPart<'a>) -> Result<(), KeypathError> {
    match key {
      KeypathPart::Index(index) => {
        if index >= self.len() {
          self.resize(index + 1, JsonValue::Null);
        } else {
          self[index] = JsonValue::Null;
        }
        Ok(())
      }
      KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
    }
  }

  fn unset<'a>(&mut self, key: KeypathPart<'a>) -> Result<Option<Self::Output>, KeypathError> {
    match key {
      KeypathPart::Index(index) if index < self.len() => Ok(Some(self.remove(index))),
      KeypathPart::Index(_) => Ok(None),
      KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
    }
  }
}

impl KeypathTraversal for JsonValue {
  type Output = JsonValue;

  fn descend<'a>(&self, key: KeypathPart<'a>) -> Result<&Self::Output, KeypathError> {
    match self {
      JsonValue::Object(map) => map.descend(key),
      JsonValue::Array(arr) => arr.descend(key),
      _ => match key {
        KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
        KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
      },
    }
  }

  fn descend_mut<'a>(&mut self, key: KeypathPart<'a>) -> Result<&mut Self::Output, KeypathError> {
    match self {
      JsonValue::Object(map) => map.descend_mut(key),
      JsonValue::Array(arr) => arr.descend_mut(key),
      _ => match key {
        KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
        KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
      },
    }
  }

  fn set<'a>(&mut self, key: KeypathPart<'a>, value: Self::Output) -> Result<Option<Self::Output>, KeypathError> {
    materialize_null(self, &key);
    match self {
      JsonValue::Object(map) => map.set(key, value),
      JsonValue::Array(arr) => arr.set(key, value),
      _ => match key {
        KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
        KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
      },
    }
  }

  fn set_default<'a>(&mut self, key: KeypathPart<'a>) -> Result<(), KeypathError> {
    materialize_null(self, &key);
    match self {
      JsonValue::Object(map) => map.set_default(key),
      JsonValue::Array(arr) => arr.set_default(key),
      _ => match key {
        KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
        KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
      },
    }
  }

  fn unset<'a>(&mut self, key: KeypathPart<'a>) -> Result<Option<Self::Output>, KeypathError> {
    if self.is_null() {
      return Ok(None);
    }

    match self {
      JsonValue::Object(map) => map.unset(key),
      JsonValue::Array(arr) => arr.unset(key),
      _ => match key {
        KeypathPart::Field(_) => Err(KeypathError::NotAnObject),
        KeypathPart::Index(_) => Err(KeypathError::NotAnArray),
      },
    }
  }

  fn descend_or_insert_mut<'a>(&mut self, key: KeypathPart<'a>) -> Result<&mut Self::Output, KeypathError> {
    materialize_null(self, &key);
    match self {
      JsonValue::Object(map) => map.descend_or_insert_mut(key),
      JsonValue::Array(arr) => arr.descend_or_insert_mut(key),
      _ => self.descend_mut(key),
    }
  }
}

/// Replace `value` with an empty object or array — whichever `key` demands —
/// if it currently holds `null`. Lets auto-created slots materialize into the
/// right container shape lazily, one descent at a time.
fn materialize_null(value: &mut JsonValue, key: &KeypathPart<'_>) {
  if value.is_null() {
    *value = match key {
      KeypathPart::Field(_) => json!({}),
      KeypathPart::Index(_) => json!([]),
    };
  }
}

/// Chumsky parser extracting a [KeypathPart] vector from an edit path
/// string: a bare field or a leading bracketed index starts the path,
/// followed by `.field` or `[index]` segments. Parses e.g.
/// `quests.quest-1.objectives[1]` into
/// `[Field("quests"), Field("quest-1"), Field("objectives"), Index(1)]`,
/// which converts into an owned [EditPath].
///
/// Field names may contain any characters except the structural separators
/// (`.`, `[`, `]`) — engine state keys carry hyphens (`npc-1`, `quest-2`) and
/// digits. Indices are always bracketed, so bare digits after a dot
/// (`foo.0`) are unambiguously *fields*, keeping the representation
/// round-trip safe.
fn editpath_parser<'src>() -> impl Parser<'src, &'src str, Vec<KeypathPart<'src>>, chumsky::extra::Err<EmptyErr>> {
  let field_text = any()
    .filter(|c: &char| !matches!(c, '.' | '[' | ']'))
    .repeated()
    .at_least(1)
    .collect::<String>();
  let field = just('.').ignore_then(field_text)
    .map(|field| KeypathPart::Field(field.into()));
  let index = chumsky::text::int(10)
    .delimited_by(just('['), just(']'))
    .try_map(|idx: &str, _span| idx
      .parse::<usize>()
      .map(KeypathPart::Index)
      .map_err(|_| Default::default()));

  let segments = choice((field, index)).repeated().collect::<Vec<_>>();
  choice((
    just('.').ignore_then(index).then(segments),
    field_text.map(|field| KeypathPart::Field(field.into())).then(segments),
  ))
  .map(|(first, mut segments)| {
    segments.insert(0, first);
    segments
  })
  .then_ignore(end())
}

#[cfg(test)]
mod tests {
  use super::*;
  use KeypathPart::{Field, Index};

  fn f(s: &str) -> KeypathPart<'_> {
    Field(s.into())
  }

  fn i(n: usize) -> KeypathPart<'static> {
    Index(n)
  }

  #[test]
  fn keypath_macro_builds_providers() {
    // Fields, suffixed integer indices & existing parts mix freely.
    let path: [KeypathPart<'static>; 4] = keypath!("npcs", "npc-1", 1usize, i(2));
    assert_eq!(path, [f("npcs"), f("npc-1"), i(1), i(2)]);

    // Trailing commas are fine; so is the empty path.
    let single: [KeypathPart<'_>; 1] = keypath!("a",);
    assert_eq!(single, [f("a")]);
    let empty: [KeypathPart<'_>; 0] = keypath!();
    assert_eq!(empty.len(), 0);

    // The array is a KeypathProvider — its .keypath() feeds deep ops...
    let mut map: JsonMap<String, JsonValue> = JsonMap::new();
    map.set_deep(keypath!("npcs", "npc-1", "mood").keypath(), json!("curious")).unwrap();
    assert_eq!(map.get("npcs"), Some(&json!({"npc-1": {"mood": "curious"}})));

    // ...or hand it straight to traversal as an iterator.
    let removed = map.remove_deep(keypath!("npcs", "npc-1", "mood").into_iter()).unwrap();
    assert_eq!(removed, Some(json!("curious")));
  }

  #[test]
  fn map_ops() {
    let mut map = JsonMap::new();

    // Set returns the previous value if any.
    assert_eq!(map.set(f("a"), json!(1)).unwrap(), None);
    assert_eq!(map.set(f("a"), json!(2)).unwrap(), Some(json!(1)));
    assert_eq!(map.get("a"), Some(&json!(2)));

    // Descend.
    assert_eq!(map.descend(f("a")).unwrap(), &json!(2));
    assert!(matches!(map.descend(f("b")), Err(KeypathError::NoSuchKey)));
    assert!(matches!(map.descend(i(0)), Err(KeypathError::NotAnArray)));
    assert!(matches!(map.set(i(0), json!(1)), Err(KeypathError::NotAnArray)));
    assert!(matches!(map.unset(i(0)), Err(KeypathError::NotAnArray)));

    // set_default inserts null, overwriting existing values.
    map.set_default(f("b")).unwrap();
    assert_eq!(map.get("b"), Some(&JsonValue::Null));
    map.set_default(f("a")).unwrap();
    assert_eq!(map.get("a"), Some(&JsonValue::Null));

    // Unset.
    assert_eq!(map.unset(f("a")).unwrap(), Some(JsonValue::Null));
    assert_eq!(map.unset(f("a")).unwrap(), None);
    assert_eq!(map.unset(f("b")).unwrap(), Some(JsonValue::Null));
  }

  #[test]
  fn vec_ops() {
    let mut vec = vec![json!(1), json!(2), json!(3)];

    // Descend.
    assert_eq!(vec.descend(i(1)).unwrap(), &json!(2));
    assert!(matches!(vec.descend(i(3)), Err(KeypathError::OutOfBounds(3))));
    assert!(matches!(vec.descend(f("0")), Err(KeypathError::NotAnObject)));

    // Set replaces in-bounds values...
    assert_eq!(vec.set(i(1), json!("two")).unwrap(), Some(json!(2)));
    assert_eq!(vec, vec![json!(1), json!("two"), json!(3)]);
    assert!(matches!(vec.set(f("a"), json!(1)), Err(KeypathError::NotAnObject)));

    // ...appends at the end without holes...
    let mut vec = vec![json!(1), json!(2)];
    assert_eq!(vec.set(i(2), json!(3)).unwrap(), None);
    assert_eq!(vec, vec![json!(1), json!(2), json!(3)]);

    // ...and grows with nulls beyond the end.
    assert_eq!(vec.set(i(4), json!(5)).unwrap(), None);
    assert_eq!(vec, vec![json!(1), json!(2), json!(3), JsonValue::Null, json!(5)]);

    // set_default nulls the slot, growing with nulls as needed.
    vec.set_default(i(6)).unwrap();
    assert_eq!(vec, vec![
      json!(1),
      json!(2),
      json!(3),
      JsonValue::Null,
      json!(5),
      JsonValue::Null,
      JsonValue::Null
    ]);
    vec.set_default(i(0)).unwrap();
    assert_eq!(vec[0], JsonValue::Null);

    // Unset removes & shifts; out-of-bounds is a no-op.
    assert_eq!(vec.unset(i(1)).unwrap(), Some(json!(2)));
    assert_eq!(vec.len(), 6);
    assert_eq!(vec.unset(i(99)).unwrap(), None);
    assert!(matches!(vec.unset(f("a")), Err(KeypathError::NotAnObject)));
  }

  #[test]
  fn value_descend() {
    let value = json!({"a": [1, 2], "s": "str"});

    assert_eq!(value.descend(f("a")).unwrap(), &json!([1, 2]));
    assert_eq!(value.descend(f("a")).unwrap().descend(i(1)).unwrap(), &json!(2));
    assert!(matches!(value.descend(f("missing")), Err(KeypathError::NoSuchKey)));
    assert!(matches!(value.descend(i(0)), Err(KeypathError::NotAnArray)));

    let arr = json!([{"x": 1}]);
    assert_eq!(arr.descend(i(0)).unwrap().descend(f("x")).unwrap(), &json!(1));
    assert!(matches!(arr.descend(i(1)), Err(KeypathError::OutOfBounds(1))));
    assert!(matches!(arr.descend(f("x")), Err(KeypathError::NotAnObject)));

    // Scalars (incl. null) address nothing.
    assert!(matches!(json!("s").descend(f("x")), Err(KeypathError::NotAnObject)));
    assert!(matches!(json!(1).descend(i(0)), Err(KeypathError::NotAnArray)));
    assert!(matches!(JsonValue::Null.descend(f("x")), Err(KeypathError::NotAnObject)));
    assert!(matches!(JsonValue::Null.descend(i(0)), Err(KeypathError::NotAnArray)));
  }

  #[test]
  fn value_descend_mut() {
    let mut value = json!({"list": [1, 2]});

    let item = value.descend_mut(f("list")).unwrap().descend_mut(i(1)).unwrap();
    *item = json!(20);
    assert_eq!(value, json!({"list": [1, 20]}));

    assert!(matches!(value.descend_mut(f("missing")), Err(KeypathError::NoSuchKey)));
  }

  #[test]
  fn value_set_materializes_null() {
    let mut value = JsonValue::Null;
    assert_eq!(value.set(f("a"), json!(1)).unwrap(), None);
    assert_eq!(value, json!({"a": 1}));

    let mut value = JsonValue::Null;
    assert_eq!(value.set(i(1), json!(true)).unwrap(), None);
    assert_eq!(value, json!([null, true]));

    // Non-container scalars reject sets.
    let mut value = json!(0.5);
    assert!(matches!(value.set(f("a"), json!(1)), Err(KeypathError::NotAnObject)));
    assert!(matches!(value.set(i(0), json!(1)), Err(KeypathError::NotAnArray)));
  }

  #[test]
  fn value_set_default_and_unset() {
    let mut value = JsonValue::Null;
    value.set_default(f("a")).unwrap();
    assert_eq!(value, json!({"a": null}));

    let mut value = JsonValue::Null;
    value.set_default(i(1)).unwrap();
    assert_eq!(value, json!([null, null]));

    let mut value = json!({"a": 1});
    assert_eq!(value.unset(f("a")).unwrap(), Some(json!(1)));
    assert_eq!(value, json!({}));

    let mut value = JsonValue::Null;
    assert_eq!(value.unset(f("a")).unwrap(), None);
  }

  #[test]
  fn get_deep_mixed_containers() {
    let value = json!({
      "quests": {"quest-1": {"objectives": ["a", "b"]}},
      "chapters": [{"title": "prologue"}]
    });

    let quest = value.get_deep([f("quests"), f("quest-1")].into_iter()).unwrap();
    assert_eq!(quest, &json!({"objectives": ["a", "b"]}));

    let objective = value.get_deep([f("quests"), f("quest-1"), f("objectives"), i(1)].into_iter()).unwrap();
    assert_eq!(objective, &json!("b"));

    let title = value.get_deep([f("chapters"), i(0), f("title")].into_iter()).unwrap();
    assert_eq!(title, &json!("prologue"));

    // Errors: missing key, out-of-bounds index, scalar at the path's end,
    // empty path.
    assert!(matches!(value.get_deep([f("nope"), f("x")].into_iter()), Err(KeypathError::NoSuchKey)));
    assert!(matches!(value.get_deep([f("chapters"), i(5)].into_iter()), Err(KeypathError::OutOfBounds(5))));
    assert!(matches!(value.get_deep([f("chapters"), i(0), f("title"), i(0)].into_iter()), Err(KeypathError::NotAnArray)));
    assert!(matches!(value.get_deep([].into_iter()), Err(KeypathError::Empty)));
  }

  #[test]
  fn get_deep_mut_updates_nested() {
    let mut value = json!({"flags": [true, false]});

    let flag = value.get_deep_mut([f("flags"), i(1)].into_iter()).unwrap();
    *flag = json!(true);
    assert_eq!(value, json!({"flags": [true, true]}));
  }

  #[test]
  fn set_deep_creates_missing_containers() {
    let mut value = JsonValue::Null;

    value.set_deep([f("npcs"), i(0), f("name")].into_iter(), json!("Aria")).unwrap();
    assert_eq!(value, json!({"npcs": [{"name": "Aria"}]}));

    value.set_deep([f("meta"), f("style")].into_iter(), json!("noir")).unwrap();
    assert_eq!(value, json!({"npcs": [{"name": "Aria"}], "meta": {"style": "noir"}}));

    // Array indices grow the array with nulls.
    value.set_deep([f("npcs"), i(2), f("name")].into_iter(), json!("Boreas")).unwrap();
    assert_eq!(value, json!({
      "npcs": [{"name": "Aria"}, null, {"name": "Boreas"}],
      "meta": {"style": "noir"}
    }));

    assert!(matches!(value.set_deep([].into_iter(), json!(1)), Err(KeypathError::Empty)));
  }

  #[test]
  fn set_deep_overwrites_and_reports_previous() {
    let mut value = json!({"a": {"b": 5}});

    assert_eq!(value.set_deep([f("a"), f("b")].into_iter(), json!(9)).unwrap(), Some(json!(5)));
    assert_eq!(value, json!({"a": {"b": 9}}));
  }

  #[test]
  fn set_deep_rejects_scalar_intermediates() {
    let mut value = json!({"a": "scalar"});

    assert!(matches!(value.set_deep([f("a"), f("b")].into_iter(), json!(1)), Err(KeypathError::NotAnObject)));
    assert_eq!(value, json!({"a": "scalar"}));
  }

  #[test]
  fn set_deep_works_from_map_root() {
    let mut map: JsonMap<String, JsonValue> = JsonMap::new();

    map.set_deep([f("npcs"), i(1), f("mood")].into_iter(), json!("wary")).unwrap();
    assert_eq!(map.get("npcs"), Some(&json!([null, {"mood": "wary"}])));
  }

  #[test]
  fn remove_deep_removes_nested_values() {
    let mut value = json!({"quests": {"quest-1": {"title": "prologue"}}, "notes": [1, 2, 3]});

    assert_eq!(
      value.remove_deep([f("quests"), f("quest-1"), f("title")].into_iter()).unwrap(),
      Some(json!("prologue"))
    );
    assert_eq!(value, json!({"quests": {"quest-1": {}}, "notes": [1, 2, 3]}));

    // Array removal shifts the remaining items.
    assert_eq!(value.remove_deep([f("notes"), i(1)].into_iter()).unwrap(), Some(json!(2)));
    assert_eq!(value, json!({"quests": {"quest-1": {}}, "notes": [1, 3]}));
  }

  #[test]
  fn remove_deep_ignores_missing_paths() {
    let mut value = json!({"notes": [1]});

    // Missing intermediate containers and out-of-bounds indices are no-ops.
    assert_eq!(value.remove_deep([f("missing"), f("deep")].into_iter()).unwrap(), None);
    assert_eq!(value.remove_deep([f("notes"), i(3)].into_iter()).unwrap(), None);
    // Single-segment removal of a missing key too.
    assert_eq!(value.remove_deep([f("missing")].into_iter()).unwrap(), None);
    assert!(matches!(value.remove_deep([].into_iter()), Err(KeypathError::Empty)));

    // ...but shape mismatches still error.
    let mut value = json!({"a": "scalar"});
    assert!(matches!(value.remove_deep([f("a"), f("b")].into_iter()), Err(KeypathError::NotAnObject)));
  }

  #[test]
  fn editpath_from_legacy_maps_decimal_segments() {
    let path = EditPath::from_legacy(vec!["story", "chapters", "0", "summary", "npc-1"]);

    assert_eq!(path, EditPath::from(vec![
      f("story"),
      f("chapters"),
      i(0),
      f("summary"),
      f("npc-1"),
    ]));
  }

  #[test]
  fn editpath_display_roundtrip() {
    for (segments, string) in [
      (vec!["npcs", "npc-1", "mood"], "npcs.npc-1.mood"),
      (vec!["story", "chapters", "0", "summary"], "story.chapters[0].summary"),
      (vec!["0", "first"], ".[0].first"),
      (vec!["quests"], "quests"),
      (vec!["weird key", "x_1", "42"], "weird key.x_1[42]"),
    ] {
      let path = EditPath::from_legacy(segments);
      assert_eq!(path.to_string(), string);

      let parsed: EditPath = string.parse().unwrap();
      assert_eq!(parsed, path, "round-trip failed for {string:?}");

      // The parsed form re-renders identically.
      assert_eq!(parsed.to_string(), string);
    }
  }

  #[test]
  fn editpath_parse_errors() {
    for bad in ["", ".a", "a.", "a.[x]", "a[-1]", "a[999999999999999999999999]", "a[]"] {
      assert!(bad.parse::<EditPath>().is_err(), "expected {bad:?} to be rejected");
    }
  }

  #[test]
  fn editpath_parser_distinguishes_fields_and_indices() {
    // Bare digits after a dot are fields; only bracketed segments are
    // indices — the string form is unambiguous where the legacy form is not.
    let fielded: EditPath = "a.42.b".parse().unwrap();
    assert_eq!(fielded, EditPath::from(vec![f("a"), f("42"), f("b")]));
    let indexed: EditPath = "a[42].b".parse().unwrap();
    assert_eq!(indexed, EditPath::from(vec![f("a"), i(42), f("b")]));
  }

  #[test]
  fn editpath_serde_string_and_legacy() {
    use serde_json::json;

    // Newer sessions store the string representation.
    let path: EditPath = serde_json::from_value(json!("story.chapters[0].summary")).unwrap();
    assert_eq!(path, EditPath::from_legacy(vec!["story", "chapters", "0", "summary"]));
    assert_eq!(serde_json::to_value(&path).unwrap(), json!("story.chapters[0].summary"));

    // Older sessions store decimal-indexed segment lists — still accepted.
    let path: EditPath = serde_json::from_value(json!(["npcs", "npc-1", "mood"])).unwrap();
    assert_eq!(path, EditPath::from_legacy(vec!["npcs", "npc-1", "mood"]));

    // Invalid strings are rejected.
    assert!(serde_json::from_value::<EditPath>(json!("a.")).is_err());
  }

  #[test]
  fn editpath_provider_end_to_end() {
    let mut map: JsonMap<String, JsonValue> = JsonMap::new();

    let path = EditPath::from_legacy(vec!["npcs", "npc-1", "mood"]);
    map.set_deep(path.keypath(), json!("curious")).unwrap();
    assert_eq!(map.get("npcs"), Some(&json!({"npc-1": {"mood": "curious"}})));

    let removed = map.remove_deep(EditPath::from_legacy(vec!["npcs", "npc-1", "mood"]).keypath()).unwrap();
    assert_eq!(removed, Some(json!("curious")));
  }

  #[test]
  fn borrowed_segments_work_over_mutable_target() {
    let mut map: JsonMap<String, JsonValue> = JsonMap::new();
    let segment = String::from("borrowed");

    map.set_deep([f(&segment)].into_iter(), json!(1)).unwrap();
    let found = map.get_deep([f(&segment)].into_iter()).unwrap();
    assert_eq!(found, &json!(1));
    assert_eq!(map.get("borrowed"), Some(&json!(1)));
  }
}
