use crate::f2::cube::abi::SiftScopeRowsFullC;
use crate::f2::scope::store::common::parts_rel;
use crate::scope::store::added_rows::sift_rs_f2b_added_keyset;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::map_cells::{
    CMapDispatch, CSiftScopeMapMeasure, sift_rs_f2b_map_accum_cells, sift_rs_f2b_map_part_code,
    sift_rs_f2b_map_strings,
};
use crate::scope::store::over::core::{
    CSiftF2sSink, CSiftPendDelIndex, sift_rs_f2b_keys_mask, sift_rs_f2b_px_may_hit,
    sift_rs_f2b_rowset_index, sift_rs_f2b_rowset_run_sink, sift_rs_f2b_rowset_sink,
    sift_rs_f2b_sink_add, sift_rs_f2b_slot_pending,
};
use crate::scope::store::over::dv::{
    sift_rs_f2b_decode_dv_granules, sift_rs_f2b_dv_entry_rows, sift_rs_f2b_gone_cube,
    sift_rs_f2b_slot_dirty,
};
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe fn sift_f2s_rowset_index(p: *mut c_void, a: *mut c_void) {
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_rowset_index(p, a)
        })
    };
}
pub(crate) unsafe fn sift_f2s_sink_one(o: *mut c_void, s: *const c_void) -> CSiftF2sSink {
    let mut sink: Option<CSiftF2sSink> = None;
    unsafe {
        pg_global::result(|| {
            sink = Some(CSiftF2sSink::single(o, s.cast())?);
            Ok(())
        });
    }
    match sink {
        Some(v) => v,
        None => sift_pg_base::guard::diverge_abort("sift_f2s_sink_one"),
    }
}
pub(crate) unsafe fn sift_f2s_sink_add(k: *mut CSiftF2sSink, r: *const c_void, i: u32, t: i64) {
    unsafe { pg_global::result(|| sift_rs_f2b_sink_add(k, r, i, t)) };
}
pub(crate) unsafe fn sift_f2s_rowset_run_sink(
    a: *const c_void,
    r: u32,
    sp: CSiftScopeSpan,
    k: *mut CSiftF2sSink,
) {
    unsafe { pg_global::result(|| sift_rs_f2b_rowset_run_sink(a, r, sp, k)) };
}
pub(crate) unsafe fn sift_f2s_rowset_sink(
    p: *mut crate::scope::store::structs::CScopeParts,
    a: *mut c_void,
    k: i64,
    sp: CSiftScopeSpan,
    sk: &mut CSiftF2sSink,
) {
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_rowset_sink(p, a, k, sp, sk)
        });
    }
}
pub(crate) unsafe fn sift_f2s_slot_pending(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    pd: *const CSiftPendDelIndex,
) -> *const CSiftPendDelIndex {
    let mut r = ptr::null();
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_slot_pending(p, s, pd, &mut r)
        });
    }
    r
}
pub(crate) unsafe fn sift_f2s_px_may_hit(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    g: u32,
    t: *const c_void,
) -> bool {
    let mut r = false;
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_px_may_hit(p, s, g, t, &mut r)
        });
    }
    r
}
pub(crate) unsafe fn sift_f2s_keys_mask(
    p: *mut crate::scope::store::structs::CScopeParts,
    sp: *const CSiftScopeSpan,
) -> *const c_void {
    let mut r = ptr::null();
    unsafe {
        sift_pg_base::pg::frame::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_keys_mask(p, sp, &mut r)
        })
    };
    r
}
pub unsafe fn sift_f2s_map_strings(
    p: *mut crate::scope::store::structs::CScopeParts,
) -> *const CMapDispatch {
    let mut r = ptr::null();
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_map_strings(p, &mut r)
        })
    };
    r
}
pub unsafe fn sift_f2s_map_part_code(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    kl: i32,
) -> i32 {
    let mut r = -1i32;
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_map_part_code(p, s, m, kl, &mut r)
        });
    }
    r
}
pub(crate) unsafe fn sift_f2s_map_accum_cells(
    rel: *mut sift_abi::HostRel,
    pp: *const c_void,
    c: i32,
    dn: u32,
    cnt: *mut u64,
    ix: &mut bool,
) -> bool {
    let mut r = false;
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_map_accum_cells(rel, pp, c, dn, cnt, ix, &mut r)
        });
    }
    r
}
pub(crate) unsafe fn sift_f2s_dv_entry_rows(e: *const c_void) -> SiftScopeRowsFullC {
    let mut o = SiftScopeRowsFullC::default();
    unsafe {
        sift_rs_f2b_dv_entry_rows(e, (&raw mut o).cast());
        o
    }
}
pub(crate) unsafe fn sift_f2s_decode_dv_granules(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    dv: *const c_void,
    nd: CSiftScopeNeedMask,
    pr: *const c_void,
    t: u32,
    o: *mut c_void,
) {
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_decode_dv_granules(p, s, dv, nd, pr, t, o)
        });
    }
}
pub(crate) unsafe fn sift_f2s_slot_dirty(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
) -> bool {
    let mut r = false;
    unsafe {
        crate::pg_try_fn(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_slot_dirty(p, s.cast(), &mut r)
        })
    };
    r
}
pub(crate) unsafe extern "C" fn sift_f2s_gone_cube(
    arg: *mut crate::scope::store::structs::CScopeParts,
    k: i64,
    m: i32,
    o: *mut c_void,
) -> i32 {
    let mut r = 0i32;
    unsafe {
        pg_global::result(|| {
            r = sift_rs_f2b_gone_cube(arg, k, m, o)?;
            Ok(())
        });
    }
    r
}
pub(crate) unsafe fn sift_f2s_added_keyset(
    p: *mut c_void,
    mr: *const c_void,
    f: *const c_void,
    ks: *mut c_void,
    em: &mut bool,
) -> bool {
    let mut r = false;
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_added_keyset(p, mr, f, ks, em, &mut r)
        });
    }
    r
}
