//! Run-mode tests for the range `contains` builtin: the
//! `std::ops` range types' `contains` methods, whose concrete
//! bodies are not always collected (for `f16` the call reaches
//! the interpreter in generic form with no converted body).

use super::run_ok;

const RANGE_CONTAINS_SRC: &str = r#"
fn main() {
    // RangeToInclusive (`..=X`): the target family.
    assert!((..=u8::MIN).contains(&u8::MIN));
    assert!((..=5u8).contains(&5));
    assert!(!(..=5u8).contains(&6));
    assert!((..=0i16).contains(&i16::MIN));
    assert!((..=-5i16).contains(&-5));
    assert!(!(..=-5i16).contains(&-4));
    assert!((..='a').contains(&'\u{0}'));
    assert!((..='a').contains(&'a'));
    assert!(!(..='a').contains(&'b'));
    assert!((..=1.0f32).contains(&f32::NEG_INFINITY));
    assert!((..=1.5f32).contains(&1.5f32));
    assert!(!(..=-1.5f32).contains(&1.6f32));
    assert!(!(..=f32::NAN).contains(&0.5f32));
    assert!(!(..=1.0f32).contains(&f32::NAN));
    assert!((..=1.0f64).contains(&f64::NEG_INFINITY));
    assert!((..=1.5f64).contains(&1.5f64));
    assert!(!(..=-1.5f64).contains(&1.6f64));
    // RangeTo (`..X`).
    assert!((..5u8).contains(&0));
    assert!(!(..5u8).contains(&5));
    assert!((..-5i16).contains(&-6));
    assert!(!(..-5i16).contains(&-5));
    assert!((..'b').contains(&'a'));
    assert!(!(..'a').contains(&'a'));
    assert!((..1.0f64).contains(&f64::NEG_INFINITY));
    assert!(!(..1.5f64).contains(&1.5f64));
    // RangeFrom (`X..`).
    assert!((5u8..).contains(&u8::MAX));
    assert!(! (5u8..).contains(&4));
    assert!((5u8..).contains(&5));
    assert!((-4i16..).contains(&-4));
    assert!(!(-4i16..).contains(&-5));
    assert!(('a'..).contains(&'b'));
    assert!(!('b'..).contains(&'a'));
    assert!((1.0f64..).contains(&f64::INFINITY));
    assert!(!(1.0f64..).contains(&f64::NAN));
    // Range (`X..Y`) and RangeInclusive (`X..=Y`).
    assert!((3u8..5u8).contains(&4));
    assert!(!(3u8..5u8).contains(&5));
    assert!(!(3u8..5u8).contains(&2));
    assert!((3u8..=5u8).contains(&5));
    assert!(!(3u8..=5u8).contains(&6));
    assert!((0.0f64..=1.0).contains(&1.0));
    assert!(!(0.0f64..=f64::NAN).contains(&0.0));
    // An exhausted inclusive range contains nothing.
    let mut r = 3u8..=5u8;
    assert!(r.contains(&3) && r.contains(&5));
    for _ in r.by_ref() {}
    assert!(!r.contains(&3) && !r.contains(&5));
    println!("ok");
}
"#;

#[test]
fn run_mode_range_contains_matches_bounds_semantics() {
    run_ok("range-contains", RANGE_CONTAINS_SRC, "ok\n");
}

const RANGE_CONTAINS_F16_SRC: &str = r#"#![feature(f16)]
fn main() {
    assert!((..=1.0f16).contains(&f16::NEG_INFINITY));
    assert!((..=1.5f16).contains(&1.5f16));
    assert!(!(..=-1.5f16).contains(&1.6f16));
    assert!((..1.0f16).contains(&f16::NEG_INFINITY));
    assert!(!(..1.5f16).contains(&1.5f16));
    assert!((1.0f16..).contains(&f16::INFINITY));
    assert!(!(1.0f16..).contains(&(1.0f16 - f16::EPSILON)));
    println!("ok");
}
"#;

#[test]
fn run_mode_range_contains_f16_generic_call() {
    // The shape that reached the interpreter as
    // `std::ops::RangeToInclusive::<Idx>::contains` with no
    // converted body (the f16 sections of
    // half-open-range-pats-semantics).
    run_ok("range-contains-f16", RANGE_CONTAINS_F16_SRC, "ok\n");
}

const RANGE_CONTAINS_F128_SRC: &str = r#"#![feature(f128)]
fn main() {
    assert!((..=1.0f128).contains(&f128::NEG_INFINITY));
    assert!((..=1.5f128).contains(&1.5f128));
    assert!(!(..=-1.5f128).contains(&1.6f128));
    assert!(!(..=f128::NAN).contains(&0.5f128));
    println!("ok");
}
"#;

#[test]
fn run_mode_range_contains_f128() {
    run_ok("range-contains-f128", RANGE_CONTAINS_F128_SRC, "ok\n");
}
