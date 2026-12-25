//! Pure-Rust dimension inference, `F2bDimReader` callbacks, and plan setup
//! (replaces part 1 of `src/col/f2/scope/dims.c`).

#![allow(private_interfaces)]

pub(crate) use super::pg_host::{
    sift_pg_cdict_intern, sift_pg_w4_cdict_create, sift_pg_w4_decode_keyp,
};
use super::pg_host::{
    sift_pg_w4_build_seed_strs, sift_pg_w4_granule_open_part, sift_pg_w4_slot_granule_cols,
    sift_pg_w4_slot_zone_flags, sift_pg_w4_unsupported_dims_err,
};
use core::ffi::{CStr, c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMetaC, SiftScopeRollupDefC, SiftScopeShapeC};
use crate::f2a_cube_ffi::sdict::{sift_rs_f2a_scope_dict_count, sift_rs_f2a_scope_dict_get};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::cfg_maps_ffi::{sift_f2s_kept, sift_f2s_plain_leaf};
use super::cfg_structs::{
    CColDef, CF2Store, CGranuleView, CPartDict, CScopeCfgFull, CScopeDimDesc, sift_pg_def_map_key,
    sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_list_has_int, sift_pg_list_len,
    sift_pg_list_nth_int, sift_pg_part_dict_load, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct, sift_pg_store_is_table,
};
use super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use super::dim_infer_ffi::{
    CDimInfer, CDimPart, CDimStats, sift_rs_f2b_dims_append, sift_rs_f2b_dims_infer,
};
use super::dims_ent_slot_ffi::sift_rs_f2b_dim_kex_selective;
use super::dims_p1_ffi::{
    CSiftDimCand, CSiftDimStrVec, CSiftScopeDimPlan, sift_f2s_dim_dict_budget,
    sift_f2s_dim_vec_init,
};
use super::dims_slot_ent_ffi::{
    DimColMetaFfi, sift_rs_f2b_dim_reads, sift_rs_f2b_dim_zones, sift_rs_f2b_dims_validate_explicit,
};
use super::handoff_exec_rt::sift_pg_phase_visit_w4;
use super::list_meas_rt::{CScopeCursor, CScopeLeafStats, sift_pg_w4_cursor_part};
use super::map_cells::CSiftStrCell;
use super::over_core::CSiftMeasMask;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::query_rt::sift_pg_over_slot_gdir;
use super::scope_lineage_api::sift_f2s_dims_finalize;
use super::scope_state_ffi::sift_rs_f2b_plan_dict_find;
use super::scope_structs::{CScopeParts, CScopeSlot};

const SIFT_DIM_RAW_CAP: usize = 16;
const SIFT_SCOPE_DIMS_CAP: usize = 8;
const SIFT_SCOPE_DIM_GROUPS: u32 = 4096;
const SIFT_SCOPE_ROLLUPS_CAP: usize = 4;
const SIFT_SDIM_DICT: u8 = 1;
const SIFT_SMETA_DUAL_EXCL: u32 = 1 << 14;
const F2B_DIM_PART_SKIP: u8 = 0;
const F2B_DIM_PART_UNREADABLE: u8 = 1;
const F2B_DIM_PART_DICTIONARY: u8 = 2;
const F2B_DIM_PART_GRANULES: u8 = 3;

/// Exact C ABI mirror of `F2bDimReader` (64 bytes).
#[repr(C)]
pub(crate) struct CDimReader {
    pub scan: *mut CScopeCursor,
    pub resident: *mut CScopeParts,
    pub scratch: *mut c_void,
    pub seen_cx: *mut c_void,
    pub p: *mut CScopeParts,
    pub s: *mut CScopeSlot,
    pub part: *mut c_void,
    pub phys: i32,
    pub pphys: i32,
}

/// Exact C ABI mirror of `SiftScopeBuildSpec` (2688 bytes).
#[repr(C)]
pub(crate) struct CScopeBuildSpec {
    pub shape: SiftScopeShapeC,
    pub _pad0: [u8; 2068],
    pub flags: u32,
    pub _pad1: u32,
    pub null_filter_leaf: i32,
    pub _pad2: [u8; 148],
    pub dim_desc: [CScopeDimDesc; 8],
    pub _pad3: u32,
    pub append_dict: *const *const c_char,
    pub append_dict_len: *const u32,
    pub append_dict_n: u32,
    pub _tail: [u8; 172],
}

const _: () = {
    assert!(size_of::<CDimReader>() == 64);
    assert!(offset_of!(CDimReader, phys) == 56);
    assert!(size_of::<CScopeBuildSpec>() == 2688);
    assert!(offset_of!(CScopeBuildSpec, flags) == 2140);
    assert!(offset_of!(CScopeBuildSpec, null_filter_leaf) == 2148);
    assert!(offset_of!(CScopeBuildSpec, dim_desc) == 2300);
    assert!(offset_of!(CScopeBuildSpec, append_dict) == 2496);
};

pub(crate) use sift_pg_cdict_intern as sift_pg_w4_cdict_intern;
#[inline]
unsafe fn sift_pg_w4_cdict_find(cd: *const c_void, s: *const c_char, len: u32) -> i64 {
    unsafe { crate::am_table_ffi::f1_dict::sift_cdict_find(cd.cast_mut().cast(), s, len) }
}

#[inline]
unsafe fn col_def_is_present(d: &CColDef) -> bool {
    if d.path.is_null() {
        return false;
    }
    let bytes = unsafe { CStr::from_ptr(d.path) }.to_bytes();
    bytes.len() > 8 && bytes.ends_with(b"#present")
}

pub(crate) unsafe fn doc_present_leaf(store: &CF2Store, leaf: i32) -> i32 {
    let cols = unsafe { (*store.schema).cols };
    let attno = unsafe { (*cols.add(leaf as usize)).attno };
    let mut i = unsafe { *store.att_first.add(attno as usize) };
    while i >= 0 && i < store.ncols && unsafe { (*cols.add(i as usize)).attno } == attno {
        if unsafe { col_def_is_present(&*cols.add(i as usize)) } {
            return i;
        }
        i += 1;
    }
    -1
}

/* ---- 1. F2bDimReader callbacks called by dim_infer_ffi.rs ---- */

pub(crate) unsafe fn sift_f2b_dim_stats(
    r_ptr: *mut c_void,
    leaf: u32,
    out: *mut CDimStats,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &*r_ptr.cast::<CDimReader>() };
    let scan = unsafe { &*r.scan };
    let st = unsafe { &*scan.stats.add(leaf as usize) };
    let ngrans = unsafe { (*scan.input).granules };
    unsafe {
        sift_pg_phase_visit_w4(7);
        *out = CDimStats {
            nrows: st.nrows,
            nnull: st.nnull,
            min: st.min,
            max: st.max,
            nsamples: if ngrans > 1 { 2 } else { 1 },
            range: st.range,
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_dim_sample(
    r_ptr: *mut c_void,
    sample: u32,
    leaf: u32,
    vals: *mut *const i64,
    nulls: *mut *const bool,
    n: *mut u32,
    readable: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *n = 0;
        *readable = false;
    }
    let r = unsafe { &mut *r_ptr.cast::<CDimReader>() };
    let rs = unsafe { sift_host_pg_mcxt_reset(r.scratch.cast(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let old = unsafe { sift_pg_mcxt_switch(r.scratch) };
    let status = (|| -> SiftStatus {
        let scan = unsafe { &mut *r.scan };
        let pidx = if sample == 0 {
            0
        } else {
            unsafe { (*scan.input).nparts - 1 }
        };
        let mut p_ptr: *mut CScopeParts = ptr::null_mut();
        let rs = unsafe { sift_pg_w4_cursor_part(r.scan, pidx, &mut p_ptr, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let s_ptr = unsafe { (*p_ptr).s };
        let mut part: *mut c_void = ptr::null_mut();
        let rs = unsafe { sift_pg_over_slot_part(p_ptr.cast(), s_ptr.cast(), &mut part, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut phys = -1i32;
        let rs = unsafe {
            sift_pg_slot_phys_direct(
                p_ptr.cast(),
                s_ptr.cast(),
                leaf as i32,
                false,
                &mut phys,
                err,
            )
        };
        if rs != SiftStatus::Ok || phys < 0 {
            return rs;
        }
        let ncols = unsafe { (*part.cast::<super::store_structs::CSiftPart>()).hdr.ncols } as usize;
        let mut want = vec![false; ncols.max(1)];
        want[phys as usize] = true;
        #[cfg(feature = "testing")]
        {
            scan.samples += 1;
        }
        let g = unsafe { (*s_ptr).phys_first + if sample == 0 { 0 } else { (*s_ptr).ng - 1 } };
        let mut gd: CSiftGranuleDesc = unsafe { core::mem::zeroed() };
        let mut rec: *mut c_char = ptr::null_mut();
        let rs = unsafe {
            sift_pg_w4_slot_granule_cols(p_ptr, s_ptr, g, want.as_ptr(), &mut gd, &mut rec, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut gv: CGranuleView = unsafe { core::mem::zeroed() };
        let rs = unsafe {
            sift_pg_w4_granule_open_part((*p_ptr).rel, part, rec, gd.data_len, &gd, &mut gv, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let nr = gd.nrows.max(1) as usize;
        let iv =
            unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), nr * 8, 0, false, err) }
                .cast::<i64>();
        let nl = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), nr, 0, false, err) }
            .cast::<bool>();
        if iv.is_null() || nl.is_null() {
            return SiftStatus::ErrOom;
        }
        let rs = unsafe { sift_pg_granule_ints(&gv, phys, iv, nl, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        unsafe {
            *vals = iv;
            *nulls = nl;
            *n = u32::from(gd.nrows);
            *readable = true;
        }
        SiftStatus::Ok
    })();
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    status
}

pub(crate) unsafe fn sift_f2b_dim_nparts(r_ptr: *const c_void) -> u32 {
    let r = unsafe { &*r_ptr.cast::<CDimReader>() };
    if !r.scan.is_null() {
        unsafe { (*(*r.scan).input).nparts }
    } else {
        unsafe { (*r.resident).n as u32 }
    }
}

pub(crate) unsafe fn sift_f2b_dim_part(
    r_ptr: *mut c_void,
    i: u32,
    leaf: u32,
    is_child: bool,
    out: *mut CDimPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = CDimPart {
            dict_bytes: ptr::null(),
            dict_off: ptr::null(),
            len: 0,
            state: F2B_DIM_PART_SKIP,
        };
    }
    let r = unsafe { &mut *r_ptr.cast::<CDimReader>() };
    if !r.scan.is_null() {
        let rs = unsafe { sift_pg_w4_cursor_part(r.scan, i, &mut r.p, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        r.s = unsafe { (*r.p).s };
    } else {
        r.p = r.resident;
        r.s = unsafe { (*r.p).s.add(i as usize) };
        if u64::from(unsafe { (*r.s).base }) < unsafe { (*(*r.resident).meta).hdr.total_granules } {
            return SiftStatus::Ok;
        }
    }
    let rs = unsafe { sift_pg_over_slot_part(r.p.cast(), r.s.cast(), &mut r.part, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let rs = unsafe {
        sift_pg_slot_phys_direct(r.p.cast(), r.s.cast(), leaf as i32, false, &mut r.phys, err)
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if is_child {
        let st = unsafe { &*(*r.p).store.cast::<CF2Store>() };
        let par = i32::from(unsafe { (*(*st.schema).cols.add(leaf as usize)).parent });
        let rs = unsafe {
            sift_pg_slot_phys_direct(r.p.cast(), r.s.cast(), par, false, &mut r.pphys, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    } else {
        r.pphys = -1;
    }
    if r.phys < 0 {
        unsafe { (*out).state = F2B_DIM_PART_UNREADABLE };
        return SiftStatus::Ok;
    }
    if !r.resident.is_null() {
        unsafe { sift_pg_phase_visit_w4(8) };
    }
    let mut dict: *const CPartDict = ptr::null();
    let rs = unsafe { sift_pg_part_dict_load((*r.p).rel, r.part, r.phys, &mut dict, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if !dict.is_null() && !is_child {
        let d = unsafe { &*dict };
        unsafe {
            *out = CDimPart {
                dict_bytes: d.bytes,
                dict_off: d.off,
                len: d.n,
                state: F2B_DIM_PART_DICTIONARY,
            };
        }
    } else {
        unsafe {
            *out = CDimPart {
                dict_bytes: ptr::null(),
                dict_off: ptr::null(),
                len: (*r.s).ng,
                state: F2B_DIM_PART_GRANULES,
            };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_dim_granule(
    r_ptr: *mut c_void,
    off: u32,
    cells: *mut *const CSiftStrCell,
    n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *cells = ptr::null();
        *n = 0;
    }
    let r = unsafe { &mut *r_ptr.cast::<CDimReader>() };
    let rs = unsafe { sift_host_pg_mcxt_reset(r.scratch.cast(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let old = unsafe { sift_pg_mcxt_switch(r.scratch) };
    let status = (|| -> SiftStatus {
        let ncols = unsafe {
            (*r.part.cast::<super::store_structs::CSiftPart>())
                .hdr
                .ncols
        } as usize;
        let mut want = vec![false; ncols.max(1)];
        want[r.phys as usize] = true;
        if r.pphys >= 0 {
            want[r.pphys as usize] = true;
        }
        let g = unsafe { (*r.s).phys_first + off };
        let mut gd: CSiftGranuleDesc = unsafe { core::mem::zeroed() };
        let mut rec: *mut c_char = ptr::null_mut();
        let rs = unsafe {
            sift_pg_w4_slot_granule_cols(r.p, r.s, g, want.as_ptr(), &mut gd, &mut rec, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut gv: CGranuleView = unsafe { core::mem::zeroed() };
        let rs = unsafe {
            sift_pg_w4_granule_open_part((*r.p).rel, r.part, rec, gd.data_len, &gd, &mut gv, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut nc = u32::from(gd.nrows);
        if r.pphys >= 0 {
            let nr = gd.nrows.max(1) as usize;
            let mut lens = vec![0i64; nr];
            let mut lnl = vec![false; nr];
            let rs = unsafe {
                sift_pg_granule_ints(&gv, r.pphys, lens.as_mut_ptr(), lnl.as_mut_ptr(), err)
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
            nc = 0;
            for row in 0..usize::from(gd.nrows) {
                if !lnl[row] && lens[row] > 0 {
                    nc += lens[row] as u32;
                }
            }
        }
        if nc > 0 {
            let out = unsafe {
                sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    (nc as usize) * size_of::<CSiftStrCell>(),
                    0,
                    false,
                    err,
                )
            }
            .cast::<CSiftStrCell>();
            if out.is_null() {
                return SiftStatus::ErrOom;
            }
            let rs = unsafe { sift_pg_granule_strs(&gv, r.phys, out, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            unsafe {
                *cells = out;
                *n = nc;
            }
        }
        SiftStatus::Ok
    })();
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    status
}

pub(crate) unsafe fn sift_f2b_dim_stored_str(
    r_ptr: *mut c_void,
    code: u32,
    s: *mut *const u8,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *r_ptr.cast::<CDimReader>() };
    let rs = unsafe { sift_host_pg_mcxt_reset(r.scratch.cast(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let old = unsafe { sift_pg_mcxt_switch(r.scratch) };
    let (mut owned, mut out_s) = (ptr::null_mut::<c_char>(), ptr::null::<c_char>());
    let rs = unsafe {
        sift_rs_f2a_scope_dict_get(
            (*r.resident).meta.cast(),
            code,
            len,
            &mut owned,
            &mut out_s,
            err,
        )
    };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if rs == SiftStatus::Ok {
        unsafe { *s = out_s.cast() };
    }
    rs
}

pub(crate) unsafe fn sift_f2b_dim_seen_begin(
    r_ptr: *mut c_void,
    seen: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *r_ptr.cast::<CDimReader>() };
    let parent = unsafe { sift_host_current_mcxt() };
    let rs = unsafe {
        sift_pg_mcxt_create(
            parent.cast(),
            c"sift scope dim distinct".as_ptr(),
            true,
            &mut r.seen_cx,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { sift_pg_w4_cdict_create(r.seen_cx, seen, err) }
}

pub(crate) unsafe fn sift_f2b_dim_seen_end(r_ptr: *mut c_void) {
    let r = unsafe { &mut *r_ptr.cast::<CDimReader>() };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_host_pg_mcxt_delete(r.seen_cx.cast(), &mut eb) };
}

/* ---- 2. Public C-ABI dimension functions (part 1) ---- */

fn key_order_leaf(store: &CF2Store, leaf: i32) -> bool {
    (0..store.nkey.clamp(0, 8) as usize).any(|k| i32::from(store.key_cols[k]) == leaf)
}

/// Replaces `sift_f2s_dim_leaf_exact_all` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_leaf_exact_all(p_ptr: *mut CScopeParts, leaf: i32) -> bool {
    let mut res = true;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            let p = &*p_ptr;
            for i in 0..p.n.max(0) as usize {
                let s = p.s.add(i);
                let mut phys = -1i32;
                let rs =
                    sift_pg_slot_phys_direct(p_ptr.cast(), s.cast(), leaf, true, &mut phys, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let mut ex = false;
                if phys >= 0 {
                    let rs = sift_pg_slot_leaf_exact(p_ptr.cast(), s.cast(), phys, &mut ex, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
                if phys < 0 || !ex {
                    res = false;
                    return SiftStatus::Ok;
                }
            }
            SiftStatus::Ok
        });
    }
    res
}

/// Replaces `sift_f2s_dim_key_exists_selective` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_key_exists_selective(
    p_ptr: *mut CScopeParts,
    leaf: i32,
) -> bool {
    let p = unsafe { &*p_ptr };
    let total: u32 = (0..p.n.max(0) as usize)
        .map(|i| unsafe { (*p.s.add(i)).ng })
        .sum();
    if total == 0 {
        return false;
    }
    let (mut nr, mut zf) = (
        Vec::with_capacity(total as usize),
        Vec::with_capacity(total as usize),
    );
    unsafe {
        pg_rs_call(p.rel, |eb| {
            for i in 0..p.n.max(0) as usize {
                let s = p.s.add(i);
                let mut gd_arr: *const CSiftGranuleDesc = ptr::null();
                let rs = sift_pg_over_slot_gdir(p_ptr.cast(), s.cast(), &mut gd_arr, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let pf = (*s).phys_first;
                for off in 0..(*s).ng {
                    let g = pf + off;
                    nr.push((*gd_arr.add(g as usize)).nrows);
                    let mut flags = 0u32;
                    let rs = sift_pg_w4_slot_zone_flags(p_ptr, s, leaf, g, &mut flags, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    zf.push(flags);
                }
            }
            SiftStatus::Ok
        });
        sift_rs_f2b_dim_kex_selective(nr.as_ptr(), zf.as_ptr(), total)
    }
}

/// Replaces `sift_f2s_plan_dict_find` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_plan_dict_find(
    plan_ptr: *const CSiftScopeDimPlan,
    s: *const c_char,
    len: u32,
) -> i64 {
    let plan = unsafe { &*plan_ptr };
    if !plan.lookup.is_null() {
        return unsafe { sift_pg_w4_cdict_find(plan.lookup, s, len) };
    }
    unsafe { sift_rs_f2b_plan_dict_find(plan.dict_str.cast(), plan.dict_len, plan.ndict, s, len) }
}

unsafe fn dim_col_meta_one(
    store: &CF2Store,
    cfg: &CScopeCfgFull,
    stats: *const CScopeLeafStats,
    leaf: i32,
) -> DimColMetaFfi {
    let cols = unsafe { (*store.schema).cols };
    let d_ptr = unsafe { cols.add(leaf as usize) };
    let d = unsafe { &*d_ptr };
    let parent_kind = if d.parent >= 0 {
        unsafe { (*cols.add(d.parent as usize)).kind }
    } else {
        0
    };
    let has_path = !d.path.is_null() && unsafe { *d.path } != 0;
    let is_jkey =
        !store.spec.key_leaf.is_null() && unsafe { *store.spec.key_leaf.add(leaf as usize) };
    let st = if !stats.is_null() {
        Some(unsafe { &*stats.add(leaf as usize) })
    } else {
        None
    };
    DimColMetaFfi {
        parent: i32::from(d.parent),
        flags: u32::from(d.flags),
        lanes: u16::from(d.lanes),
        lane: u16::from(d.lane),
        parent_kind,
        kind: d.kind,
        store: d.store,
        col_type: d.col_type,
        is_present: unsafe { col_def_is_present(d) },
        is_map_key: unsafe { sift_pg_def_map_key(d_ptr.cast()) },
        has_path,
        is_jkey,
        is_key_order: key_order_leaf(store, leaf),
        kept: unsafe { sift_f2s_kept((store as *const CF2Store).cast(), cfg.spec.cast(), leaf) },
        plain_leaf: unsafe { sift_f2s_plain_leaf(d_ptr.cast()) },
        inexact: st.is_some_and(|x| x.inexact),
        present: st.is_some_and(|x| x.present),
        absent: st.is_some_and(|x| x.absent),
        pad0: [0; 6],
    }
}

/// Replaces `sift_f2s_dim_zones` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_zones(
    store: *const CF2Store,
    cfg: *const CScopeCfgFull,
    leaf: i32,
) -> bool {
    let c = unsafe { &*cfg };
    let m = unsafe { dim_col_meta_one(&*store, c, ptr::null(), leaf) };
    let in_exp = c.explicit_dims && unsafe { sift_pg_list_has_int(c.dims, leaf) };
    unsafe {
        sift_rs_f2b_dim_zones(
            &m,
            leaf,
            c.member_leaf,
            c.time_leaf,
            c.explicit_dims,
            in_exp,
        )
    }
}

/// Replaces `sift_f2s_dims_reset` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_reset(
    cfg_ptr: *mut CScopeCfgFull,
    spec_ptr: *mut CScopeBuildSpec,
    plan_ptr: *mut CSiftScopeDimPlan,
) {
    unsafe { ptr::write_bytes(plan_ptr, 0, 1) };
    let cfg = unsafe { &mut *cfg_ptr };
    let spec = unsafe { &mut *spec_ptr };
    cfg.shape.ndims = 0;
    cfg.shape.nrollups = 0;
    cfg.shape.rollup = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
    cfg.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
    spec.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
}

#[inline]
unsafe fn create_dim_scratch() -> *mut c_void {
    let mut cx: *mut c_void = ptr::null_mut();
    unsafe {
        let parent = sift_host_current_mcxt();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_mcxt_create(
                parent.cast(),
                c"sift scope dim sample".as_ptr(),
                true,
                &mut cx,
                eb,
            )
        });
    }
    cx
}

/// Replaces `sift_f2s_dims_infer` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_infer(
    scan_ptr: *mut CScopeCursor,
    cfg_ptr: *mut CScopeCfgFull,
    spec_ptr: *mut CScopeBuildSpec,
    plan_ptr: *mut CSiftScopeDimPlan,
) {
    let scan = unsafe { &*scan_ptr };
    let store = unsafe { &*scan.store };
    let cfg = unsafe { &mut *cfg_ptr };
    let spec = unsafe { &mut *spec_ptr };
    unsafe { sift_f2s_dims_reset(cfg_ptr, spec_ptr, plan_ptr) };
    let ncols = store.ncols.max(0) as usize;
    let cols: Vec<DimColMetaFfi> = (0..ncols)
        .map(|c| unsafe { dim_col_meta_one(store, cfg, scan.stats, c as i32) })
        .collect();
    let nexp = unsafe { sift_pg_list_len(cfg.dims) }.max(0) as usize;
    let el: Vec<i32> = (0..nexp)
        .map(|k| unsafe { sift_pg_list_nth_int(cfg.dims, k as i32) })
        .collect();
    if nexp > 0
        && !unsafe {
            sift_rs_f2b_dims_validate_explicit(
                cols.as_ptr(),
                ncols as u32,
                el.as_ptr(),
                nexp as u32,
            )
        }
    {
        unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_pg_w4_unsupported_dims_err(eb)) };
    }
    if unsafe { (*scan.input).nparts } == 0 {
        spec.shape = cfg.shape;
        spec.dim_desc = cfg.dim_desc;
        return;
    }
    let mut reader = CDimReader {
        scan: scan_ptr,
        resident: ptr::null_mut(),
        scratch: unsafe { create_dim_scratch() },
        seen_cx: ptr::null_mut(),
        p: ptr::null_mut(),
        s: ptr::null_mut(),
        part: ptr::null_mut(),
        phys: -1,
        pphys: -1,
    };
    let inp = CDimInfer {
        cols: cols.as_ptr(),
        explicit: el.as_ptr(),
        ncols: ncols as u32,
        nexplicit: nexp as u32,
        dict_budget: unsafe { sift_f2s_dim_dict_budget(cfg_ptr.cast()) },
        member_leaf: cfg.member_leaf,
        time_leaf: cfg.time_leaf,
        dual_excl_leaf: if (spec.flags & SIFT_SMETA_DUAL_EXCL) != 0 {
            spec.null_filter_leaf
        } else {
            -1
        },
        max_candidates: SIFT_DIM_RAW_CAP as u32,
        explicit_dims: cfg.explicit_dims,
        is_table: unsafe { sift_pg_store_is_table(scan.store.cast()) },
    };
    let mut raw: [CSiftDimCand; SIFT_DIM_RAW_CAP] = unsafe { core::mem::zeroed() };
    let mut nraw = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_infer(
                &inp,
                (&raw mut reader).cast(),
                raw.as_mut_ptr(),
                &mut nraw,
                eb,
            )
        });
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_host_pg_mcxt_delete(reader.scratch.cast(), &mut eb);
        if (!sift_f2s_dims_finalize(
            raw.as_mut_ptr(),
            nraw,
            cfg_ptr.cast(),
            spec_ptr.cast(),
            plan_ptr.cast(),
        ) && cfg.explicit_dims)
            || (cfg.explicit_dims && usize::from(cfg.shape.ndims) != nexp)
        {
            pg_rs_call(ptr::null_mut(), |eb2| sift_pg_w4_unsupported_dims_err(eb2));
        }
    }
}

/// Replaces `sift_f2s_dims_append` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_append(
    p_ptr: *mut CScopeParts,
    spec_ptr: *mut CScopeBuildSpec,
    plan_ptr: *mut CSiftScopeDimPlan,
) -> bool {
    let p = unsafe { &mut *p_ptr };
    let spec = unsafe { &mut *spec_ptr };
    unsafe { sift_pg_phase_visit_w4(9) };
    let mut leaves = [0u32; SIFT_SCOPE_DIMS_CAP];
    let mut nleaves = 0usize;
    for d in 0..usize::from(spec.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        if spec.dim_desc[d].kind == SIFT_SDIM_DICT {
            leaves[nleaves] = spec.dim_desc[d].leaf as u32;
            nleaves += 1;
        }
    }
    if nleaves == 0 {
        return true;
    }
    let mut nold = 0u32;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            sift_rs_f2a_scope_dict_count(p.meta.cast(), &mut nold, eb)
        })
    };
    let (mut cx, mut seen) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
    unsafe {
        let parent = sift_host_current_mcxt();
        pg_rs_call(p.rel, |eb| {
            let s1 = sift_pg_mcxt_create(
                parent.cast(),
                c"sift scope dim append".as_ptr(),
                true,
                &mut cx,
                eb,
            );
            if s1 != SiftStatus::Ok {
                return s1;
            }
            sift_pg_w4_cdict_create(cx, &mut seen, eb)
        });
    }
    let mut reader = CDimReader {
        scan: ptr::null_mut(),
        resident: p_ptr,
        scratch: unsafe { create_dim_scratch() },
        seen_cx: ptr::null_mut(),
        p: ptr::null_mut(),
        s: ptr::null_mut(),
        part: ptr::null_mut(),
        phys: -1,
        pphys: -1,
    };
    let mut vec: CSiftDimStrVec = unsafe { core::mem::zeroed() };
    let mut ok = false;
    unsafe {
        sift_f2s_dim_vec_init(
            &mut vec,
            (SIFT_SCOPE_DIMS_CAP as u32) * SIFT_SCOPE_DIM_GROUPS,
            sift_f2s_dim_dict_budget(p.sc.cast()),
        );
        sift_pg_phase_visit_w4(10);
        pg_rs_call(p.rel, |eb| {
            sift_rs_f2b_dims_append(
                (&raw mut reader).cast(),
                leaves.as_ptr(),
                nleaves as u32,
                nold,
                seen,
                &mut vec,
                &mut ok,
                eb,
            )
        });
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_host_pg_mcxt_delete(reader.scratch.cast(), &mut eb);
        if ok {
            let n = vec.n.max(1) as usize;
            let ds = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                n * size_of::<*mut c_char>(),
                0,
                false,
                &mut eb,
            )
            .cast::<*mut c_char>();
            let dl = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), n * 4, 0, false, &mut eb)
                .cast::<u32>();
            for c in 0..(vec.n as usize) {
                let it = &*vec.items.add(c);
                *ds.add(c) = it.s;
                *dl.add(c) = it.len;
            }
            let plan = &mut *plan_ptr;
            plan.dict_str = ds;
            plan.dict_len = dl;
            plan.ndict = vec.n;
            plan.lookup = seen;
            p.dim_plan = plan_ptr.cast();
            if plan.ndict > nold {
                spec.append_dict = plan.dict_str.add(nold as usize).cast();
                spec.append_dict_len = plan.dict_len.add(nold as usize);
                spec.append_dict_n = plan.ndict - nold;
            }
        } else {
            let _ = sift_host_pg_mcxt_delete(cx.cast(), &mut eb);
        }
        if !vec.items.is_null() {
            sift_host_free(vec.items.cast());
        }
    }
    ok
}

/// Replaces `sift_f2s_dims_seed` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_seed(b: *mut c_void, plan: *const CSiftScopeDimPlan) {
    if !plan.is_null() && unsafe { (*plan).ndict } > 0 {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_pg_w4_build_seed_strs(
                    b,
                    (*plan).dict_str.cast(),
                    (*plan).dict_len,
                    (*plan).ndict,
                    eb,
                )
            });
        }
    }
}

/// Replaces `sift_f2s_dims_of` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_of(
    cfg_ptr: *mut CScopeCfgFull,
    store_ptr: *const CF2Store,
    meta_ptr: *const SiftScopeMetaC,
) {
    let cfg = unsafe { &mut *cfg_ptr };
    let store = unsafe { &*store_ptr };
    let meta = unsafe { &*meta_ptr };
    cfg.shape.ndims = 0;
    cfg.shape.nrollups = 0;
    cfg.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
    cfg.shape.rollup = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
    if meta.ndims_meta == 0 {
        return;
    }
    let nd = usize::from(meta.ndims_meta).min(SIFT_SCOPE_DIMS_CAP);
    for d in 0..nd {
        let md = unsafe { *(&raw const meta.dim_desc[d]).cast::<CScopeDimDesc>() };
        if i32::from(md.leaf) < 0 || i32::from(md.leaf) >= store.ncols {
            cfg.shape.ndims = 0;
            return;
        }
        cfg.dim_leaf[d] = i32::from(md.leaf);
        cfg.dim_desc[d] = md;
    }
    cfg.shape.ndims = nd as u16;
    cfg.shape.nrollups = meta.nrollups_meta.min(SIFT_SCOPE_ROLLUPS_CAP as u8);
    for r in 0..usize::from(cfg.shape.nrollups) {
        cfg.shape.rollup[r] = meta.rollup_def[r];
    }
    cfg.shape.dim_bins = CSiftMeasMask {
        w: cfg.shape.bin_meas.w,
    }
    .any()
        && (cfg.shape.ndims > 0 || cfg.shape.nrollups > 0);
}

/// Replaces `sift_f2s_dim_reads` (`src/col/f2/scope/dims.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_reads(
    store_ptr: *const CF2Store,
    cfg_ptr: *const CScopeCfgFull,
    leaf: i32,
) -> bool {
    let store = unsafe { &*store_ptr };
    let m = unsafe { dim_col_meta_one(store, &*cfg_ptr, ptr::null(), leaf) };
    unsafe { sift_rs_f2b_dim_reads(&m, !store.spec.key_leaf.is_null()) }
}
