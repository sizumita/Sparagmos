//! A fast, non-cryptographic hasher for the interpreter's own
//! internal tables, and the map/set aliases built on it.
//!
//! The interpreter prices nearly every guest step with lookups
//! in its own tables: the program's function and type tables
//! (keyed by long rendered instance names), the allocation
//! store (keyed by allocation id), the recorded layout tables
//! (keyed by rendered type tags). With the standard library's
//! default SipHash those lookups dominate the run time of
//! collection-heavy guest programs — hashing a two-hundred-byte
//! function name costs orders of magnitude more than the step
//! the lookup serves, and an integer allocation id pays the
//! same cryptographic price. The tables hold only the
//! interpreter's own program data (names and ids produced by
//! its own conversion of the guest program), never untrusted
//! input keyed by an adversary, so a fast multiply-rotate hash
//! — the design `rustc` itself uses for its internal tables
//! (FxHash) — is the right price here.
//!
//! The hasher is deterministic: the same key hashes to the
//! same bucket in every run, so table iteration order is
//! stable for a given build (the default hasher's per-map
//! random seed made it differ between runs already).

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

/// The multiply-rotate core: one `usize` word is folded into
/// the running hash per step.
const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

/// A hasher in the FxHash family: the state is rotated,
/// xor-ed with the next word of input, and multiplied by a
/// fixed odd constant. Byte slices are consumed a word at a
/// time; the scalar `write_*` forms fold their value directly.
#[derive(Clone, Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let (chunk, rest) = bytes.split_at(8);
            self.add_to_hash(u64::from_le_bytes(chunk.try_into().expect("chunk is 8 bytes")));
            bytes = rest;
        }
        if bytes.len() >= 4 {
            let (chunk, rest) = bytes.split_at(4);
            self.add_to_hash(u64::from(u32::from_le_bytes(
                chunk.try_into().expect("chunk is 4 bytes"),
            )));
            bytes = rest;
        }
        if bytes.len() >= 2 {
            let (chunk, rest) = bytes.split_at(2);
            self.add_to_hash(u64::from(u16::from_le_bytes(
                chunk.try_into().expect("chunk is 2 bytes"),
            )));
            bytes = rest;
        }
        if let [byte] = bytes {
            self.add_to_hash(u64::from(*byte));
        }
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add_to_hash(u64::from(n));
    }

    #[inline]
    fn write_u16(&mut self, n: u16) {
        self.add_to_hash(u64::from(n));
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add_to_hash(u64::from(n));
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add_to_hash(n);
    }

    #[inline]
    fn write_u128(&mut self, n: u128) {
        self.add_to_hash(n as u64);
        self.add_to_hash((n >> 64) as u64);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add_to_hash(n as u64);
    }

    #[inline]
    fn write_i8(&mut self, n: i8) {
        self.add_to_hash(n as u8 as u64);
    }

    #[inline]
    fn write_i16(&mut self, n: i16) {
        self.add_to_hash(n as u16 as u64);
    }

    #[inline]
    fn write_i32(&mut self, n: i32) {
        self.add_to_hash(n as u32 as u64);
    }

    #[inline]
    fn write_i64(&mut self, n: i64) {
        self.add_to_hash(n as u64);
    }

    #[inline]
    fn write_i128(&mut self, n: i128) {
        self.write_u128(n as u128);
    }

    #[inline]
    fn write_isize(&mut self, n: isize) {
        self.add_to_hash(n as usize as u64);
    }
}

/// The [`std::hash::BuildHasher`] for [`FxHasher`]; stateless,
/// so every map seeds identically and iteration order is a
/// function of the inserted keys alone.
pub type BuildFxHasher = BuildHasherDefault<FxHasher>;

/// A [`HashMap`] priced by [`FxHasher`]: the form of every
/// internal table the interpreter and the MIR layer consult on
/// the execution path (see the module note).
pub type FastMap<K, V> = HashMap<K, V, BuildFxHasher>;

/// A [`HashSet`] priced by [`FxHasher`].
pub type FastSet<T> = HashSet<T, BuildFxHasher>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hash;

    fn hash_of<T: Hash>(value: &T) -> u64 {
        let mut hasher = FxHasher::default();
        value.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn equal_keys_hash_equal() {
        assert_eq!(hash_of(&"hashbrown::map::HashMap::insert"), hash_of(&"hashbrown::map::HashMap::insert"));
        assert_eq!(hash_of(&42u64), hash_of(&42u64));
        assert_eq!(hash_of(&vec![1u8, 2, 3]), hash_of(&vec![1u8, 2, 3]));
    }

    #[test]
    fn distinct_short_keys_spread() {
        // The allocation-id space is sequential: consecutive
        // ids must not collide in the low bits a small table
        // masks on, or the store's probes would lengthen as it
        // grows.
        let mut low_bits = std::collections::HashSet::new();
        for id in 0..4096u64 {
            low_bits.insert(hash_of(&id) & 0xfff);
        }
        assert!(low_bits.len() > 4000, "only {} distinct low bits", low_bits.len());
    }

    #[test]
    fn fast_map_round_trips() {
        let mut map: FastMap<String, u64> = FastMap::default();
        for i in 0..1000u64 {
            map.insert(format!("fn-{i}"), i);
        }
        for i in 0..1000u64 {
            assert_eq!(map.get(&format!("fn-{i}")), Some(&i));
        }
        assert_eq!(map.get("fn-1000"), None);
    }
}
