pub(super) use crate::abi::SIFT_BUDGET_MAINT_MEM;
pub(super) use crate::abi::consts::SNAPSHOT_DIRTY;
use crate::c::sift_host_free;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::consts::SK_SEARCHNULL;
pub(super) use crate::f2::storage::abi::consts::{BTEQUAL_STRATEGY, INDEX_MAX_KEYS, SK_ISNULL};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::du::{DeleteMetadata, UniqueIndex, res_to_status, reset_mcxt};
use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::l0::gbuf::CPinPtr;
use crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete;
use crate::f2::storage::l0::uniq::parts::{SiftR3UniqPartsPruneArgs, sift_r3_uniq_parts_prune};
use crate::f2::storage::l0::uniq::shm::{
    sift_r3_uniq_shm_probe, sift_uniq_key_add, sift_uniq_key_begin, sift_uniq_shm_release,
};
use crate::f2::storage::l0::uniq::slab::{SiftR3UniqSlabPruneArgs, sift_r3_uniq_slab_prune};
use crate::f2::storage::l0::uniq::{
    CF2KeyRange, CItemPointerData, CRelFileLocator, CUniqConflict, CUniqFpPutFn, CUniqHits,
    CUniqKey, CUniqSlabKeyFn, SIFT_UNIQ_HITS, sift_r3_uniq_rel_locator,
    sift_r3_uniq_stage_flush_try, sift_r3_uniq_xid_is_current, uniq_bloom_tag,
};
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(super) use sift_abi::agg::SIFT_CELL_INT;
pub(super) use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR};
use sift_abi::pg::INVALID_OID;
pub(super) use sift_abi::pg::NUMERICOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
pub(super) unsafe fn du_drop_fetch_slot(fetch: *mut c_void, slot: *mut sift_abi::HostSlot) {
    let mut er = sift_pg_base::req!(UniqueIndex; kind: 2, index: fetch.cast(), heap: slot.cast());
    let _ = unsafe { er.publish_result() };
}
#[repr(C)]
pub(super) struct UniqueKey {
    pub(super) n: c_int,
    pub(super) nulls_not_distinct: bool,
    pub(super) subtype: [u32; INDEX_MAX_KEYS],
    pub(super) collation: [u32; INDEX_MAX_KEYS],
    pub(super) lt: [u32; INDEX_MAX_KEYS],
    pub(super) eq_fn_oid: [u32; INDEX_MAX_KEYS],
    pub(super) typlen: [i16; INDEX_MAX_KEYS],
    pub(super) typbyval: [bool; INDEX_MAX_KEYS],
    pub(super) fmgr_buf: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct Row {
    pub(super) index: *mut HostRel,
    pub(super) info: *mut sift_abi::PgIndexInfo,
    pub(super) estate: *mut sift_abi::PgExecutorState,
}
#[repr(C)]
pub(super) struct UniqueInsert {
    pub(super) k: UniqueKey,
    pub(super) row: Row,
    pub(super) probe_cx: *mut sift_abi::HostMemCtx,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct PublishedProbe {
    pub(super) parts: *const c_void,
    pub(super) range: CF2KeyRange,
    pub(super) version: u64,
    pub(super) scope_gen: u64,
}
const _: () = assert!(size_of::<PublishedProbe>() <= 24 * size_of::<u64>());
#[repr(C)]
pub(super) struct UniqueBuild {
    pub(super) heap: *mut HostRel,
    pub(super) index: *mut HostRel,
    pub(super) key: UniqueKey,
    pub(super) desc: *mut sift_abi::PgTupleDesc,
    pub(super) sort: *mut sift_abi::handles::Tuplesortstate,
    pub(super) put: *mut sift_abi::HostSlot,
}
struct UniqueSlabKey {
    k: *mut UniqueKey,
    row: *const Row,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}
struct PartTags {
    tag: *mut u32,
    n: u32,
    cap: u32,
}
#[inline]
pub(super) fn item_ptr_eq(a: CItemPointerData, b: CItemPointerData) -> bool {
    a.bi_hi == b.bi_hi && a.bi_lo == b.bi_lo && a.ip_posid == b.ip_posid
}
#[inline]
fn tid_set(dst: &mut CItemPointerData, tid64: u64) {
    let blk = (tid64 >> 16) as u32;
    dst.bi_hi = (blk >> 16) as u16;
    dst.bi_lo = (blk & 0xFFFF) as u16;
    dst.ip_posid = (tid64 & 0xFFFF) as u16;
}
#[inline]
fn xid_valid(xid: u32) -> bool {
    xid != 0
}
pub(super) unsafe fn index_meta(index: *mut HostRel, k: i32) -> DeleteMetadata {
    let mut r = sift_pg_base::req!(DeleteMetadata; relation: index.cast(), kind: k);
    unsafe { r.inspect(5) };
    r
}
pub(super) unsafe fn key_init(k: &mut UniqueKey, index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let m0 = { index_meta(index, -1) };
        let n = m0.mode;
        k.n = n;
        k.nulls_not_distinct = m0.result_code != 0;
        for i in 0..n as usize {
            let mi = { index_meta(index, i as i32) };
            k.collation[i] = mi.block;
            k.typbyval[i] = mi.ordinal != 0;
        }
        let mut r = sift_pg_base::req!(UniqueIndex; mode: n, index: index.cast(), heap: (k.subtype.as_mut_ptr()).cast(), key: (k.lt.as_mut_ptr()).cast(), slot: (k.eq_fn_oid.as_mut_ptr()).cast(), context: (k.typlen.as_mut_ptr()).cast());
        {
            r.conflict_result()?
        };
        k.fmgr_buf = r.values;
        Ok(())
    }
}
pub(super) unsafe fn key_has_null(k: &UniqueKey, isnull: *const bool) -> bool {
    for i in 0..k.n as usize {
        if unsafe { *isnull.add(i) } {
            return true;
        }
    }
    false
}
pub(super) unsafe fn key_equal(
    k: &UniqueKey,
    a: *const usize,
    an: *const bool,
    b: *const usize,
    bn: *const bool,
) -> Result<bool, SiftError> {
    unsafe {
        for (i, &ai) in { sift_pg_base::guard::opt_slice(an, k.n as usize) }
            .iter()
            .enumerate()
        {
            let bi = { *bn.add(i) };
            if ai || bi {
                if ai != bi {
                    return Ok(false);
                }
                continue;
            }
            let mut r = UniqueIndex {
                kind: 1,
                mode: i as i32,
                index: k.fmgr_buf.cast(),
                oid: k.collation[i],
                value: { *a.add(i) } as u64,
                size: { *b.add(i) } as u64,
                ..Default::default()
            };
            {
                r.conflict_result()?
            };
            if r.offset == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(super) unsafe fn key_hash(
    k: &UniqueKey,
    values: *const usize,
    isnull: *const bool,
) -> Result<u32, SiftError> {
    unsafe {
        let mut h: u32 = 0;
        let n = k.n as usize;
        for i in 0..n {
            if !{ *isnull.add(i) } {
                let mut r = sift_pg_base::req!(UniqueIndex; kind: 2, mode: (n + i) as i32, index: k.fmgr_buf.cast(), oid: k.collation[i]);
                r.part_id = h;
                r.value = { *values.add(i) } as u64;
                {
                    r.conflict_result()?
                };
                h = r.part_id;
            }
        }
        Ok(h)
    }
}
pub(super) unsafe fn registry_key(
    k: &UniqueKey,
    index: *mut HostRel,
    hash: u32,
    values: *const usize,
    isnull: *const bool,
    rk: *mut CUniqKey,
) -> Result<(), SiftError> {
    unsafe {
        let loc = { sift_r3_uniq_rel_locator(index) };
        {
            sift_uniq_key_begin(rk, &loc, hash, k.n)
        };
        let n = k.n as usize;
        for (i, &nl) in { sift_pg_base::guard::opt_slice(isnull, n) }
            .iter()
            .enumerate()
        {
            let val = { *values.add(i) };
            let h64 = if nl {
                0
            } else {
                let mut r = sift_pg_base::req!(UniqueIndex; kind: 1, mode: (2 * n + i) as i32, index: k.fmgr_buf.cast(), oid: k.collation[i], value: val as u64);
                {
                    r.conflict_result()?
                };
                r.offset
            };
            {
                sift_uniq_key_add(&mut *rk, val, nl, k.typlen[i], k.typbyval[i], h64)
            };
        }
        Ok(())
    }
}
unsafe fn row_key(
    row: &Row,
    slot: *mut sift_abi::HostSlot,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 3, index: row.index.cast(), heap: row.info.cast(), key: slot.cast(), slot: row.estate.cast(), context: values.cast(), values: isnull.cast());
    unsafe { r.executor_result() }
}
unsafe fn reset_estate(estate: *mut sift_abi::PgExecutorState) -> Result<(), SiftError> {
    if estate.is_null() {
        return Ok(());
    }
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 2, index: estate.cast());
    unsafe { r.executor_result() }
}
pub(super) unsafe fn row_has_key(
    k: &UniqueKey,
    row: &Row,
    slot: *mut sift_abi::HostSlot,
    values: *const usize,
    isnull: *const bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut have = [0usize; INDEX_MAX_KEYS];
        let mut have_null = [false; INDEX_MAX_KEYS];
        {
            row_key(row, slot, have.as_mut_ptr(), have_null.as_mut_ptr())?
        };
        let eq = { key_equal(k, have.as_ptr(), have_null.as_ptr(), values, isnull)? };
        {
            reset_estate(row.estate)?
        };
        Ok(eq)
    }
}
unsafe fn slab_key_fp_cb(arg: *mut c_void, slot: *mut c_void) -> u64 {
    unsafe {
        let s = { &mut *arg.cast::<UniqueSlabKey>() };
        if s.status != SiftStatus::Ok {
            return 0;
        }
        let mut values = [0usize; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        let mut rk = CUniqKey::default();
        let res = (|| -> Result<u64, SiftError> {
            let (k, row) = { (&*s.k, &*s.row) };
            {
                row_key(row, slot.cast(), values.as_mut_ptr(), isnull.as_mut_ptr())?
            };
            {
                registry_key(k, row.index, 0, values.as_ptr(), isnull.as_ptr(), &mut rk)?
            };
            {
                reset_estate(row.estate)?
            };
            Ok(
                if { key_has_null(k, isnull.as_ptr()) } && !k.nulls_not_distinct {
                    0
                } else {
                    rk.fp64
                },
            )
        })();
        match res {
            Ok(fp) => fp,
            Err(e) => {
                if let Some(eb) = { s.err.as_mut() } {
                    e.write_to_buf(eb);
                }
                s.status = e.status();
                0
            }
        }
    }
}
pub(super) unsafe fn eq_keys(
    k: &UniqueKey,
    values: *const usize,
    isnull: *const bool,
    keys_buf: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        for (i, &nl) in { sift_pg_base::guard::opt_slice(isnull, k.n as usize) }
            .iter()
            .enumerate()
        {
            let mut r = UniqueIndex {
                kind: 4,
                mode: if nl { SK_ISNULL | SK_SEARCHNULL } else { 0 },
                result_code: (i + 1) as i32,
                oid: k.subtype[i],
                block: k.collation[i],
                part_id: if nl { INVALID_OID } else { k.eq_fn_oid[i] },
                ..Default::default()
            };
            r.value = if nl { 0 } else { ({ *values.add(i) }) as u64 };
            r.index = keys_buf.cast();
            {
                r.publish_result()?
            };
        }
        Ok(())
    }
}
pub(super) struct WarmProbeArgs<'a0, 'a1> {
    pub(super) k: &'a0 mut UniqueKey,
    pub(super) row: &'a1 Row,
    pub(super) heap: *mut HostRel,
    pub(super) rk: *const CUniqKey,
    pub(super) values: *const usize,
    pub(super) isnull: *const bool,
    pub(super) allow_cover: bool,
    pub(super) cx: *mut sift_abi::HostMemCtx,
}
pub(super) unsafe fn warm_probe(
    WarmProbeArgs {
        k,
        row,
        heap,
        rk,
        values,
        isnull,
        allow_cover,
        cx,
    }: WarmProbeArgs<'_, '_>,
) -> Result<PublishedProbe, SiftError> {
    unsafe {
        let mut keys_buf = [0u64; INDEX_MAX_KEYS * 10];
        let old = { sift_r3_mcxt_current() };
        {
            sift_r3_mcxt_switch(cx)
        };
        let range_res = (|| -> Result<CF2KeyRange, SiftError> {
            {
                eq_keys(&*k, values, isnull, keys_buf.as_mut_ptr().cast())?
            };
            let mut range = { core::mem::zeroed::<CF2KeyRange>() };
            let mut lr = sift_pg_base::req!(UniqueIndex; kind: 1, mode: (*k).n, index: ((*row).index).cast(), heap: (keys_buf.as_mut_ptr()).cast(), key: (&raw mut range).cast());
            {
                lr.probe_result()?
            };
            Ok(range)
        })();
        {
            sift_r3_mcxt_switch(old)
        };
        let range = range_res?;
        let mut pr = sift_pg_base::req!(UniqueIndex; kind: 5, index: ((*row).index).cast(), heap: cx.cast(), key: ((&raw const range).cast_mut()).cast());
        {
            pr.probe_result()?
        };
        let plan = pr.heap;
        let snap = { &*plan.cast::<CSiftPlanSnapshot>() };
        let mut eb = SiftErrBuf::zero();
        let mut sk = UniqueSlabKey {
            k,
            row,
            err: &mut eb,
            status: SiftStatus::Ok,
        };
        let mut parts = ptr::null();
        {
            sift_r3_uniq_parts_prune(SiftR3UniqPartsPruneArgs {
                index: (*row).index,
                heap,
                plan: plan.cast(),
                r: &range,
                fp64: (*rk).fp64,
                key_fp: slab_key_fp_cb,
                arg: (&raw mut sk).cast(),
                allow_cover,
                cx,
                out: &mut parts,
            })
        }?;
        if sk.status != SiftStatus::Ok {
            return Err(crate::f2::storage::common::err_from_buf(sk.status, &eb));
        }
        Ok(PublishedProbe {
            parts,
            range,
            version: snap.manifest_version,
            scope_gen: snap.scope_dir_gen,
        })
    }
}
pub(super) unsafe fn published_plan(
    k: &mut UniqueKey,
    row: &Row,
    heap: *mut HostRel,
    rk: *const CUniqKey,
    probe: &PublishedProbe,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*const c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    let mut sk = UniqueSlabKey {
        k,
        row,
        err: &mut eb,
        status: SiftStatus::Ok,
    };
    let lo = if probe.range.has_lo {
        probe.range.lo.as_ptr()
    } else {
        ptr::null()
    };
    let hi = if probe.range.has_hi {
        probe.range.hi.as_ptr()
    } else {
        ptr::null()
    };
    let mut out = ptr::null();
    unsafe {
        sift_r3_uniq_slab_prune(SiftR3UniqSlabPruneArgs {
            index: (*row).index,
            heap,
            plan: probe.parts.cast(),
            lo,
            hi,
            fp64: (*rk).fp64,
            key_fp: slab_key_fp_cb,
            arg: (&raw mut sk).cast(),
            cx,
            out: &mut out,
        })
    }?;
    if sk.status != SiftStatus::Ok {
        return Err(crate::f2::storage::common::err_from_buf(sk.status, &eb));
    }
    Ok(out)
}
pub(super) unsafe fn probe_staged(
    index: *mut HostRel,
    rk: *const CUniqKey,
    hits: &mut CUniqHits,
) -> Result<(), SiftError> {
    unsafe {
        { sift_r3_uniq_shm_probe(&*rk, hits) }?;
        let mut own: c_int = 0;
        let h = &*hits;
        for i in 0..h.n as usize {
            if sift_r3_uniq_xid_is_current((*h.hit.add(i)).xid) {
                own += 1;
            }
        }
        if own > SIFT_UNIQ_HITS {
            {
                sift_host_free(h.hit)
            };
            { host_result!(sift_r3_uniq_stage_flush_try(index)) }?;
            let loc = { sift_r3_uniq_rel_locator(index) };
            {
                sift_uniq_shm_release(&loc)
            };
            { sift_r3_uniq_shm_probe(&*rk, hits) }?;
        }
        Ok(())
    }
}
pub(super) unsafe fn judge(
    c: &mut CUniqConflict,
    dirty_buf: *mut c_void,
    at: CItemPointerData,
    in_stage: bool,
) {
    let mut dr = sift_pg_base::req!(DeleteMetadata; kind: 1, relation: dirty_buf.cast());
    unsafe { dr.inspect(8) };
    let xwait = if xid_valid(dr.oid) { dr.oid } else { dr.block };
    c.xwait = xwait;
    c.token = dr.part_id;
    c.at = at;
    c.in_stage = in_stage;
    c.found = if xid_valid(xwait) { 2 } else { 1 };
}
/* ---- Public hook replacements for `uniq_ffi/mod.rs` ---- */
pub unsafe fn sift_r3_uniq_register_shm_cbs_try() -> Result<(), SiftError> {
    let mut r = UniqueIndex::default();
    unsafe { r.probe_result() }
}
pub unsafe fn sift_r3_uniq_lru_find(
    is_parts: bool,
    loc: *const CRelFileLocator,
    part_id: u64,
    entry_out: *mut *mut c_void,
    used_out: *mut u64,
) -> *mut c_void {
    unsafe {
        let mut r = sift_pg_base::req!(UniqueIndex; kind: 9, mode: i32::from(is_parts), index: loc.cast_mut().cast(), value: part_id);
        let mut eb = SiftErrBuf::default();
        if { r.probe(&mut eb) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        if !r.heap.is_null() {
            if !entry_out.is_null() {
                {
                    *entry_out = r.key.cast()
                };
            }
            if !used_out.is_null() {
                {
                    *used_out = r.size
                };
            }
        }
        r.heap.cast()
    }
}
pub unsafe fn sift_r3_uniq_lru_enter_try(
    is_parts: bool,
    loc: *const CRelFileLocator,
    part_id: u64,
    filter: *mut c_void,
    entry_out: *mut *mut c_void,
    used_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = sift_pg_base::req!(UniqueIndex; kind: 8, mode: i32::from(is_parts), index: loc.cast_mut().cast(), heap: filter.cast(), value: part_id);
        let st = { r.probe(err) };
        if st == SiftStatus::Ok {
            if !entry_out.is_null() {
                {
                    *entry_out = r.key.cast()
                };
            }
            if !used_out.is_null() {
                {
                    *used_out = r.size
                };
            }
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_lru_forget(is_parts: bool, loc: *const CRelFileLocator) {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 7, mode: i32::from(is_parts), relation: loc.cast_mut().cast());
    unsafe { r.inspect(4) };
}
pub unsafe fn sift_r3_uniq_parts_lru_set_filter(entry: *mut c_void, filter: *mut c_void) {
    let mut r =
        sift_pg_base::req!(DeleteMetadata; kind: 8, relation: entry.cast(), state: filter.cast());
    unsafe { r.inspect(4) };
}
#[derive(Debug)]
pub struct SiftR3UniqFoldTidsTryArgs<'a0> {
    pub heap: *mut HostRel,
    pub tids: *const CItemPointerData,
    pub n: u32,
    pub key_fp: CUniqSlabKeyFn,
    pub arg: *mut c_void,
    pub put: CUniqFpPutFn,
    pub put_arg: *mut c_void,
    pub out: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_uniq_fold_tids_try(
    SiftR3UniqFoldTidsTryArgs {
        heap,
        tids,
        n,
        key_fp,
        arg,
        put,
        put_arg,
        out,
        err,
    }: SiftR3UniqFoldTidsTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<bool, SiftError> {
            let mut br = sift_pg_base::req!(UniqueIndex; index: heap.cast());
            {
                br.publish_result()?
            };
            let fetch = br.heap;
            let slot = br.key;
            let mut room = true;
            let step = (|| -> Result<(), SiftError> {
                for i in 0..n as usize {
                    if !room {
                        break;
                    }
                    let mut tid = { *tids.add(i) };
                    let mut fr = sift_pg_base::req!(UniqueIndex; kind: 1, index: fetch.cast(), heap: (&raw mut tid).cast(), key: ptr::null_mut(), slot: slot.cast());
                    {
                        fr.publish_result()?
                    };
                    if fr.mode != 0 {
                        let fp = { key_fp(arg, slot.cast()) };
                        room = fp == 0 || { put(put_arg, fp) };
                    }
                }
                Ok(())
            })();
            {
                du_drop_fetch_slot(fetch.cast(), slot.cast())
            };
            step?;
            Ok(room)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(ok) = v {
            *out = ok;
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_rel_spec_snap_try(
    index: *mut HostRel,
    need_snap: bool,
    spec_out: &mut *const sift_pg_base::abi::CSiftPartSpec,
    snap_out: &mut *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 7, index: index.cast());
    let st = unsafe { r.probe(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    *spec_out = r.heap.cast();
    if need_snap {
        let mut sr = sift_pg_base::req!(UniqueIndex; kind: 3);
        let st2 = unsafe { sr.probe(err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        *snap_out = sr.heap.cast();
    }
    SiftStatus::Ok
}
pub unsafe fn sift_r3_uniq_plan_hydrated_get_try(
    index: *mut HostRel,
    cx: *mut sift_abi::HostMemCtx,
    out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 6, index: index.cast(), heap: cx.cast());
    let st = unsafe { r.probe(err) };
    if st == SiftStatus::Ok {
        *out = r.heap.cast();
    }
    st
}
unsafe fn part_tag_put_cb(arg: *mut c_void, fp: u64) -> bool {
    unsafe {
        let t = &mut *arg.cast::<PartTags>();
        if t.n == t.cap {
            return false;
        }
        *t.tag.add(t.n as usize) = uniq_bloom_tag(fp);
        t.n += 1;
        true
    }
}
#[derive(Debug)]
pub struct SiftR3UniqReadPartTagsTryArgs<'a0, 'a1, 'a2> {
    pub index: *mut HostRel,
    pub heap: *mut HostRel,
    pub partition_id: u64,
    pub d: *const CPartDesc,
    pub key_fp: CUniqSlabKeyFn,
    pub arg: *mut c_void,
    pub tags_buf: *mut u32,
    pub cap: u32,
    pub n_out: &'a0 mut u32,
    pub ok_out: &'a1 mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_r3_uniq_read_part_tags_try(
    SiftR3UniqReadPartTagsTryArgs {
        index,
        heap,
        partition_id,
        d,
        key_fp,
        arg,
        tags_buf,
        cap,
        n_out,
        ok_out,
        err,
    }: SiftR3UniqReadPartTagsTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(u32, bool), SiftError> {
            let mut pr = sift_pg_base::req!(UniqueIndex; kind: 8, index: index.cast(), heap: d.cast_mut().cast());
            pr.oid = partition_id as u32;
            {
                pr.publish_result()?
            };
            let pin = pr.key;
            let mut cxr = UniqueIndex {
                mode: 4,
                index: { sift_r3_mcxt_current().cast() },
                heap: c"sift unique part keys".as_ptr().cast_mut().cast(),
                ..Default::default()
            };
            let cx_res = { cxr.executor_result() };
            if let Err(e) = cx_res {
                let mut ur = sift_pg_base::req!(UniqueIndex; kind: 9, index: pin.cast());
                let _ = { ur.publish_result() };
                return Err(e);
            }
            let cx = cxr.heap;
            let old = { sift_r3_mcxt_current() };
            {
                sift_r3_mcxt_switch(cx.cast())
            };
            let mut pt = PartTags {
                tag: tags_buf,
                n: 0,
                cap,
            };
            let mut room = true;
            let loop_res = (|| -> Result<(), SiftError> {
                let pp = CPinPtr(pin.cast());
                let part = { pp.part() };
                let gdir = { pp.gdir() };
                let ng = part_ngranules(part.cast());
                for g in 0..ng {
                    if !room {
                        break;
                    }
                    let nrows = u32::from({ (*gdir.add(g as usize)).nrows });
                    let mut tr = sift_pg_base::req!(UniqueIndex; kind: 10, index: index.cast(), heap: part.cast(), key: gdir.cast_mut().cast(), oid: g);
                    {
                        tr.publish_result()?
                    };
                    let addr = tr.key.cast::<u64>();
                    let mut tids = vec![CItemPointerData::default(); nrows.max(1) as usize];
                    for i in 0..nrows as usize {
                        tid_set(&mut tids[i], { *addr.add(i) });
                    }
                    {
                        sift_pg_base::guard::call_host(|__err| {
                            sift_r3_uniq_fold_tids_try(SiftR3UniqFoldTidsTryArgs {
                                heap,
                                tids: tids.as_ptr(),
                                n: nrows,
                                key_fp,
                                arg,
                                put: part_tag_put_cb,
                                put_arg: (&raw mut pt).cast(),
                                out: &mut room,
                                err: __err,
                            })
                        })
                    }?;
                    {
                        reset_mcxt(cx.cast())
                    };
                }
                Ok(())
            })();
            let mut ur = sift_pg_base::req!(UniqueIndex; kind: 9, index: pin.cast());
            let _ = { ur.publish_result() };
            {
                sift_r3_mcxt_switch(old);
                sift_r3_rb_ctx_delete(cx.cast());
            }
            loop_res?;
            Ok((pt.n, room))
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some((n, ok)) = v {
            *n_out = n;
            *ok_out = ok;
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_read_part_sec_try(
    index: *mut HostRel,
    partition_id: u64,
    d: *const CPartDesc,
    len_out: &mut u64,
    raw_out: &mut *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(u64, *mut c_void), SiftError> {
            let mut pr = sift_pg_base::req!(UniqueIndex; kind: 8, index: index.cast(), heap: d.cast_mut().cast(), oid: partition_id as u32);
            {
                pr.publish_result()?
            };
            let pin = pr.key;
            let pp = CPinPtr(pin.cast());
            let mut sr = UniqueIndex {
                kind: 11,
                index: index.cast(),
                heap: ({ pp.part() }).cast(),
                ..Default::default()
            };
            let sres = { sr.publish_result() };
            let mut ur = sift_pg_base::req!(UniqueIndex; kind: 9, index: pin.cast());
            let _ = { ur.publish_result() };
            sres?;
            Ok((sr.value, sr.key.cast()))
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some((len, raw)) = v {
            *len_out = len;
            *raw_out = raw.cast();
        }
        st
    }
}
pub use crate::storage::l0::uniq::pg_ops::*;
