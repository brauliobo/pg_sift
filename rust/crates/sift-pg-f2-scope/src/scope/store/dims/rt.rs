//! Pure-Rust dimension inference, `F2bDimReader` callbacks, and plan setup
//! (replaces part 1 of `src/col/f2/scope/dims.c`).

#![allow(private_interfaces)]

use crate::scope::store::Phase;
pub(crate) use crate::scope::store::pg::sift_pg_cdict_intern;
use crate::scope::store::pg::sift_pg_w4_build_seed_strs;
pub(crate) use crate::scope::store::pg::sift_pg_w4_cdict_create;
pub(crate) use crate::scope::store::pg::sift_pg_w4_decode_keyp;
use crate::scope::store::pg::sift_pg_w4_granule_open_part;
use crate::scope::store::pg::sift_pg_w4_slot_granule_cols;
use crate::scope::store::pg::sift_pg_w4_slot_zone_flags;
use crate::scope::store::pg::sift_pg_w4_unsupported_dims_err;
use core::ffi::{CStr, c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeRollupDefC};
use crate::f2::cube::sdict::{sift_rs_f2a_scope_dict_count, sift_rs_f2a_scope_dict_get};
use sift_pg_base::pg::frame::pg_rs_call;

use crate::scope::store::cfg::maps::sift_f2s_kept;
use crate::scope::store::cfg::maps::sift_f2s_plain_leaf;
use crate::scope::store::cfg::structs::CColDef;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CGranuleView;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::CScopeDimDesc;
use crate::scope::store::cfg::structs::sift_pg_def_map_key;
use crate::scope::store::cfg::structs::sift_pg_granule_ints;
use crate::scope::store::cfg::structs::sift_pg_granule_strs;
use crate::scope::store::cfg::structs::sift_pg_list_has_int;
use crate::scope::store::cfg::structs::sift_pg_list_len;
use crate::scope::store::cfg::structs::sift_pg_list_nth_int;
use crate::scope::store::cfg::structs::sift_pg_part_dict_load;
use crate::scope::store::cfg::structs::sift_pg_slot_leaf_exact;
use crate::scope::store::cfg::structs::sift_pg_slot_phys_direct;
use crate::scope::store::cfg::structs::sift_pg_store_is_table;
use crate::scope::store::delta::rt::sift_host_pg_mcxt_reset;
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::dim_infer::CDimInfer;
use crate::scope::store::dim_infer::CDimPart;
use crate::scope::store::dim_infer::sift_rs_f2b_dims_append;
use crate::scope::store::dim_infer::sift_rs_f2b_dims_infer;
use crate::scope::store::dims::ent_slot::sift_rs_f2b_dim_kex_selective;
use crate::scope::store::dims::p1::CSiftDimCand;
use crate::scope::store::dims::p1::CSiftDimStrVec;
use crate::scope::store::dims::p1::CSiftScopeDimPlan;
use crate::scope::store::dims::p1::sift_f2s_dim_dict_budget;
use crate::scope::store::dims::p1::sift_f2s_dim_vec_init;
use crate::scope::store::dims::slot_ent::DimColMetaFfi;
use crate::scope::store::dims::slot_ent::sift_rs_f2b_dim_reads;
use crate::scope::store::dims::slot_ent::sift_rs_f2b_dim_zones;
use crate::scope::store::dims::slot_ent::sift_rs_f2b_dims_validate_explicit;
use crate::scope::store::lineage::api::sift_f2s_dims_finalize;
use crate::scope::store::list::meas_rt::CScopeCursor;
use crate::scope::store::list::meas_rt::CScopeLeafStats;
use crate::scope::store::list::meas_rt::sift_pg_w4_cursor_part;
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::pg_leaf::sift_host_current_mcxt;
use crate::scope::store::pg_leaf::sift_host_pg_mcxt_delete;
use crate::scope::store::pg_leaf::sift_pg_mcxt_create;
use crate::scope::store::pg_leaf::sift_pg_mcxt_switch;
use crate::scope::store::query_rt::sift_pg_over_slot_gdir;
use crate::scope::store::state::sift_rs_f2b_plan_dict_find;
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::structs::CScopeSlot;

use crate::f2::consts::{SIFT_SCOPE_ROLLUPS_CAP, SIFT_SMETA_DUAL_EXCL};
use crate::f2::scope::common::{
    SIFT_DIM_RAW_CAP, SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_DIMS_CAP, SIFT_SDIM_DICT,
};
const F2B_DIM_PART_SKIP: u8 = 0;
const F2B_DIM_PART_UNREADABLE: u8 = 1;
const F2B_DIM_PART_DICTIONARY: u8 = 2;
const F2B_DIM_PART_GRANULES: u8 = 3;

/// Exact C ABI mirror of `F2bDimReader` (64 bytes).
#[repr(C)]
pub(crate) struct CDimReader {
    pub scan: *mut CScopeCursor,
    pub resident: *mut CScopeParts,
    pub scratch: *mut sift_abi::HostMemCtx,
    pub seen_cx: *mut sift_abi::HostMemCtx,
    pub p: *mut CScopeParts,
    pub s: *mut CScopeSlot,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub phys: i32,
    pub pphys: i32,
}

pub(crate) use crate::scope::store::abi::CScopeBuildSpec;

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
    unsafe { crate::host::sift_cdict_find(cd.cast_mut().cast(), s, len) }
}

#[inline]
pub(crate) fn col_def_is_present(d: &CColDef) -> bool {
    if d.path.is_null() {
        return false;
    }
    let bytes = unsafe { CStr::from_ptr(d.path) }.to_bytes();
    bytes.len() > 8 && bytes.ends_with(b"#present")
}

pub(crate) fn doc_present_leaf(store: &CF2Store, leaf: i32) -> i32 {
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
    r_ptr: *mut CDimReader,
    leaf: u32,
) -> sift_f2_scope_store::dim_infer::IntStats {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let scan = &*(*r_ptr).scan;
        let st = &*scan.stats.cast::<CScopeLeafStats>().add(leaf as usize);
        Phase::IntDimCard.visit();
        sift_f2_scope_store::dim_infer::IntStats {
            nrows: st.shape.nrows,
            nnull: st.shape.nnull,
            range: st.range.then_some((st.min, st.max)),
            nsamples: if (*scan.input).granules > 1 { 2 } else { 1 },
        }
    }
}

pub(crate) unsafe fn sift_f2b_dim_sample(
    r_ptr: *mut CDimReader,
    sample: u32,
    leaf: u32,
    vals: &mut *const i64,
    nulls: &mut *const bool,
    n: &mut u32,
    readable: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *n = 0;
    *readable = false;
    let r = unsafe { &mut *r_ptr };
    crate::try_status!(unsafe { sift_host_pg_mcxt_reset(r.scratch, err) });
    let old = unsafe { sift_pg_mcxt_switch(r.scratch) };
    let status = (|| -> SiftStatus {
        let scan = unsafe { &mut *r.scan };
        let pidx = if sample == 0 {
            0
        } else {
            unsafe { (*scan.input).nparts - 1 }
        };
        let mut p_ptr = ptr::null_mut();
        crate::try_status!(unsafe { sift_pg_w4_cursor_part(r.scan, pidx, &mut p_ptr, err) });
        let s_ptr = unsafe { (*p_ptr).s };
        let mut part = ptr::null_mut();
        crate::try_status!(unsafe { sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err) });
        let mut phys = -1i32;
        let rs = unsafe {
            sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), leaf as i32, false, &mut phys, err)
        };
        if rs != SiftStatus::Ok || phys < 0 {
            return rs;
        }
        let ncols = unsafe { (*part).hdr.ncols } as usize;
        let mut want = vec![false; ncols.max(1)];
        want[phys as usize] = true;
        #[cfg(feature = "testing")]
        {
            scan.samples += 1;
        }
        let g = unsafe { (*s_ptr).phys_first + if sample == 0 { 0 } else { (*s_ptr).ng - 1 } };
        let mut gd = CSiftGranuleDesc::default();
        let mut rec = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_pg_w4_slot_granule_cols(p_ptr, s_ptr, g, want.as_ptr(), &mut gd, &mut rec, err)
        });
        let mut gv: CGranuleView = unsafe { core::mem::zeroed() };
        crate::try_status!(unsafe {
            sift_pg_w4_granule_open_part((*p_ptr).rel, part, rec, gd.data_len, &gd, &mut gv, err)
        });
        let nr = gd.nrows.max(1) as usize;
        let iv = unsafe { crate::f2::scope::store::common::host_alloc_cur(nr * 8, false, err) }
            .cast::<i64>();
        let nl = unsafe { crate::f2::scope::store::common::host_alloc_cur(nr, false, err) }
            .cast::<bool>();
        if iv.is_null() || nl.is_null() {
            return SiftStatus::ErrOom;
        }
        crate::try_status!(unsafe { sift_pg_granule_ints(&gv, phys, iv, nl, err) });
        *vals = iv;
        *nulls = nl;
        *n = u32::from(gd.nrows);
        *readable = true;
        SiftStatus::Ok
    })();
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    status
}

pub(crate) unsafe fn sift_f2b_dim_nparts(r_ptr: *const CDimReader) -> u32 {
    let r = unsafe { &*r_ptr };
    if !r.scan.is_null() {
        unsafe { (*(*r.scan).input).nparts }
    } else {
        unsafe { (*r.resident).n as u32 }
    }
}

pub(crate) unsafe fn sift_f2b_dim_part(
    r_ptr: *mut CDimReader,
    i: u32,
    leaf: u32,
    is_child: bool,
    out: &mut CDimPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *out = CDimPart {
        dict_bytes: ptr::null(),
        dict_off: ptr::null(),
        len: 0,
        state: F2B_DIM_PART_SKIP,
    };
    let r = unsafe { &mut *r_ptr };
    if !r.scan.is_null() {
        crate::try_status!(unsafe { sift_pg_w4_cursor_part(r.scan, i, &mut r.p, err) });
        r.s = unsafe { (*r.p).s };
    } else {
        r.p = r.resident;
        r.s = unsafe { (*r.p).s.add(i as usize) };
        if u64::from(unsafe { (*r.s).base }) < unsafe { (*(*r.resident).meta).hdr.total_granules } {
            return SiftStatus::Ok;
        }
    }
    crate::try_status!(unsafe { sift_pg_over_slot_part(r.p, r.s, &mut r.part, err) });
    crate::try_status!(unsafe {
        sift_pg_slot_phys_direct(r.p, r.s.cast(), leaf as i32, false, &mut r.phys, err)
    });
    if is_child {
        let st = unsafe { &*(*r.p).store.cast::<CF2Store>() };
        let par = i32::from(unsafe { (*(*st.schema).cols.add(leaf as usize)).parent });
        crate::try_status!(unsafe {
            sift_pg_slot_phys_direct(r.p, r.s.cast(), par, false, &mut r.pphys, err)
        });
    } else {
        r.pphys = -1;
    }
    if r.phys < 0 {
        out.state = F2B_DIM_PART_UNREADABLE;
        return SiftStatus::Ok;
    }
    if !r.resident.is_null() {
        Phase::StrDimScan.visit();
    }
    let mut dict = ptr::null();
    crate::try_status!(unsafe {
        sift_pg_part_dict_load((*r.p).rel, r.part, r.phys, &mut dict, err)
    });
    if !dict.is_null() && !is_child {
        let d = unsafe { &*dict };
        *out = CDimPart {
            dict_bytes: d.bytes,
            dict_off: d.off,
            len: d.n,
            state: F2B_DIM_PART_DICTIONARY,
        };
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
    r_ptr: *mut CDimReader,
    off: u32,
    cells: &mut *const CSiftStrCell,
    n: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *cells = ptr::null();
    *n = 0;
    let r = unsafe { &mut *r_ptr };
    crate::try_status!(unsafe { sift_host_pg_mcxt_reset(r.scratch, err) });
    let old = unsafe { sift_pg_mcxt_switch(r.scratch) };
    let status = (|| -> SiftStatus {
        let ncols = unsafe { (*r.part).hdr.ncols } as usize;
        let mut want = vec![false; ncols.max(1)];
        want[r.phys as usize] = true;
        if r.pphys >= 0 {
            want[r.pphys as usize] = true;
        }
        let g = unsafe { (*r.s).phys_first + off };
        let mut gd = CSiftGranuleDesc::default();
        let mut rec = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_pg_w4_slot_granule_cols(r.p, r.s, g, want.as_ptr(), &mut gd, &mut rec, err)
        });
        let mut gv: CGranuleView = unsafe { core::mem::zeroed() };
        crate::try_status!(unsafe {
            sift_pg_w4_granule_open_part((*r.p).rel, r.part, rec, gd.data_len, &gd, &mut gv, err)
        });
        let mut nc = u32::from(gd.nrows);
        if r.pphys >= 0 {
            let nr = gd.nrows.max(1) as usize;
            let mut lens = vec![0i64; nr];
            let mut lnl = vec![false; nr];
            crate::try_status!(unsafe {
                sift_pg_granule_ints(&gv, r.pphys, lens.as_mut_ptr(), lnl.as_mut_ptr(), err)
            });
            nc = 0;
            for row in 0..usize::from(gd.nrows) {
                if !lnl[row] && lens[row] > 0 {
                    nc += lens[row] as u32;
                }
            }
        }
        if nc > 0 {
            let bytes = (nc as usize) * size_of::<CSiftStrCell>();
            let out = unsafe { crate::scope::store::common::host_alloc_cur(bytes, false, err) }
                .cast::<CSiftStrCell>();
            if out.is_null() {
                return SiftStatus::ErrOom;
            }
            crate::try_status!(unsafe { sift_pg_granule_strs(&gv, r.phys, out, err) });
            *cells = out;
            *n = nc;
        }
        SiftStatus::Ok
    })();
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    status
}

pub(crate) unsafe fn sift_f2b_dim_stored_str(
    r_ptr: *mut CDimReader,
    code: u32,
    s: &mut *const u8,
    len: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *r_ptr };
    crate::try_status!(unsafe { sift_host_pg_mcxt_reset(r.scratch, err) });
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
        *s = out_s.cast();
    }
    rs
}

pub(crate) unsafe fn sift_f2b_dim_seen_begin(
    r_ptr: *mut CDimReader,
    seen: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *r_ptr };
    let parent = sift_host_current_mcxt();
    crate::try_status!(unsafe {
        sift_pg_mcxt_create(
            parent,
            c"sift scope dim distinct".as_ptr(),
            true,
            &mut r.seen_cx,
            err,
        )
    });
    unsafe { sift_pg_w4_cdict_create(r.seen_cx, seen, err) }
}

pub(crate) unsafe fn sift_f2b_dim_seen_end(r_ptr: *mut CDimReader) {
    let r = unsafe { &mut *r_ptr };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_host_pg_mcxt_delete(r.seen_cx, &mut eb) };
}

/* ---- 2. Public C-ABI dimension functions (part 1) ---- */

fn key_order_leaf(store: &CF2Store, leaf: i32) -> bool {
    (0..store.nkey.clamp(0, 8) as usize).any(|k| i32::from(store.key_cols[k]) == leaf)
}

/// Replaces `sift_f2s_dim_leaf_exact_all` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dim_leaf_exact_all(p_ptr: *mut CScopeParts, leaf: i32) -> bool {
    let mut res = true;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            let p = &*p_ptr;
            for i in 0..p.n.max(0) as usize {
                let s = p.s.add(i);
                let mut phys = -1i32;
                crate::try_status!(sift_pg_slot_phys_direct(
                    p_ptr,
                    s.cast(),
                    leaf,
                    true,
                    &mut phys,
                    eb
                ));
                let mut ex = false;
                if phys >= 0 {
                    crate::try_status!(sift_pg_slot_leaf_exact(p_ptr, s.cast(), phys, &mut ex, eb));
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
pub(crate) unsafe fn sift_f2s_dim_key_exists_selective(p_ptr: *mut CScopeParts, leaf: i32) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &*p_ptr;
        let total: u32 = (0..p.n.max(0) as usize).map(|i| (*p.s.add(i)).ng).sum();
        if total == 0 {
            return false;
        }
        let (mut nr, mut zf) = (
            Vec::with_capacity(total as usize),
            Vec::with_capacity(total as usize),
        );

        pg_rs_call(p.rel, |eb| {
            for i in 0..p.n.max(0) as usize {
                let s = p.s.add(i);
                let mut gd_arr = ptr::null();
                crate::try_status!(sift_pg_over_slot_gdir(p_ptr, s.cast(), &mut gd_arr, eb));
                let pf = (*s).phys_first;
                for off in 0..(*s).ng {
                    let g = pf + off;
                    nr.push((*gd_arr.add(g as usize)).nrows);
                    let mut flags = 0u32;
                    crate::try_status!(sift_pg_w4_slot_zone_flags(
                        p_ptr, s, leaf, g, &mut flags, eb
                    ));
                    zf.push(flags);
                }
            }
            SiftStatus::Ok
        });
        sift_rs_f2b_dim_kex_selective(nr.as_ptr(), zf.as_ptr(), total)
    }
}

/// Replaces `sift_f2s_plan_dict_find` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_plan_dict_find(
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
        col_type: d.r#type,
        is_present: col_def_is_present(d),
        is_map_key: unsafe { sift_pg_def_map_key(d_ptr) },
        has_path,
        is_jkey,
        is_key_order: key_order_leaf(store, leaf),
        kept: unsafe { sift_f2s_kept(core::ptr::from_ref(store).cast(), cfg.spec.cast(), leaf) },
        plain_leaf: unsafe { sift_f2s_plain_leaf(d_ptr.cast()) },
        inexact: st.is_some_and(|x| x.inexact),
        present: st.is_some_and(|x| x.present),
        absent: st.is_some_and(|x| x.absent),
        pad0: [0; 6],
    }
}

/// Replaces `sift_f2s_dim_zones` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe extern "C" fn sift_f2s_dim_zones(
    store: *const CF2Store,
    cfg: *const CScopeCfgFull,
    leaf: i32,
) -> bool {
    let c = unsafe { &*cfg };
    let m = unsafe { dim_col_meta_one(&*store, c, ptr::null(), leaf) };
    let in_exp = c.explicit_dims && unsafe { sift_pg_list_has_int(c.dims.cast(), leaf) };
    sift_rs_f2b_dim_zones(
        &m,
        leaf,
        c.member_leaf,
        c.time_leaf,
        c.explicit_dims,
        in_exp,
    )
}

/// Replaces `sift_f2s_dims_reset` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dims_reset(
    cfg_ptr: *mut CScopeCfgFull,
    spec_ptr: *mut CScopeBuildSpec,
    plan_ptr: *mut CSiftScopeDimPlan,
) {
    unsafe { ptr::write_bytes(plan_ptr, 0, 1) };
    let (cfg, spec) = unsafe { (&mut *cfg_ptr, &mut *spec_ptr) };
    cfg.shape.ndims = 0;
    cfg.shape.nrollups = 0;
    cfg.shape.rollup = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
    cfg.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
    spec.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
}

#[inline]
fn create_dim_scratch() -> *mut sift_abi::HostMemCtx {
    let mut cx = ptr::null_mut();
    unsafe {
        let parent = sift_host_current_mcxt();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_mcxt_create(parent, c"sift scope dim sample".as_ptr(), true, &mut cx, eb)
        });
    }
    cx
}

/// Replaces `sift_f2s_dims_infer` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe extern "C" fn sift_f2s_dims_infer(
    scan_ptr: *mut CScopeCursor,
    cfg_ptr: *mut CScopeCfgFull,
    spec_ptr: *mut CScopeBuildSpec,
    plan_ptr: *mut CSiftScopeDimPlan,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let scan = &*scan_ptr;
        let (store, cfg, spec) = (
            &*scan.store.cast::<CF2Store>(),
            &mut *cfg_ptr,
            &mut *spec_ptr,
        );
        sift_f2s_dims_reset(cfg_ptr, spec_ptr, plan_ptr);
        let ncols = store.ncols.max(0) as usize;
        let cols: Vec<DimColMetaFfi> = (0..ncols)
            .map(|c| dim_col_meta_one(store, cfg, scan.stats.cast(), c as i32))
            .collect();
        let nexp = sift_pg_list_len(cfg.dims).max(0) as usize;
        let el: Vec<i32> = (0..nexp)
            .map(|k| sift_pg_list_nth_int(cfg.dims, k as i32))
            .collect();
        if nexp > 0
            && !sift_rs_f2b_dims_validate_explicit(
                cols.as_ptr(),
                ncols as u32,
                el.as_ptr(),
                nexp as u32,
            )
        {
            pg_rs_call(ptr::null_mut(), |eb| sift_pg_w4_unsupported_dims_err(eb));
        }
        if (*scan.input).nparts == 0 {
            spec.shape = cfg.shape;
            spec.dim_desc = cfg.dim_desc;
            return;
        }
        let mut reader = CDimReader {
            scan: scan_ptr,
            resident: ptr::null_mut(),
            scratch: create_dim_scratch(),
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
            dict_budget: sift_f2s_dim_dict_budget(cfg_ptr.cast()),
            member_leaf: cfg.member_leaf,
            time_leaf: cfg.time_leaf,
            dual_excl_leaf: if (spec.flags & SIFT_SMETA_DUAL_EXCL) != 0 {
                i32::from(spec.null_filter_leaf)
            } else {
                -1
            },
            max_candidates: SIFT_DIM_RAW_CAP as u32,
            explicit_dims: cfg.explicit_dims,
            is_table: sift_pg_store_is_table(scan.store),
        };
        let mut raw: [CSiftDimCand; SIFT_DIM_RAW_CAP] = core::mem::zeroed();
        let mut nraw = 0u32;
        {
            crate::pg_result(ptr::null_mut(), || {
                sift_rs_f2b_dims_infer(&inp, (&raw mut reader).cast(), raw.as_mut_ptr(), &mut nraw)
            });
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_host_pg_mcxt_delete(reader.scratch, &mut eb);
            if (!sift_f2s_dims_finalize(
                raw.as_mut_ptr(),
                nraw,
                cfg_ptr.cast(),
                spec_ptr.cast(),
                plan_ptr,
            ) && cfg.explicit_dims)
                || (cfg.explicit_dims && usize::from(cfg.shape.ndims) != nexp)
            {
                pg_rs_call(ptr::null_mut(), |eb2| sift_pg_w4_unsupported_dims_err(eb2));
            }
        }
    }
}

/// Replaces `sift_f2s_dims_append` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dims_append(
    p_ptr: *mut CScopeParts,
    spec_ptr: *mut CScopeBuildSpec,
    plan_ptr: *mut CSiftScopeDimPlan,
) -> bool {
    let (p, spec) = unsafe { (&mut *p_ptr, &mut *spec_ptr) };
    Phase::DimsAppend.visit();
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
    let (mut cx, mut seen) = (
        ptr::null_mut::<sift_abi::HostMemCtx>(),
        ptr::null_mut::<c_void>(),
    );
    unsafe {
        let parent = sift_host_current_mcxt();
        pg_rs_call(p.rel, |eb| {
            crate::try_status!(sift_pg_mcxt_create(
                parent,
                c"sift scope dim append".as_ptr(),
                true,
                &mut cx,
                eb,
            ));
            sift_pg_w4_cdict_create(cx, &mut seen, eb)
        });
    }
    let mut reader = CDimReader {
        scan: ptr::null_mut(),
        resident: p_ptr,
        scratch: create_dim_scratch(),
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
        Phase::SeedOldDict.visit();
        crate::pg_result(p.rel, || {
            sift_rs_f2b_dims_append(
                (&raw mut reader).cast(),
                leaves.as_ptr(),
                nleaves as u32,
                nold,
                seen,
                &mut vec,
                &mut ok,
            )
        });
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_host_pg_mcxt_delete(reader.scratch, &mut eb);
        if ok {
            let n = vec.n.max(1) as usize;
            let ds = crate::f2::scope::store::common::host_alloc_cur(
                n * size_of::<*mut c_char>(),
                false,
                &mut eb,
            )
            .cast::<*mut c_char>();
            let dl = crate::f2::scope::store::common::host_alloc_cur(n * 4, false, &mut eb)
                .cast::<u32>();
            for (c, it) in sift_pg_base::guard::opt_slice(vec.items, vec.n as usize)
                .iter()
                .enumerate()
            {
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
            let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
        }
        if !vec.items.is_null() {
            sift_host_free(vec.items);
        }
    }
    ok
}

/// Replaces `sift_f2s_dims_seed` (`src/col/f2/scope/dims.c`).
pub(crate) unsafe fn sift_f2s_dims_seed(
    b: *mut crate::cube::abi::RustScopeBuild,
    plan: *const CSiftScopeDimPlan,
) {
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
    let (cfg, store, meta) = unsafe { (&mut *cfg_ptr, &*store_ptr, &*meta_ptr) };
    cfg.shape.ndims = 0;
    cfg.shape.nrollups = 0;
    cfg.dim_desc = [CScopeDimDesc::default(); SIFT_SCOPE_DIMS_CAP];
    cfg.shape.rollup = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
    if meta.ndims_meta == 0 {
        return;
    }
    let nd = usize::from(meta.ndims_meta).min(SIFT_SCOPE_DIMS_CAP);
    for d in 0..nd {
        let md = unsafe { *(&raw const meta.dim_desc[d]) };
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
pub(crate) unsafe fn sift_f2s_dim_reads(
    store_ptr: *const CF2Store,
    cfg_ptr: *const CScopeCfgFull,
    leaf: i32,
) -> bool {
    let store = unsafe { &*store_ptr };
    let m = unsafe { dim_col_meta_one(store, &*cfg_ptr, ptr::null(), leaf) };
    sift_rs_f2b_dim_reads(&m, !store.spec.key_leaf.is_null())
}
