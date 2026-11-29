//! R1 census (migration phase 1, issue #1162, design risk
//! R1): observational counters over the LEGACY model's
//! allocation entry points, recording how sparse the passing
//! set really is — the maximum allocation extent requested
//! vs. the extent the model actually materialises. The
//! substrate choice for the byte memory model (a lazy-commit
//! region allocator vs. the host allocator) rests on this
//! evidence, and the counters exist to gather it over the
//! exec subset before M1-4.
//!
//! The counters are observational only: noting a value never
//! changes any execution behaviour. They live in a
//! process-global snapshot because a driver process runs one
//! guest program; the driver prints the snapshot to stderr at
//! the end of a run when the `SPARAGMOS_CENSUS` environment
//! variable is set.
//!
//! Instrumentation sits at allocation entry points only:
//!
//! - the `__rust_alloc` / `__rust_alloc_zeroed` /
//!   `__rust_realloc` builtin arms (requested bytes);
//! - `vec_with_len` / `vec_grow_storage`, where a `SparseVec`
//!   is created or grown (declared length, capacity, and the
//!   materialised element count — the elements the model
//!   actually holds, i.e. the touched extent at creation and
//!   growth points);
//! - the `Rvalue::Repeat` evaluation (declared repeat count).
//!
//! Per-element touched-offset tracking would need a hook in
//! every index projection of the legacy model; that was
//! judged too invasive for an observational census, so the
//! materialised element count at the entry points above is
//! the touched-extent proxy. See the M1-1 PR body.

use std::sync::{Mutex, OnceLock};

/// A point-in-time reading of the census counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CensusSnapshot {
    /// Maximum size requested of `__rust_alloc` /
    /// `__rust_alloc_zeroed` / `__rust_realloc`, in bytes.
    pub max_alloc_request_bytes: u128,
    /// Maximum declared length of a `SparseVec`, in elements.
    pub max_sparse_len: u128,
    /// Maximum capacity of a `SparseVec`, in elements.
    pub max_sparse_cap: u128,
    /// Maximum materialised element count of a `SparseVec`:
    /// the elements the model actually held.
    pub max_sparse_materialised: u128,
    /// Maximum declared count of a `Repeated` value.
    pub max_repeated_len: u128,
}

fn census() -> &'static Mutex<CensusSnapshot> {
    static CENSUS: OnceLock<Mutex<CensusSnapshot>> = OnceLock::new();
    CENSUS.get_or_init(|| Mutex::new(CensusSnapshot::default()))
}

/// Note a `__rust_alloc`-family request of `size` bytes.
pub(crate) fn note_alloc_request(size: u128) {
    let mut snap = census().lock().unwrap();
    if size > snap.max_alloc_request_bytes {
        snap.max_alloc_request_bytes = size;
    }
}

/// Note a `SparseVec` state: declared length, capacity, and
/// materialised element count, all in elements.
pub(crate) fn note_sparse(len: u128, cap: u128, materialised: u128) {
    let mut snap = census().lock().unwrap();
    if len > snap.max_sparse_len {
        snap.max_sparse_len = len;
    }
    if cap > snap.max_sparse_cap {
        snap.max_sparse_cap = cap;
    }
    if materialised > snap.max_sparse_materialised {
        snap.max_sparse_materialised = materialised;
    }
}

/// Note a `Repeated` value of `len` elements.
pub(crate) fn note_repeated(len: u128) {
    let mut snap = census().lock().unwrap();
    if len > snap.max_repeated_len {
        snap.max_repeated_len = len;
    }
}

/// The current census counters.
pub fn census_snapshot() -> CensusSnapshot {
    *census().lock().unwrap()
}

/// Print the census to stderr when the `SPARAGMOS_CENSUS`
/// environment variable is set; a no-op otherwise. The
/// driver calls this at the end of a run.
pub fn print_census_report_if_enabled() {
    if std::env::var_os("SPARAGMOS_CENSUS").is_none() {
        return;
    }
    let s = census_snapshot();
    eprintln!(
        "sparagmos census (R1, legacy model): max __rust_alloc request {} bytes; \
         max SparseVec len {} cap {} materialised {}; max Repeated len {}",
        s.max_alloc_request_bytes,
        s.max_sparse_len,
        s.max_sparse_cap,
        s.max_sparse_materialised,
        s.max_repeated_len,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_take_maxima() {
        // The counters are process-global and other tests in
        // this process may note larger values; assert the
        // maxima only move up from a fresh reading.
        let before = census_snapshot();
        note_alloc_request(12345);
        note_sparse(10, 20, 3);
        note_repeated(7);
        let after = census_snapshot();
        assert!(after.max_alloc_request_bytes >= before.max_alloc_request_bytes.max(12345));
        assert!(after.max_sparse_len >= before.max_sparse_len.max(10));
        assert!(after.max_sparse_cap >= before.max_sparse_cap.max(20));
        assert!(after.max_sparse_materialised >= before.max_sparse_materialised.max(3));
        assert!(after.max_repeated_len >= before.max_repeated_len.max(7));
    }
}
