// HashMap / HashSet tests.


const HASH_COLLECTION_DEFAULT_SRC: &str = r#"
use std::collections::{HashMap, HashSet};

fn main() {
    let e: HashSet<i32> = Default::default();
    println!("empty contains={} len={}", e.contains(&9), e.len());
    let mut s: HashSet<i32> = Default::default();
    for i in 0..100 {
        s.insert(i * 3);
    }
    println!(
        "grown len={} has99={} has100={}",
        s.len(),
        s.contains(&99),
        s.contains(&100)
    );
    let sum: i32 = s.iter().sum();
    println!("iter sum={}", sum);
    let mut m: HashMap<String, i32> = Default::default();
    for i in 0..50 {
        m.insert(format!("k{}", i), i);
    }
    *m.get_mut(&"k7".to_string()).unwrap() += 100;
    m.remove(&"k0".to_string());
    println!(
        "map len={} k7={:?} k0={:?}",
        m.len(),
        m.get(&"k7".to_string()),
        m.get(&"k0".to_string())
    );
    println!("values sum={}", m.values().sum::<i32>());
}
"#;

#[test]
fn run_mode_default_for_hash_collections() {
    // `Default::default` for the std hash collections has no
    // collected body (the trait path reaches the interpreter's
    // name fallback), so the model assembles the empty table
    // directly. The expected lines are the native 1.100.0
    // output of the same source: probes of the empty table,
    // growth out of the empty singleton, iteration, and
    // mutation of a default-built map.
    run_ok(
        "hash-collection-default",
        HASH_COLLECTION_DEFAULT_SRC,
        "empty contains=false len=0\ngrown len=100 has99=true has100=false\niter sum=14850\nmap len=49 k7=Some(107) k0=None\nvalues sum=1325\n",
    );
}

// The map is held behind a trait-object box, the shape of
// rustc's issue-6128 test: a plain local `HashMap` value's drop
// glue is a separate, still-unmodelled conversion gap.
const HASHMAP_NEW_SRC: &str = r#"
use std::collections::HashMap;
trait G { fn g(&self); }
impl G for HashMap<i32, i32> { fn g(&self) {} }
fn main() {
    let g: Box<HashMap<i32, i32>> = Box::new(HashMap::new());
    let _g2: Box<dyn G> = g as Box<dyn G>;
    println!("ok");
}
"#;

#[test]
fn run_mode_hashmap_new_uses_modelled_random_keys() {
    let dir = temp_dir("hashmap-new");
    let src = fixture(&dir, "hashmap_new.rs", HASHMAP_NEW_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
}

const HASHSET_FLOOD_FILL_SRC: &str = r#"
use std::collections::HashSet;

#[derive(Clone, PartialEq, Eq, Hash)]
struct XYZ {
    x: isize,
    y: isize,
    z: isize,
}

fn inside(x: isize, y: isize, z: isize) -> bool {
    x * x + 2 * y * y + 3 * z * z <= 60
}

fn main() {
    let mut connected = HashSet::new();
    let mut todo = HashSet::new();
    let origin = XYZ { x: 0, y: 0, z: 0 };
    connected.insert(origin.clone());
    todo.insert(origin);
    while connected.len() < 120 {
        let current = todo.iter().next().unwrap().clone();
        todo.remove(&current);
        let deltas = [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];
        for d in deltas {
            let next = XYZ {
                x: current.x + d.0,
                y: current.y + d.1,
                z: current.z + d.2,
            };
            if inside(next.x, next.y, next.z) && !connected.contains(&next) {
                connected.insert(next.clone());
                todo.insert(next);
            }
        }
    }
    assert!(connected.len() >= 120);
    assert!(connected.contains(&XYZ { x: 0, y: 0, z: 0 }));
    println!("ok");
}
"#;

const HASHSET_FLOOD_FILL_LARGE_SRC: &str = r#"
use std::collections::HashSet;

#[derive(Clone, PartialEq, Eq, Hash)]
struct XYZ {
    x: isize,
    y: isize,
    z: isize,
}

fn inside(x: isize, y: isize, z: isize) -> bool {
    x * x + 2 * y * y + 3 * z * z <= 120
}

fn main() {
    let mut connected = HashSet::new();
    let mut todo = HashSet::new();
    let origin = XYZ { x: 0, y: 0, z: 0 };
    connected.insert(origin.clone());
    todo.insert(origin);
    while connected.len() < 150 {
        let current = todo.iter().next().unwrap().clone();
        todo.remove(&current);
        let deltas = [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];
        for d in deltas {
            let next = XYZ {
                x: current.x + d.0,
                y: current.y + d.1,
                z: current.z + d.2,
            };
            if inside(next.x, next.y, next.z) && !connected.contains(&next) {
                connected.insert(next.clone());
                todo.insert(next);
            }
        }
    }
    // Probe the grown table: every point's six neighbours are
    // looked up again, so the run reads bucket storage of a
    // several-hundred-bucket table thousands of times.
    let mut found = 0usize;
    let points: Vec<XYZ> = connected.iter().cloned().collect();
    for p in &points {
        let deltas = [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];
        for d in deltas {
            let next = XYZ {
                x: p.x + d.0,
                y: p.y + d.1,
                z: p.z + d.2,
            };
            if connected.contains(&next) {
                found += 1;
            }
        }
    }
    assert!(connected.len() >= 150);
    assert!(found > 150);
    println!("ok");
}
"#;

#[test]
fn run_mode_hashset_flood_fill_large_table() {
    // The scaled shape of the long-running hash-table
    // programs of issue #399: a flood fill that grows two
    // `HashSet`s to several hundred buckets and then probes
    // the grown table thousands of times. The byte view's
    // read walks borrow the table's allocation instead of
    // cloning it per byte composed, so the per-probe cost
    // stays proportional to the bucket read, not to the
    // table's whole size; the membership assertions in the
    // guest guard that the borrowed walk reads the same
    // bytes the owned one did.
    let dir = temp_dir("hashset-flood-fill-large");
    let src = fixture(&dir, "hashset_flood_fill_large.rs", HASHSET_FLOOD_FILL_LARGE_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
}

#[test]
fn run_mode_hashset_flood_fill() {
    // A flood fill over two growing `HashSet`s: insert /
    // contains / remove / iterate through the collected
    // hashbrown bodies, reading bucket arrays that live in
    // allocations. Guards the borrowing read projection the
    // sets' per-operation cost now rests on: a read that
    // projected the wrong bucket would fail the membership
    // assertions in the guest.
    let dir = temp_dir("hashset-flood-fill");
    let src = fixture(&dir, "hashset_flood_fill.rs", HASHSET_FLOOD_FILL_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
}

const RANDOM_STATE_DEFAULT_SRC: &str = r#"
use std::collections::HashMap;
use std::hash::RandomState;
trait G { fn g(&self); }
impl G for HashMap<i32, i32> { fn g(&self) {} }
fn main() {
    let h: Box<HashMap<i32, i32>> = Box::new(HashMap::with_hasher(RandomState::default()));
    let _h2: Box<dyn G> = h as Box<dyn G>;
    println!("ok");
}
"#;

#[test]
fn run_mode_random_state_default_builds_hasher() {
    let dir = temp_dir("random-state-default");
    let src = fixture(&dir, "random_state_default.rs", RANDOM_STATE_DEFAULT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
}

// ----- HashMap / hashbrown raw-table execution (Lane HX) -----

const HASHMAP_BASIC_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let mut m: HashMap<i32, i32> = HashMap::new();
    m.insert(1, 2);
    println!("{}", m[&1]);
}
"#;

#[test]
fn run_mode_hashmap_insert_and_index() {
    let dir = temp_dir("hashmap-basic");
    let src = fixture(&dir, "hashmap_basic.rs", HASHMAP_BASIC_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2\n");
}

const HASHMAP_RESIZE_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let mut m: HashMap<i32, i32> = HashMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    println!("len {}", m.len());
    for i in 0..10 {
        assert_eq!(m[&i], i * 10);
    }
    println!("resize ok");
}
"#;

#[test]
fn run_mode_hashmap_resize_rehashes_entries() {
    let dir = temp_dir("hashmap-resize");
    let src = fixture(&dir, "hashmap_resize.rs", HASHMAP_RESIZE_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len 10\nresize ok\n");
}

const HASHMAP_STRING_KEYS_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let mut m: HashMap<String, String> = HashMap::new();
    for (k, v) in [("a", "1"), ("b", "2"), ("c", "3"), ("d", "4")] {
        m.insert(k.to_string(), v.to_string());
    }
    println!("len {}", m.len());
    println!("got {}", &m["c"]);
}
"#;

#[test]
fn run_mode_hashmap_string_keys_across_resize() {
    let dir = temp_dir("hashmap-string-keys");
    let src = fixture(&dir, "hashmap_string_keys.rs", HASHMAP_STRING_KEYS_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len 4\ngot 3\n");
}

const HASHMAP_COW_KEYS_SRC: &str = r#"
use std::borrow::Cow;
use std::collections::HashMap;
fn main() {
    let mut m: HashMap<Cow<str>, i32> = HashMap::new();
    m.insert(Cow::Borrowed("foo"), 42);
    assert_eq!(m.get(&Cow::Owned("foo".to_string())), Some(&42));
    assert_eq!(m.insert(Cow::Owned("foo".to_string()), 43), Some(42));
    println!("cow ok {}", m.len());
}
"#;

#[test]
fn run_mode_hashmap_cow_keys_borrowed_owned_agree() {
    let dir = temp_dir("hashmap-cow-keys");
    let src = fixture(&dir, "hashmap_cow_keys.rs", HASHMAP_COW_KEYS_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "cow ok 1\n");
}

const HASHMAP_ITER_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let mut m: HashMap<i32, i32> = HashMap::new();
    m.insert(1, 10);
    m.insert(2, 20);
    m.insert(3, 30);
    let mut sum = 0;
    for (k, v) in &m {
        sum += k + v;
    }
    assert_eq!(sum, 66);
    let mut it = m.iter();
    let mut seen = 0;
    for _ in it.by_ref() {
        seen += 1;
        break;
    }
    for _ in it {
        seen += 1;
    }
    assert_eq!(seen, 3);
    println!("iter ok");
}
"#;

#[test]
fn run_mode_hashmap_iter_and_by_ref_restart() {
    let dir = temp_dir("hashmap-iter");
    let src = fixture(&dir, "hashmap_iter.rs", HASHMAP_ITER_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "iter ok\n");
}

const HASHSET_ITER_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let mut s: HashSet<i32> = HashSet::new();
    s.insert(1);
    s.insert(2);
    let mut n = 0;
    for x in &s {
        n += x;
    }
    assert_eq!(n, 3);
    println!("set ok");
}
"#;

#[test]
fn run_mode_hashset_iter() {
    let dir = temp_dir("hashset-iter");
    let src = fixture(&dir, "hashset_iter.rs", HASHSET_ITER_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "set ok\n");
}

const HASHMAP_WITH_CAPACITY_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let mut m: HashMap<u8, u8> = HashMap::with_capacity(100);
    m.insert(7, 9);
    println!("{}", m[&7]);
}
"#;

#[test]
fn run_mode_hashmap_with_capacity() {
    let dir = temp_dir("hashmap-capacity");
    let src = fixture(&dir, "hashmap_capacity.rs", HASHMAP_WITH_CAPACITY_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "9\n");
}

// ----- HashSet / HashMap collect (FromIterator) execution (#350) -----
//
// `Iterator::collect` / `FromIterator::from_iter` into a hash
// collection cannot be served by the consumer builtin (it builds
// only the target shapes it models natively), so the collected
// instance bodies -- `with_hasher` + `extend` over the raw-table
// memory model -- execute instead. These tests pin that path for
// the modelled iterator sources (array / slice / range / vec),
// which previously failed with "collect into std::collections::
// HashSet<...> is not runtime-supported".

const HASHSET_COLLECT_ARRAY_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let s: HashSet<i32> = [1, 2, 2, 3].into_iter().collect();
    println!("len={} has2={} sum={}", s.len(), s.contains(&2), s.iter().sum::<i32>());
}
"#;

#[test]
fn run_mode_hashset_collect_from_array() {
    let dir = temp_dir("hashset-collect-array");
    let src = fixture(&dir, "hashset_collect_array.rs", HASHSET_COLLECT_ARRAY_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len=3 has2=true sum=6\n");
}

const HASHSET_COLLECT_RANGE_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let s: HashSet<u64> = (0..100).collect();
    println!("len={} has99={} sum={}", s.len(), s.contains(&99), s.iter().sum::<u64>());
}
"#;

#[test]
fn run_mode_hashset_collect_from_range_grows_table() {
    let dir = temp_dir("hashset-collect-range");
    let src = fixture(&dir, "hashset_collect_range.rs", HASHSET_COLLECT_RANGE_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "len=100 has99=true sum=4950\n"
    );
}

const HASHSET_COLLECT_VEC_STRING_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let v = vec!["x".to_string(), "y".to_string(), "x".to_string()];
    let s: HashSet<String> = v.into_iter().collect();
    println!("len={} hasy={}", s.len(), s.contains("y"));
}
"#;

#[test]
fn run_mode_hashset_collect_from_vec_strings() {
    let dir = temp_dir("hashset-collect-vec-string");
    let src = fixture(&dir, "hashset_collect_vec_string.rs", HASHSET_COLLECT_VEC_STRING_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len=2 hasy=true\n");
}

const HASHSET_COLLECT_COPIED_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let a = [1, 2, 3, 3];
    let s: HashSet<i32> = a.iter().copied().collect();
    println!("len={} sum={}", s.len(), s.iter().sum::<i32>());
}
"#;

#[test]
fn run_mode_hashset_collect_copied() {
    let dir = temp_dir("hashset-collect-copied");
    let src = fixture(&dir, "hashset_collect_copied.rs", HASHSET_COLLECT_COPIED_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len=3 sum=6\n");
}

const HASHSET_FROM_ITER_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let s: HashSet<i32> = HashSet::from_iter([7, 8, 8]);
    println!("len={} has7={}", s.len(), s.contains(&7));
}
"#;

#[test]
fn run_mode_hashset_from_iter_direct() {
    let dir = temp_dir("hashset-from-iter");
    let src = fixture(&dir, "hashset_from_iter.rs", HASHSET_FROM_ITER_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len=2 has7=true\n");
}

const HASHMAP_COLLECT_ARRAY_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let m: HashMap<&str, i32> = [("a", 1), ("b", 2), ("a", 3)].into_iter().collect();
    println!("len={} a={:?} b={:?}", m.len(), m.get("a"), m.get("b"));
}
"#;

#[test]
fn run_mode_hashmap_collect_from_array() {
    let dir = temp_dir("hashmap-collect-array");
    let src = fixture(&dir, "hashmap_collect_array.rs", HASHMAP_COLLECT_ARRAY_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "len=2 a=Some(3) b=Some(2)\n"
    );
}

const HASHMAP_COLLECT_VEC_PAIRS_SRC: &str = r#"
use std::collections::HashMap;
fn main() {
    let mut v = Vec::new();
    for i in 0..100u64 {
        v.push((i, i * 2));
    }
    let m: HashMap<u64, u64> = v.into_iter().collect();
    println!("len={} m77={:?}", m.len(), m.get(&77));
}
"#;

#[test]
fn run_mode_hashmap_collect_from_vec_pairs_grows_table() {
    let dir = temp_dir("hashmap-collect-vec-pairs");
    let src = fixture(&dir, "hashmap_collect_vec_pairs.rs", HASHMAP_COLLECT_VEC_PAIRS_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len=100 m77=Some(154)\n");
}

const HASHSET_RECOLLECT_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let s: HashSet<i32> = [4, 5, 6].into_iter().collect();
    let t: HashSet<i32> = s.into_iter().collect();
    println!("len={} sum={}", t.len(), t.iter().sum::<i32>());
}
"#;

#[test]
fn run_mode_hashset_recollect_from_own_into_iter() {
    let dir = temp_dir("hashset-recollect");
    let src = fixture(&dir, "hashset_recollect.rs", HASHSET_RECOLLECT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "len=3 sum=15\n");
}

const HASH_SET_COLLECT_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let mut s = HashSet::new();
    s.insert(3u32); s.insert(1); s.insert(2);
    let mut v: Vec<u32> = s.into_iter().collect();
    v.sort_unstable();
    println!("{:?}", v);
    let mut s2 = HashSet::new();
    s2.insert(10u32); s2.insert(20);
    println!("count {}", s2.into_iter().count());
}
"#;

#[test]
fn run_mode_hash_set_collect_into_vec() {
    // `collect::<Vec>()` over a hash-set iterator: the
    // nested specialization entry (`SpecFromIterNested`)
    // was pre-empted by the builtin for every iterator, and
    // the builtin's drain drives the modelled `next` state
    // machine, which cannot walk a raw table -- the collect
    // died on the first step even though the direct `next`
    // body chain worked. For a body-served iterator the
    // entry's collected body chain is the execution. The
    // outputs are native rustc 1.100.0's.
    let dir = temp_dir("hash-set-collect");
    let src = fixture(&dir, "hash_set_collect.rs", HASH_SET_COLLECT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "hash set collect must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[1, 2, 3]\ncount 2\n"
    );
}

const HASH_ITER_CONSUMERS_SRC: &str = r#"
use std::collections::{HashMap, HashSet};
fn main() {
    let s: HashSet<i32> = [1, 2, 3, 4].into_iter().collect();
    println!("all={}", s.iter().all(|x| *x > 0));
    println!("all2={}", s.iter().all(|x| *x > 2));
    println!("any={}", s.iter().any(|x| *x == 3));
    println!("any2={}", s.iter().any(|x| *x == 9));
    println!("find={:?}", s.iter().find(|x| **x == 3));
    println!("position_some={}", s.iter().position(|x| *x == 3).is_some());
    let mut it = s.iter();
    println!("nth_some={} rest={}", it.nth(1).is_some(), it.count());
    println!("count={} fold={}", s.iter().count(), s.iter().fold(0, |a, x| a + *x));
    let m: HashMap<i32, i32> = [(1, 10), (2, 20), (3, 30)].into_iter().collect();
    println!("mapall={}", m.iter().all(|(k, v)| *v == *k * 10));
    println!("mapany={}", m.iter().any(|(k, _)| *k == 2));
    println!("mapvalues={}", m.values().sum::<i32>());
}
"#;

#[test]
fn run_mode_hash_iter_consumers() {
    // The consumers that reach the iterator through
    // `try_fold` (`all` / `any` / `find` / `position`) and
    // `nth` over a hash-collection iterator: the builtin
    // consumers drive the modelled `next` state machine,
    // which cannot walk a raw table, so the collected
    // instance bodies are the execution -- the same rule the
    // older consumers (`count` / `fold`) already had. Every
    // printed value is iteration-order independent (a hash
    // table's order is not part of the contract).
    let dir = temp_dir("hash_iter_consumers");
    let src = fixture(&dir, "hash_iter_consumers.rs", HASH_ITER_CONSUMERS_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "try_fold / nth consumers over hash iterators must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "all=true\nall2=false\nany=true\nany2=false\nfind=Some(3)\nposition_some=true\nnth_some=true rest=2\ncount=4 fold=10\nmapall=true\nmapany=true\nmapvalues=60\n"
    );
}

const ADAPTER_OVER_HASH_COLLECT_SRC: &str = r#"
use std::collections::HashSet;
fn main() {
    let s: HashSet<i32> = [1, 2, 3, 4, 5].into_iter().collect();
    let mapped: Vec<i32> = s.iter().map(|x| *x + 1).collect();
    println!("mapcollect={}", mapped.iter().sum::<i32>());
    let filtered: Vec<i32> = s.iter().filter(|x| **x % 2 == 0).cloned().collect();
    println!("filtercollect={} {}", filtered.len(), filtered.iter().sum::<i32>());
    let cloned: Vec<i32> = s.iter().cloned().collect();
    println!("clonedcollect={}", cloned.len());
    let skipped: Vec<i32> = s.iter().skip(2).cloned().collect();
    println!("skipcollect={}", skipped.len());
    let taken: Vec<i32> = s.iter().take(2).cloned().collect();
    println!("takecollect={}", taken.len());
}
"#;

#[test]
fn run_mode_adapter_over_hash_iter_collect() {
    // Collecting an adapter over a hash iterator into a
    // `Vec`: the nested / in-place collect entries are
    // pre-empted by their builtin only for iterators the
    // state machine drains, and an adapter's step composes
    // its inner iterator's step, so an adapter over a
    // body-served iterator is itself body-served -- the
    // collected entry chain, stepping the adapter's own
    // collected `next` body, is the execution.
    let dir = temp_dir("adapter_hash_collect");
    let src = fixture(&dir, "adapter_hash_collect.rs", ADAPTER_OVER_HASH_COLLECT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "collect of adapters over a hash iterator must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "mapcollect=20\nfiltercollect=2 6\nclonedcollect=5\nskipcollect=3\ntakecollect=2\n"
    );
}

const HASH_MAP_DEBUG_SRC: &str = r#"
use std::collections::{HashMap, HashSet};
fn main() {
    let empty: HashMap<i32, i32> = HashMap::new();
    println!("empty {:?}", empty);
    let mut one: HashMap<i32, i32> = HashMap::new();
    one.insert(1, 10);
    println!("one {:?}", one);
    let mut m: HashMap<String, i32> = HashMap::new();
    m.insert("a".to_string(), 1);
    println!("strkey {:?}", m);
    let mut s: HashSet<i32> = HashSet::new();
    s.insert(7);
    println!("set {:?}", s);
    let mut v: HashMap<i32, Vec<i32>> = HashMap::new();
    v.insert(1, vec![1, 2]);
    println!("vecval {:?}", v);
    println!("pretty {:#?}", one);
    let d: HashMap<String, Vec<i32>> = HashMap::default();
    println!("default {:?}", d);
}
"#;

#[test]
fn run_mode_hash_map_debug_format() {
    // `{:?}` of a `HashMap` / `HashSet` is std's handwritten
    // `debug_map` / `debug_set` form (`{k: v, ...}` / `{a, ...}`),
    // not the derived form of the storage aggregate (`HashMap
    // { base: HashMap { hash_builder: ..., table: RawTable
    // { ... } } }`): the fmt engine composes it from the entries
    // the raw-table walk reads back. Single-element maps keep
    // the expected text exact (a multi-element hash map's entry
    // order is the table's bucket order, which std leaves to
    // the hasher). The empty map is the `{}` form, not an error
    // over the empty table's control-byte block.
    let dir = temp_dir("hashmapdebug");
    let src = fixture(&dir, "hashmapdebug.rs", HASH_MAP_DEBUG_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "formatting a HashMap with {{:?}} must terminate normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "empty {}\none {1: 10}\nstrkey {\"a\": 1}\nset {7}\nvecval {1: [1, 2]}\npretty {\n    1: 10,\n}\ndefault {}\n"
    );
}
const HASHSET_LARGE_CLONE_SRC: &str = r#"
use std::collections::HashSet;

fn main() {
    let mut s: HashSet<i32> = HashSet::new();
    for i in 0..1200 {
        s.insert(i);
    }
    let t = s.clone();
    println!("len={} sum={}", t.len(), t.iter().sum::<i32>());
    println!("has0={} has1199={} has1200={}", t.contains(&0), t.contains(&1199), t.contains(&1200));
    let mut b: Box<[i32]> = vec![0; 1200].into_boxed_slice();
    for i in 0..1200 {
        b[i] = (i * 2) as i32;
    }
    println!("boxed sum={}", b.iter().sum::<i32>());
}
"#;

#[test]
fn run_mode_hashset_large_clone_and_boxed_writes() {
    // Regression for #399: filling and copying a large hash
    // table writes single elements into a large buffer one by
    // one; the pointer-crossing probe on each projected write
    // must not re-read (clone) the whole buffer per element,
    // which made such programs cost superlinearly per step.
    // The clone and the element-by-element boxed-slice fill
    // exercise exactly that write shape and must stay correct.
    run_ok(
        "hashset-large-clone",
        HASHSET_LARGE_CLONE_SRC,
        "len=1200 sum=719400\nhas0=true has1199=true has1200=false\nboxed sum=1438800\n",
    );
}

const HASHMAP_OSSTRING_AGG_KEY_SRC: &str = r#"
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
fn hash_of(f: impl Fn(&mut DefaultHasher)) -> u64 {
    let mut h = DefaultHasher::new();
    f(&mut h);
    h.finish()
}
fn main() {
    // A real-aggregate OsString (with_capacity + push: the bytes sit
    // behind the buffer allocation) used as a HashMap key. The hash
    // reads through the as_os_str wrapper chain; the key's hash must
    // be the encoded-bytes hash and must agree with the from-form
    // key of the same bytes in both directions.
    let mut agg = OsString::with_capacity(16);
    agg.push("key");
    let from = OsString::from("key");
    let agg_hash = hash_of(|h| agg.hash(h));
    let from_hash = hash_of(|h| from.hash(h));
    let bytes_hash = hash_of(|h| "key".as_bytes().hash(h));
    assert_eq!(agg_hash, from_hash);
    assert_eq!(agg_hash, bytes_hash);
    let mut m: HashMap<OsString, i32> = HashMap::new();
    m.insert(agg.clone(), 7);
    assert_eq!(m.get(&agg), Some(&7));
    assert_eq!(m.get(&from), Some(&7));
    assert!(m.contains_key(&OsString::from("key")));
    let mut m2: HashMap<OsString, i32> = HashMap::new();
    m2.insert(from, 7);
    assert_eq!(m2.get(&agg), Some(&7));
    assert_eq!(m2.remove(&agg), Some(7));
    println!("osstring agg key ok");
}
"#;

#[test]
fn run_mode_hashmap_osstring_real_aggregate_key() {
    let dir = temp_dir("hashmap-osstring-agg-key");
    let src = fixture(
        &dir,
        "hashmap_osstring_agg_key.rs",
        HASHMAP_OSSTRING_AGG_KEY_SRC,
    );
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "osstring agg key ok\n"
    );
}

const OSSTRING_KEY_COLLECTIONS_SRC: &str = r#"
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
fn main() {
    let mut agg = OsString::with_capacity(16);
    agg.push("key");
    let mut b: BTreeMap<OsString, i32> = BTreeMap::new();
    b.insert(agg.clone(), 1);
    assert_eq!(b.get(&OsString::from("key")), Some(&1));
    let mut s: HashSet<OsString> = HashSet::new();
    s.insert(agg.clone());
    assert!(s.contains(&OsString::from("key")));
    let mut pb = PathBuf::from("/tmp");
    pb.push("key");
    let mut p: HashMap<PathBuf, i32> = HashMap::new();
    p.insert(pb, 5);
    assert_eq!(p.get(&PathBuf::from("/tmp/key")), Some(&5));
    // Non-UTF-8 bytes: hash and equality still agree across forms.
    let bytes: &[u8] = &[107, 0, 255, 121];
    let a2 = OsString::from_vec(bytes.to_vec());
    let f2 = OsString::from_vec(bytes.to_vec());
    let mut m: HashMap<OsString, i32> = HashMap::new();
    m.insert(a2, 11);
    assert_eq!(m.get(&f2), Some(&11));
    assert_eq!(m.keys().next().unwrap().as_encoded_bytes(), bytes);
    println!("osstring key collections ok");
}
"#;

#[test]
fn run_mode_osstring_key_collections_cross_form() {
    let dir = temp_dir("osstring-key-collections");
    let src = fixture(
        &dir,
        "osstring_key_collections.rs",
        OSSTRING_KEY_COLLECTIONS_SRC,
    );
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "osstring key collections ok\n"
    );
}

const HASHMAP_REHASH_SURVIVAL_SRC: &str = r#"
use std::collections::HashMap;

fn main() {
    // String keys across several growth rehashes.
    let mut m: HashMap<String, i32> = HashMap::new();
    for i in 0..40 {
        m.insert(format!("key-{:02}", i), i * 3 + 1);
    }
    assert_eq!(m.len(), 40);
    for i in 0..40 {
        let k = format!("key-{:02}", i);
        assert_eq!(m.get(&k), Some(&(i * 3 + 1)), "string key {}", i);
    }
    // i32 pair keys across several growth rehashes.
    let mut p: HashMap<(i32, i32), i32> = HashMap::new();
    for i in 0..40 {
        p.insert((i, i * 2), i + 100);
    }
    assert_eq!(p.len(), 40);
    for i in 0..40 {
        assert_eq!(p.get(&(i, i * 2)), Some(&(i + 100)), "pair key {}", i);
    }
    // Removal + reinsertion churn keeps the survivors.
    for i in (0..40).step_by(3) {
        m.remove(&format!("key-{:02}", i));
    }
    for i in (0..40).step_by(3) {
        m.insert(format!("key-{:02}", i), -i);
    }
    for i in 0..40 {
        let k = format!("key-{:02}", i);
        let want = if i % 3 == 0 { -i } else { i * 3 + 1 };
        assert_eq!(m.get(&k), Some(&want), "churned key {}", i);
    }
    let sum: i32 = m.values().sum();
    println!("rehash ok len={} sum={}", m.len(), sum);
}
"#;

#[test]
fn run_mode_hashmap_rehash_survives_growth_and_churn() {
    // Regression for the M1-4 rehash residue: a rehash
    // copies the bucket block through memory, and every
    // entry must survive it under any hash seed (the guest
    // was verified over repeated runs before landing).
    // String keys and i32-pair keys both cross several
    // growth rehashes, then a remove/reinsert churn.
    let dir = temp_dir("hashmap-rehash-survival");
    let src = fixture(&dir, "hashmap_rehash_survival.rs", HASHMAP_REHASH_SURVIVAL_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "rehash ok len=40 sum=1274\n"
    );
}

const HASHSET_STORED_KEY_SRC: &str = r#"
use std::collections::HashSet;

fn main() {
    // One set built line by line out of a text buffer, the
    // other collected from an iterator over literals: the two
    // construction paths the run-make recipes use.
    let text = "cfg(unix, values(none()))\ncfg(miri, values(none()))\ncfg(target_os, values(\"linux\"))\ncfg(target_arch, values(\"x86_64\"))\n";
    let mut found = HashSet::<String>::new();
    for l in text.lines() {
        found.insert(l.to_string());
    }
    let expected = ["cfg(unix, values(none()))", "cfg(miri, values(none()))"];
    let should_found =
        HashSet::<String>::from_iter(expected.iter().map(|s| s.to_string()));
    let diff: Vec<_> = should_found.difference(&found).collect();
    println!("diff={}", diff.len());
    let inter: Vec<_> = should_found.intersection(&found).collect();
    println!("inter={}", inter.len());
    let back: Vec<_> = found.difference(&should_found).collect();
    println!("back={}", back.len());
    let mut misses = 0;
    for elt in &found {
        if !found.contains(elt) {
            misses += 1;
        }
    }
    for elt in &should_found {
        if !found.contains(elt) {
            misses += 1;
        }
    }
    println!("stored-key misses={}", misses);
    let g = found.get("cfg(miri, values(none()))").unwrap();
    println!("get-probe={}", found.contains(g));
    let mut other = HashSet::<String>::new();
    other.insert("cfg(unix, values(none()))".to_string());
    let b = other.iter().next().unwrap();
    println!("cross-set any-eq={}", should_found.iter().any(|x| x == b));
    let a = should_found.iter().next().unwrap();
    println!("self eq={}", a == a);
}
"#;

#[test]
fn run_mode_hashset_difference_with_stored_keys() {
    // Regression for the M1-4 stored-key equality gap: a key
    // loaded out of a memory-resident table's storage (the
    // shape a `difference` / `intersection` iterator hands
    // the probe, an iterated element, a reference `get`
    // returns) did not compare equal to the same key stored
    // in another table, so set algebra over two independently
    // built sets reported every shared element as missing
    // (the failure `tests/run-make/print-check-cfg` showed).
    // Probing with stored keys must agree with probing with
    // fresh keys, in both directions.
    run_ok(
        "hashset-stored-key",
        HASHSET_STORED_KEY_SRC,
        "diff=0\ninter=2\nback=2\nstored-key misses=0\nget-probe=true\ncross-set any-eq=true\nself eq=true\n",
    );
}

const HASHMAP_STORED_KEY_SRC: &str = r#"
use std::collections::HashMap;

fn main() {
    let mut m1 = HashMap::<String, i32>::new();
    m1.insert("alpha".to_string(), 1);
    m1.insert("beta".to_string(), 2);
    let mut m2 = HashMap::<String, i32>::new();
    m2.insert("alpha".to_string(), 10);
    m2.insert("beta".to_string(), 20);
    let mut total = 0;
    for k in m1.keys() {
        total += m2.get(k).copied().unwrap_or(-1);
    }
    println!("string cross-map total={}", total);
    let mut n1 = HashMap::<Vec<u8>, i32>::new();
    n1.insert(vec![9u8, 9], 1);
    n1.insert(vec![7u8], 2);
    let mut n2 = HashMap::<Vec<u8>, i32>::new();
    n2.insert(vec![9u8, 9], 100);
    n2.insert(vec![7u8], 200);
    let mut vtotal = 0;
    for k in n1.keys() {
        vtotal += n2.get(k).copied().unwrap_or(-1);
    }
    println!("vec cross-map total={}", vtotal);
}
"#;

#[test]
fn run_mode_hashmap_get_with_stored_keys() {
    // The same stored-key gap from the map side: a key
    // iterated out of one map's storage must find its entry
    // in another map, for `String` keys (whose stored form
    // is the real aggregate around its buffer) and for
    // `Vec<u8>` keys (whose stored form is the real
    // aggregate itself, buffer pointer included).
    run_ok(
        "hashmap-stored-key",
        HASHMAP_STORED_KEY_SRC,
        "string cross-map total=30\nvec cross-map total=300\n",
    );
}

// An element of a hash table's bucket block is addressed by
// the byte displacement of its bucket, and the drop of one of
// its fields composes that displacement with the field step.
// Bucket 0 sits at displacement 0, where the projection used
// to read the whole block instead of the element at it: the
// field step after the zero displacement then read the
// element itself (the whole pair) where the element's first
// field was meant, and the field's drop plan -- one field,
// for the Rc-carrying key -- met the two-element pair value
// and stopped the drop (or, one plan node later, met the key
// where its Rc handle was meant). The shape is what stopped
// tests/run-make/weird-output-filenames intermittently: the
// regex-automata cache's HashMap pair only lands in bucket 0
// on some hash seeds. Here every key hashes to 0, so the
// first element inserted occupies bucket 0 deterministically
// and the rest probe forward from it; growing the table past
// a hundred elements puts it in the layout class whose
// bucket 0 is at displacement 0. The printed count proves
// every destructor ran -- a drop silently skipped would
// print less, and a drop that stops prints nothing.
const HASHMAP_BUCKET_ZERO_DROP_SRC: &str = r#"
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

static DROPS: AtomicUsize = AtomicUsize::new(0);

#[derive(PartialEq, Eq)]
struct Key {
    rc: Rc<Vec<u8>>,
    tag: u32,
}

impl std::hash::Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.tag);
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Id(u32);

#[derive(Default)]
struct ConstHasher(u64);

impl Hasher for ConstHasher {
    fn write(&mut self, _bytes: &[u8]) {}
    fn write_u32(&mut self, _n: u32) {}
    fn write_u64(&mut self, _n: u64) {}
    fn write_usize(&mut self, _n: usize) {}
    fn finish(&self) -> u64 {
        0
    }
}

fn main() {
    let mut map: HashMap<Key, Id, BuildHasherDefault<ConstHasher>> =
        HashMap::default();
    for i in 0..200u32 {
        map.insert(Key { rc: Rc::new(vec![i as u8; 4]), tag: i }, Id(i));
    }
    map.clear();
    println!("drops={}", DROPS.load(Ordering::SeqCst));
}
"#;

#[test]
fn run_mode_hashmap_bucket_zero_element_drop() {
    run_ok(
        "hashmap-bucket-zero-drop",
        HASHMAP_BUCKET_ZERO_DROP_SRC,
        "drops=200\n",
    );
}

// The control for the bucket-zero drop above: a stored value
// that genuinely disagrees with its drop plan's field count
// must still stop, not run. A two-element tuple is written
// over a one-field struct's allocation and the place is then
// dropped as the struct; the drop glue reads the pair where
// the struct's plan expects its single field's shape, and the
// run ends in an explicit drop-glue error (exit 2).
const DROP_PLAN_VALUE_MISMATCH_SRC: &str = r#"
use std::rc::Rc;

struct One {
    rc: Rc<Vec<u8>>,
}

#[derive(Clone, Copy)]
struct Id(u32);

fn main() {
    let b = Box::new(One { rc: Rc::new(vec![1, 2, 3]) });
    let p = Box::into_raw(b) as *mut (One, Id);
    unsafe {
        std::ptr::write(p, (One { rc: Rc::new(vec![4, 5, 6]) }, Id(7)));
        std::ptr::drop_in_place(p as *mut One);
    }
    println!("done");
}
"#;

#[test]
fn run_mode_drop_plan_value_mismatch_still_stops() {
    let dir = temp_dir("drop-plan-value-mismatch");
    let src_path = fixture(&dir, "case.rs", DROP_PLAN_VALUE_MISMATCH_SRC);
    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "a genuinely mismatched drop must stop; stderr={stderr}"
    );
    assert!(
        stderr.contains("drop glue"),
        "the stop must be the drop glue's explicit error; stderr={stderr}"
    );
}
