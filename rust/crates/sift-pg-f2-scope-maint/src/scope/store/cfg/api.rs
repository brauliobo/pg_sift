use crate::scope::store::cfg::maps::{
    sift_rs_f2b_cfg, sift_rs_f2b_cfg_attrs, sift_rs_f2b_cfg_options, sift_rs_f2b_cfg_validate_opt,
    sift_rs_f2b_granule_elems, sift_rs_f2b_map_part_exact, sift_rs_f2b_maps_append,
    sift_rs_f2b_maps_count, sift_rs_f2b_maps_from_p1, sift_rs_f2b_maps_infer,
    sift_rs_f2b_maps_pick, sift_rs_f2b_maps_slot_complete, sift_rs_f2b_maps_sort,
    sift_rs_f2b_maps_sort_put, sift_rs_f2b_maps_want, sift_rs_f2b_predicate_col,
    sift_rs_f2b_predicate_filter, sift_rs_f2b_predicate_init, sift_rs_f2b_predicate_slab,
    sift_rs_f2b_predicate_want,
};
use crate::scope::store::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use crate::scope::store::over::core::CSiftMeasMask;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::handles::{SiftF2ScopeCfg, SiftScopeOptions};
pub(crate) unsafe fn sift_f2s_cfg(
    rel: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    sc: *mut c_void,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(eb, sift_rs_f2b_cfg(rel, store, ord, sc.cast()))
        })
    };
}
pub unsafe extern "C" fn sift_scope_validate_dims(value: *const c_char) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_cfg_validate_opt(0, value))
        });
    }
}
pub unsafe extern "C" fn sift_scope_validate_ring_cols(value: *const c_char) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_cfg_validate_opt(1, value))
        });
    }
}
pub unsafe extern "C" fn sift_scope_validate_measures(value: *const c_char) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_cfg_validate_opt(2, value))
        });
    }
}
pub unsafe extern "C" fn sift_f2s_cfg_options(
    base: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    options: *const SiftScopeOptions,
    sc: *mut SiftF2ScopeCfg,
    missing_ok: bool,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_cfg_options(
                    base.cast(),
                    store,
                    ord,
                    options.cast(),
                    sc.cast(),
                    missing_ok,
                    &mut ret_val,
                ),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_route_attrs(
    base: *mut u8,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *const c_void,
    with_time: bool,
) -> *mut sift_abi::PgBitmapset {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_cfg_attrs(
                    base.cast(),
                    store,
                    cfg.cast(),
                    true,
                    with_time,
                    &mut ret_val,
                ),
            )
        });
    }
    ret_val.cast()
}
pub unsafe extern "C" fn sift_f2s_index_attrs(
    base: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *const SiftF2ScopeCfg,
) -> *mut sift_abi::PgBitmapset {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_cfg_attrs(base.cast(), store, cfg.cast(), false, false, &mut ret_val),
            )
        });
    }
    ret_val.cast()
}
pub(crate) unsafe fn sift_f2s_predicate_col(
    rel: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    att: i16,
) -> i32 {
    let mut ret_val = 0i32;
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(eb, sift_rs_f2b_predicate_col(rel, store, att, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_predicate_init(p: *const c_void) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_predicate_init(p, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_predicate_want(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    want: *mut bool,
) {
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_predicate_want(p, s, want))
        });
    }
}
pub(crate) unsafe fn sift_f2s_predicate_slab(p: *mut c_void, rb: *const c_void, row: i32) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_predicate_slab(p, rb, row, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_predicate_filter(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    r: *mut c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_predicate_filter(p, s, v, at, r, &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe extern "C" fn sift_f2s_maps_sort_put(
    arg: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    count: u64,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_sort_put(arg, m, count))
        });
    }
}
pub(crate) unsafe fn sift_f2s_maps_count(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftScopeMapMeasure, u64)>,
    arg: *mut c_void,
) {
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_count(p, s, sink, arg))
        });
    }
}
pub(crate) unsafe fn sift_f2s_maps_sort(
    cfg: *const c_void,
) -> *mut sift_abi::handles::Tuplesortstate {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_sort(cfg, &mut ret_val))
        });
    }
    ret_val.cast()
}
pub(crate) unsafe fn sift_f2s_maps_pick(
    sort: *mut sift_abi::handles::Tuplesortstate,
    store: *const sift_pg_table::types::CSiftF2Store,
    cfg: *mut c_void,
    maps: *mut c_void,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_pick(sort.cast(), store, cfg, maps))
        });
    }
}
pub(crate) unsafe fn sift_f2s_maps_from_p1(
    store: *const sift_pg_table::types::CSiftF2Store,
    codecs: *const c_void,
    cfg: *mut c_void,
    maps: *mut c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_maps_from_p1(store, codecs.cast(), cfg, maps.cast(), &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_maps_infer(
    scan: *mut sift_abi::HostIndexScan,
    cfg: *mut c_void,
    maps: *mut c_void,
) {
    unsafe {
        let rel = crate::scope::store::common::cursor_rel(scan.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_infer(scan.cast(), cfg, maps))
        });
    }
}
pub(crate) unsafe fn sift_f2s_maps_want(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    map_mask: CSiftMeasMask,
    want: *mut bool,
) {
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_want(p, s, map_mask, want))
        });
    }
}
pub(crate) unsafe fn sift_f2s_map_part_exact(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_map_part_exact(p, s, &*m, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_granule_elems(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    parent: i32,
    child: i32,
    n_out: &mut u32,
) -> *mut CSiftStrCell {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_granule_elems(rel, part, g, want, parent, child, n_out, &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_maps_slot_complete(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_slot_complete(p, s, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_maps_append(
    p: *mut crate::scope::store::structs::CScopeParts,
    maps: *mut c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_maps_append(p, maps.cast(), &mut ret_val))
        });
    }
    ret_val
}
