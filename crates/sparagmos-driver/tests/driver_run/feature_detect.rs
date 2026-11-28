use super::run_ok;

// ----- runtime CPU-feature detection (`std_detect`) -----
//
// `is_x86_feature_detected!` expands to `cache::test(bit)`,
// whose collected body bottoms out in
// `std_detect::detect::cache::detect_and_initialize` — a
// `#[cold]`, non-`#[inline]` function with no Stable MIR
// body. The interpreter models it by detecting the host
// CPU's features itself (`builtins::feature_detect`), so a
// feature-gated guest path runs exactly when the native
// program's would.

const ISSUE_79865_SRC: &str = r#"
use std::arch::x86_64::*;
fn main() {
    if is_x86_feature_detected!("avx") {
        let res: [f64; 4] = unsafe { std::mem::transmute::<_, _>(first()) };
        assert_eq!(res, [22.0, 44.0, 66.0, 88.0]);
    }
    println!("issue-79865 done");
}
#[target_feature(enable = "avx")]
unsafe fn first() -> __m256d {
    second()
}
unsafe fn second() -> __m256d {
    let v0 = _mm256_setr_pd(1.0, 2.0, 3.0, 4.0);
    let v1 = _mm256_setr_pd(10.0, 20.0, 30.0, 40.0);
    let (add, _) = add_sub(v0, v1);
    let (add, _) = add_sub(add, add);
    add
}
#[inline(never)]
unsafe fn add_sub(v1: __m256d, v0: __m256d) -> (__m256d, __m256d) {
    let add = _mm256_add_pd(v0, v1);
    let sub = _mm256_sub_pd(v0, v1);
    (add, sub)
}
"#;

#[test]
fn run_mode_issue_79865_feature_gated_avx_code_runs() {
    run_ok(
        "issue-79865-feature-detect",
        ISSUE_79865_SRC,
        "issue-79865 done\n",
    );
}

const FEATURE_REPORT_SRC: &str = r#"
fn main() {
    println!(
        "avx={} avx2={} sse4.1={} sse4.2={} popcnt={} aes={} pclmulqdq={} bmi1={} bmi2={} fma={} f16c={} rdrand={} rdseed={} movbe={} sse4a={} xsave={}",
        is_x86_feature_detected!("avx"),
        is_x86_feature_detected!("avx2"),
        is_x86_feature_detected!("sse4.1"),
        is_x86_feature_detected!("sse4.2"),
        is_x86_feature_detected!("popcnt"),
        is_x86_feature_detected!("aes"),
        is_x86_feature_detected!("pclmulqdq"),
        is_x86_feature_detected!("bmi1"),
        is_x86_feature_detected!("bmi2"),
        is_x86_feature_detected!("fma"),
        is_x86_feature_detected!("f16c"),
        is_x86_feature_detected!("rdrand"),
        is_x86_feature_detected!("rdseed"),
        is_x86_feature_detected!("movbe"),
        is_x86_feature_detected!("sse4a"),
        is_x86_feature_detected!("xsave"),
    );
    // A second probe in the same run: the cache is still
    // uninitialised in the model, so this detects again and
    // must answer consistently.
    assert_eq!(
        is_x86_feature_detected!("avx"),
        is_x86_feature_detected!("avx")
    );
}
"#;

#[test]
fn run_mode_feature_detect_reports_host_features() {
    // The expected report is the test host's own detection:
    // the guest runs in-process on the same CPU.
    let expected = format!(
        "avx={} avx2={} sse4.1={} sse4.2={} popcnt={} aes={} pclmulqdq={} bmi1={} bmi2={} fma={} f16c={} rdrand={} rdseed={} movbe={} sse4a={} xsave={}\n",
        is_x86_feature_detected!("avx"),
        is_x86_feature_detected!("avx2"),
        is_x86_feature_detected!("sse4.1"),
        is_x86_feature_detected!("sse4.2"),
        is_x86_feature_detected!("popcnt"),
        is_x86_feature_detected!("aes"),
        is_x86_feature_detected!("pclmulqdq"),
        is_x86_feature_detected!("bmi1"),
        is_x86_feature_detected!("bmi2"),
        is_x86_feature_detected!("fma"),
        is_x86_feature_detected!("f16c"),
        is_x86_feature_detected!("rdrand"),
        is_x86_feature_detected!("rdseed"),
        is_x86_feature_detected!("movbe"),
        is_x86_feature_detected!("sse4a"),
        is_x86_feature_detected!("xsave"),
    );
    run_ok("feature-detect-report", FEATURE_REPORT_SRC, &expected);
}
