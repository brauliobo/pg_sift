//! Thin C-ABI shim for zone clustering math (`sift_col_am::cluster`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

pub use sift_col_am::cluster::SiftClusterZone;
use sift_col_am::cluster::{ClusterVerdict, compute_leaf_clustering};

use crate::guard::opt_slice_mut;

use super::col_abi::SiftColDef;

/// Output clustering summary (`src/col/cluster.h` `SiftLeafClust`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftLeafClust {
    pub n: i64,
    pub useful_pct: f64,
    pub point: f64,
    pub range: f64,
    pub ideal: f64,
    pub depth: f64,
    pub corr: f64,
    pub has_range: bool,
    pub has_corr: bool,
    pub verdict: *const c_char,
}

unsafe extern "C" {
    fn sift_flip7_col_emit_cluster_row(
        rsi: *mut c_void,
        index: *mut c_void,
        c: c_int,
        def: *const SiftColDef,
        units: i64,
        lc: *const SiftLeafClust,
        scored: bool,
    );
}

/// Computes zone clustering metrics over `za[0..n]` plus `nbad` unzoned units.
/// Sorts `za` in place by `.order`.
///
/// # Safety
/// `o` must be a valid writable `SiftLeafClust`; when `n > 0`, `za` must hold `n` writable elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_clustering(
    za: *mut SiftClusterZone,
    n: i64,
    nbad: i64,
    width: f64,
    o: *mut SiftLeafClust,
) {
    // SAFETY: caller guarantees `o` is writable and `za` holds `n.max(0)` writable elements.
    let (Some(out), zones) = (unsafe { o.as_mut() }, unsafe {
        opt_slice_mut(za, n.max(0) as usize)
    }) else {
        return;
    };
    let s = compute_leaf_clustering(zones, n, nbad, width);
    *out = SiftLeafClust {
        n: s.n,
        useful_pct: s.useful_pct,
        point: s.point,
        range: s.range,
        ideal: s.ideal,
        depth: s.depth,
        corr: s.corr,
        has_range: s.has_range,
        has_corr: s.has_corr,
        verdict: match s.verdict {
            ClusterVerdict::None => ptr::null(),
            ClusterVerdict::Clustered => c"clustered".as_ptr(),
            ClusterVerdict::Partial => c"partial".as_ptr(),
            ClusterVerdict::Scattered => c"scattered".as_ptr(),
        },
    };
}

/// Emits one row of `sift.col_clustering` into `rsi->setResult`.
///
/// # Safety
/// All pointers must be valid PostgreSQL SRF / relation / descriptor pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_emit_clustering_row(
    rsi: *mut c_void,
    index: *mut c_void,
    c: c_int,
    def: *const SiftColDef,
    units: i64,
    lc: *const SiftLeafClust,
    scored: bool,
) {
    // SAFETY: `sift_flip7_col_emit_cluster_row` wraps tuplestore insertion in `PG_TRY`.
    unsafe { sift_flip7_col_emit_cluster_row(rsi, index, c, def, units, lc, scored) };
}
