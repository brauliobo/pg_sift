//! Rust-owned maintenance SQL functions (`SIFT_SQL_SPACE`..`SIFT_SQL_CLUSTERING`)

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::LeafCensusC;
use sift_f2_wire::caps::SIFT_FORMAT2_MAJOR;
use sift_host::SiftError;

use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::core_io::sift_f2_block_extent_name;
use crate::f2::manifest::fsm::check::sift_rs_fsm_effective_high_water;
use crate::f2::manifest::fsm_quarantine::sift_rs_fsm_shrink_block;
use crate::f2::manifest::mf::rt_parts::read_parts_bounded_inner;
use crate::f2::manifest::mf::rt_read::read_range_guarded;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::manifest::rt::inspect::{inspect_free_inner, inspect_partitions_with};
use crate::f2::manifest::rt::walk::{CSiftF2BlockWalk, walk_blocks_inner};
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::core::sift_compact_pressure_target;
use crate::f2::storage::granule::api::{
    sift_f2_granules_emit_part, sift_f2_granules_walk_manifest,
};
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::part::base::read::sift_r3_part_blocks;
use crate::f2::storage::part::base::sift_part_section;

use crate::f2::storage::root::maint::inspect::{
    sift_f2s3_insp_block_cause_rs, sift_f2s3_insp_cat_name_rs,
};
use crate::f2::storage::root::rel::meta_ops::read_meta_inner;
use crate::guard::{call_host, run_ffi};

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

use crate::f2::consts::{SEC_PREAGG, SIFT_BLK_SLAB_FREE, SIFT_BLK_STRUCT_PENDING};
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
    fcinfo: *mut sift_abi::HostCallInfo,
    rsi: *mut c_void,
    fs: &[F2eField],
) -> Result<usize, SiftError> {
    let mut result_out = 0;
    unsafe {
        sift_pg_base::host_result!(f2e_emit(
            fcinfo,
            rsi,
            fs.as_ptr(),
            fs.len(),
            &mut result_out
        ))
    }?;
    Ok(result_out)
}

unsafe fn srf_init(
    fcinfo: *mut sift_abi::HostCallInfo,
    check_kind: i32,
) -> Result<*mut c_void, SiftError> {
    let mut result_out = ptr::null_mut();
    unsafe { sift_pg_base::host_result!(f2e_srf(fcinfo, check_kind, &mut result_out)) }?;
    Ok(result_out)
}

struct RelCloseGuard {
    rel: *mut HostRel,
    is_index: bool,
    nblocks: u32,
}

impl Drop for RelCloseGuard {
    fn drop(&mut self) {
        if !self.rel.is_null() {
            unsafe { f2e_close(self.rel, self.is_index, ptr::null_mut()) };
        }
    }
}

unsafe fn open_f2(
    fcinfo: *mut sift_abi::HostCallInfo,
    mode: i32,
) -> Result<RelCloseGuard, SiftError> {
    let mut index_out = ptr::null_mut();
    let mut blocks = 0;
    unsafe { sift_pg_base::host_result!(f2e_open(fcinfo, mode, &mut index_out, &mut blocks)) }?;
    Ok(RelCloseGuard {
        rel: index_out.cast(),
        is_index: mode == 0,
        nblocks: blocks,
    })
}

pub(super) unsafe fn maint_leaves_emit_close_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    index: *mut HostRel,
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
            let mut result_out = ptr::null_mut();
            f2e_result_info(fcinfo, &mut result_out);
            let rsi = result_out;
            for k in 0..(ncols.max(0) as usize) {
                let mut scalar_out = false;
                let mut path = ptr::null();
                let type_name = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                    f2e_leaf(index, k as i32, &mut scalar_out, &mut path, output, eb)
                })?;
                let r = &*lc.add(k);
                let kind = if scalar_out { c"scalar" } else { c"group" };
                let fs = [
                    F2eField::i32(k as i32),
                    F2eField::cstr(path),
                    F2eField::cstr(kind.as_ptr()),
                    F2eField::cstr(type_name),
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
    fcinfo: *mut sift_abi::HostCallInfo,
    bytes: *const u64,
    total: u64,
    rows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let rsi = srf_init(fcinfo, 1)?;
            for (k, &b) in sift_pg_base::guard::opt_slice(bytes, 28usize)
                .iter()
                .enumerate()
            {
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
    fcinfo: *mut sift_abi::HostCallInfo,
    rel: *mut HostRel,
    leaf: *const u64,
    nleaf: c_int,
    bytes: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let rsi = srf_init(fcinfo, 2)?;
            for i in 0..(nleaf.max(0) as usize) {
                let name_out = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                    f2e_column_name(rel, i as i32, output, eb)
                })?;
                let fs = [
                    F2eField::cstr(c"chunks".as_ptr()),
                    F2eField::cstr(name_out),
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
    fcinfo: *mut sift_abi::HostCallInfo,
    rel: *mut HostRel,
    is_empty: bool,
    datum_out: *mut usize,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut blocks = 0;
            let mut min_safe = 0;
            let mut horizon = 0;
            let mut standby_hz = 0;
            let mut vac_reading = false;
            let mut standby_blocks = false;
            let mut blocker = ptr::null();
            let mut tail_out = ptr::null();
            let policy_out = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                f2e_shrink(
                    fcinfo,
                    rel,
                    is_empty,
                    &mut blocks,
                    &mut min_safe,
                    &mut horizon,
                    &mut standby_hz,
                    &mut vac_reading,
                    &mut standby_blocks,
                    &mut blocker,
                    &mut tail_out,
                    output,
                    eb,
                )
            })?;
            *isnull_out = is_empty;
            if is_empty {
                *datum_out = 0;
                return Ok(());
            }
            let m = read_meta_inner(rel)?;

            let blk: *const c_char = blocker;
            let tname: *const c_char = tail_out;
            let policy: *const c_char = policy_out;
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

unsafe extern "C" fn emit_derived_granules(
    rel: *mut HostRel,
    id: u64,
    desc: *const CSiftPartDesc,
    arg: *mut c_void,
) {
    unsafe { sift_f2_granules_emit_part(rel, id, desc.cast(), arg) };
}
pub(super) unsafe fn insp_granules_run_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    rel: *mut HostRel,
    is_proj: bool,
    is_derived: bool,
    major: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let rsi = srf_init(fcinfo, 3)?;
            if is_proj && major == SIFT_FORMAT2_MAJOR {
                let mut guarded = false;
                sift_pg_base::guard::host_out(0, |output, eb| {
                    f2e_guard(rel, true, &mut guarded, output, eb)
                })?;

                let res =
                    sift_pg_base::host_result!(f2e_derived_parts(rel, emit_derived_granules, rsi));

                f2e_unguard(rel, guarded);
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

unsafe fn open_worker_or_null(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<Option<RelCloseGuard>, SiftError> {
    let g = unsafe { open_f2(fcinfo, 2)? };
    if g.rel.is_null() {
        unsafe { f2e_set_null(fcinfo) };
        return Ok(None);
    }
    Ok(Some(g))
}

unsafe fn for_each_part_entry(
    rel: *mut HostRel,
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
            let e = mr.entries.add(i);
            let mut np: c_int = 0;
            let pd =
                read_parts_bounded_inner(rel, e.cast(), &mut np, ptr::null_mut(), ptr::null_mut());
            match pd {
                Ok(pd) => {
                    let r = f(e, pd, np, mr.entries, mr.n);
                    if !pd.is_null() {
                        pg_free(pd);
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
            pg_free(mr.entries);
        }
        res
    }
}

pub(super) unsafe fn maint_sql_dispatch_rs(
    fn_id: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *datum_out = 0;
            if fn_id == SIFT_SQL_CLUSTERING || fn_id == SIFT_SQL_MAINTAIN {
                let mut result_out = 0;
                call_host(|eb| {
                    if fn_id == SIFT_SQL_CLUSTERING {
                        f2e_clustering(fcinfo, &mut result_out, eb)
                    } else {
                        f2e_maintain(fcinfo, &mut result_out, eb)
                    }
                })?;
                *datum_out = result_out;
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
                let hw = sift_pg_base::guard::host_out(0u32, |output, eb| {
                    sift_rs_fsm_effective_high_water(g.rel, m.high_water, nb, output, eb)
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
                sift_rs_fsm_shrink_block(g.rel, u16::from(m.shrink_blocked), &mut why)?;
                let mut name_out = ptr::null();
                f2e_shrink_name(why, &mut name_out);
                let fs = [
                    F2eField::opt(why != 0, F2eField::cstr(name_out)),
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
                        let part_raw =
                            sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                                sift_r3_part_open_desc(
                                    g.rel,
                                    core::ptr::from_ref(d).cast(),
                                    (*e).part_id as u32,
                                    output,
                                    eb,
                                )
                            })?;
                        let part = part_raw;
                        let mut nb: c_int = 0;
                        let mut exts = ptr::null_mut();
                        sift_r3_part_blocks(part, &mut nb, &mut exts)?;
                        if !exts.is_null() {
                            pg_free(exts);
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
                let mut name_out = ptr::null();
                f2e_job_name(m.maint_ok_job as i32, &mut name_out);
                let ok_at = m.maint_ok_at != 0;
                let fs = [
                    F2eField::opt(ok_at, F2eField::ts(m.maint_ok_at)),
                    F2eField::opt(ok_at, F2eField::cstr(name_out)),
                    F2eField::opt(ok_at, F2eField::i64(i64::from(m.maint_ok_ms))),
                    F2eField::i64(i64::from(m.failures_total)),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            if fn_id == SIFT_SQL_REFRESH || fn_id == SIFT_SQL_TRACKING {
                let g = open_f2(fcinfo, 0)?;
                let mut enabled_out = false;
                let mut active_out = false;
                let sealed_out = sift_pg_base::guard::host_out(false, |output, eb| {
                    if fn_id == SIFT_SQL_REFRESH {
                        f2e_check_maintain(g.rel, eb)
                    } else {
                        f2e_tracking(g.rel, &mut enabled_out, &mut active_out, output, eb)
                    }
                })?;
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
                            F2eField::bool(enabled_out),
                            F2eField::bool(active_out),
                            F2eField::bool(sealed_out),
                            F2eField::bool(sealed_out),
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
                        let p_raw =
                            sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                                sift_r3_part_open_desc(
                                    g.rel,
                                    ptr::from_ref(d).cast(),
                                    e.part_id as u32,
                                    output,
                                    eb,
                                )
                            })?;
                        let part = p_raw;
                        let ng = if d.ngranules != 0 {
                            d.ngranules
                        } else {
                            (*part).hdr.ngranules
                        };
                        granules += i64::from(ng);
                        if (d.ext_flags & SIFT_PART_EXT_PREAGG) != 0 {
                            let sec = sift_part_section(part, SEC_PREAGG);
                            if !sec.is_null() {
                                preagg_bytes += (*sec).len as i64;
                                preagg_units += i64::from((*part).hdr.ngranules);
                            }
                        }
                    }
                    Ok(true)
                })?;
                let mut ncols_out = 0;
                let simd = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                    f2e_schema(g.rel, &mut ncols_out, output, eb)
                })?;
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
                    F2eField::i32(ncols_out),
                    F2eField::null(),
                    F2eField::cstr(simd),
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
                    let groups_out = sift_pg_base::guard::host_out(0, |output, eb| {
                        f2e_plan_cut(
                            g.rel,
                            pd.cast(),
                            np,
                            (*e).part_id,
                            (*e).part_id == t,
                            output,
                            eb,
                        )
                    })?;
                    groups += i64::from(groups_out);
                    Ok(())
                })?;
                if groups == 0 {
                    f2e_set_null(fcinfo);
                } else {
                    let msg = CString::new(format!("{groups} groups of parts to compact"))
                        .unwrap_or_default();
                    let result_out = sift_pg_base::guard::host_out(0, |output, eb| {
                        f2e_text(msg.as_ptr(), output, eb)
                    })?;
                    *datum_out = result_out;
                }
                return Ok(());
            }
            if fn_id == SIFT_SQL_MAINTENANCE_STATUS {
                let g = open_f2(fcinfo, 0)?;
                let m = read_meta_inner(g.rel)?;
                let mut heap_out = 0;
                let mut blockers = 0;
                let mut has_stats = false;
                let mut vacuumed = false;
                let mut last_vacuum = 0;
                let mut changes = 0;
                let threshold = sift_pg_base::guard::host_out(0, |output, eb| {
                    f2e_maint_status(
                        g.rel,
                        &mut heap_out,
                        &mut blockers,
                        &mut has_stats,
                        &mut vacuumed,
                        &mut last_vacuum,
                        &mut changes,
                        output,
                        eb,
                    )
                })?;
                let fs = [
                    F2eField::oid(heap_out),
                    F2eField::opt(vacuumed, F2eField::ts(last_vacuum)),
                    F2eField::opt(has_stats, F2eField::i64(changes)),
                    F2eField::opt(has_stats, F2eField::i64(threshold)),
                    F2eField::null(),
                    F2eField::opt(
                        m.maint_requested_at != 0,
                        F2eField::ts(m.maint_requested_at),
                    ),
                    F2eField::raw(blockers),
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
                let mut parts_out = 0;
                let mut slabs_out = 0;
                let mut retry_out = 0;
                let mut ss = 0;
                let mut running = false;
                let mut skipped = false;
                let mut detail = ptr::null();
                let sqlstate = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                    f2e_worker_state(
                        g.rel,
                        is_derived,
                        m.failures_consec,
                        m.maint_errcode,
                        m.maint_errmsg.as_ptr().cast_mut().cast(),
                        &mut parts_out,
                        &mut slabs_out,
                        &mut retry_out,
                        &mut ss,
                        &mut running,
                        &mut skipped,
                        &mut detail,
                        output,
                        eb,
                    )
                })?;
                if is_derived {
                    parts = parts_out;
                    slabs = slabs_out;
                }

                let em: *const c_char = detail;
                let has_em = !em.is_null() && *em != 0;
                let fs = [
                    F2eField::i32(parts as i32),
                    F2eField::i32(slabs as i32),
                    F2eField::bool(running),
                    F2eField::i32(m.failures_consec as i32),
                    F2eField::opt(
                        m.failures_consec != 0 && m.maint_failed_at != 0,
                        F2eField::ts(m.maint_failed_at),
                    ),
                    F2eField::opt(skipped, F2eField::ts(retry_out)),
                    F2eField::opt(ss != 0, F2eField::cstr(sqlstate)),
                    F2eField::opt(has_em, F2eField::cstr(em)),
                ];
                *datum_out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                return Ok(());
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn maint_verify_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut errctx = [0u64; 25];
            let mut idx = ptr::null_mut();
            let check_heap = sift_pg_base::guard::host_out(false, |output, eb| {
                f2e_diagnostic_open(fcinfo, 0, errctx.as_mut_ptr().cast(), &mut idx, output, eb)
            })?;
            let res = sift_pg_base::host_result!(f2e_verify(idx, check_heap));
            f2e_close(idx, true, errctx.as_mut_ptr().cast());
            res
        })
    }
}

use crate::storage::root::maint::sql_ffi::f2e_check_maintain;
use crate::storage::root::maint::sql_ffi::f2e_close;
use crate::storage::root::maint::sql_ffi::f2e_clustering;
use crate::storage::root::maint::sql_ffi::f2e_column_name;
use crate::storage::root::maint::sql_ffi::f2e_derived_parts;
use crate::storage::root::maint::sql_ffi::f2e_diagnostic_open;
use crate::storage::root::maint::sql_ffi::f2e_emit;
use crate::storage::root::maint::sql_ffi::f2e_guard;
use crate::storage::root::maint::sql_ffi::f2e_job_name;
use crate::storage::root::maint::sql_ffi::f2e_leaf;
use crate::storage::root::maint::sql_ffi::f2e_maint_status;
use crate::storage::root::maint::sql_ffi::f2e_maintain;
use crate::storage::root::maint::sql_ffi::f2e_open;
use crate::storage::root::maint::sql_ffi::f2e_plan_cut;
use crate::storage::root::maint::sql_ffi::f2e_result_info;
use crate::storage::root::maint::sql_ffi::f2e_schema;
use crate::storage::root::maint::sql_ffi::f2e_set_null;
use crate::storage::root::maint::sql_ffi::f2e_shrink;
use crate::storage::root::maint::sql_ffi::f2e_shrink_name;
pub(crate) use crate::storage::root::maint::sql_ffi::f2e_srf;
pub(crate) use crate::storage::root::maint::sql_ffi::f2e_text;
use crate::storage::root::maint::sql_ffi::f2e_tracking;
use crate::storage::root::maint::sql_ffi::f2e_unguard;
use crate::storage::root::maint::sql_ffi::f2e_verify;
use crate::storage::root::maint::sql_ffi::f2e_worker_state;
