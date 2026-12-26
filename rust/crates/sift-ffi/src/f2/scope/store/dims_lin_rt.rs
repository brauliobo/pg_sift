//! Pure-Rust lineage-remap helpers and dims P1/hold/layout runtime
//! orchestration (replaces part 1 of `src/host_pg/f2_scope_pg_dims_h.c`).

pub(crate) use super::pg_host::{
    sift_pg_cdict_intern, sift_pg_col_def_is_present, sift_pg_dim_plan_read_fs,
    sift_pg_dim_plan_write_fs, sift_pg_dims_finalize, sift_pg_dims_hold_leaf, sift_pg_dims_reset,
    sift_pg_mpost_build_layout, sift_pg_phase_visit_lin, sift_pg_u64set_has,
};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_free, sift_host_realloc};
use crate::f2::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC, SiftScopeRollupDefC};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_read, sift_scope_absorbed_delta, sift_scope_absorbed_span_rows,
};
use crate::f2::cube::sdict::sift_rs_f2a_scope_dict_get;

use super::cfg_rt::{
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_key_order_leaf, sift_f2b_hook_cfg_plain_leaf,
};
use super::cfg_structs::{CF2Store, CScopeCfgFull, CScopeDimDesc, sift_pg_def_map_key};
use super::dims_p1::{CSiftDimCand, CSiftScopeDimPlan};
use super::dims_slot_ent::DimColMetaFfi;
use super::hooks_exec::sift_rs_f2b_dims_from_p1_select;
use super::lineage_remap::{CScopeGenerationRunV3, CSiftLineageGranMap};
use super::pg_leaf::{sift_f2b_hook_bytes_read, sift_pg_invariant_fail};
use super::prebuilt_lineage::{CSiftLineageEvent, CSiftLineageLog};
use super::structs::CScopeParts;
use super::syn_rt::CSiftF2ScopeLayout;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_LINEAGE_F_FOLDED_DELTA;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_LINEAGE_GMAP_EXCISED;
use crate::f2::scope::common::SIFT_DIM_RAW_CAP;
const SIFT_SCOPE_LAYOUT_DIMS: usize = 8;
const SIFT_SCOPE_LAYOUT_ROLLUPS: usize = 4;
const SIFT_SCOPE_LAYOUT_FLAGS: usize = 3;
const SIFT_SCOPE_LAYOUT_FLAG_LEN: usize = 64;
use crate::f2::scope::common::SIFT_SDIM_ARR_FLAGS;
use crate::f2::scope::common::SIFT_SDIM_DICT;
use crate::f2::scope::common::SIFT_SDIM_INT;
use crate::f2::scope::common::SIFT_SDIM_KEY_EXISTS;

/// Exact C ABI mirror of `SiftHandoffAffPart` (80 bytes).
#[repr(C)]
pub(crate) struct CHandoffAffPart {
    pub _pad0: [u8; 16],
    pub pdir_pad: [u8; 8],
    pub generation_runs_off: u64,
    pub pdir_tail: [u8; 24],
    pub _pad1: u32,
    pub rcnt: u32,
    pub local_off: u32,
    pub _pad2: [u8; 12],
}

/// Exact C ABI mirror of `SiftScopeBuildSpec` (2688 bytes).
#[repr(C)]
pub(crate) struct CScopeBuildSpec {
    pub shape: crate::f2::cube::abi::SiftScopeShapeC,
    pub _pad0: [u8; 2228],
    pub dim_desc: [CScopeDimDesc; 8],
    pub _pad1: [u8; 196],
}

const _: () = {
    assert!(size_of::<CScopeBuildSpec>() == 2688);
    assert!(offset_of!(CScopeBuildSpec, dim_desc) == 2300);
    assert!(size_of::<CHandoffAffPart>() == 80);
    assert!(offset_of!(CHandoffAffPart, generation_runs_off) == 24);
    assert!(offset_of!(CHandoffAffPart, rcnt) == 60);
    assert!(offset_of!(CHandoffAffPart, local_off) == 64);
};

#[inline]
pub(crate) unsafe fn sift_pg_cdict_find(seen: *mut c_void, s: *const c_char, len: u32) -> i64 {
    unsafe { crate::am_table_ffi::f1_dict::sift_cdict_find(seen.cast(), s, len) }
}

#[inline]
pub(crate) unsafe fn sift_pg_gen_map_find(gm: *const c_void, key: u64, val: *mut u32) -> bool {
    unsafe { super::slot_rt::sift_f2s_gen_map_find(gm.cast(), key, val) }
}

#[inline]
pub(crate) unsafe fn sift_pg_spec_shape(spec: *mut c_void, cfg: *const c_void) {
    unsafe { super::build_rt::spec_copy_shape(&mut *spec.cast(), &*cfg.cast()) };
}

/* ---- 1. lineage_remap hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_lineage_map_holds(
    ev_ptr: *const c_void,
    gm_ptr: *const CSiftLineageGranMap,
    absorbed_ptr: *const c_void,
    read_bloom: u64,
) -> bool {
    let ev = unsafe { &*ev_ptr.cast::<CSiftLineageEvent>() };
    let gm = unsafe { &*gm_ptr };
    let ab = absorbed_ptr.cast::<SiftScopeAbsorbedC>();
    let old_fold = ev.extra_fields[0] as *const u64;
    let folded_att_bloom = ev.extra_fields[1];
    let has_folded_bloom = (ev.extra_fields[2] & 0xff) != 0;
    let di = (ev.hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0
        && has_folded_bloom
        && read_bloom != 0
        && (folded_att_bloom & read_bloom) == 0;
    unsafe { sift_pg_phase_visit_lin(1) };
    for j in 0..usize::from(ev.hdr.nold) {
        let op = unsafe { &*ev.old_parts.add(j) };
        if op.part_gen == gm.old_gen {
            let fd = if di || old_fold.is_null() {
                0
            } else {
                unsafe { *old_fold.add(j) }
            };
            let d = unsafe { sift_scope_absorbed_delta(ab, gm.old_gen) };
            let dig = if d.is_null() {
                0
            } else {
                unsafe { (*d).digest }
            };
            if fd != dig {
                return false;
            }
            return if (gm.flags & SIFT_LINEAGE_GMAP_EXCISED) != 0 {
                op.ndead == unsafe { sift_scope_absorbed_span_rows(ab, gm.old_gen, 0, u32::MAX) }
            } else {
                (unsafe {
                    sift_scope_absorbed_span_rows(ab, gm.old_gen, gm.old_granule, gm.ngranules)
                }) == 0
            };
        }
    }
    false
}

pub(crate) unsafe fn sift_f2b_hook_lineage_plan_init(
    old_ptr: *const c_void,
    log_ptr: *const c_void,
    ab_buf: *mut c_void,
    mg: *mut u64,
    nev: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    const _: () = assert!(size_of::<SiftScopeAbsorbedC>() <= 128);
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let log = unsafe { &*log_ptr.cast::<CSiftLineageLog>() };
    unsafe { sift_pg_phase_visit_lin(2) };
    let rs = unsafe {
        sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed).cast(), ab_buf.cast(), err)
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe {
        *mg = old.hdr.max_part_gen;
        *nev = log.nevents;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_lineage_aff_read_runs(
    old_ptr: *const c_void,
    aff_ptr: *mut c_void,
    a: u32,
    runs: *mut CScopeGenerationRunV3,
    rcnt: *mut u32,
    loff: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let aff = unsafe { &*aff_ptr.cast::<CHandoffAffPart>().add(a as usize) };
    unsafe {
        *rcnt = aff.rcnt;
        *loff = aff.local_off;
    }
    if aff.rcnt > 0 {
        let elem_sz = 24usize;
        return unsafe {
            sift_f2b_hook_bytes_read(
                (&raw const old.part_dir).cast(),
                aff.generation_runs_off,
                u64::from(aff.rcnt) * (elem_sz as u64),
                runs.cast::<u8>()
                    .add((aff.local_off as usize) * elem_sz)
                    .cast(),
                err,
            )
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_lineage_aff_set_off(aff: *mut c_void, a: u32, loff: u32) {
    unsafe { (*aff.cast::<CHandoffAffPart>().add(a as usize)).local_off = loff };
}

pub(crate) unsafe fn sift_f2b_hook_lineage_ev_info(
    log_ptr: *const c_void,
    e: u32,
    evp: *mut *const c_void,
    fl: *mut u32,
    pid: *mut u64,
    nm: *mut u32,
    gm: *mut *const CSiftLineageGranMap,
) {
    let log = unsafe { &*log_ptr.cast::<CSiftLineageLog>() };
    let ev = unsafe { &*log.events.add(e as usize) };
    unsafe {
        *evp = (ev as *const CSiftLineageEvent).cast();
        *fl = ev.hdr.flags;
        *pid = ev.hdr.part_id;
        *nm = u32::from(ev.hdr.nmap);
        *gm = ev.gran_map.cast();
    }
}

pub(crate) unsafe fn sift_f2b_hook_gen_map_find(
    gm: *const c_void,
    key: u64,
    val: *mut u32,
) -> bool {
    unsafe { sift_pg_gen_map_find(gm, key, val) }
}

pub(crate) unsafe fn sift_f2b_hook_u64set_has(set: *const c_void, key: u64) -> bool {
    unsafe { sift_pg_u64set_has(set, key) }
}

/* ---- 2. dims_p1 hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_cdict_find(
    seen: *mut c_void,
    s: *const c_char,
    len: u32,
) -> i64 {
    unsafe { sift_pg_cdict_find(seen, s, len) }
}

pub(crate) unsafe fn sift_f2b_hook_cdict_intern(
    seen: *mut c_void,
    s: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_cdict_intern(seen, s, len, ptr::null_mut(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_dim_repalloc(
    old_ptr: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { sift_host_realloc(old_ptr, ptr::null_mut(), bytes.max(1), err) };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe { *out_ptr = p };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_dims_cfg_explicit(cfg: *const c_void) -> bool {
    unsafe { (*cfg.cast::<CScopeCfgFull>()).explicit_dims }
}

pub(crate) unsafe fn sift_f2b_hook_dims_flag_invariant(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_pg_invariant_fail(
            c"scope dims: flag string missing from canonical dict".as_ptr(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_dim_plan_write_fs(
    fs: *mut c_void,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_dim_plan_write_fs(fs, name, plan, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dim_plan_read_fs(
    fs: *mut c_void,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_dim_plan_read_fs(fs, name, n, dbytes, plan, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dims_finalize_apply(
    cfg_ptr: *mut c_void,
    spec_ptr: *mut c_void,
    cands: *const CSiftDimCand,
    ncands: u32,
    rollups: *const [u8; 2],
    nrollups: u32,
) {
    let cfg = unsafe { &mut *cfg_ptr.cast::<CScopeCfgFull>() };
    let spec = unsafe { &mut *spec_ptr.cast::<CScopeBuildSpec>() };
    cfg.shape.ndims = ncands as u16;
    for d in 0..(ncands as usize) {
        let cd = unsafe { (*cands.add(d)).desc };
        let dd = CScopeDimDesc {
            leaf: cd.leaf,
            kind: cd.kind,
            nflag_codes: cd.nflag_codes,
            wide_dict: cd.wide_dict,
            flag_codes: cd.flag_codes,
            _pad: cd.pad,
        };
        cfg.dim_leaf[d] = i32::from(dd.leaf);
        cfg.dim_desc[d] = dd;
        spec.dim_desc[d] = dd;
    }
    for r in 0..(nrollups as usize) {
        let rp = unsafe { *rollups.add(r) };
        cfg.shape.rollup[r] = SiftScopeRollupDefC {
            nd: 2,
            dim: [rp[0], rp[1], 0, 0, 0, 0],
        };
    }
    cfg.shape.nrollups = nrollups as u8;
    let any_bin = (cfg.shape.bin_meas.w[0] | cfg.shape.bin_meas.w[1]) != 0;
    cfg.shape.dim_bins = any_bin && (cfg.shape.ndims > 0 || cfg.shape.nrollups > 0);
    unsafe { sift_pg_spec_shape(spec_ptr, cfg_ptr) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_dims_from_p1_run(
    st_ptr: *const c_void,
    cd_ptr: *const c_void,
    cfg_ptr: *mut c_void,
    excl_leaf: i32,
    spec_ptr: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rs = unsafe { sift_pg_dims_reset(cfg_ptr, spec_ptr, plan, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let cfg = unsafe { &*cfg_ptr.cast::<CScopeCfgFull>() };
    if cfg.explicit_dims || cd_ptr.is_null() {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let cd = unsafe { &*cd_ptr.cast::<super::cfg_structs::CBuildSharedCodecs>() };
    if cd.scope_cols.is_null() || cd.ncols != st.ncols {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    if cd.total_rows == 0 {
        unsafe {
            sift_pg_spec_shape(spec_ptr, cfg_ptr);
            *ok_out = true;
        }
        return SiftStatus::Ok;
    }
    let ncols = st.ncols.max(0) as usize;
    let cols = unsafe { (*st.schema).cols };
    let mut cm = Vec::with_capacity(ncols.max(1));
    for i in 0..ncols {
        let d = unsafe { &*cols.add(i) };
        let has_path = !d.path.is_null() && unsafe { *d.path != 0 };
        let is_jkey = d.parent < 0
            && d.kind == SIFT_COLK_SCALAR
            && has_path
            && !st.spec.key_leaf.is_null()
            && unsafe { *st.spec.key_leaf.add(i) };
        let parent_kind = if d.parent >= 0 {
            unsafe { (*cols.add(d.parent as usize)).kind }
        } else {
            0
        };
        cm.push(DimColMetaFfi {
            parent: i32::from(d.parent),
            flags: u32::from(d.flags),
            lanes: u16::from(d.lanes),
            lane: u16::from(d.lane),
            parent_kind,
            kind: d.kind,
            store: d.store,
            col_type: d.col_type,
            is_present: unsafe {
                sift_pg_col_def_is_present((d as *const super::cfg_structs::CColDef).cast())
            },
            is_map_key: unsafe { sift_pg_def_map_key(d) },
            has_path,
            is_jkey,
            is_key_order: unsafe { sift_f2b_hook_cfg_key_order_leaf(st_ptr, i as i32) },
            kept: unsafe { sift_f2b_hook_cfg_kept(st_ptr, cfg.spec.cast(), i as i32) },
            plain_leaf: unsafe {
                sift_f2b_hook_cfg_plain_leaf((d as *const super::cfg_structs::CColDef).cast())
            },
            ..DimColMetaFfi::default()
        });
    }
    let mut raw = [unsafe { core::mem::zeroed::<CSiftDimCand>() }; SIFT_DIM_RAW_CAP];
    let mut nraw = 0u32;
    let rs = unsafe {
        sift_rs_f2b_dims_from_p1_select(
            cm.as_ptr(),
            cd.scope_cols.cast(),
            cd.non_null,
            ncols as u32,
            cd.total_rows,
            cfg.member_leaf,
            cfg.time_leaf,
            excl_leaf,
            raw.as_mut_ptr(),
            &mut nraw,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { sift_pg_dims_finalize(raw.as_mut_ptr(), nraw, cfg_ptr, spec_ptr, plan, ok_out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dims_hold_run(
    p_ptr: *mut c_void,
    cfg_ptr: *const c_void,
    spec_ptr: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let st = unsafe { &*p.store.cast::<CF2Store>() };
    let cfg = unsafe { &*cfg_ptr.cast::<CScopeCfgFull>() };
    let spec = unsafe { &*spec_ptr.cast::<CScopeBuildSpec>() };
    let cols = unsafe { (*st.schema).cols };
    let mut ok = true;
    for d in 0..usize::from(spec.shape.ndims) {
        if !ok {
            break;
        }
        let desc = &spec.dim_desc[d];
        let lf = i32::from(desc.leaf);
        if lf < 0
            || lf >= st.ncols
            || lf == cfg.member_leaf
            || lf == cfg.time_leaf
            || lf == p.excl_leaf
        {
            ok = false;
            break;
        }
        let col = unsafe { &*cols.add(lf as usize) };
        let rs = match desc.kind {
            SIFT_SDIM_INT => unsafe { sift_pg_dims_hold_leaf(p_ptr, lf, 0, &mut ok, err) },
            SIFT_SDIM_DICT => {
                let kind = if col.path.is_null() || unsafe { *col.path == 0 } {
                    0
                } else {
                    1
                };
                unsafe { sift_pg_dims_hold_leaf(p_ptr, lf, kind, &mut ok, err) }
            }
            SIFT_SDIM_KEY_EXISTS => unsafe { sift_pg_dims_hold_leaf(p_ptr, lf, 2, &mut ok, err) },
            SIFT_SDIM_ARR_FLAGS => {
                if col.parent < 0 {
                    ok = false;
                    SiftStatus::Ok
                } else {
                    let s1 = unsafe {
                        sift_pg_dims_hold_leaf(p_ptr, i32::from(col.parent), 1, &mut ok, err)
                    };
                    if s1 == SiftStatus::Ok && ok {
                        unsafe { sift_pg_dims_hold_leaf(p_ptr, lf, 1, &mut ok, err) }
                    } else {
                        s1
                    }
                }
            }
            _ => SiftStatus::Ok,
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_dims_layout_run(
    st_ptr: *const c_void,
    meta_ptr: *const c_void,
    out_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let meta = unsafe { &*meta_ptr.cast::<SiftScopeMetaC>() };
    let out = unsafe { &mut *out_ptr.cast::<CSiftF2ScopeLayout>() };
    out.ndims = 0;
    out.nrollups = 0;
    if meta.ndims_meta == 0 {
        return SiftStatus::Ok;
    }
    let cols = unsafe { (*st.schema).cols };
    let n = usize::from(meta.ndims_meta).min(SIFT_SCOPE_LAYOUT_DIMS);
    let mut ok = true;
    for d in 0..n {
        let desc = &meta.dim_desc[d];
        let lf = i32::from(desc.leaf);
        if lf < 0 || lf >= st.ncols {
            ok = false;
            break;
        }
        let col = unsafe { &*cols.add(lf as usize) };
        let ld = &mut out.dims[d];
        ld.col = i32::from(col.attno);
        ld.path = if (!col.path.is_null() && unsafe { *col.path != 0 }) || col.parent >= 0 {
            lf + 1
        } else {
            0
        };
        ld.kind = desc.kind;
        ld.nflags = 0;
        ld.flags = [[0; SIFT_SCOPE_LAYOUT_FLAG_LEN]; SIFT_SCOPE_LAYOUT_FLAGS];
        if desc.kind == SIFT_SDIM_ARR_FLAGS {
            let nf = usize::from(desc.nflag_codes).min(SIFT_SCOPE_LAYOUT_FLAGS);
            for b in 0..nf {
                let mut owned: *mut c_char = ptr::null_mut();
                let mut len = 0u32;
                let mut str_p: *const c_char = ptr::null();
                let rs = unsafe {
                    sift_rs_f2a_scope_dict_get(
                        meta_ptr,
                        desc.flag_codes[b],
                        &mut len,
                        &mut owned,
                        &mut str_p,
                        err,
                    )
                };
                if rs != SiftStatus::Ok {
                    return rs;
                }
                ld.nflags = (b + 1) as u8;
                if !str_p.is_null() && (len as usize) < SIFT_SCOPE_LAYOUT_FLAG_LEN {
                    let src = unsafe { slice::from_raw_parts(str_p.cast::<u8>(), len as usize) };
                    ld.flags[b][..len as usize].copy_from_slice(src);
                    ld.flags[b][len as usize] = 0;
                }
                if !owned.is_null() {
                    unsafe { sift_host_free(owned.cast()) };
                }
            }
        }
    }
    if ok {
        out.ndims = n as i32;
        let nr = usize::from(meta.nrollups_meta).min(SIFT_SCOPE_LAYOUT_ROLLUPS);
        out.nrollups = nr as i32;
        for r in 0..nr {
            out.rollups[r].nd = meta.rollup_def[r].nd;
            out.rollups[r]
                .dim
                .copy_from_slice(&meta.rollup_def[r].dim[..3]);
        }
    }
    SiftStatus::Ok
}
