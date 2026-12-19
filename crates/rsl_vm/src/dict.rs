//! Insertion-ordered hash map used by dicts and sets.

use std::hash::{BuildHasher, Hasher};
use std::sync::LazyLock;

use hashbrown::{DefaultHashBuilder, HashTable};

use crate::error::{Result, raise};
use crate::value::Value;

/// One seed for the whole process, so a copied value keeps its hash in every worker.
static HASHER: LazyLock<DefaultHashBuilder> = LazyLock::new(DefaultHashBuilder::default);

#[derive(Clone, Debug)]
struct Entry {
    hash: u64,
    key: Value,
    value: Value,
}

/// Hash map that iterates in insertion order.
#[derive(Clone, Debug, Default)]
pub struct Dict {
    /// Removed entries stay as holes until the next compaction.
    entries: Vec<Option<Entry>>,
    table: HashTable<usize>,
}

impl Dict {
    /// Creates an empty map with room for `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            table: HashTable::with_capacity(capacity),
        }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// Returns true when the map has no entries.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    fn find(&self, hash: u64, key: &Value) -> Option<usize> {
        self.table
            .find(hash, |index| {
                self.entries[*index]
                    .as_ref()
                    .is_some_and(|entry| entry.hash == hash && keys_equal(&entry.key, key))
            })
            .copied()
    }

    /// Looks up a key.
    pub fn get(&self, key: &Value) -> Result<Option<&Value>> {
        let hash = hash_value(key)?;
        Ok(self
            .find(hash, key)
            .and_then(|index| self.entries[index].as_ref())
            .map(|entry| &entry.value))
    }

    /// Looks up a string key without creating a value.
    pub fn get_str(&self, key: &str) -> Option<&Value> {
        let hash = hash_str(key);
        self.table
            .find(hash, |index| {
                self.entries[*index]
                    .as_ref()
                    .is_some_and(|entry| matches!(&entry.key, Value::Str(text) if ***text == *key))
            })
            .and_then(|index| self.entries[*index].as_ref())
            .map(|entry| &entry.value)
    }

    /// Returns true when the key is present.
    pub fn contains(&self, key: &Value) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    /// Inserts or replaces a value, keeping the position of an existing key.
    pub fn insert(&mut self, key: Value, value: Value) -> Result<Option<Value>> {
        let hash = hash_value(&key)?;
        if let Some(index) = self.find(hash, &key)
            && let Some(entry) = &mut self.entries[index]
        {
            return Ok(Some(std::mem::replace(&mut entry.value, value)));
        }
        let index = self.entries.len();
        self.entries.push(Some(Entry { hash, key, value }));
        let entries = &self.entries;
        self.table.insert_unique(hash, index, |index| {
            entries[*index].as_ref().map_or(0, |entry| entry.hash)
        });
        Ok(None)
    }

    /// Inserts a string key that is known to be hashable.
    pub fn insert_str(&mut self, key: &str, value: Value) {
        // Strings are always hashable.
        let _ = self.insert(Value::str(key), value);
    }

    /// Removes a key.
    pub fn remove(&mut self, key: &Value) -> Result<Option<(Value, Value)>> {
        let hash = hash_value(key)?;
        let Some(index) = self.find(hash, key) else {
            return Ok(None);
        };
        if let Ok(found) = self.table.find_entry(hash, |item| *item == index) {
            found.remove();
        }
        let removed = self.entries[index].take();
        while matches!(self.entries.last(), Some(None)) {
            self.entries.pop();
        }
        if self.entries.len() > 32 && self.entries.len() > self.table.len() * 2 {
            self.compact();
        }
        Ok(removed.map(|entry| (entry.key, entry.value)))
    }

    /// Removes the most recently inserted entry.
    pub fn pop_last(&mut self) -> Option<(Value, Value)> {
        let key = self.iter().next_back()?.0.clone();
        self.remove(&key).ok().flatten()
    }

    fn compact(&mut self) {
        self.entries.retain(Option::is_some);
        self.table.clear();
        for (index, entry) in self.entries.iter().enumerate() {
            let hash = entry.as_ref().map_or(0, |entry| entry.hash);
            let entries = &self.entries;
            self.table.insert_unique(hash, index, |index| {
                entries[*index].as_ref().map_or(0, |entry| entry.hash)
            });
        }
    }

    /// Iterates entries in insertion order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&Value, &Value)> {
        self.entries
            .iter()
            .flatten()
            .map(|entry| (&entry.key, &entry.value))
    }

    /// Returns the first key at or after a raw position, with the next position.
    pub fn key_from(&self, position: usize) -> Option<(Value, usize)> {
        self.entries
            .iter()
            .enumerate()
            .skip(position)
            .find_map(|(index, entry)| entry.as_ref().map(|entry| (entry.key.clone(), index + 1)))
    }
}

/// Equality used for keys. Numbers compare by value across `int`, `float`, and `bool`.
fn keys_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Int(a), Value::Int(b)) => a == b,
        _ => left.equals(right),
    }
}

fn hash_str(text: &str) -> u64 {
    let mut hasher = HASHER.build_hasher();
    hasher.write(text.as_bytes());
    hasher.write_u8(0xff);
    hasher.finish()
}

fn hash_int(value: i64) -> u64 {
    let mut hasher = HASHER.build_hasher();
    hasher.write_i64(value);
    hasher.finish()
}

/// Hashes a value, or raises `TypeError` for mutable ones.
pub fn hash_value(value: &Value) -> Result<u64> {
    Ok(match value {
        Value::Str(text) => hash_str(text),
        Value::Int(number) => hash_int(*number),
        Value::Bool(flag) => hash_int(i64::from(*flag)),
        Value::Float(number) => {
            let whole = *number as i64;
            if whole as f64 == *number {
                hash_int(whole)
            } else {
                hash_int(number.to_bits() as i64)
            }
        }
        Value::Big(number) => hash_str(&number.to_string()),
        Value::None => hash_int(0x6e6f_6e65),
        Value::Tuple(items) => {
            let mut hasher = HASHER.build_hasher();
            hasher.write_usize(items.len());
            for item in items.iter() {
                hasher.write_u64(hash_value(item)?);
            }
            hasher.finish()
        }
        Value::Instance(instance) => {
            if instance.class.lookup("__eq__").is_some() {
                return Err(raise(
                    "TypeError",
                    format!(
                        "`{}` defines `__eq__`, so it cannot be a dict key or set item",
                        instance.class.name
                    ),
                ));
            }
            hash_int(std::rc::Rc::as_ptr(instance) as usize as i64)
        }
        Value::Function(function) => hash_int(std::rc::Rc::as_ptr(function) as usize as i64),
        Value::Class(class) => hash_int(i64::from(class.id)),
        Value::Type(kind) => hash_str(kind.name()),
        Value::Native(native) => hash_str(native.name),
        other => {
            return Err(raise(
                "TypeError",
                format!("unhashable type: `{}`", other.type_name()),
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(dict: &Dict) -> Vec<i64> {
        dict.iter()
            .filter_map(|(key, _)| match key {
                Value::Int(key) => Some(*key),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn keeps_order_across_removals() {
        let mut dict = Dict::default();
        for key in 0..1000 {
            assert!(dict.insert(Value::Int(key), Value::None).is_ok());
        }
        for key in (0..1000).filter(|key| key % 10 != 0) {
            assert!(
                dict.remove(&Value::Int(key))
                    .is_ok_and(|found| found.is_some())
            );
        }
        assert!(dict.insert(Value::Int(5), Value::None).is_ok());
        let mut expected: Vec<i64> = (0..1000).step_by(10).collect();
        expected.push(5);
        assert_eq!(keys(&dict), expected);
        assert_eq!(dict.len(), 101);
        assert!(dict.contains(&Value::Int(990)).is_ok_and(|found| found));
        assert!(dict.contains(&Value::Int(991)).is_ok_and(|found| !found));
    }

    #[test]
    fn equal_numbers_share_a_key() {
        let mut dict = Dict::default();
        assert!(dict.insert(Value::Int(1), Value::Int(10)).is_ok());
        assert!(dict.insert(Value::Float(1.0), Value::Int(20)).is_ok());
        assert!(dict.insert(Value::Bool(true), Value::Int(30)).is_ok());
        assert_eq!(dict.len(), 1);
    }
}
