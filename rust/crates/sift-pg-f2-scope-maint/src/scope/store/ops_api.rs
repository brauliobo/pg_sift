use super::absorb::{
    CSiftScopeRowHits, sift_rs_f2b_absorb, sift_rs_f2b_absorbed_verify, sift_rs_f2b_diff_deltas,
    sift_rs_f2b_exclude_absorbed, sift_rs_f2b_gran_counted, sift_rs_f2b_parts_meta,
    sift_rs_f2b_plan_deltas_unread,
};
use super::ent_batch::{sift_rs_f2b_member_mask, sift_rs_f2b_span_rows};
use super::map_rows::sift_rs_f2b_maps_decode;
use super::mem_replace::{
    CSiftF2Mem, sift_rs_f2b_mem_bytes, sift_rs_f2b_mem_hold, sift_rs_f2b_mem_ints,
    sift_rs_f2b_mem_open, sift_rs_f2b_mem_release, sift_rs_f2b_mem_slab, sift_rs_f2b_mem_translate,
    sift_rs_f2b_mem_translate_stored, sift_rs_f2b_mem_translate_transient,
};
use crate::scope::store::list::cube::{sift_rs_f2b_list_cube_attach, sift_rs_f2b_list_cube_layout};
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::refresh::budget::{
    CSiftF2PartDiff, CSiftScopeRefreshBudget, sift_rs_f2b_diff_parts_with_mode,
    sift_rs_f2b_input_slice_budget, sift_rs_f2b_part_shape, sift_rs_f2b_refresh_budget_attach,
    sift_rs_f2b_request_refresh,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe fn sift_f2s_part_shape(
    rel: *mut sift_abi::HostRel,
    d: *const c_void,
    part_id: u32,
    ngranules: *mut u32,
    nrows: *mut u64,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_part_shape(rel, d.cast(), part_id, ngranules, nrows),
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_diff_parts_with_mode(
    rel: *mut sift_abi::HostRel,
    old: *const crate::cube::abi::SiftScopeMetaC,
    mr: *const c_void,
    allow_v3_skip: bool,
    d: *mut CSiftF2PartDiff,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_diff_parts_with_mode(rel, old, mr.cast(), allow_v3_skip, d),
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_refresh_budget_attach(
    rb: *mut CSiftScopeRefreshBudget,
    obj: *mut c_void,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_refresh_budget_attach(rb, obj));
    }
}
pub(crate) unsafe fn sift_f2s_input_slice_budget(
    rel: *mut sift_abi::HostRel,
    full: *const c_void,
    mr: *const c_void,
    cap: u64,
    partial_out: &mut bool,
    total_out: &mut u32,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_input_slice_budget(rel, full, mr, cap, partial_out, total_out, &mut ret_val)
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_f2_scope_request_refresh(rel: *mut sift_abi::HostRel) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(eb, sift_rs_f2b_request_refresh(rel, &mut ret_val))
        })
    };
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_open(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: *const c_void,
    write: bool,
) -> *mut CSiftF2Mem {
    let mut ret_val = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_rs_f2b_mem_open(heap, index, store, sc, write, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_hold(mem: *mut CSiftF2Mem) {
    unsafe { pg_global::call(|eb| crate::status_of(eb, sift_rs_f2b_mem_hold(mem))) };
}
pub(crate) unsafe fn sift_f2s_mem_release(mem: *mut CSiftF2Mem) {
    unsafe { pg_global::call(|eb| crate::status_of(eb, sift_rs_f2b_mem_release(mem))) };
}
pub(crate) unsafe fn sift_f2s_mem_bytes(
    mem: *mut CSiftF2Mem,
    code: i64,
    len: &mut u32,
) -> *const c_char {
    let mut ret_val = ptr::null();
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_mem_bytes(mem, code, len, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_ints(
    mem: *mut CSiftF2Mem,
    v: *const c_void,
    leaf: i32,
    at: *const u16,
    n: u32,
    nulls_out: &mut *const u8,
) -> *const i64 {
    let mut ret_val = ptr::null();
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_mem_ints(mem, v, leaf, at, n, nulls_out, &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_translate_stored(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
    all_stored: &mut bool,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_mem_translate_stored(
                    sc,
                    words,
                    nwords,
                    changed,
                    nchanged,
                    limit,
                    all_stored,
                    &mut ret_val,
                ),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_translate_transient(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_mem_translate_transient(
                    sc,
                    words,
                    nwords,
                    changed,
                    nchanged,
                    limit,
                    &mut ret_val,
                ),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_translate(
    sc: *const c_void,
    changed: *mut *mut i64,
    nchanged: *mut u32,
    limit: u32,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_mem_translate(sc, changed, nchanged, limit, &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_mem_slab(
    sc: *const c_void,
    rb: *const c_void,
    r: i32,
    member_out: &mut i64,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_mem_slab(sc, rb, r, member_out, &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_absorb(
    p: *mut crate::scope::store::structs::CScopeParts,
    rel: *mut sift_abi::HostRel,
    diff: *const CSiftF2PartDiff,
    hits: *mut CSiftScopeRowHits,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(eb, sift_rs_f2b_absorb(p, rel, diff, hits, &mut ret_val))
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_parts_meta(
    p: *mut crate::scope::store::structs::CScopeParts,
    meta: *const c_void,
) {
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(eb, sift_rs_f2b_parts_meta(p, meta.cast()))
        });
    }
}
pub(crate) unsafe fn sift_f2s_exclude_absorbed(
    p: *const crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    g: u32,
    at: *const u16,
    n: u32,
    r: *mut c_void,
) {
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_exclude_absorbed(p, s, g, at, n, r)
        });
    }
}
pub(crate) unsafe fn sift_f2s_absorbed_verify(
    index: *mut sift_abi::HostRel,
    base: *mut u8,
    m: *const c_void,
) {
    unsafe {
        crate::pg_status(index, |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_absorbed_verify(index, base.cast(), m.cast()),
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_gran_counted(
    p: *mut c_void,
    s: *mut c_void,
    gm: *const c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_gran_counted(p.cast(), s.cast(), gm, &mut ret_val),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_diff_deltas(
    rel: *mut sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: *const c_void,
    old: *const c_void,
    mr: *const c_void,
    d: *mut CSiftF2PartDiff,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_diff_deltas(rel, store, sc.cast(), old.cast(), mr.cast(), d),
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_plan_deltas_unread(
    base: *mut u8,
    index: *mut sift_abi::HostRel,
    meta: *const crate::cube::abi::SiftScopeMetaC,
    plan: *const sift_abi::handles::Plan,
    min_absorb: u64,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(base.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_plan_deltas_unread(
                    base.cast(),
                    index,
                    meta,
                    plan.cast(),
                    min_absorb,
                    &mut ret_val,
                ),
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_maps_decode(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    map_mask: CSiftMeasMask,
    r: *mut c_void,
) {
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_maps_decode(p, s, v, at, map_mask, r)
        });
    }
}
pub(crate) unsafe fn sift_f2s_list_cube_attach(
    scan: *mut sift_abi::HostIndexScan,
    b: *mut crate::cube::abi::RustScopeBuild,
    legacy_f2: bool,
    excl_leaf: i32,
    first: u32,
    end: u32,
    key_shard_id: u32,
    key_shard_n: u32,
    buf: *mut u8,
) {
    unsafe {
        let rel = super::cursor_rel(scan.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_list_cube_attach(
                scan,
                b,
                legacy_f2,
                excl_leaf,
                first,
                end,
                key_shard_id,
                key_shard_n,
                buf,
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_list_cube_layout(meta: *const c_void, out: *mut c_void) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_list_cube_layout(meta.cast(), out.cast()))
        });
    }
}
pub(crate) unsafe extern "C" fn sift_f2s_member_mask(
    arg: *mut crate::scope::store::structs::CScopeParts,
    members: *const i64,
    n: u32,
    first: u32,
    ng: u32,
    keep: *mut bool,
) {
    unsafe {
        let rel = super::parts_rel(arg.cast());
        crate::pg_status(rel.cast(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_member_mask(arg, members, n, first, ng, keep),
            )
        });
    }
}
pub(crate) unsafe fn sift_f2s_span_rows(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    r: *mut c_void,
    gone: *const u16,
    ngone: u32,
    dead: *mut *const u8,
) {
    unsafe {
        let rel = super::parts_rel(p.cast());
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_span_rows(p, s, g, r, gone, ngone, dead)
        });
    }
}
