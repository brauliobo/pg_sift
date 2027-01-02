use crate::col::types::sift_flip7_col_emit_cluster_row;
use crate::guard::opt_slice_mut;
use crate::root::col::abi::SiftColDef;
use core::ffi::c_int;
use core::ptr;
pub use sift_col_am::cluster::SiftClusterZone;
use sift_col_am::cluster::{ClusterVerdict, compute_leaf_clustering};
pub use sift_pg_col::host::types::SiftLeafClust;
use sift_pg_sys::pg::ReturnSetInfo;
pub unsafe extern "C" fn sift_col_leaf_clustering(
    za: *mut SiftClusterZone,
    n: i64,
    nbad: i64,
    width: f64,
    o: *mut SiftLeafClust,
) {
    unsafe {
        let (Some(out), zones) = (o.as_mut(), opt_slice_mut(za, n.max(0) as usize)) else {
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
}
pub extern "C" fn sift_col_emit_clustering_row(
    rsi: Option<&mut ReturnSetInfo>,
    index: Option<&sift_abi::HostRel>,
    c: c_int,
    def: Option<&SiftColDef>,
    units: i64,
    lc: Option<&SiftLeafClust>,
    scored: bool,
) {
    let (Some(rsi), Some(index), Some(def)) = (rsi, index, def) else { return };
    unsafe {
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || {
            sift_flip7_col_emit_cluster_row(rsi, index, c, def, units, scored.then_some(lc).flatten())
        });
    }
}
