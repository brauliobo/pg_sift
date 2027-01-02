use super::inspect::block_cause;
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::core_io::sift_f2_block_extent_name;
use crate::f2::manifest::fsm::check::sift_rs_fsm_effective_high_water;
use crate::f2::manifest::fsm_quarantine::shrink_block;
use crate::f2::manifest::mf::rt_parts::read_parts_vec;
use crate::f2::manifest::mf::rt_read::read_range_guarded;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::manifest::rt::inspect::{inspect_free_inner, inspect_partitions_with};
use crate::f2::manifest::rt::walk::{CSiftF2BlockWalk, walk_blocks_inner};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::core::sift_compact_l0_pressure;
use crate::f2::storage::granule::api::{sift_f2_granules_emit_part, sift_f2_granules_walk_manifest};
use crate::f2::storage::part::base::api::sift_part_section;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::root::rel::meta_ops::read_meta_inner;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_f2_part::rel_view::LeafCensusC;
use sift_f2_wire::caps::SIFT_FORMAT2_MAJOR;
use sift_f2_wire::size_census::NAMES;
use sift_host::SiftError;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::pg::subxact;
use sift_pg_core::sys::runtime::quarantine::sift_rs_quar_consume_damage;
use std::ffi::CString;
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
        Self { tag: 0, isnull: true, val: 0 }
    }
    #[inline]
    pub const fn i64(v: i64) -> Self {
        Self { tag: 1, isnull: false, val: v as u64 }
    }
    #[inline]
    pub const fn i32(v: i32) -> Self {
        Self { tag: 2, isnull: false, val: sift_abi::datum::from_i32(v) as u64 }
    }
    #[inline]
    pub const fn bool(v: bool) -> Self {
        Self { tag: 3, isnull: false, val: v as u64 }
    }
    #[inline]
    fn cstr(p: &CStr) -> Self {
        Self { tag: 4, isnull: false, val: p.as_ptr() as usize as u64 }
    }
    #[inline]
    pub const fn oid(v: u32) -> Self {
        Self { tag: 5, isnull: false, val: v as u64 }
    }
    #[inline]
    pub const fn ts(v: i64) -> Self {
        Self { tag: 6, isnull: false, val: v as u64 }
    }
    #[inline]
    pub const fn xid(v: u32) -> Self {
        Self { tag: 7, isnull: false, val: v as u64 }
    }
    #[inline]
    pub const fn xid8(v: u64) -> Self {
        Self { tag: 8, isnull: false, val: v }
    }
    #[inline]
    pub fn f8_num(v: f64) -> Self {
        Self { tag: 9, isnull: false, val: v.to_bits() }
    }
    #[inline]
    pub const fn raw(v: u64) -> Self {
        Self { tag: 10, isnull: false, val: v }
    }
    #[inline]
    pub const fn opt(cond: bool, f: Self) -> Self {
        if cond { f } else { Self::null() }
    }
}
pub(crate) fn emit_fields(fcinfo: &sift_abi::HostCallInfo, set: bool, fs: &[F2eField]) -> Result<usize, SiftError> {
    use sift_pg_sys::pg;
    // SAFETY: `fcinfo` is a live SQL call; `fs` has <= 16 fields matching the return tuple descriptor.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut values = [0 as pg::Datum; 16];
            let mut nulls = [false; 16];
            for (i, field) in fs.iter().enumerate() {
                nulls[i] = field.isnull;
                if !field.isnull {
                    values[i] = match field.tag {
                        3 => pg::Datum::from(field.val != 0),
                        4 => pg::PointerGetDatum(pg::cstring_to_text(ptr::with_exposed_provenance(field.val as usize))),
                        9 => pg::DirectFunctionCall1Coll(
                            Some(pg::float8_numeric),
                            pg::InvalidOid,
                            field.val as pg::Datum,
                        ),
                        _ => field.val as pg::Datum,
                    };
                }
            }
            if set {
                let rsi =
                    &*(*fcinfo.as_ptr().cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<pg::ReturnSetInfo>();
                pg::tuplestore_putvalues(rsi.setResult, rsi.setDesc, values.as_mut_ptr(), nulls.as_mut_ptr());
                0
            } else {
                sift_pg_base::pg::server::sift_result_row(
                    fcinfo.as_ptr(),
                    values.as_mut_ptr().cast(),
                    nulls.as_mut_ptr(),
                ) as usize
            }
        })
    }
}
fn srf_init(fcinfo: &sift_abi::HostCallInfo, check_kind: i32) -> Result<(), SiftError> {
    let _ = (crate::host::bindings().sections.srf)(fcinfo, check_kind)?;
    Ok(())
}
struct RelCloseGuard {
    rel: *mut HostRel,
    is_index: bool,
    nblocks: u32,
}
impl Drop for RelCloseGuard {
    fn drop(&mut self) {
        if let Some(rel) = unsafe { self.rel.as_ref() } {
            close_rel(rel, self.is_index, None);
        }
    }
}
fn open_f2(fcinfo: &sift_abi::HostCallInfo, mode: i32) -> Result<RelCloseGuard, SiftError> {
    let (index_out, blocks) = (crate::host::bindings().sections.open)(fcinfo, mode)?;
    Ok(RelCloseGuard { rel: index_out, is_index: mode == 0, nblocks: blocks })
}
pub(super) fn with_leaves(
    fcinfo: &sift_abi::HostCallInfo,
    collect: impl FnOnce(&HostRel, &mut [LeafCensusC]) -> Result<(), SiftError>,
) -> Result<usize, SiftError> {
    unsafe {
        let guard = open_f2(fcinfo, 0)?;
        srf_init(fcinfo, 0)?;
        let (ncols, _) = (crate::host::bindings().sections.schema)(&*guard.rel)?;
        let mut lc = vec![LeafCensusC::default(); ncols.max(0) as usize];
        collect(&*guard.rel, &mut lc)?;
        for (k, r) in lc.iter().enumerate() {
            let (scalar_out, path, type_name) = (crate::host::bindings().sections.leaf)(&*guard.rel, k as i32)?;

            let kind = if scalar_out { c"scalar" } else { c"group" };
            let fs = [
                F2eField::i32(k as i32),
                F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(path))?),
                F2eField::cstr(kind),
                F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(
                    type_name,
                ))?),
                F2eField::i64(r.nconst),
                F2eField::i64(r.nfor),
                F2eField::i64(r.npack),
                F2eField::i64(r.ncodec),
                F2eField::i64(r.ninline),
                F2eField::i64(r.bytes),
                F2eField::i64(r.dict_bytes),
            ];
            let _ = emit_fields(fcinfo, true, &fs)?;
        }
        Ok(0)
    }
}
pub(super) fn insp_emit_breakdown_rs(
    fcinfo: &sift_abi::HostCallInfo,
    bytes: &[u64],
    total: u64,
    rows: u64,
) -> Result<(), SiftError> {
    srf_init(fcinfo, 1)?;
    for (k, &b) in bytes.iter().enumerate() {
        let pct = if total != 0 { ((b as f64) * 10000.0 / (total as f64)).round_ties_even() / 100.0 } else { 0.0 };
        let bpr = if rows != 0 { ((b as f64) * 100.0 / (rows as f64)).round_ties_even() / 100.0 } else { 0.0 };
        let fs = [F2eField::cstr(NAMES[k]), F2eField::i64(b as i64), F2eField::f8_num(pct), F2eField::f8_num(bpr)];
        let _ = emit_fields(fcinfo, true, &fs)?;
    }
    Ok(())
}
pub(super) fn insp_emit_sections_rs(
    fcinfo: &sift_abi::HostCallInfo,
    rel: &HostRel,
    leaf: &[u64],
    bytes: &[u64],
) -> Result<(), SiftError> {
    unsafe {
        srf_init(fcinfo, 2)?;
        for (i, &size) in leaf.iter().enumerate() {
            let name_out = (crate::host::bindings().sections.column_name)(rel, i as i32)?;
            let fs = [
                F2eField::cstr(c"chunks"),
                F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(
                    name_out,
                ))?),
                F2eField::i64(size as i64),
            ];
            let _ = emit_fields(fcinfo, true, &fs)?;
        }
        for (k, &size) in bytes.iter().enumerate() {
            let fs = [F2eField::cstr(NAMES[k]), F2eField::null(), F2eField::i64(size as i64)];
            let _ = emit_fields(fcinfo, true, &fs)?;
        }
        Ok(())
    }
}
pub(super) fn insp_shrink_detail_rs(
    fcinfo: &sift_abi::HostCallInfo,
    rel: &HostRel,
    is_empty: bool,
    datum_out: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        let info = (crate::host::bindings().sections.shrink)(fcinfo, rel, is_empty)?;

        if is_empty {
            *datum_out = 0;
            return Ok(());
        }
        let m = read_meta_inner(rel)?;
        let blk = (!info.blocker.is_null()).then(|| CStr::from_ptr(info.blocker));
        let tail = (!info.tail.is_null()).then(|| CStr::from_ptr(info.tail));
        let cause =
            block_cause(info.blocks, info.vac_reading, u16::from(m.shrink_blocked), info.standby_blocks, blk, tail);
        let fs = [
            F2eField::i64(info.blocks as i64),
            F2eField::opt(info.min_safe != 0, F2eField::xid8(info.min_safe)),
            F2eField::opt(info.horizon != 0, F2eField::xid8(info.horizon)),
            F2eField::opt(info.standby_hz != 0, F2eField::xid8(info.standby_hz)),
            F2eField::bool(info.vac_reading),
            cause.map_or_else(F2eField::null, F2eField::cstr),
            F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(
                info.policy,
            ))?),
            blk.map_or_else(F2eField::null, F2eField::cstr),
        ];
        *datum_out = emit_fields(fcinfo, false, &fs)?;
        Ok(())
    }
}
unsafe extern "C" fn emit_derived_granules(rel: *mut HostRel, id: u64, desc: *const CSiftPartDesc, arg: *mut c_void) {
    unsafe { sift_f2_granules_emit_part(&*rel, id, &*desc.cast(), &*arg.cast()) };
}
pub(super) fn insp_granules_run_rs(
    fcinfo: &sift_abi::HostCallInfo,
    rel: &HostRel,
    is_proj: bool,
    is_derived: bool,
    major: u16,
) -> Result<(), SiftError> {
    srf_init(fcinfo, 3)?;
    if is_proj && major == SIFT_FORMAT2_MAJOR {
        let (guarded, _) = guard_read(rel, true)?;
        let res = (crate::host::bindings().sections.derived_parts)(rel, emit_derived_granules, fcinfo.as_ptr().cast());
        unguard_read(rel, guarded);
        res?;
    } else if !is_derived && major == SIFT_FORMAT2_MAJOR {
        sift_f2_granules_walk_manifest(rel, fcinfo);
    }
    Ok(())
}
fn open_worker_or_null(fcinfo: &sift_abi::HostCallInfo) -> Result<Option<RelCloseGuard>, SiftError> {
    let g = open_f2(fcinfo, 2)?;
    if g.rel.is_null() {
        set_call_null(fcinfo);
        return Ok(None);
    }
    Ok(Some(g))
}
fn for_each_part_entry(
    rel: &HostRel,
    mut f: impl FnMut(&SiftPartitionEntry, &[SiftPartDesc], &[SiftPartitionEntry]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mr = read_range_guarded(rel, None, None, false, false)?.0;
        let wire: *const SiftPartitionEntry = mr.entries.cast();
        let entries = sift_pg_base::guard::opt_slice(wire, mr.n.max(0) as usize);
        let res = entries.iter().try_for_each(|entry| {
            let parts = read_parts_vec(rel, entry, None, None, None, None)?.unwrap_or_default();
            f(entry, &parts, entries)
        });
        sift_pg_base::guard::free_opt(mr.entries);
        res
    }
}
pub(super) fn maint_sql_dispatch_rs(
    fn_id: c_int,
    fcinfo: &sift_abi::HostCallInfo,
    datum_out: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        *datum_out = 0;
        if fn_id == SIFT_SQL_CLUSTERING || fn_id == SIFT_SQL_MAINTAIN {
            *datum_out = if fn_id == SIFT_SQL_CLUSTERING {
                (crate::host::bindings().sections.clustering)(fcinfo)?
            } else {
                (crate::host::bindings().sections.maintain)(fcinfo)?
            };
            return Ok(());
        }
        if fn_id == SIFT_SQL_EXTENTS {
            let g = open_f2(fcinfo, 3)?;
            srf_init(fcinfo, 0)?;
            let mut rows: Vec<(u32, u64, u32, u32)> = Vec::new();
            let mut on_extent = |kind, g_val, start, nblocks| rows.push((kind, g_val, start, nblocks));
            let mut walk = CSiftF2BlockWalk::new(&*g.rel, read_meta_inner(&*g.rel)?, &mut on_extent);
            walk.strict = true;
            walk.walk_free = false;
            walk.emit_pool = true;
            let _ = walk_blocks_inner(&mut walk)?;
            drop(walk);
            drop(on_extent);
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
                let _ = emit_fields(fcinfo, true, &fs)?;
            }
            return Ok(());
        }
        if fn_id == SIFT_SQL_SPACE {
            let g = open_f2(fcinfo, 0)?;
            let m = read_meta_inner(&*g.rel)?;
            let st = inspect_free_inner(&*g.rel)?;
            let nb = g.nblocks;
            let hw = sift_rs_fsm_effective_high_water(&*g.rel, m.high_water, nb)?;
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
            *datum_out = emit_fields(fcinfo, false, &fs)?;
            return Ok(());
        }
        if fn_id == SIFT_SQL_SHRINK_HISTORY {
            let g = open_f2(fcinfo, 0)?;
            let m = read_meta_inner(&*g.rel)?;
            let why = shrink_block(&*g.rel, u16::from(m.shrink_blocked))?;
            let name_out = sift_pg_core::sys::crt::misc::sift_shrink_block_name(why as u32);
            let fs = [
                if why != 0 {
                    F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(
                        name_out,
                    ))?)
                } else {
                    F2eField::null()
                },
                F2eField::opt(m.last_shrink_at != 0, F2eField::ts(m.last_shrink_at)),
            ];
            *datum_out = emit_fields(fcinfo, false, &fs)?;
            return Ok(());
        }
        if fn_id == SIFT_SQL_SEGMENTS {
            let g = open_f2(fcinfo, 0)?;
            srf_init(fcinfo, 0)?;
            for_each_part_entry(&*g.rel, |e, parts, _| {
                for d in parts {
                    let part_raw =
                        sift_r3_part_open_desc(&*g.rel, &*core::ptr::from_ref(d).cast(), (*e).part_id as u32)?
                            .into_raw();
                    let nb = sift_pg_col::host::types::OpenPart::borrow(part_raw)
                        .map(crate::storage::abi::PartViewRef::from)?
                        .blocks()
                        .len() as i32;
                    let fs = [
                        F2eField::i64(d.part_gen as i64),
                        F2eField::cstr(c"immutable"),
                        F2eField::i64(d.nrows as i64),
                        F2eField::i64(d.nbytes as i64),
                        F2eField::null(),
                        F2eField::null(),
                        F2eField::i32((*part_raw).hdr().ngranules as i32),
                        F2eField::bool(d.ndead > 0),
                        F2eField::i64(d.ndead as i64),
                        F2eField::i32(nb),
                        F2eField::i32(i32::from(SIFT_FORMAT2_MAJOR)),
                        F2eField::i32(0),
                    ];
                    let _ = emit_fields(fcinfo, true, &fs)?;
                }
                let mut tv = CSiftPartTailView::none(false);
                part_tail_read_inner(&*g.rel, e, &mut tv)?;
                if tv.l0_head != INVALID_BLOCK_NUMBER {
                    let fs = [
                        F2eField::i64(0),
                        F2eField::cstr(c"buffer"),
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
                    let _ = emit_fields(fcinfo, true, &fs)?;
                }
                Ok(())
            })?;
            return Ok(());
        }
        if fn_id == SIFT_SQL_WORKER_HISTORY {
            let Some(g) = open_worker_or_null(fcinfo)? else {
                return Ok(());
            };
            let m = read_meta_inner(&*g.rel)?;
            let name_out = (crate::host::bindings().sections.job_name)(m.maint_ok_job as i32);
            let ok_at = m.maint_ok_at != 0;
            let fs = [
                F2eField::opt(ok_at, F2eField::ts(m.maint_ok_at)),
                if ok_at {
                    F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(
                        name_out,
                    ))?)
                } else {
                    F2eField::null()
                },
                F2eField::opt(ok_at, F2eField::i64(i64::from(m.maint_ok_ms))),
                F2eField::i64(i64::from(m.failures_total)),
            ];
            *datum_out = emit_fields(fcinfo, false, &fs)?;
            return Ok(());
        }
        if fn_id == SIFT_SQL_REFRESH || fn_id == SIFT_SQL_TRACKING {
            let g = open_f2(fcinfo, 0)?;
            *datum_out = if fn_id == SIFT_SQL_REFRESH {
                (crate::host::bindings().sections.check_maintain)(&*g.rel)?;
                emit_fields(fcinfo, false, &[F2eField::i64(0), F2eField::i64(0)])?
            } else {
                let (enabled_out, active_out, sealed_out) = (crate::host::bindings().sections.tracking)(&*g.rel)?;
                emit_fields(
                    fcinfo,
                    false,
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
            let m = read_meta_inner(&*g.rel)?;
            let st = inspect_free_inner(&*g.rel)?;
            let mut granules = 0i64;
            let mut preagg_bytes = 0i64;
            let mut preagg_units = 0i64;
            let cnt = inspect_partitions_with(&*g.rel, true, |e, _tail, parts| {
                for d in parts {
                    if d.ngranules > 0 && (d.ext_flags & SIFT_PART_EXT_PREAGG) == 0 {
                        granules += i64::from(d.ngranules);
                        continue;
                    }
                    let part_raw =
                        sift_r3_part_open_desc(&*g.rel, &*ptr::from_ref(d).cast(), e.part_id as u32)?.into_raw();
                    let ng = if d.ngranules != 0 { d.ngranules } else { (*part_raw).hdr().ngranules };
                    granules += i64::from(ng);
                    if (d.ext_flags & SIFT_PART_EXT_PREAGG) != 0 {
                        let sec = sift_part_section(part_raw, SEC_PREAGG);
                        if !sec.is_null() {
                            preagg_bytes += (*sec).len as i64;
                            preagg_units += i64::from((*part_raw).hdr().ngranules);
                        }
                    }
                }
                Ok(true)
            })?;
            let (ncols_out, simd) = (crate::host::bindings().sections.schema)(&*g.rel)?;
            let fs = [
                F2eField::i64(i64::from(g.nblocks)),
                F2eField::i64(i64::from(m.high_water)),
                F2eField::i64((st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks) as i64),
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
                F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(simd))?),
                F2eField::i64(preagg_bytes),
                F2eField::i64(preagg_units),
            ];
            *datum_out = emit_fields(fcinfo, false, &fs)?;
            return Ok(());
        }
        if fn_id == SIFT_SQL_MAINTENANCE_DUE {
            let g = open_f2(fcinfo, 0)?;
            let mut groups = 0i64;
            let mut tgt = None;
            for_each_part_entry(&*g.rel, |e, parts, entries| {
                let t = *tgt.get_or_insert_with(|| {
                    sift_compact_l0_pressure(sift_pg_base::guard::opt_slice(entries.as_ptr().cast(), entries.len()))
                        .target_part_id
                });
                let groups_out = (crate::host::bindings().sections.plan_cut)(
                    &*g.rel,
                    parts.as_ptr().cast(),
                    parts.len() as i32,
                    e.part_id,
                    e.part_id == t,
                )?;
                groups += i64::from(groups_out);
                Ok(())
            })?;
            if groups == 0 {
                set_call_null(fcinfo);
            } else {
                let msg = CString::new(format!("{groups} groups of parts to compact")).unwrap_or_default();
                *datum_out = text_datum(&msg)?;
            }
            return Ok(());
        }
        if fn_id == SIFT_SQL_MAINTENANCE_STATUS {
            let g = open_f2(fcinfo, 0)?;
            let m = read_meta_inner(&*g.rel)?;
            let st = (crate::host::bindings().sections.maint_status)(&*g.rel)?;
            let fs = [
                F2eField::oid(st.heap),
                F2eField::opt(st.vacuumed, F2eField::ts(st.last_vacuum)),
                F2eField::opt(st.has_stats, F2eField::i64(st.changes)),
                F2eField::opt(st.has_stats, F2eField::i64(st.threshold)),
                F2eField::null(),
                F2eField::opt(m.maint_requested_at != 0, F2eField::ts(m.maint_requested_at)),
                F2eField::raw(st.blockers),
            ];
            *datum_out = emit_fields(fcinfo, false, &fs)?;
            return Ok(());
        }
        if fn_id == SIFT_SQL_WORKER_STATE {
            let Some(g) = open_worker_or_null(fcinfo)? else {
                return Ok(());
            };
            let m = read_meta_inner(&*g.rel)?;
            let is_derived = (5..=7).contains(&m.common.am_kind);
            let (mut parts, mut slabs) = (0i64, 0i64);
            let mut caught = None;
            if is_derived {
                // SAFETY: `g` keeps the relation open.
                let index = &*g.rel;
                match subxact(|| (crate::host::bindings().preagg.count_derived_payloads)(index))? {
                    Ok(count) => parts = i64::from(count),
                    Err(error) => {
                        sift_rs_quar_consume_damage(error.sqlstate().0);
                        caught = Some(error);
                    }
                }
            } else {
                let cnt = inspect_partitions_with(&*g.rel, true, |_e, _t, _p| Ok(true))?;
                (parts, slabs) = (cnt.parts, cnt.slabs);
            }
            let reason = caught.as_ref().map_or_else(CString::default, |error| cstring_lossy(&error.summary()));
            let caught_state = caught.as_ref().map_or(0, |error| error.sqlstate().0 as u32);
            let ws = (crate::host::bindings().sections.worker_state)(
                &*g.rel,
                caught_state,
                reason.as_ptr(),
                m.failures_consec,
                m.maint_errcode,
                m.maint_errmsg.as_ptr().cast(),
            )?;
            let em: *const c_char = ws.detail;
            let has_em = !em.is_null() && *em != 0;
            let fs = [
                F2eField::i32(parts as i32),
                F2eField::i32(slabs as i32),
                F2eField::bool(ws.running),
                F2eField::i32(m.failures_consec as i32),
                F2eField::opt(m.failures_consec != 0 && m.maint_failed_at != 0, F2eField::ts(m.maint_failed_at)),
                F2eField::opt(ws.skipped, F2eField::ts(ws.retry)),
                if ws.code != 0 {
                    F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(
                        ws.sqlstate,
                    ))?)
                } else {
                    F2eField::null()
                },
                if has_em {
                    F2eField::cstr(crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(em))?)
                } else {
                    F2eField::null()
                },
            ];
            *datum_out = emit_fields(fcinfo, false, &fs)?;
            return Ok(());
        }
        Ok(())
    }
}
pub(super) fn maint_verify_rs(fcinfo: &sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let mut errctx: sift_pg_base::abi::engine::CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
    let (idx, check_heap) =
        (crate::host::bindings().sections.diagnostic_open)(Some(fcinfo), 0, (&raw mut errctx).cast())?;
    unsafe {
        let res = (crate::host::bindings().sections.verify)(&*idx, check_heap);
        close_rel(&*idx, true, Some(&mut errctx));
        res
    }
}
pub(crate) use crate::storage::root::maint::sql_ffi::text_datum;
use crate::storage::root::maint::sql_ffi::{close_rel, guard_read, set_call_null, unguard_read};
