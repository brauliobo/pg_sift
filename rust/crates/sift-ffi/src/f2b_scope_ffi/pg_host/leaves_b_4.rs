//! Thin Rust leaf wrappers backed by `sift_f2s_pg_op_b` and direct `sift-ffi`
//! calls inside `host_try_copy` (`SIFT_HOST_TRY`).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftGranuleDesc, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};

use super::super::cfg_structs::{
    CF2Store, CGranuleView, CPartDict, CPreaggPartPrefix, CRowBuf, CScopeMapMeasures, CScopeSpec,
};
use super::super::map_cells::{CSiftGranuleDict, CSiftStrCell};
use super::super::scope_open_rt::CScopeLayoutFull;
use super::super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts};
use super::super::store_structs::{CManifestRead, CSiftPartMove, CSourcePage};
use super::super::w5a_structs::{CChainStamp, CPlanSnapshot, CTimeStride};
use super::super::w6_structs::{CDerivedLedger, CDerivedLinkHeader, CDerivedRecord, CExtVec};
use super::{F2ScopeArgs, host_try_copy, pg_b, sift_col_meta_read};

#[allow(unused_imports)]
use super::leaves_b::*;

pub(crate) unsafe fn sift_pg_w5a_cdi_snapshot_map(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    part: *mut c_void,
    xc: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::pg_b_call(
            20,
            4,
            &[rel, e.cast_mut().cast(), tail.cast_mut().cast(), part, xc],
            &[version],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe { *out = a.p[6] };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) unsafe fn sift_pg_w5a_cdi_read_tids(
    rel: *mut c_void,
    part: *mut c_void,
    dir: *const CSiftGranuleDesc,
    g: u32,
    gm: *const c_void,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::f2_storage::col_delta::srv_scan::sift_cdi_read_tids(
                    rel,
                    part.cast(),
                    dir.cast(),
                    g,
                    gm.cast(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_replace_delta_open(
    p: *mut CScopeParts,
    k: i32,
    part: *mut c_void,
    mt: *mut crate::r3_core_ffi::memtrack::CMemTracker,
    rdr_buf: *mut c_void,
    map_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = p.cast();
    a.p[1] = part;
    a.p[2] = mt.cast();
    a.p[3] = rdr_buf;
    a.i[0] = i64::from(k);
    unsafe {
        *map_out = ptr::null();
        let st = pg_b(20, &mut a, err);
        *map_out = a.p[4];
        st
    }
}
pub(crate) unsafe fn sift_pg_replace_delta_next(
    rdr_buf: *mut c_void,
    gm_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = rdr_buf;
    unsafe {
        *gm_out = ptr::null();
        let st = pg_b(20, &mut a, err);
        *gm_out = a.p[1];
        st
    }
}
pub(crate) unsafe fn sift_pg_w5a_l0_slab_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let st = crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_slab_stamp(rel, part_id, head);
                ptr::copy_nonoverlapping(
                    (&raw const st).cast::<u8>(),
                    out.cast::<u8>(),
                    core::mem::size_of::<CChainStamp>(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_l0_slab_read(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    rb: *mut CRowBuf,
    store: *const CF2Store,
    snap: *mut c_void,
    href_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *href_out = crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_slab_read(
                    rel,
                    part_id,
                    head,
                    rb.cast(),
                    (&raw const (*store).spec).cast(),
                    snap,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_rowbuf_new(
    store: *const CF2Store,
    out: *mut *mut CRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_new(
                    (&raw const (*store).spec).cast(),
                )
                .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_keystore_open_refresh(
    oid: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.u[1] = u64::from(oid);
    unsafe {
        *out = ptr::null_mut();
        let st = pg_b(20, &mut a, err);
        *out = a.p[0];
        st
    }
}
pub(crate) unsafe fn sift_pg_keystore_close(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = s;
    unsafe { pg_b(20, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_mem_bytes_raw(
    map: *mut c_void,
    store: *mut c_void,
    code: i64,
    len: *mut u32,
    ptr_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    a.p[0] = map;
    a.p[1] = store;
    a.i[0] = code;
    let st = unsafe { pg_b(20, &mut a, err) };
    unsafe {
        *ptr_out = a.p[2].cast();
        *len = a.u[1] as u32;
    }
    st
}
pub(crate) unsafe fn sift_pg_keymap_bytes(
    map: *const c_void,
    code: i64,
    len: *mut u32,
    ptr_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ptr_out = crate::plan_pg_ffi::agg2_scope_keymap::sift_keymap_bytes(
                    map.cast_mut().cast(),
                    code,
                    len,
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_mem_code_lookup_raw(
    map: *mut c_void,
    store: *mut c_void,
    s: *const c_char,
    len: u32,
    code: *mut i64,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 12;
    a.p[0] = map;
    a.p[1] = store;
    a.p[2] = s.cast_mut().cast();
    a.u[1] = u64::from(len);
    let st = unsafe { pg_b(20, &mut a, err) };
    unsafe {
        *code = a.i[0];
        *found = a.u[2] != 0;
    }
    st
}
pub(crate) unsafe fn sift_pg_keystore_word_codes(
    st_p: *mut c_void,
    w: *const i64,
    nw: u32,
    m: *mut *mut i64,
    n: *mut u32,
    cap: *mut u32,
    mt: *mut bool,
    lim: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 13;
    a.p[0] = st_p;
    a.p[1] = w.cast_mut().cast();
    a.p[2] = m.cast();
    a.p[3] = n.cast();
    a.p[4] = cap.cast();
    a.p[5] = mt.cast();
    a.u[1] = u64::from(nw);
    a.u[2] = u64::from(lim);
    let st = unsafe { pg_b(20, &mut a, err) };
    unsafe { *ok = a.u[3] != 0 };
    st
}
pub(crate) unsafe fn sift_pg_mem_open_rel(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    write: bool,
    map: *mut *mut c_void,
    oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_open_keymap_rel(12, heap, index, spec, false, write, map, oid, err) }
}
pub(crate) unsafe fn sift_pg_w5b_keymap_collect_begin(
    km: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::plan_pg_ffi::agg2_scope_keymap::sift_keymap_collect_begin(km.cast());
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5b_keymap_collect_end(
    km: *mut c_void,
    codes_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *codes_out =
                    crate::plan_pg_ffi::agg2_scope_keymap::sift_keymap_collect_end(km.cast(), true);
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_cdict_create(
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::am_table_ffi::f1_dict::sift_cdict_create(cx.cast()).cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_cdict_intern(
    seen: *mut c_void,
    s: *const c_char,
    len: u32,
    code_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 15;
    a.p[0] = seen;
    a.p[1] = s.cast_mut().cast();
    a.u[1] = u64::from(len);
    let st = unsafe { pg_b(20, &mut a, err) };
    if !code_out.is_null() {
        unsafe { *code_out = a.u[2] as u32 };
    }
    st
}
pub(crate) unsafe fn sift_pg_part_dict_code(
    rel: *mut c_void,
    part: *mut c_void,
    key_leaf: i32,
    key: *const i8,
    code_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dict: *const CPartDict = ptr::null();
    unsafe { *code_out = -1 };
    let st = unsafe { sift_pg_part_dict_load(rel, part, key_leaf, &mut dict, err) };
    if st == SiftStatus::Ok && !dict.is_null() {
        unsafe {
            let d = &*dict;
            *code_out = super::super::map_rows_ffi::sift_scope_dict_code(d.n, d.off, d.bytes, key);
        }
    }
    st
}
pub(crate) unsafe fn sift_pg_scope_key_datum(
    typ: u32,
    map: *mut c_void,
    id: i64,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = map;
    a.u[1] = u64::from(typ);
    a.i[0] = id;
    let st = unsafe { pg_b(38, &mut a, err) };
    unsafe { *datum_out = a.u[2] as usize };
    st
}
pub(crate) unsafe fn sift_pg_w6a_ext_vec_add(
    vec: *mut CExtVec,
    start: u32,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let e = CSiftExtent { start, nblocks };
                crate::flip7_core_root::extent::sift_ext_vec_add(vec.cast(), (&raw const e).cast());
            },
            err,
        )
    }
}

/* ---- Par / DSA / Barrier / LZ4 / Mpost ---- */

pub(crate) unsafe fn sift_pg_par_pool_run(
    nthreads: i32,
    loop_fn: unsafe extern "C" fn(i32, *mut c_void),
    stop_fn: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = loop_fn as usize as *mut c_void;
    a.p[1] = stop_fn as usize as *mut c_void;
    a.p[2] = arg;
    a.i[0] = i64::from(nthreads);
    unsafe { pg_b(31, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_dsa_alloc_copy(
    dsa: *mut c_void,
    src: *const c_void,
    len: usize,
    dp_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = dsa;
    a.p[1] = src.cast_mut();
    a.u[1] = len as u64;
    unsafe {
        *dp_out = 0;
        let st = pg_b(31, &mut a, err);
        *dp_out = a.u[2];
        st
    }
}
pub(crate) unsafe fn sift_pg_dsa_free_ptr(
    dsa: *mut c_void,
    dp: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = dsa;
    a.u[1] = dp;
    unsafe { pg_b(31, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_par_barrier_step(
    mem: *mut c_void,
    op: i32,
    npart: i32,
    bar: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    a.p[0] = mem;
    a.p[1] = bar;
    a.i[0] = i64::from(op);
    a.i[1] = i64::from(npart);
    let st = unsafe { pg_b(31, &mut a, err) };
    if !ok_out.is_null() {
        unsafe { *ok_out = a.u[1] != 0 };
    }
    st
}
pub(crate) unsafe fn sift_pg_w6b_par_enter(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 12;
    let st = unsafe { pg_b(31, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w6b_par_setup(
    ldr: *mut c_void,
    nworkers: i32,
    sh_sz: usize,
    parts_sz: usize,
    snap: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 13;
    a.p[0] = ldr;
    a.p[1] = snap;
    a.i[0] = i64::from(nworkers);
    a.u[1] = sh_sz as u64;
    a.u[2] = parts_sz as u64;
    let st = unsafe { pg_b(31, &mut a, err) };
    unsafe { *ok_out = a.u[3] != 0 };
    st
}
pub(crate) unsafe fn sift_pg_w6b_par_launch(
    ldr: *mut c_void,
    label: *const c_char,
    idx: *mut c_void,
    nworkers: i32,
    phase: *mut c_void,
    launched_out: *mut i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::pg_b_call(
            31,
            14,
            &[ldr, label.cast_mut().cast(), idx, phase],
            &[],
            &[i64::from(nworkers)],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *ok_out = a.u[1] != 0;
                *launched_out = a.i[1] as i32;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) unsafe fn sift_pg_w6b_lz4w_init(
    w: *mut c_void,
    f: *mut c_void,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::scope_cow_api::sift_lz4w_init(w.cast(), f.cast(), cx);
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6b_lz4w_finish(
    w: *mut c_void,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *len_out = super::super::scope_cow_api::sift_lz4w_finish(w.cast());
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6b_lz4r_open(
    r: *mut c_void,
    f: *mut c_void,
    disk_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::scope_cow_api::sift_lz4r_open(r.cast(), f.cast(), disk_len);
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_mpost_build_layout(
    part_id: u64,
    np: *const c_void,
    pids: *const u64,
    nparts: u32,
    gen_hash_out: *mut u64,
    base_out: *mut u32,
    ngran_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let mut pl: crate::f2a_cube_ffi::abi::SiftMpostLayoutC = core::mem::zeroed();
                crate::f2a_cube_ffi::mpost::sift_mpost_build_layout(
                    part_id,
                    np.cast(),
                    pids,
                    nparts,
                    &mut pl,
                );
                *gen_hash_out = pl.gen_hash;
                *base_out = if pl.nspans > 0 && !pl.spans.is_null() {
                    (*pl.spans).global_base
                } else {
                    0
                };
                *ngran_out = pl.ngranules;
                if !pl.spans.is_null() {
                    crate::c_host::sift_host_free(pl.spans.cast());
                }
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_fuse_par_merge_plan<J>(
    job: *const J,
    npart: i32,
    plan_out: *mut c_void,
    active_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *active_out = false;
        host_try_copy(
            || {
                *active_out = crate::f2a_cube_ffi::api_build::sift_scope_par_merge_plan(
                    job.cast(),
                    npart,
                    plan_out.cast(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_fuse_par_merge_worker<J>(
    job: *const J,
    plan: *mut c_void,
    sfs: *mut c_void,
    pfx: *const c_char,
    scx: *mut c_void,
    mem_budget: u64,
    pk_io: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mem: super::super::w6_structs::CMemTracker = unsafe { core::mem::zeroed() };
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = (&raw mut mem).cast();
    a.p[1] = c"scope_fused_par_merge".as_ptr().cast_mut().cast();
    a.p[2] = scx;
    a.u[1] = mem_budget;
    let st = unsafe { super::pg_a(11, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st2 = unsafe {
        host_try_copy(
            || {
                crate::f2a_cube_ffi::api_build::sift_scope_par_merge_worker(
                    job.cast(),
                    plan.cast(),
                    sfs,
                    pfx,
                    ptr::null_mut(),
                );
            },
            err,
        )
    };
    let mut ma = F2ScopeArgs::default();
    ma.u[0] = 5;
    ma.p[0] = (&raw mut mem).cast();
    let _ = unsafe { super::pg_a(11, &mut ma, err) };
    unsafe { *pk_io = (*pk_io).max(ma.u[1]) };
    let mut ea = F2ScopeArgs::default();
    ea.u[0] = 6;
    ea.p[0] = (&raw mut mem).cast();
    let _ = unsafe { super::pg_a(11, &mut ea, err) };
    st2
}
