#[allow(unused_macros)]
macro_rules! lcall {
    ($err:expr, $req:expr) => {{
        let mut __a = $req;
        #[allow(unused_unsafe)]
        if unsafe { __a.call($err) } != sift_abi::SiftStatus::Ok {
            return;
        }
        __a
    }};
    ($err:expr, $req:expr, $ret:expr) => {{
        let mut __a = $req;
        #[allow(unused_unsafe)]
        if unsafe { __a.call($err) } != sift_abi::SiftStatus::Ok {
            return $ret;
        }
        __a
    }};
    ($err:expr, $req:expr, ok => $ret:expr) => {{
        let mut __a = $req;
        #[allow(unused_unsafe)]
        if unsafe { __a.call($err) } != sift_abi::SiftStatus::Ok || !__a.flag0 {
            return $ret;
        }
        __a
    }};
    ($err:expr, status => $req:expr) => {{
        let mut __a = $req;
        #[allow(unused_unsafe)]
        let __st = unsafe { __a.call($err) };
        if __st != sift_abi::SiftStatus::Ok {
            return __st;
        }
        __a
    }};
    ($err:expr, ignore => $req:expr) => {{
        let mut __a = $req;
        #[allow(unused_unsafe)]
        let _ = unsafe { __a.call($err) };
        __a
    }};
}
pub mod ops;
pub mod pg_context;
pub use pg_context as pg_bridge_a;
pub mod index_access;
pub mod pg;
pub mod scan_api;
pub mod scan_planning;
pub mod scan_setup;
pub use scan_api as pg_leaf_ext;
pub mod pg_req;
pub mod scan_callbacks;
pub mod trampolines;
pub use scan_callbacks as trampolines_ext;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_leaf: sift_pg_base::FnTable<8> = sift_pg_base::FnTable([
    scan_callbacks::sift_f2_pull_begin as *const (),
    scan_callbacks::sift_f2_pull_end as *const (),
    scan_callbacks::sift_f2_pull_next as *const (),
    scan_callbacks::sift_f2_scan_sink as *const (),
    scan_callbacks::sift_f2_scan_sort_put as *const (),
    trampolines::sift_agg_preagg_map_injective as *const (),
    trampolines::sift_f2_store_compile_quals as *const (),
    trampolines::sift_preagg_elem_patch_matches_group as *const (),
]);
