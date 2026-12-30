//! Serde rejects duplicate struct fields. Maps such as namespace aliases and
//! unrecognized upstream records need the same check, including nested objects.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::{
  collections::{HashMap, hash_map::Entry},
  fmt,
  path::Path,
};

pub(super) fn check_keys(path: &Path, bytes: &[u8]) -> crate::Result<()> {
  serde_json::from_slice::<Keys>(bytes)
    .map(|_| ())
    .map_err(|err| format!("{}: {err}", path.display()).into())
}

struct Keys;

impl<'de> Deserialize<'de> for Keys {
  fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
    input.deserialize_any(Keys)
  }
}

impl<'de> Visitor<'de> for Keys {
  type Value = Self;

  fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str("a JSON value with distinct keys")
  }
  fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
    let mut seen = HashMap::new();
    while let Some(key) = map.next_key::<String>()? {
      match seen.entry(key) {
        Entry::Occupied(key) => {
          return Err(Error::custom(format!("duplicate key {:?}", key.key())));
        }
        Entry::Vacant(slot) => slot.insert(map.next_value::<Self>()?),
      };
    }
    Ok(self)
  }
  fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
    while seq.next_element::<Self>()?.is_some() {}
    Ok(self)
  }
  fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
    Ok(self)
  }
  fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
    Ok(self)
  }
  fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
    Ok(self)
  }
  fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
    Ok(self)
  }
  fn visit_unit<E>(self) -> Result<Self, E> {
    Ok(self)
  }
  fn visit_str<E>(self, _: &str) -> Result<Self, E> {
    Ok(self)
  }
}
