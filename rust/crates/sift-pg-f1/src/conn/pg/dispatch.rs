use crate::abi::bm::{SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftColFillC, SiftConnStampC};
use sift_abi::handles::{SiftColRel, SiftMetaPageData};
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox, borrow::PgRef};

use crate::core::SiftColBatchC;
use crate::leaf::pg;
use crate::leaf::segment_callbacks::maintenance_work_mem;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::{ScopeSrcC, SiftScopeFillHeadC};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::{TableRow, TableRows, guard};
use sift_pg_sys::pg::{GetActiveSnapshot, GetLatestSnapshot, IsInParallelMode, RegisterSnapshot};
#[repr(C)]
#[derive(Debug)]
pub struct SiftConnProbeC {
    pub parent: u32,
    pub index: u32,
    pub keytype: u32,
    pub _pad0: u32,
    pub km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub pos: i16,
    pub reads: [i16; 2],
    pub _pad1: i16,
    pub nreads: c_int,
    pub _pad2: u32,
    pub snap: *mut HostSnap,
    pub cx: *mut HostMemCtx,
    pub seen: *mut sift_pg_base::sys::pg::HTAB,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftConnProbeScanC {
    pub heap: *mut HostRel,
    pub idx: *mut HostRel,
    pub ix: sift_pg_col::admin::CSiftIxScan,
}
const _: () = {
    assert!(size_of::<SiftConnProbeScanC>() == 96);
    assert!(core::mem::offset_of!(SiftConnProbeScanC, heap) == 0);
    assert!(core::mem::offset_of!(SiftConnProbeScanC, idx) == 8);
    assert!(core::mem::offset_of!(SiftConnProbeScanC, ix) == 16);
};
#[repr(C)]
pub(crate) struct FillConnC {
    pub(crate) found: c_int,
    pub(crate) fk_leaf: c_int,
    pub(crate) stamp: SiftConnStampC,
    pub(crate) keys: *const sift_f1_store::conn_keys_probe_records::KeySet,
    pub(crate) probe: *mut SiftConnProbeC,
    pub(crate) orphans: bool,
}
#[repr(C)]
pub(crate) struct SiftConnFillC {
    pub(crate) hook: SiftColFillC,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) nconn: c_int,
    pub(crate) _pad0: u32,
    pub(crate) snap: *mut HostSnap,
    pub(crate) c: [FillConnC; SIFT_CONN_MAX_CONNECTIONS],
}
/// A parent whose changes can make the found flags of a segment stale.
#[derive(Debug)]
pub(crate) struct StaleParent {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    /// Its journal covers every change up to the snapshot.
    pub(crate) vouches: bool,
    pub(crate) lineage: u64,
    pub(crate) horizon: u32,
    pub(crate) rows: f64,
}
/// The open parents of an index, in the order of its connections.
#[derive(Debug)]
pub(crate) struct StaleParents {
    pub(crate) snap: *mut HostSnap,
    pub(crate) parents: Vec<StaleParent>,
}
pub(crate) unsafe fn sift_r3_scope_cut_info(
    r: &SiftColRel,
    scope: c_int,
    scope_leaf_out: &mut c_int,
    time_leaf_out: &mut c_int,
) {
    let c = unsafe { pg::scope_time_leaf(ptr::from_ref(r).cast(), i64::from(scope)) };
    let tl = c.0 as i64 as c_int;
    *scope_leaf_out = c.1 as c_int;
    *time_leaf_out = tl;
}
pub(crate) unsafe fn sift_r3_scope_fill_init_hook(head: &mut SiftScopeFillHeadC) {
    unsafe { pg::hook(ptr::from_mut(head).cast()) };
}
pub(crate) unsafe fn sift_r3_scope_snap_begin<'a>() -> Result<(&'a HostSnap, bool), SiftError> {
    // SAFETY: the backend is in a transaction, and the body owns no value.
    Ok(guard(|| unsafe {
        let parallel = IsInParallelMode();
        let snapshot = if parallel { GetActiveSnapshot() } else { RegisterSnapshot(GetLatestSnapshot()) };
        (&*snapshot.cast(), parallel)
    })?)
}
pub(crate) unsafe fn sift_r3_scope_snap_end(snap: &HostSnap) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::unregister_snapshot(snap.as_ptr(), err) })
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_r3_scope_snap_xmin(snap: &HostSnap) -> u32 {
    unsafe { sift_pg_base::sys::pg_snap_xmin(snap.as_ptr().cast()) as u32 }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_r3_scope_open_all(
    index: Option<&HostRel>,
    mcxt: &HostMemCtx,
    snap: &HostSnap,
    n_out: &mut c_int,
    nsrc_out: &mut [c_int; SIFT_SCOPE_MAX],
    srcs_out: &mut [ScopeSrcC; SIFT_SCOPE_MAX * 3],
    stamps_out: &mut [SiftConnStampC; SIFT_SCOPE_MAX * SIFT_SCOPE_JOURNALS],
    fk_leaves_out: &mut [c_int; SIFT_SCOPE_MAX],
) -> Result<(), SiftError> {
    unsafe {
        *n_out = 0;
        let c = pg::run(|err| {
            pg::raw::scope_info(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), mcxt.as_ptr(), err)
        })?;
        if c.0 == 0 {
            return Ok(());
        }
        let (n, specs, rel_p, indrelid) = (c.1 as usize, c.2, c.3, c.4 as u32);
        let heap = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::table_open(indrelid, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw())
        })?;
        let snap_xmin = sift_pg_base::sys::pg_snap_xmin(snap.as_ptr().cast()) as u32;
        *n_out = n as c_int;
        let res = (|| -> Result<(), SiftError> {
            for i in 0..n {
                let sources = &mut srcs_out[i * 3..][..3];
                let stamps = &mut stamps_out[i * SIFT_SCOPE_JOURNALS..][..SIFT_SCOPE_JOURNALS];
                let s0 = pg::run(|err| {
                    pg::raw::scope_relation(
                        index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                        specs,
                        i as i64,
                        sources.as_mut_ptr().cast(),
                        0,
                        rel_p,
                        heap.cast(),
                        mcxt.as_ptr(),
                        err,
                    )
                })?;
                let nsrc = s0.0 as usize;
                nsrc_out[i] = nsrc as c_int;
                fk_leaves_out[i] = s0.1 as c_int;
                for h in 1..nsrc {
                    let km = if h == 1 { sources[0].km } else { sources[0].kma };
                    let srch = &mut sources[h];
                    pg::run(|err| {
                        pg::raw::scope_relation(
                            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                            specs,
                            i as i64,
                            ptr::from_mut(srch).cast(),
                            h as i64,
                            ptr::null_mut(),
                            heap.cast(),
                            ptr::null_mut(),
                            err,
                        )
                    })?;
                    srch.km = km;
                    srch.kma = ptr::null_mut();
                }
                let tc = sift_pg_base::pg::pg_try_call(|| {
                    i64::from(sift_pg_col::scope::tramps::sift_scope_take(
                        index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                        i as i32,
                        snap.as_ptr(),
                        stamps.as_mut_ptr().cast(),
                    )) as u64
                })?;
                if (tc as i64) != 0 {
                    for stamp in &mut stamps[..nsrc] {
                        stamp.xmin = snap_xmin;
                    }
                }
            }
            Ok(())
        })();
        let _ = pg::run(|err| pg::raw::table_close(heap.cast(), err));
        res
    }
}
pub(crate) use pg::table_close as sift_r3_scope_close_rel;
pub(crate) fn sift_r3_scope_carry_info(
    index: &HostRel,
    nj_out: &mut [c_int; SIFT_SCOPE_MAX],
) -> Result<c_int, SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::scope_config(index.as_ptr().cast(), nj_out.as_mut_ptr().cast(), err) })?;
    Ok(c as c_int)
}
pub(crate) unsafe fn sift_r3_scope_parent_rows(rel: &HostRel) -> Result<f64, SiftError> {
    Ok(pg::run(|err| unsafe { pg::raw::table_relation_estimate_size(rel.as_ptr().cast(), true, err) })?.2)
}
#[inline]
pub(crate) fn sift_r3_scope_maint_work_mem_kb() -> usize {
    unsafe { maintenance_work_mem as usize }
}
pub(crate) fn sift_r3_scope_refuse_entries(max_entries: u32) -> Result<(), sift_host::SiftError> {
    unsafe { pg::scope_limit_error(u64::from(max_entries), core::ptr::null_mut()) }
}
pub(crate) unsafe fn sift_r3_scope_scan_pairs(
    s: &ScopeSrcC,
    snap: &HostSnap,
    each: PairFn<'_>,
    collect_km: bool,
) -> Result<(), SiftError> {
    unsafe {
        if collect_km && !s.km.is_null() {
            pg::run(|err| pg::raw::keymap_collect_begin(s.km, err))?;
        }
        conn_scan_pairs_rs(
            s.rel.cast::<sift_abi::HostRel>().as_ref(),
            s.btree,
            s.a,
            PgRef::from_raw(s.kma),
            s.b,
            PgRef::from_raw(s.km),
            Some(snap),
            each,
        )?;
        if collect_km && !s.km.is_null() {
            pg::run(|err| pg::raw::keymap_collect_end(s.km, err))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_begin<'a>(
    cx: &'a HostMemCtx,
    s: &ScopeSrcC,
    by: i16,
    out_att: i16,
    snap: &HostSnap,
) -> Result<&'a mut SiftConnProbeC, SiftError> {
    unsafe {
        let p = conn_probe_begin_on_rs(cx, &*s.rel, s.btree, by, snap)?;
        conn_probe_reads_rs(p, out_att, 0);
        for (att, keymap) in [(s.b, s.km), (s.a, s.kma)] {
            if by == att
                && let Some(km) = PgRef::from_raw(keymap)
            {
                conn_probe_codec_rs(p, km)
            }
        }
        Ok(p)
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_open_run<'a>(
    probe: &'a SiftConnProbeC,
    km: Option<PgRef<'_, CSiftKeyMap>>,
) -> Result<PgBox<'a, SiftConnProbeScanC>, SiftError> {
    unsafe {
        let scan = McxtRef::from_raw(sift_pg_base::pg::mcxt_current()).boxed(conn_probe_open_rs(probe)?)?;
        if let Some(km) = km {
            sift_pg_base::pg::pg_try_call(|| crate::host::sift_keymap_hold(km.as_ptr()))?
        }
        Ok(scan)
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_key(
    probe: &SiftConnProbeC,
    run: &mut SiftConnProbeScanC,
    out_att: i16,
    km: Option<PgRef<'_, CSiftKeyMap>>,
    val: i64,
    keys: &mut Vec<i64>,
) -> Result<(), sift_host::SiftError> {
    let mut collect = |slot: *mut c_void| unsafe {
        keys.extend(conn_slot_code_rs(TableRow::new(&mut *slot.cast()), out_att, km)?);
        Ok(true)
    };
    unsafe { conn_probe_key_rs(probe, run, val, &mut collect) }
}
pub(crate) unsafe fn sift_r3_scope_probe_close_run(
    mut run: PgBox<'_, SiftConnProbeScanC>,
    km: Option<PgRef<'_, CSiftKeyMap>>,
) -> Result<(), SiftError> {
    unsafe {
        if let Some(km) = km {
            sift_pg_base::pg::pg_try_call(|| crate::host::sift_keymap_release(km.as_ptr()))?;
        }
        conn_probe_close_rs(&mut run)
    }
}
pub(crate) unsafe fn sift_r3_scope_fill_member_pg(
    kma: Option<PgRef<'_, CSiftKeyMap>>,
    ty: u32,
    datum: usize,
    out: &mut i64,
) -> Result<(), SiftError> {
    if let Some(kma) = kma {
        let kc = pg::run(|err| unsafe { pg::raw::keymap_code(kma.as_ptr(), datum as u64, err) })?;
        *out = if kc.0 != 0 { kc.1 } else { 0 };
    } else {
        *out = unsafe { pg::datum_get_int16(u64::from(ty), datum as u64) as i64 };
    }
    Ok(())
}
pub(crate) unsafe fn sift_r3_scope_keymap_batch_codes(
    kma: PgRef<'_, CSiftKeyMap>,
    b: &SiftColBatchC,
    fk_leaf: c_int,
    out: &mut [i64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::keymap_batch_codes(kma.as_ptr(), ptr::from_ref(b).cast(), i64::from(fk_leaf), out.as_mut_ptr().cast())
    }
}
pub(crate) unsafe fn sift_r3_meta_floor_get(
    meta: &SiftMetaPageData,
    scope: c_int,
    out: &mut [SiftConnStampC; SIFT_SCOPE_JOURNALS],
) {
    unsafe { pg::meta_floor_get(out.as_mut_ptr().cast(), ptr::from_ref(meta).cast(), i64::from(scope)) };
}
pub(crate) unsafe fn sift_r3_meta_floor_put(
    meta: &mut SiftMetaPageData,
    scope: c_int,
    stamp: &[SiftConnStampC; SIFT_SCOPE_JOURNALS],
) {
    unsafe { pg::meta_floor_set(ptr::from_mut(meta).cast(), i64::from(scope), stamp.as_ptr().cast()) };
}
pub(crate) unsafe fn sift_r3_scope_dir_update_put(
    index: &HostRel,
    fs: &SiftScopeStampsC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::put_directory(index.as_ptr().cast(), ptr::from_ref(fs).cast()) }
}
pub(crate) unsafe fn sift_r3_scope_precheck_info(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
) -> Result<(c_int, u32), SiftError> {
    let c = pg::run(|err| unsafe {
        pg::raw::scope_count(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            err,
        )
    })?;
    Ok((c.1 as c_int, c.0 as u32))
}
/// The members of one scope in the rows of a run of blocks, and a bit for each row that has none.
#[derive(Debug, Default)]
pub(crate) struct ScopeMembers {
    pub(crate) keys: Vec<i64>,
    pub(crate) nulls: Vec<u64>,
}
impl ScopeMembers {
    pub(crate) unsafe fn read(
        &mut self,
        table: TableRows<'_>,
        blocks: Range<u32>,
        attribute: i16,
        mut member: impl FnMut(u32, usize) -> Result<i64, SiftError>,
    ) -> Result<(), SiftError> {
        self.keys.clear();
        self.nulls.clear();
        // SAFETY: the closure owns no value while it reads the row.
        unsafe {
            table.try_scan(Some(blocks), |token, row| {
                let value = row.value(token, attribute);
                let bit = self.keys.len() % 64;
                if bit == 0 {
                    self.nulls.push(0);
                }
                if let (None, Some(word)) = (value, self.nulls.last_mut()) {
                    *word |= 1 << bit;
                }
                self.keys.push(value.map_or(Ok(0), |value| member(value.type_id(), value.datum()))?);
                Ok(())
            })
        }
    }
}
pub(crate) unsafe fn scope_attribute(
    index: Option<&HostRel>,
    heap: Option<&HostRel>,
    scope: c_int,
) -> Result<i16, SiftError> {
    let (_, attribute) = pg::run(|err| unsafe {
        pg::raw::scope_attribute(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            i64::from(scope),
            err,
        )
    })?;
    Ok(attribute as i16)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_sample_check_refuse(
    index: Option<&HostRel>,
    scope: c_int,
    ratio: f64,
    se: f64,
    sigmas: f64,
    rows: f64,
    n: c_int,
    run_blocks: u32,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::scope_journal(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            i64::from(scope),
            sigmas.to_bits(),
            rows.to_bits(),
            ratio,
            se,
            i64::from(n),
            u64::from(run_blocks),
            u64::from(nblocks),
        )
    }
    .map(|_| ())
}
pub(crate) use crate::conn::pg::fill::*;
pub(crate) use crate::conn::pg::probe::*;
