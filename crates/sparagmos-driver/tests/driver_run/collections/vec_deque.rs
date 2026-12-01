// VecDeque tests.



const VEC_DEQUE_ITER_CONSUMERS_SRC: &str = r#"
use std::collections::VecDeque;
fn main() {
    let mut d = VecDeque::new();
    d.push_back(1); d.push_back(2); d.push_back(3);
    println!("count {}", d.iter().count());
    let v: Vec<&i32> = d.iter().collect();
    println!("collect {:?}", v);
    let mut seen = 0;
    let n = d.iter().fold(0, |a, x| { seen += 1; a + x });
    println!("fold {} {}", n, seen);
    let mut w = VecDeque::new();
    for i in 1..=6 { w.push_back(i); }
    for _ in 0..4 { w.pop_front(); }
    w.push_back(7); w.push_back(8);
    println!("wrapped {}", w.iter().count());
    let mut seen2 = 0;
    let s = w.iter().fold(0, |a, x| { seen2 += 1; a + x });
    println!("wrapped fold {} {}", s, seen2);
    let wv: Vec<&i32> = w.iter().collect();
    println!("wrapped collect {:?}", wv);
}
"#;

#[test]
fn run_mode_vec_deque_iter_consumers() {
    // `vec_deque::Iter`'s own `fold` / `try_fold` bodies
    // forward to the two inner slice iterators with `&mut f`:
    // the modelled consumer receives a reference to the
    // closure as its callable operand and must call through
    // it (the blanket `FnMut` impl for `&mut F`), with the
    // closure's capture mutations persisting across both
    // inner folds and back to the caller. The wrapped deque
    // exercises both slice halves.
    let dir = temp_dir("vecdequeiterconsumers");
    let src = fixture(&dir, "vecdequeiterconsumers.rs", VEC_DEQUE_ITER_CONSUMERS_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "VecDeque iterator consumers must terminate normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "count 3\ncollect [1, 2, 3]\nfold 6 3\nwrapped 4\nwrapped fold 26 4\nwrapped collect [5, 6, 7, 8]\n"
    );
}

const VEC_DEQUE_INTO_ITER_FOLD_SRC: &str = r#"
use std::collections::VecDeque;
fn main() {
    let mut d: VecDeque<i32> = VecDeque::new();
    d.push_back(1); d.push_back(2); d.push_back(3);
    println!("fold {}", d.into_iter().fold(0, |a, b| a + b));
    let mut d: VecDeque<i32> = VecDeque::new();
    for i in 0..6 { d.push_back(i); }
    d.pop_front(); d.pop_front();
    d.push_back(6); d.push_back(7); d.push_back(8); d.push_back(9);
    println!("wrapped {}", d.into_iter().fold(0, |a, b| a + b));
    let mut d: VecDeque<i32> = VecDeque::new();
    d.push_back(1); d.push_back(2); d.push_back(3);
    println!("try_fold {:?}", d.into_iter().try_fold(0, |a, b| Some(a + b)));
    let mut d: VecDeque<i32> = VecDeque::new();
    d.push_back(1); d.push_back(2); d.push_back(3);
    let v: Vec<i32> = d.into_iter().collect();
    println!("collect {:?}", v);
    let mut d: VecDeque<String> = VecDeque::new();
    d.push_back("a".to_string()); d.push_back("b".to_string()); d.push_back("c".to_string());
    println!("strings {}", d.into_iter().fold(String::new(), |mut a, b| { a.push_str(&b); a }));
}
"#;

#[test]
fn run_mode_vecdeque_into_iter_fold() {
    // `IntoIter::fold` wraps the fold closure in a
    // `Result`-returning closure and forwards it through the
    // slice iterators' `Map` adapter: the wrapper closure is
    // called through a `&mut` stored in the adapter closure's
    // own capture field, so the `FnMut` receiver chain carries
    // an extra reference indirection. The environment
    // reference the wrapper body is entered with must denote
    // the wrapper closure itself, not the capture field
    // holding the reference to it - entered through the field,
    // the body's first capture read yields the stored `&mut`
    // (a reference to the wrapper closure), the call recurses
    // into the wrapper, and its `Result` return lands in the
    // inner call's integer destination.
    let dir = temp_dir("vecdequeintoiterfold");
    let src = fixture(&dir, "vecdequeintoiterfold.rs", VEC_DEQUE_INTO_ITER_FOLD_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "VecDeque into_iter fold consumers must terminate normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fold 6\nwrapped 44\ntry_fold Some(6)\ncollect [1, 2, 3]\nstrings abc\n"
    );
}

const VEC_DEQUE_DRAIN_NEXT_SRC: &str = r#"
use std::collections::VecDeque;
fn main() {
    let mut d: VecDeque<i32> = VecDeque::new();
    d.push_back(1); d.push_back(2); d.push_back(3); d.push_back(4);
    let mut sum = 0;
    for x in d.drain(1..3) { sum += x; println!("drained {x}"); }
    println!("sum={sum} len={} front={:?}", d.len(), d.front());
    let v: Vec<i32> = d.drain(..).collect();
    println!("v={v:?} len={}", d.len());
    let mut d: VecDeque<i32> = (0..6).collect();
    let mut it = d.drain(..);
    println!("next={:?}", it.next());
    println!("next_back={:?}", it.next_back());
    println!("next={:?}", it.next());
    drop(it);
    println!("len={}", d.len());
    let mut s: VecDeque<String> = VecDeque::new();
    s.push_back("a".to_string()); s.push_back("b".to_string());
    s.push_back("c".to_string()); s.push_back("d".to_string());
    let mut joined = String::new();
    for x in s.drain(1..3) { joined.push_str(&x); }
    println!("joined={joined} rest={s:?}");
    let n = s.drain(..).count();
    println!("n={n} len={}", s.len());
    let mut e: VecDeque<i32> = VecDeque::new();
    println!("empty={:?}", e.drain(..).next());
    e.push_back(9);
    let r = e.drain(0..0).next();
    println!("emptyrange={r:?} len={} front={:?}", e.len(), e.front());
}
"#;

#[test]
fn run_mode_vecdeque_drain_next() {
    // `Iterator::next` / `next_back` for `vec_deque::Drain`:
    // the drain state is the real layout `[deque, drain_len,
    // idx, tail_len, remaining, marker]` over a `NonNull` back
    // to the source deque, and a step reads the element at the
    // wrapped physical slot of the deque's ring buffer. Before
    // the step was modelled, any guest code iterating a
    // VecDeque drain stopped with "Iterator::next for
    // std::collections::vec_deque::Drain<...> is not
    // runtime-supported". The expected values are native output.
    let dir = temp_dir("vecdeque-drain-next");
    let src = fixture(&dir, "vecdeque_drain_next.rs", VEC_DEQUE_DRAIN_NEXT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "VecDeque drain iteration must terminate normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "drained 2\ndrained 3\nsum=5 len=2 front=Some(1)\nv=[1, 4] len=0\nnext=Some(0)\nnext_back=Some(5)\nnext=Some(1)\nlen=0\njoined=bc rest=[\"a\", \"d\"]\nn=2 len=0\nempty=None\nemptyrange=None len=1 front=Some(9)\n"
    );
}

const VEC_DEQUE_DRAIN_WRAPPED_SRC: &str = r#"
use std::collections::VecDeque;
fn main() {
    let mut d: VecDeque<i32> = VecDeque::with_capacity(8);
    for i in 0..6 { d.push_back(i); }
    for _ in 0..4 { d.pop_front(); }
    for i in 6..11 { d.push_back(i); }
    println!("before={d:?}");
    let got: Vec<i32> = d.drain(2..5).collect();
    println!("got={got:?} after={d:?} len={}", d.len());
    let mut it = d.drain(..);
    println!("hint={:?} len={}", it.size_hint(), it.len());
    println!("back={:?}", it.next_back());
    println!("hint={:?}", it.size_hint());
    println!("front={:?} front={:?} back={:?} none={:?}", it.next(), it.next(), it.next_back(), it.next());
    drop(it);
    println!("final len={}", d.len());
    let mut d: VecDeque<i32> = (1..=6).collect();
    let doubled: Vec<i32> = d.drain(1..5).map(|x| x * 2).collect();
    println!("doubled={doubled:?} rest={d:?}");
    let mut d2: VecDeque<i32> = (1..=5).collect();
    let rev: Vec<i32> = d2.drain(..).rev().collect();
    println!("rev={rev:?}");
    let mut d3: VecDeque<i32> = (1..=10).collect();
    let s: i32 = d3.drain(..).filter(|x| x % 2 == 0).sum();
    println!("s={s}");
    let mut d4: VecDeque<i32> = (1..=4).collect();
    let mut total = 0;
    d4.drain(2..).for_each(|x| total += x);
    println!("total={total} rest={d4:?}");
}
"#;

#[test]
fn run_mode_vecdeque_drain_wrapped_and_adapters() {
    // The same drain step over a ring buffer whose head has
    // wrapped (the physical slot is `(head + logical) % cap`,
    // not the logical index), and through the adapter
    // consumers (`Map`, `Rev`, `Filter`/`sum`, `for_each`)
    // that drive the modelled step. The expected values are
    // native output.
    let dir = temp_dir("vecdeque-drain-wrapped");
    let src = fixture(
        &dir,
        "vecdeque_drain_wrapped.rs",
        VEC_DEQUE_DRAIN_WRAPPED_SRC,
    );
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "VecDeque drain over a wrapped buffer must terminate normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "before=[4, 5, 6, 7, 8, 9, 10]\ngot=[6, 7, 8] after=[4, 5, 9, 10] len=4\nhint=(4, Some(4)) len=4\nback=Some(10)\nhint=(3, Some(3))\nfront=Some(4) front=Some(5) back=Some(9) none=None\nfinal len=0\ndoubled=[4, 6, 8, 10] rest=[1, 6]\nrev=[5, 4, 3, 2, 1]\ns=30\ntotal=7 rest=[1, 2]\n"
    );
}

const VECDEQUE_WRAPPED_DEBUG_SRC: &str = r#"
use std::collections::VecDeque;

fn main() {
    let mut d: VecDeque<i32> = VecDeque::new();
    for i in 0..24 {
        d.push_back(i);
    }
    for _ in 0..10 {
        d.pop_front();
    }
    for i in 24..40 {
        d.push_back(i);
    }
    println!("{:?}", d);
    println!("len={} front={:?} back={:?}", d.len(), d.front(), d.back());
}
"#;

#[test]
fn run_mode_vecdeque_wrapped_debug_list() {
    // Regression for the M1-4 VecDeque facet: the Debug
    // list format loads the ring buffer whole through
    // memory; a buffer that has wrapped (head displaced)
    // and grown must still print in ring order.
    let dir = temp_dir("vecdeque-wrapped-debug");
    let src = fixture(&dir, "vecdeque_wrapped_debug.rs", VECDEQUE_WRAPPED_DEBUG_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39]\nlen=30 front=Some(10) back=Some(39)\n"
    );
}

const VECDEQUE_INSERT_WRAPPED_GROWTH_SRC: &str = r#"
use std::collections::VecDeque;
fn main() {
    let mut d = VecDeque::from(vec![0]);
    d.insert(0, 30);
    d.insert(1, 31);
    d.push_back(98);
    d.push_back(99);
    let v: Vec<i32> = d.iter().copied().collect();
    assert_eq!(v, vec![30, 31, 0, 98, 99]);
    let mut a = VecDeque::from(vec![]);
    a.append(&mut d);
    assert_eq!(a, VecDeque::from(vec![30, 31, 0, 98, 99]));
    println!("insert wrapped growth ok {:?}", a);
}
"#;

#[test]
fn run_mode_vecdeque_insert_wrapped_growth() {
    // Regression for the M1-4 round-3 facet: a deque built
    // from a Vec and wrapped by head inserts reaches
    // len == cap with its head displaced; the growth that
    // follows reallocates the ring and copies its head
    // segment within the buffer, starting from the head
    // element's pointer -- a bare element index over the
    // buffer block, whose recorded denomination is its
    // element width, not a type. The sequence continuation
    // of that copy priced the index as a byte slot (the
    // block has no type on record), landing the second
    // element in the spare capacity and failing the copy
    // as an uninitialised read. The append that follows
    // exercises the same continuation through `copy_slice`.
    let dir = temp_dir("vecdeque-insert-wrapped-growth");
    let src = fixture(
        &dir,
        "vecdeque_insert_wrapped_growth.rs",
        VECDEQUE_INSERT_WRAPPED_GROWTH_SRC,
    );
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "insert wrapped growth ok [30, 31, 0, 98, 99]\n"
    );
}
