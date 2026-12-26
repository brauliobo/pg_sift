//! Rust-owned maintenance SQL functions (`SIFT_SQL_SPACE`..`SIFT_SQL_CLUSTERING`)
//! and inspect SRF/row emission (replaces `op 48`, `op 49`, `op 71..74` in `f2_root_pg_ext.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::LeafCensusC;
use sift_f2_wire::caps::SIFT_FORMAT2_MAJOR;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact::sift_compact_pressure_target;
use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::core_io_ops::sift_f2_block_extent_name;
use crate::f2_fsm_manifest_ffi::f2_rt_inspect::{inspect_free_inner, inspect_partitions_with};
use crate::f2_fsm_manifest_ffi::f2_rt_walk::{CSiftF2BlockWalk, walk_blocks_inner};
use crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_effective_high_water;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::read_parts_bounded_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_read::read_range_guarded;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_maint_ffi::inspect::{
    sift_f2s3_insp_block_cause_rs, sift_f2s3_insp_cat_name_rs,
};
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner;
use crate::f2d_storage_ffi::granules_api::{
    sift_f2_granules_emit_part, sift_f2_granules_walk_manifest,
};
use crate::guard::{host_try, run_ffi};
use crate::r3_f2_fm_ffi::fsm_quarantine::sift_rs_fsm_shrink_block;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_blocks;
use crate::r3_f2_gp_ffi::f2_part_ffi::sift_part_section;

const SIFT_SQL_SPACE: c_int = 0;
const SIFT_SQL_EXTENTS: c_int = 1;
const SIFT_SQL_SHRINK_HISTORY: c_int = 2;
const SIFT_SQL_INDEX_INFO: c_int = 3;
const SIFT_SQL_SEGMENTS: c_int = 4;
const SIFT_SQL_MAINTAIN: c_int = 8;
const SIFT_SQL_MAINTENANCE_DUE: c_int = 9;
const SIFT_SQL_MAINTENANCE_STATUS: c_int = 10;
const SIFT_SQL_TRACKING: c_int = 11;
const SIFT_SQL_WORKER_STATE: c_int = 12;
const SIFT_SQL_WORKER_HISTORY: c_int = 13;
const SIFT_SQL_REFRESH: c_int = 14;
const SIFT_SQL_CLUSTERING: c_int = 15;

#[allow(unused_imports)]
use crate::f2::consts::SEC_PREAGG;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_BLK_SLAB_FREE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_BLK_STRUCT_PENDING;
use sift_abi::format::SIFT_PART_EXT_PREAGG;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct F2eField {
    pub tag: u8,
    pub isnull: bool,
    pub val: u64,
}

impl F2eField {
    #[inline]
    pub const fn null() -> Self {
        Self {
            tag: 0,
            isnull: true,
            val: 0,
        }
    }
    #[inline]
    pub const fn i64(v: i64) -> Self {
        Self {
            tag: 1,
            isnull: false,
            val: v as u64,
        }
    }
    #[inline]
    pub const fn i32(v: i32) -> Self {
        Self {
            tag: 2,
            isnull: false,
            val: v as u32 as u64,
        }
    }
    #[inline]
    pub const fn bool(v: bool) -> Self {
        Self {
            tag: 3,
            isnull: false,
            val: v as u64,
        }
    }
    #[inline]
    pub fn cstr(p: *const c_char) -> Self {
        Self {
            tag: 4,
            isnull: false,
            val: p as usize as u64,
        }
    }
    #[inline]
    pub const fn oid(v: u32) -> Self {
        Self {
            tag: 5,
            isnull: false,
            val: v as u64,
        }
    }
    #[inline]
    pub const fn ts(v: i64) -> Self {
        Self {
            tag: 6,
            isnull: false,
            val: v as u64,
        }
    }
    #[inline]
    pub const fn xid(v: u32) -> Self {
        Self {
            tag: 7,
            isnull: false,
            val: v as u64,
        }
    }
    #[inline]
    pub const fn xid8(v: u64) -> Self {
        Self {
            tag: 8,
            isnull: false,
            val: v,
        }
    }
    #[inline]
    pub fn f8_num(v: f64) -> Self {
        Self {
            tag: 9,
            isnull: false,
            val: v.to_bits(),
        }
    }
    #[inline]
    pub const fn raw(v: u64) -> Self {
        Self {
            tag: 10,
            isnull: false,
            val: v,
        }
    }
    #[inline]
    pub const fn opt(cond: bool, f: Self) -> Self {
        if cond { f } else { Self::null() }
    }
}

pub(crate) unsafe fn emit_fields(
    fcinfo: *mut c_void,
    rsi: *mut c_void,
    fs: &[F2eField],
) -> Result<usize, SiftError> {
    let mut c = F2rCall::new();
    c.i[0] = 1;
    c.p[0] = fcinfo;
    c.p[1] = rsi;
    c.p[2] = fs.as_ptr().cast_mut().cast();
    c.i[1] = fs.len() as i64;
    host_try(|eb| unsafe { c.e(49, eb) })?;
    Ok(c.u[0] as usize)
}

unsafe fn srf_init(fcinfo: *mut c_void, check_kind: i64) -> Result<*mut c_void, SiftError> {
    let mut c = F2rCall::new();
    c.i[0] = 2;
    c.p[0] = fcinfo;
    c.i[1] = check_kind;
    host_try(|eb| unsafe { c.e(49, eb) })?;
    Ok(c.p[1])
}

struct RelCloseGuard {
    rel: *mut c_void,
    is_index: bool,
    nblocks: u32,
}

impl Drop for RelCloseGuard {
    fn drop(&mut self) {
        if !self.rel.is_null() {
            let mut c = F2rCall::new();
            c.i[0] = 3;
            c.p[0] = self.rel;
            c.b[0] = self.is_index;
            unsafe { c.e_void(49) };
        }
    }
}

unsafe fn open_f2(fcinfo: *mut c_void, mode: i64) -> Result<RelCloseGuard, SiftError> {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.i[1] = mode;
    c.p[0] = fcinfo;
    host_try(|eb| unsafe { c.e(49, eb) })?;
    Ok(RelCloseGuard {
        rel: c.p[1],
        is_index: mode == 0 || mode == 1,
        nblocks: c.u[0] as u32,
    })
}

pub(super) unsafe fn maint_leaves_emit_close_rs(
    fcinfo: *mut c_void,
    index: *mut c_void,
    lc: *const LeafCensusC,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let _g = RelCloseGuard {
                rel: index,
                is_index: true,
                nblocks: 0,
            };
            let mut rc = F2rCall::new();
            rc.i[0] = 12;
            rc.p[0] = fcinfo;
            host_try(|eb| rc.e(49, eb))?;
            let rsi = rc.p[1];
            for k in 0..(ncols.max(0) as usize) {
                let mut kc = F2rCall::new();
                kc.i[0] = 13;
                kc.p[0] = index;
                kc.i[1] = k as i64;
                host_try(|eb| kc.e(49, eb))?;
                let r = &*lc.add(k);
                let kind = if kc.b[0] { c"scalar" } else { c"group" };
                let fs = [
                    F2eField::i32(k as i32),
                    F2eField::cstr(kc.p[1].cast()),
                    F2eField::cstr(kind.as_ptr()),
                    F2eField::cstr(kc.p[2].cast()),
                    F2eField::i64(r.nconst),
                    F2eField::i64(r.nfor),
                    F2eField::i64(r.npack),
                    F2eField::i64(r.ncodec),
                    F2eField::i64(r.ninline),
                    F2eField::i64(r.bytes),
                    F2eField::i64(r.dict_bytes),
                ];
                let _ = emit_fields(fcinfo, rsi, &fs)?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_emit_breakdown_rs(
    fcinfo: *mut c_void,
    bytes: *const u64,
    total: u64,
    rows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let rsi = srf_init(fcinfo, 1)?;
            for k in 0..28usize {
                let b = *bytes.add(k);
                let pct = if total != 0 {
                    ((b as f64) * 10000.0 / (total as f64)).round_ties_even() / 100.0
                } else {
                    0.0
                };
                let bpr = if rows != 0 {
                    ((b as f64) * 100.0 / (rows as f64)).round_ties_even() / 100.0
                } else {
                    0.0
                };
                let fs = [
                    F2eField::cstr(sift_f2s3_insp_cat_name_rs(k as c_int)),
                    F2eField::i64(b as i64),
                    F2eField::f8_num(pct),
                    F2eField::f8_num(bpr),
                ];
                let _ = emit_fields(fcinfo, rsi, &fs)?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_emit_sections_rs(
    fcinfo: *mut c_void,
    rel: *mut c_void,
    leaf: *const u64,
    nleaf: c_int,
    bytes: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let rsi = srf_init(fcinfo, 2)?;
            for i in 0..(nleaf.max(0) as usize) {
                let mut kc = F2rCall::new();
                kc.i[0] = 14;
                kc.p[0] = rel;
                kc.i[1] = i as i64;
                host_try(|eb| kc.e(49, eb))?;
                let fs = [
                    F2eField::cstr(c"chunks".as_ptr()),
                    F2eField::cstr(kc.p[1].cast()),
                    F2eField::i64(*leaf.add(i) as i64),
                ];
                let _ = emit_fields(fcinfo, rsi, &fs)?;
            }
            for k in 0..28usize {
                let fs = [
                    F2eField::cstr(sift_f2s3_insp_cat_name_rs(k as c_int)),
                    F2eField::null(),
                    F2eField::i64(*bytes.add(k) as i64),
                ];
                let _ = emit_fields(fcinfo, rsi, &fs)?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_shrink_detail_rs(
    fcinfo: *mut c_void,
    rel: *mut c_void,
    is_empty: bool,
    datum_out: *mut usize,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut c = F2rCall::new();
            c.i[0] = 19;
            c.p[0] = fcinfo;
            c.p[1] = rel;
            c.b[0] = is_empty;
            host_try(|eb| c.e(49, eb))?;
            *isnull_out = is_empty;
            if is_empty {
                *datum_out = 0;
                return Ok(());
            }
            let m = read_meta_inner(rel)?;
            let blocks = c.u[0];
            let min_safe = c.u[1];
            let horizon = c.u[2];
            let standby_hz = c.u[3];
            let vac_reading = c.b[1];
            let standby_blocks = c.b[2];
            let blk: *const c_char = c.p[2].cast();
            let tname: *const c_char = c.p[3].cast();
            let policy: *const c_char = c.p[4].cast();
            let cause = sift_f2s3_insp_block_cause_rs(
                blocks,
                vac_reading,
                u16::from(m.shrink_blocked),
                standby_blocks,
                blk,
                tname,
            );
            let fs = [
                F2eField::i64(blocks as i64),
                F2eField::opt(min_safe != 0, F2eField::xid8(min_safe)),
                F2eField::opt(horizon != 0, F2eField::xid8(horizon)),
                F2eField::opt(standby_hz != 0, F2eField::xid8(standby_hz)),
                F2eField::bool(vac_reading),
                F2eField::cstr(cause),
                F2eField::cstr(policy),
                F2eField::cstr(blk),
            ];
            *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_granules_run_rs(
    fcinfo: *mut c_void,
    rel: *mut c_void,
    is_proj: bool,
    is_derived: bool,
    major: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let rsi = srf_init(fcinfo, 3)?;
            if is_proj && major == SIFT_FORMAT2_MAJOR {
                let mut gc = F2rCall::new();
                gc.p[0] = rel;
                gc.b[0] = true;
                host_try(|eb| gc.e(62, eb))?;
                let guarded = gc.b[1];
                let mut dc = F2rCall::new();
                dc.p[0] = rel;
                dc.p[1] = sift_f2_granules_emit_part as *mut c_void;
                dc.p[2] = rsi;
                let res = host_try(|eb| dc.e(68, eb));
                let mut uc = F2rCall::new();
                uc.p[0] = rel;
                uc.b[0] = guarded;
                uc.e_void(63);
                res?;
            } else if !is_derived && major == SIFT_FORMAT2_MAJOR {
                sift_f2_granules_walk_manifest(rel, rsi);
            }
            Ok(())
        })
    }
}

unsafe extern "C" fn extent_collect_cb(
    ctx: *mut c_void,
    kind: u32,
    g_val: u64,
    start: u32,
    nblocks: u32,
) {
    let out = unsafe { &mut *ctx.cast::<Vec<(u32, u64, u32, u32)>>() };
    out.push((kind, g_val, start, nblocks));
}

unsafe fn open_worker_or_null(fcinfo: *mut c_void) -> Result<Option<RelCloseGuard>, SiftError> {
    let g = unsafe { open_f2(fcinfo, 2)? };
    if g.rel.is_null() {
        let mut nc = F2rCall::new();
        nc.i[0] = 7;
        nc.p[0] = fcinfo;
        unsafe { nc.e_void(49) };
        return Ok(None);
    }
    Ok(Some(g))
}

unsafe fn for_each_part_entry(
    rel: *mut c_void,
    mut f: impl FnMut(
        *const CSiftPartitionEntry,
        *mut sift_f2_manifest::wire::SiftPartDesc,
        c_int,
        *const CSiftPartitionEntry,
        c_int,
    ) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mr = read_range_guarded(
            rel,
            ptr::null(),
            ptr::null(),
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        let nents = mr.n.max(0) as usize;
        let mut res = Ok(());
        for i in 0..nents {
            let e = mr.entries.add(i).cast::<CSiftPartitionEntry>();
            let mut np: c_int = 0;
            let pd =
                read_parts_bounded_inner(rel, e.cast(), &mut np, ptr::null_mut(), ptr::null_mut());
            match pd {
                Ok(pd) => {
                    let r = f(e, pd, np, mr.entries.cast(), mr.n);
                    if !pd.is_null() {
                        pg_free(pd.cast());
                    }
                    if let Err(err) = r {
                        res = Err(err);
                        break;
                    }
                }
                Err(err) => {
                    res = Err(err);
                    break;
                }
            }
        }
        if !mr.entries.is_null() {
            pg_free(mr.entries.cast());
        }
        res
    }
}

pub(super) unsafe fn maint_sql_dispatch_rs(
    fn_id: c_int,
    fcinfo: *mut c_void,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *datum_out = 0;
            if fn_id == SIFT_SQL_CLUSTERING || fn_id == SIFT_SQL_MAINTAIN {
                let mut c = F2rCall::new();
                c.i[0] = if fn_id == SIFT_SQL_CLUSTERING { 10 } else { 11 };
                c.p[0] = fcinfo;
                host_try(|eb| c.e(49, eb))?;
                *datum_out = c.u[0] as usize;
                return Ok(());
            }
            if fn_id == SIFT_SQL_EXTENTS {
                let g = open_f2(fcinfo, 3)?;
                let rsi = srf_init(fcinfo, 0)?;
                let mut rows: Vec<(u32, u64, u32, u32)> = Vec::new();
                let mut walk = CSiftF2BlockWalk::new(
                    g.rel,
                    read_meta_inner(g.rel)?,
                    extent_collect_cb,
                    (&raw mut rows).cast(),
                );
                walk.strict = true;
                walk.walk_free = false;
                walk.emit_pool = true;
                let _ = walk_blocks_inner(&mut walk)?;
                for (kind, g_val, start, mut nb) in rows {
                    if kind == SIFT_BLK_SLAB_FREE {
                        if start >= g.nblocks {
                            continue;
                        }
                        nb = nb.min(g.nblocks - start);
                    }
                    let fs = [
                        F2eField::cstr(sift_f2_block_extent_name(kind)),
                        F2eField::i64(g_val as i64),
                        F2eField::i64(i64::from(start)),
                        F2eField::i64(i64::from(nb)),
                        F2eField::bool(kind == SIFT_BLK_STRUCT_PENDING),
                    ];
                    let _ = emit_fields(fcinfo, rsi, &fs)?;
                }
                return Ok(());
            }
            if fn_id == SIFT_SQL_SPACE {
                let g = open_f2(fcinfo, 0)?;
                let m = read_meta_inner(g.rel)?;
                let st = inspect_free_inner(g.rel)?;
                let nb = g.nblocks;
                let mut hw = 0u32;
                host_try(|eb| {
                    sift_rs_fsm_effective_high_water(g.rel.cast(), m.high_water, nb, &mut hw, eb)
                })?;
                let fb = st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks;
                let used = u64::from(hw.min(nb)).saturating_sub(fb);
                let fs = [
                    F2eField::i64(i64::from(nb)),
                    F2eField::i64(i64::from(hw)),
                    F2eField::i64(used as i64),
                    F2eField::i64(st.reusable_blocks as i64),
                    F2eField::i64((st.quarantine_blocks + st.struct_pending_blocks) as i64),
                    F2eField::i32(st.reusable_extents as i32),
                    F2eField::null(),
                    F2eField::null(),
                    F2eField::null(),
                    F2eField::i64(i64::from(hw)),
                    F2eField::null(),
                    F2eField::null(),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_SHRINK_HISTORY {
                let g = open_f2(fcinfo, 0)?;
                let m = read_meta_inner(g.rel)?;
                let mut why: c_int = 0;
                host_try(|eb| {
                    sift_rs_fsm_shrink_block(g.rel, u16::from(m.shrink_blocked), &mut why, eb)
                })?;
                let mut nc = F2rCall::new();
                nc.i[0] = 5;
                nc.i[1] = i64::from(why);
                nc.e_void(49);
                let fs = [
                    F2eField::opt(why != 0, F2eField::cstr(nc.p[0].cast())),
                    F2eField::opt(m.last_shrink_at != 0, F2eField::ts(m.last_shrink_at)),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_SEGMENTS {
                let g = open_f2(fcinfo, 0)?;
                let rsi = srf_init(fcinfo, 0)?;
                for_each_part_entry(g.rel, |e, pd, np, _, _| {
                    for p in 0..(np.max(0) as usize) {
                        let d = &*pd.add(p).cast::<CSiftPartDesc>();
                        let mut part_raw = ptr::null_mut();
                        host_try(|eb| {
                            sift_r3_part_open_desc(
                                g.rel,
                                (d as *const CSiftPartDesc).cast(),
                                (*e).part_id as u32,
                                &mut part_raw,
                                eb,
                            )
                        })?;
                        let part = part_raw.cast::<CSiftPart>();
                        let mut nb: c_int = 0;
                        let mut exts = ptr::null_mut();
                        host_try(|eb| sift_r3_part_blocks(part.cast(), &mut nb, &mut exts, eb))?;
                        if !exts.is_null() {
                            pg_free(exts.cast());
                        }
                        let fs = [
                            F2eField::i64(d.part_gen as i64),
                            F2eField::cstr(c"immutable".as_ptr()),
                            F2eField::i64(d.nrows as i64),
                            F2eField::i64(d.nbytes as i64),
                            F2eField::null(),
                            F2eField::null(),
                            F2eField::i32((*part).hdr.ngranules as i32),
                            F2eField::bool(d.ndead > 0),
                            F2eField::i64(d.ndead as i64),
                            F2eField::i32(nb),
                            F2eField::i32(i32::from(SIFT_FORMAT2_MAJOR)),
                            F2eField::i32(0),
                        ];
                        let _ = emit_fields(fcinfo, rsi, &fs)?;
                    }
                    let mut tv = CSiftPartTailView::none(false);
                    part_tail_read_inner(g.rel, &*e.cast(), &mut tv)?;
                    if tv.l0_head != INVALID_BLOCK_NUMBER {
                        let fs = [
                            F2eField::i64(0),
                            F2eField::cstr(c"buffer".as_ptr()),
                            F2eField::null(),
                            F2eField::null(),
                            F2eField::null(),
                            F2eField::null(),
                            F2eField::null(),
                            F2eField::bool(true),
                            F2eField::null(),
                            F2eField::i32(1),
                            F2eField::i32(i32::from(SIFT_FORMAT2_MAJOR)),
                            F2eField::null(),
                        ];
                        let _ = emit_fields(fcinfo, rsi, &fs)?;
                    }
                    Ok(())
                })?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_WORKER_HISTORY {
                let Some(g) = open_worker_or_null(fcinfo)? else {
                    return Ok(());
                };
                let m = read_meta_inner(g.rel)?;
                let mut jc = F2rCall::new();
                jc.i[0] = 6;
                jc.i[1] = i64::from(m.maint_ok_job);
                jc.e_void(49);
                let ok_at = m.maint_ok_at != 0;
                let fs = [
                    F2eField::opt(ok_at, F2eField::ts(m.maint_ok_at)),
                    F2eField::opt(ok_at, F2eField::cstr(jc.p[0].cast())),
                    F2eField::opt(ok_at, F2eField::i64(i64::from(m.maint_ok_ms))),
                    F2eField::i64(i64::from(m.failures_total)),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_REFRESH || fn_id == SIFT_SQL_TRACKING {
                let g = open_f2(fcinfo, 0)?;
                let mut tc = F2rCall::new();
                tc.i[0] = if fn_id == SIFT_SQL_REFRESH { 9 } else { 15 };
                tc.p[0] = g.rel;
                host_try(|eb| tc.e(49, eb))?;
                *datum_out = if fn_id == SIFT_SQL_REFRESH {
                    emit_fields(
                        fcinfo,
                        ptr::null_mut(),
                        &[F2eField::i64(0), F2eField::i64(0)],
                    )?
                } else {
                    emit_fields(
                        fcinfo,
                        ptr::null_mut(),
                        &[
                            F2eField::bool(tc.b[0]),
                            F2eField::bool(tc.b[1]),
                            F2eField::bool(tc.b[2]),
                            F2eField::bool(tc.b[2]),
                        ],
                    )?
                };
                return Ok(());
            }
            if fn_id == SIFT_SQL_INDEX_INFO {
                let g = open_f2(fcinfo, 0)?;
                let m = read_meta_inner(g.rel)?;
                let st = inspect_free_inner(g.rel)?;
                let mut granules = 0i64;
                let mut preagg_bytes = 0i64;
                let mut preagg_units = 0i64;
                let cnt = inspect_partitions_with(g.rel, true, |e, _tail, parts| {
                    for d in parts {
                        if d.ngranules > 0 && (d.ext_flags & SIFT_PART_EXT_PREAGG) == 0 {
                            granules += i64::from(d.ngranules);
                            continue;
                        }
                        let mut p_raw = ptr::null_mut();
                        host_try(|eb| {
                            sift_r3_part_open_desc(
                                g.rel,
                                ptr::from_ref(d).cast(),
                                e.part_id as u32,
                                &mut p_raw,
                                eb,
                            )
                        })?;
                        let part = p_raw.cast::<CSiftPart>();
                        let ng = if d.ngranules != 0 {
                            d.ngranules
                        } else {
                            (*part).hdr.ngranules
                        };
                        granules += i64::from(ng);
                        if (d.ext_flags & SIFT_PART_EXT_PREAGG) != 0 {
                            let sec = sift_part_section(part.cast(), SEC_PREAGG);
                            if !sec.is_null() {
                                preagg_bytes += (*sec).len as i64;
                                preagg_units += i64::from((*part).hdr.ngranules);
                            }
                        }
                    }
                    Ok(true)
                })?;
                let mut ic = F2rCall::new();
                ic.i[0] = 4;
                ic.p[0] = g.rel;
                host_try(|eb| ic.e(49, eb))?;
                let fs = [
                    F2eField::i64(i64::from(g.nblocks)),
                    F2eField::i64(i64::from(m.high_water)),
                    F2eField::i64(
                        (st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks)
                            as i64,
                    ),
                    F2eField::i64(st.reusable_blocks as i64),
                    F2eField::i64(st.reusable_extents as i64),
                    F2eField::i32(cnt.parts as i32),
                    F2eField::null(),
                    F2eField::i64(m.total_rows.saturating_sub(m.total_dead) as i64),
                    F2eField::i64(m.total_bytes as i64),
                    F2eField::i64(granules),
                    F2eField::i32(cnt.slabs as i32),
                    F2eField::i32(ic.i[1] as i32),
                    F2eField::null(),
                    F2eField::cstr(ic.p[1].cast()),
                    F2eField::i64(preagg_bytes),
                    F2eField::i64(preagg_units),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_MAINTENANCE_DUE {
                let g = open_f2(fcinfo, 0)?;
                let mut groups = 0i64;
                let mut tgt = None;
                for_each_part_entry(g.rel, |e, pd, np, all_ents, n_all| {
                    let t = *tgt.get_or_insert_with(|| {
                        sift_compact_pressure_target(all_ents.cast(), n_all)
                    });
                    let mut pc = F2rCall::new();
                    pc.i[0] = 16;
                    pc.p[0] = g.rel;
                    pc.p[1] = pd.cast();
                    pc.i[1] = i64::from(np);
                    pc.u[0] = (*e).part_id;
                    pc.b[0] = (*e).part_id == t;
                    host_try(|eb| pc.e(49, eb))?;
                    groups += pc.i[2];
                    Ok(())
                })?;
                if groups == 0 {
                    let mut nc = F2rCall::new();
                    nc.i[0] = 7;
                    nc.p[0] = fcinfo;
                    nc.e_void(49);
                } else {
                    let msg = CString::new(format!("{groups} groups of parts to compact"))
                        .unwrap_or_default();
                    let mut tc = F2rCall::new();
                    tc.i[0] = 8;
                    tc.p[0] = msg.as_ptr().cast_mut().cast();
                    host_try(|eb| tc.e(49, eb))?;
                    *datum_out = tc.u[0] as usize;
                }
                return Ok(());
            }
            if fn_id == SIFT_SQL_MAINTENANCE_STATUS {
                let g = open_f2(fcinfo, 0)?;
                let m = read_meta_inner(g.rel)?;
                let mut sc = F2rCall::new();
                sc.i[0] = 17;
                sc.p[0] = g.rel;
                host_try(|eb| sc.e(49, eb))?;
                let fs = [
                    F2eField::oid(sc.u[0] as u32),
                    F2eField::opt(sc.b[1], F2eField::ts(sc.i[1])),
                    F2eField::opt(sc.b[0], F2eField::i64(sc.i[2])),
                    F2eField::opt(sc.b[0], F2eField::i64(sc.i[3])),
                    F2eField::null(),
                    F2eField::opt(
                        m.maint_requested_at != 0,
                        F2eField::ts(m.maint_requested_at),
                    ),
                    F2eField::raw(sc.u[1]),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_WORKER_STATE {
                let Some(g) = open_worker_or_null(fcinfo)? else {
                    return Ok(());
                };
                let m = read_meta_inner(g.rel)?;
                let is_derived = (5..=7).contains(&m.common.am_kind);
                let mut parts = 0i64;
                let mut slabs = 0i64;
                if !is_derived {
                    let cnt = inspect_partitions_with(g.rel, true, |_e, _t, _p| Ok(true))?;
                    parts = cnt.parts;
                    slabs = cnt.slabs;
                }
                let mut wc = F2rCall::new();
                wc.i[0] = 18;
                wc.p[0] = g.rel;
                wc.b[0] = is_derived;
                wc.u[0] = u64::from(m.failures_consec);
                wc.u[1] = u64::from(m.maint_errcode);
                wc.p[1] = m.maint_errmsg.as_ptr().cast_mut().cast();
                host_try(|eb| wc.e(49, eb))?;
                if is_derived {
                    parts = wc.i[1];
                    slabs = wc.i[2];
                }
                let ss = wc.u[2] as u32;
                let em: *const c_char = wc.p[2].cast();
                let has_em = !em.is_null() && *em != 0;
                let fs = [
                    F2eField::i32(parts as i32),
                    F2eField::i32(slabs as i32),
                    F2eField::bool(wc.b[1]),
                    F2eField::i32(m.failures_consec as i32),
                    F2eField::opt(
                        m.failures_consec != 0 && m.maint_failed_at != 0,
                        F2eField::ts(m.maint_failed_at),
                    ),
                    F2eField::opt(wc.b[2], F2eField::ts(wc.i[3])),
                    F2eField::opt(ss != 0, F2eField::cstr(wc.p[3].cast())),
                    F2eField::opt(has_em, F2eField::cstr(em)),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn maint_verify_rs(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut errctx = [0u64; 25];
            let mut oc = F2rCall::new();
            oc.i[0] = 0;
            oc.i[1] = 4;
            oc.p[0] = fcinfo;
            oc.p[2] = errctx.as_mut_ptr().cast();
            host_try(|eb| oc.e(49, eb))?;
            let idx = oc.p[1];
            let check_heap = oc.b[0];
            let res: Result<(), SiftError> = (|| {
                for which in 0..5i64 {
                    let mut sc = F2rCall::new();
                    sc.i[0] = which;
                    sc.p[1] = idx;
                    host_try(|eb| sc.e(50, eb))?;
                }
                let mut fc = F2rCall::new();
                fc.i[0] = 21;
                fc.p[0] = idx;
                fc.b[0] = check_heap;
                host_try(|eb| fc.e(49, eb))?;
                Ok(())
            })();
            let mut cc = F2rCall::new();
            cc.i[0] = 3;
            cc.p[0] = idx;
            cc.p[1] = errctx.as_mut_ptr().cast();
            cc.b[0] = true;
            cc.e_void(49);
            res
        })
    }
}
