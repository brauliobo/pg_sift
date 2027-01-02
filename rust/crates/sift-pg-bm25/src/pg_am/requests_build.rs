//! Build, parallel build, range, and TS `bm25_pg_*` request handlers ported from
//! `postgres/am/text/build.c` and the 4 `SiftBuildShared` functions from `wbuf.c`.

pub(crate) use super::requests_build_types::ParCommonC;
use super::requests_build_types::*;
use super::*;
use crate::SiftSegEntry;
use crate::bm25::{sift_cache_create_context, sift_mem_par_budget, sift_progress_build_phase, sift_wt_bm25_f21};
use crate::eval_abi::CSiftIndexState;
use crate::index_access::host::build::{Bm25aRangesInfo, Bm25aSharedInfo};
use crate::index_access::host::system::{Bm25aIndexInfo, Bm25aLexRes};
use crate::index_access::requests::{
    AdoptRuns, AttachQueue, BeginWorker, BuildOptions, CacheAction, DocumentSizes, FormKeys, IndexFlags, InitParallel,
    Lexize, ParallelScan, ParallelSize, RunHome as RunHomeReq,
};
use crate::index_access::shared_build::BuildStorage;
use crate::runs::{CRunHome, CSiftSpoolRef};
use crate::seg_abi::SIFT_ATTR_MAXCOLS;
#[cfg(feature = "testing")]
use crate::seg_abi::SIFT_WRITE_SEGFMT;
use sift_abi::pg::INVALID_BUFFER;
use sift_bm25::abi_consts::RANGE_QUEUE_BYTES;
#[cfg(feature = "testing")]
use sift_bm25::seg_abi_consts::SIFT_SEGFMT_F21;
use sift_bm25::seg_read_plan::CTermCut;
#[cfg(feature = "testing")]
use sift_host::pg_consts_shared::SIFT_SEGFMT_FMT11;
use sift_pg_base::view::{counted_mut, slice_i32};
use sift_pg_sys::pg::{
    self, Datum, ErrorSaveContext, FileSet, HeapTupleData, IndexInfo, ItemPointerData, LOCKMODE, LOCKTAG,
    ParallelContext, SnapshotData, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN, dsm_segment, shm_toc,
};

unsafe extern "C" {
    fn sift_dir_update(index: &mut HostRel, chg: &DirChangeArg);
    pub(super) fn sift_options_fields(opts: *const SiftOptionsHead) -> *const c_char;
    fn sift_par_worker_begin(w: &mut ParWorkerC, toc: &shm_toc);
    fn sift_syscache_register(cacheid: c_int, cb: unsafe extern "C" fn(u64, c_int, u32), arg: Datum);
    #[cfg(feature = "testing")]
    static mut sift_semi_cache_hits: u64;
    #[cfg(feature = "testing")]
    static mut sift_segcache_stats: [u64; 2];
    #[cfg(feature = "testing")]
    static mut sift_docdir_stats: [u64; 3];
    #[cfg(feature = "testing")]
    static mut sift_test_range_pieces: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_build_worker_postings: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_build_peak: c_int;
    #[cfg(feature = "testing")]
    static sift_test_fail_merge: c_int;
    #[cfg(feature = "testing")]
    static sift_test_fail_who: c_int;
    #[cfg(feature = "testing")]
    static sift_test_create_format1: bool;
    #[cfg(feature = "testing")]
    static sift_test_segfmt: c_int;
}

#[inline]
const fn align_up(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

#[inline]
const fn buffer_align_shared() -> usize {
    align_up(size_of::<Bm25BuildShared>(), 32)
}

#[repr(C)]
struct BuildScanBridge {
    cb: unsafe extern "C" fn(*mut u8, u32, u16, *mut u64, *mut bool, bool),
    ctx: *mut u8,
}

bm25_unwind_cbs! {
    build_scan_tramp(_idx: pg::Relation, tid: pg::ItemPointer, vs: *mut Datum, ns: *mut bool, alive: bool, st: *mut core::ffi::c_void) -> () => {
        let br = &*st.cast::<BuildScanBridge>();
        let blk = u32::from((*tid).ip_blkid.bi_hi) << 16 | u32::from((*tid).ip_blkid.bi_lo);
        (br.cb)(br.ctx, blk, (*tid).ip_posid, vs.cast(), ns, alive);
    };
}

bm25_c_exports! {
    bm25_publish_dir_cb(m: *mut u8, d: *mut u8, _ex: *mut u8, arg: *mut u8) -> () => {
        let a = &*arg.cast::<PublishDirReq>();
        let ns = a.count as usize;
        let meta = &mut *m.cast::<MetaPageHead>();
        let dir = &mut *d.cast::<DirPageHead>();
        meta.next_gen = (ns + 1) as u64;
        dir.nsegs = ns as u16;
        if ns > 0 && !a.segments.is_null() {
            sift_pg_base::guard::copy_opt(a.segments, d.add(size_of::<DirPageHead>()).cast::<SiftSegEntry>(), ns);
            for seg in slice_i32(a.segments, ns as i32) { (meta.ndocs, meta.sum_dl) = (meta.ndocs + u64::from(seg.ndocs), meta.sum_dl + seg.sum_dl); }
        }
    };
}

macro_rules! rwait_shared {
    ($sh:expr, $kind:expr, $arg:expr) => {{
        let sh = $sh;
        let cv = if $kind == 6 { &raw mut (*sh).scan_cv } else { &raw mut (*sh).ranges.cv };
        pg::ConditionVariablePrepareToSleep(cv);
        loop {
            pg::SpinLockAcquire(&raw mut (*sh).mutex);
            let ok = match $kind {
                0 => (*sh).ranges.gen_id > $arg || (*sh).ranges.closed,
                1 => (*sh).unique_sources > 0,
                2 => (*sh).unique_done == (*sh).unique_partitions,
                3 => (*sh).ranges.range[$arg as usize].fin,
                4 => (*sh).ranges.fst_finished,
                5 => (*sh).ranges.stream_done == $arg,
                _ => (*sh).nscanned == $arg,
            };
            pg::SpinLockRelease(&raw mut (*sh).mutex);
            if ok {
                break;
            }
            pg::CHECK_FOR_INTERRUPTS();
            pg::ConditionVariableSleep(cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
        }
        pg::ConditionVariableCancelSleep();
    }};
}

bm25_c_exports! {
    sift_build_spool_arena(sh: &mut Bm25BuildShared) -> *mut u8 => {
        if sh.spool_offset != 0 { ptr::from_mut(sh).cast::<u8>().add(sh.spool_offset).cast() } else { ptr::null_mut() }
    };
    sift_attr_datum(t: pg::Oid, d: Datum) -> i64 => match t {
        pg::BOOLOID => i64::from((d as u8) != 0),
        pg::INT2OID => i64::from(pg::DatumGetInt16(d)),
        pg::INT4OID | pg::DATEOID => i64::from(pg::DatumGetInt32(d)),
        _ => d as i64,
    };
    bm25a_rel_must_exist(r: pg::Oid) -> pg::Oid => {
        let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, pg::ObjectIdGetDatum(r));
        if tup.is_null() {
            pg::raise(|| {
                let _ = pg::errcode(pg::ERRCODE_UNDEFINED_TABLE as c_int);
                let _ = pg::errmsg_internal(c"relation with OID %u does not exist".as_ptr(), r);
            });
        }
        pg::ReleaseSysCache(tup);
        r
    };
    bm25a_relid_is_sift_table(r: pg::Oid) -> bool => {
        let tbl_am = (*sift_pg_base::pg::externs::sift_catalog()).tbl_am;
        if tbl_am == 0 { return false; }
        let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, pg::ObjectIdGetDatum(r));
        if tup.is_null() { return false; }
        let am = (*pg::GETSTRUCT::<pg::FormData_pg_class>(tup)).relam;
        pg::ReleaseSysCache(tup);
        am == tbl_am
    };
    bm25a_ts_register_hooks(cb: unsafe extern "C" fn(u64, c_int, u32)) -> () => {
        let mut caches = [0 as c_int; 5];
        pg::ts_cache_ids(caches.as_mut_ptr());
        let _ = sift_cache_create_context(c"sift cache stem memos".as_ptr());
        for c in caches {
            sift_syscache_register(c, cb, 0);
        }
    };
    bm25a_run_in_subxact_try(cb: unsafe extern "C" fn(*mut u8), arg: *mut u8, had_err: &mut bool, err: &mut SiftErrBuf) -> SiftStatus => {
        match sift_pg_base::pg::subxact(|| {
            cb(arg);
            Ok(())
        }) {
            Ok(Ok(())) => {
                *had_err = false;
                SiftStatus::Ok
            }
            Ok(Err(_)) => {
                *had_err = true;
                SiftStatus::Ok
            }
            Err(e) => sift_pg_base::guard::write_error(err, &e),
        }
    };
    bm25a_build_table_scan_try(
        h: *mut HostRel, idx: *mut HostRel, info: *mut IndexInfo, sh: *mut Bm25BuildShared, prog: bool,
        cb: unsafe extern "C" fn(*mut u8, u32, u16, *mut u64, *mut bool, bool), ctx: *mut u8,
        rt: &mut f64, err: &mut SiftErrBuf,
    ) -> SiftStatus => sift_pg_base::pg::pg_try_eb(err, || {
        let mut br = BuildScanBridge { cb, ctx };
        let scan = if !sh.is_null() {
            let pscan = sh.cast::<u8>().add(buffer_align_shared()).cast::<pg::ParallelTableScanDescData>();
            sift_pg_sys::version::begin_parallel_table_scan(h.cast(), pscan)
        } else { ptr::null_mut() };
        *rt = pg::table_index_build_scan_ex(h.cast(), idx.cast(), info, !sh.is_null(), prog, Some(build_scan_tramp), (&raw mut br).cast(), scan);
    });
    bm25a_build_storage(sh: &mut Bm25BuildShared) -> BuildStorage => {
        let arena = if sh.spool_offset != 0 { ptr::from_mut(sh).cast::<u8>().add(sh.spool_offset).cast() } else { ptr::null_mut() };
        BuildStorage {
            fs: (&raw mut sh.fileset.fs).cast(), arena, ref_p: &raw mut sh.ranges.score_ref,
            cut_ptr: sh.ranges.cut.as_mut_ptr(), seg_ptr: sh.ranges.seg.as_mut_ptr(),
            budget: sh.budget, npart: sh.nparticipants, f21: sh.f21,
        }
    };
    bm25_pg_shared_size() -> u64 => size_of::<Bm25BuildShared>() as u64;
    bm25_pg_worker_begin(worker: &mut ParWorkerC, toc: *mut shm_toc, segment: *mut dsm_segment, result: &mut WorkerBeginOut, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            sift_par_worker_begin(worker, &*toc);
            pg::SharedFileSetAttach(&raw mut (*worker.shared).fileset, segment);
            result.shared = worker.shared.cast();
            result.index = worker.index.cast();
        })
    };
    bm25_pg_init_shared(
        leader: &mut ParLeaderC, index: &mut HostRel, writer: *const sift_abi::HostWriteTarget,
        entries: *const SiftSegEntry, cuts: *const CTermCut, nsegs: i64, ncuts: i64, workers: i64,
        result: &mut *mut u8, err: &mut SiftErrBuf,
    ) -> SiftStatus => sift_pg_base::pg::pg_try_eb(err, || {
        let sh = &mut *leader.shared;
        ptr::write_bytes(ptr::from_mut(sh), 0, 1);
        sh.common.indexrelid = (*index.as_ptr().cast::<pg::RelationData>()).rd_id;
        sh.nparticipants = workers as c_int + 1;
        sh.budget = sift_mem_par_budget(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), sh.nparticipants, 1);
        sh.f21 = sift_wt_bm25_f21(writer);
        sh.ranges.nsegs = nsegs as c_int;
        pg::ConditionVariableInit(&raw mut sh.ranges.cv);
        pg::SharedFileSetInit(&raw mut sh.fileset, (*leader.pcxt).seg);
        pg::SpinLockInit(&raw mut sh.mutex);
        if nsegs > 0 && !entries.is_null() { sift_pg_base::guard::copy_opt(entries, sh.ranges.seg.as_mut_ptr(), nsegs as usize); }
        if ncuts > 0 && !cuts.is_null() { sift_pg_base::guard::copy_opt(cuts, sh.ranges.cut.as_mut_ptr(), ncuts as usize); }
        *result = ptr::from_mut(sh).cast();
    });
}

bm25_req_exports! {
    bm25_pg_visit_phase(a: &mut VisitPhaseReq) => {
        #[cfg(feature = "testing")]
        if a.phase == 5 { sift_pg_base::pg::externs::sift_test_phase_wait(55); }
        #[cfg(not(feature = "testing"))]
        let _ = a;
    };
    bm25_pg_index_info(a: &mut IndexInfoReq) => {
        let r = a.relation.cast::<pg::RelationData>();
        let opt = if !(*r).rd_index.is_null() && (*(*r).rd_rel).relam != 0 { sift_index_options(a.relation) } else { ptr::null() };
        *a.info = if !(*r).rd_index.is_null() {
            let ix = &*(*r).rd_index;
            let has_pred = !(*r).rd_indextuple.is_null() && !pg::heap_attisnull((*r).rd_indextuple, pg::Anum_pg_index_indpred as c_int, ptr::null_mut());
            let is_sift_am = (*(*r).rd_rel).relam != 0 && (*(*r).rd_rel).relam == (*sift_pg_base::pg::externs::sift_catalog()).am;
            Bm25aIndexInfo {
                relid: (*r).rd_id, heap_relid: ix.indrelid, nkeyatts: c_int::from(ix.indnkeyatts), natts: c_int::from(ix.indnatts),
                is_unique: ix.indisunique, nulls_not_distinct: ix.indnullsnotdistinct, is_valid: ix.indisvalid, is_ready: ix.indisready,
                has_pred, is_sift_am, relkind: (*(*r).rd_rel).relkind as u8,
                positions: !opt.is_null() && (*opt).positions,
                analyzer_kind: if !opt.is_null() { (*opt).analyzer } else { 0 },
                build_segments: if !opt.is_null() { (*opt).build_segments } else { 0 },
                k1: if !opt.is_null() { (*opt).k1 as f32 } else { 0.0 },
                b: if !opt.is_null() { (*opt).b as f32 } else { 0.0 },
            }
        } else {
            Bm25aIndexInfo { relid: (*r).rd_id, relkind: (*(*r).rd_rel).relkind as u8, ..Bm25aIndexInfo::default() }
        };
    };
    bm25_pg_index_flags(a: &mut IndexFlags) => {
        let st = &*a.state.cast::<CSiftIndexState>();
        let flags = (*st.dir.cast::<MetaPageHead>()).flags;
        let relid = (*st.index.cast::<pg::RelationData>()).rd_id;
        *a = IndexFlags { state: ptr::null_mut(), flags: u64::from(flags), relid: u64::from(relid) };
    };
    bm25_pg_reg_config(a: &mut RegConfigReq) => {
        let mut esc = core::mem::MaybeUninit::<ErrorSaveContext>::zeroed();
        (*esc.as_mut_ptr()).type_ = NodeTag::T_ErrorSaveContext;
        let mut d: Datum = 0;
        a.valid = pg::DirectInputFunctionCallSafe(Some(pg::regconfigin), a.name.cast_mut(), 0, -1, esc.as_mut_ptr().cast(), &raw mut d);
        a.oid = if a.valid { u64::from(pg::DatumGetObjectId(d)) } else { 0 };
    };
    bm25_pg_config_map(a: &mut ConfigMapReq) => {
        let c = pg::lookup_ts_config_cache(a.config as pg::Oid);
        if !a.lookup_token { a.token = i64::from(pg::ts_config_lenmap(c)); }
        else { a.count = i64::from(pg::ts_config_dict_len(c, a.token as c_int)); }
    };
    bm25_pg_lexize(a: &mut Lexize) => {
        let c = pg::lookup_ts_config_cache(a.config as pg::Oid);
        let d = pg::lookup_ts_dictionary_cache(pg::ts_config_dict_id(c, a.token as c_int, a.dictionary as c_int));
        let mut ds = DictSubState { isend: false, getnext: false, private_state: ptr::null_mut() };
        let (mut flinfo, mut dict_data) = (ptr::null_mut(), ptr::null_mut());
        pg::ts_dict_lexize(d, &raw mut flinfo, &raw mut dict_data);
        let r = pg::DatumGetPointer::<u8>(pg::FunctionCall4Coll(
            flinfo,
            pg::InvalidOid,
            pg::PointerGetDatum(dict_data),
            pg::PointerGetDatum(a.word),
            pg::Int32GetDatum(a.length as i32),
            pg::PointerGetDatum(&raw mut ds),
        ));
        let out = &mut *a.result.cast::<Bm25aLexRes>();
        *out = Bm25aLexRes { status: 0, len: 0 };
        if !r.is_null() {
            let (mut s_ptr, mut flags) = (ptr::null_mut::<c_char>(), 0u16);
            let l = pg::ts_lexeme_at(r.cast(), 0, &raw mut s_ptr, &raw mut flags);
            if l >= 0 {
                let cp = (l as usize).min(a.count as usize);
                if cp > 0 && !a.lexemes.is_null() { sift_pg_base::guard::copy_opt(s_ptr.cast::<u8>(), a.lexemes.cast::<u8>(), cp); }
            }
            *out = if l < 0 { Bm25aLexRes { status: 1, len: 0 } } else { Bm25aLexRes { status: if (flags & TSL_FILTER) != 0 { 2 } else { 3 }, len: l } };
            let mut idx = 0 as c_int;
            loop {
                let (mut cur, mut fl) = (ptr::null_mut::<c_char>(), 0u16);
                if pg::ts_lexeme_at(r.cast(), idx, &raw mut cur, &raw mut fl) < 0 { break; }
                pg::pfree(cur.cast());
                idx += 1;
            }
            pg::pfree(r.cast());
        }
    };
    bm25_pg_cache_action(a: &mut CacheAction) => match a.action as c_int {
        1 => {
            let snap = &*a.context.cast::<SnapshotData>();
            a.success = snap.snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC && !snap.suboverflowed && !snap.takenDuringRecovery
                && !pg::IsolationIsSerializable() && pg::GetTopTransactionIdIfAny() == 0 && pg::GetCurrentTransactionIdIfAny() == 0;
            if a.success { a.value = pg::full_xid_allowable(pg::ReadNextFullTransactionId(), snap.xmax); }
        }
        2 => {
            #[cfg(feature = "testing")]
            match a.kind {
                0 => sift_semi_cache_hits += 1,
                1 => sift_segcache_stats[0] += 1,
                2 => sift_segcache_stats[1] += 1,
                3 => sift_docdir_stats[0] += 1,
                4 => sift_docdir_stats[1] += 1,
                _ => {}
            }
        }
        4 => {
            let idx = a.context.cast::<HostRel>();
            let rel = idx.cast::<pg::RelationData>();
            let opts = sift_index_options(idx);
            let nkey = c_int::from((*(*rel).rd_index).indnkeyatts);
            for (k, slot) in counted_mut(a.name.cast::<*const c_char>(), nkey.min(a.kind as c_int).max(0)).iter_mut().enumerate() {
                *slot = (*pg::TupleDescAttr((*rel).rd_att, k)).attname.data.as_ptr();
            }
            *a = CacheAction {
                context: a.context, name: a.name, options: opts.cast(), fields: sift_options_fields(opts),
                index_name: (*(*rel).rd_rel).relname.data.as_ptr(), action: 0, kind: 0, count: i64::from(nkey), success: false, value: 0,
            };
        }
        _ => {}
    };
    bm25_pg_form_keys(a: &mut FormKeys) => {
        let ii = &*a.info.cast::<IndexInfo>();
        if ii.ii_Expressions.is_null() {
            let (heap, hslot) = (&*a.heap, &mut *a.slot.cast::<TupleTableSlot>());
            let nk = ii.ii_NumIndexKeyAttrs;
            for (i, (v, n)) in counted_mut(a.values, nk).iter_mut().zip(counted_mut(a.nulls, nk)).enumerate() {
                *v = tbl_slot_getattr(heap, hslot, c_int::from(ii.ii_IndexAttrNumbers[i]), n) as u64;
            }
        } else {
            (*pg::GetPerTupleExprContext(a.estate.cast())).ecxt_scantuple = a.slot.cast();
            pg::FormIndexDatum(a.info.cast(), a.slot.cast(), a.estate.cast(), a.values.cast(), a.nulls);
        }
    };
    bm25_pg_included_columns(a: &mut IncludedColsReq) => {
        let idx = a.index.cast::<pg::RelationData>();
        let nk = c_int::from((*(*idx).rd_index).indnkeyatts);
        let nc = (c_int::from((*(*idx).rd_index).indnatts) - nk).min(SIFT_ATTR_MAXCOLS as c_int);
        (a.keys, a.count) = (i64::from(nk), i64::from(nc));
        let indkey = slice_i32((&raw const (*(*idx).rd_index).indkey.values).cast::<pg::AttrNumber>(), nk + nc.max(0));
        let (types_s, attrs_s) = (counted_mut(a.types, nc.max(0)), counted_mut(a.attributes, nc.max(0)));
        for c in 0..nc.max(0) as usize {
            types_s[c] = (*pg::TupleDescAttr((*idx).rd_att, nk as usize + c)).atttypid;
            attrs_s[c] = indkey[nk as usize + c];
        }
    };
    bm25_pg_read_attributes(a: &mut ReadAttrsReq) => {
        let (h, n, nc, blk) = (a.heap.cast::<pg::RelationData>(), a.rows as usize, a.columns as usize, a.block as pg::BlockNumber);
        let buf = if !a.use_table && blk < pg::RelationGetNumberOfBlocksInFork(h, pg::ForkNumber::MAIN_FORKNUM) {
            pg::ReadBuffer(h, blk)
        } else { INVALID_BUFFER };
        let (mut page, mut maxoff) = (ptr::null_mut::<u8>(), 0u16);
        let (offs, intlike, attrs, types) = (
            slice_i32(a.offsets, a.rows as i32), slice_i32(a.intlike, a.columns as i32),
            slice_i32(a.attributes, a.columns as i32), slice_i32(a.types, a.columns as i32),
        );
        let (vals, status) = (counted_mut(a.values, n * nc), counted_mut(a.status, n * nc));
        status.fill(SIFT_AV_UNKNOWN);
        if buf != INVALID_BUFFER {
            pg::LockBuffer(buf, pg::BufferLockMode::BUFFER_LOCK_SHARE);
            page = pg::BufferGetPage(buf).cast();
            maxoff = pg::PageGetMaxOffsetNumber(page.cast());
        }
        for (i, &off0) in offs.iter().enumerate() {
            let mut tup = core::mem::MaybeUninit::<HeapTupleData>::zeroed();
            if !a.use_table {
                let mut off = off0;
                let mut lp = if buf != INVALID_BUFFER && off <= maxoff { pg::PageGetItemId(page.cast(), off) } else { ptr::null_mut() };
                if !lp.is_null() && (*lp).lp_flags() == LP_REDIRECT {
                    off = (*lp).lp_off() as u16;
                    lp = if off <= maxoff { pg::PageGetItemId(page.cast(), off) } else { ptr::null_mut() };
                }
                if lp.is_null() || (*lp).lp_flags() != pg::LP_NORMAL as u32 { continue; }
                let tp = tup.as_mut_ptr();
                (*tp).t_len = (*lp).lp_len();
                (*tp).t_tableOid = (*h).rd_id;
                (*tp).t_data = page.add((*lp).lp_off() as usize).cast();
                (*tp).t_self = ItemPointerData { ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 }, ip_posid: off };
            } else {
                let mut tid = ItemPointerData { ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 }, ip_posid: off0 };
                if !pg::table_tuple_fetch_row_version(h, &raw mut tid, &raw mut pg::SnapshotAnyData, a.slot) { continue; }
            }
            for c in 0..nc {
                if !intlike[c] { continue; }
                let mut isn = false;
                let d = if !a.use_table {
                    pg::heap_getattr(tup.as_mut_ptr(), c_int::from(attrs[c]), (*h).rd_att, &mut isn)
                } else {
                    pg::slot_getattr(a.slot, c_int::from(attrs[c]), &mut isn)
                };
                vals[c * n + i] = if isn { 0 } else { sift_attr_datum(types[c], d) };
                status[c * n + i] = if isn { SIFT_AV_NULL } else { SIFT_AV_VALUE };
            }
        }
        if buf != INVALID_BUFFER { pg::UnlockReleaseBuffer(buf); }
    };
    bm25_pg_lock_conflicts(a: &mut LockConflictsReq) => {
        let mut tag = core::mem::MaybeUninit::<LOCKTAG>::zeroed();
        pg::set_locktag_relation(tag.as_mut_ptr(), pg::MyDatabaseId, a.relation as pg::Oid);
        a.conflict = false;
        let mut v = pg::GetLockConflicts(tag.as_mut_ptr(), pg::ShareLock as LOCKMODE, ptr::null_mut())
            .cast::<pg::VirtualTransactionId>();
        while (*v).procNumber != INVALID_PROC_NUMBER && (*v).localTransactionId != 0 {
            if pg::proc_xid((*v).procNumber) != 0 {
                a.conflict = true;
                if a.wait { pg::VirtualXactLock(*v, true); }
            }
            v = v.add(1);
        }
    };
    bm25_pg_check_heap(a: &mut CheckHeapReq) => {
        let rel = a.heap.cast::<pg::RelationData>();
        if (*rel).rd_tableam != pg::GetHeapamTableAmRoutine() && !sift_pg_base::pg::externs::sift_tbl_is_table(a.heap) {
            pg::raise(|| {
                let _ = pg::errcode(pg::ERRCODE_FEATURE_NOT_SUPPORTED as c_int);
                let _ = pg::errmsg_internal(c"sift indexes require a heap or sift_table table".as_ptr());
                let _ = pg::errhint(c"Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.".as_ptr());
            });
        }
    };
    bm25_pg_build_progress(a: &mut BuildProgressReq) => {
        #[cfg(feature = "testing")]
        {
            const MAP: &[(i64, c_int)] = &[(2, 50), (3, 51), (4, 52), (5, 53), (101, 57), (102, 58), (103, 54)];
            for &(p, g) in MAP {
                if a.phase == p { sift_pg_base::pg::externs::sift_test_phase_wait_id(g); }
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = a;
    };
    bm25_pg_build_notice(a: &mut BuildNoticeReq) => {
        if pg::errstart(pg::NOTICE as c_int, ptr::null()) {
            let _ = pg::errmsg_internal(c"%s".as_ptr(), a.message);
            pg::errfinish(ptr::null(), 0, ptr::null());
        }
    };
    bm25_pg_document_sizes(a: &mut DocumentSizes) => {
        let idx = a.index.cast::<pg::RelationData>();
        let nkey = c_int::from((*(*idx).rd_index).indnkeyatts);
        let (sizes, cols, out) = (counted_mut(a.sizes.cast::<pg::Size>(), nkey), counted_mut(a.columns.cast::<pg::Size>(), nkey), counted_mut(a.output.cast::<bool>(), nkey));
        let mut nv = 0usize;
        for (&isn, &val) in slice_i32(a.nulls, nkey).iter().zip(slice_i32(a.values, nkey)) {
            if isn { continue; }
            let mut d = pg::DatumGetPointer::<pg::varlena>(val as Datum).cast_const();
            if let Some(ind) = pg::varatt_indirect_target(d) { d = ind; }
            let dt = pg::PointerGetDatum(d);
            sizes[nv] = pg::toast_raw_datum_size(dt);
            let ext = pg::varatt_ext_or_comp(d);
            out[nv] = ext;
            cols[nv] = if ext { pg::toast_datum_size(dt) } else { 0 };
            nv += 1;
        }
        a.count = nv as i64;
    };
    bm25_pg_build_options(a: &mut BuildOptions) => { a.options = sift_index_options(a.index).cast_mut().cast(); };
    bm25_pg_publish_directory(a: &mut PublishDirReq) => {
        sift_progress_build_phase(c"publish".as_ptr(), 0);
        let chg = DirChangeArg {
            fn_cb: Some(bm25_publish_dir_cb), arg: ptr::from_mut(a).cast(), release: ptr::null_mut(),
            nrelease: 0, extra: INVALID_BUFFER, immediate: false, _pad: [0; 3],
        };
        sift_dir_update(&mut *a.index, &chg);
    };
    bm25_pg_run_home(a: &mut RunHomeReq) => {
        let h = &mut *pg::MemoryContextAllocZero(a.context.cast(), size_of::<CRunHome>() as pg::Size).cast::<CRunHome>();
        if a.fileset.is_null() {
            let fs = pg::MemoryContextAlloc(a.context.cast(), size_of::<FileSet>() as pg::Size).cast::<FileSet>();
            h.fileset = fs;
            a.shared = fs.cast();
        } else {
            let sh = &mut *a.fileset.cast::<Bm25BuildShared>();
            h.fileset = &raw mut sh.fileset.fs;
            h.arena = sift_build_spool_arena(sh).cast();
            h.worker = a.worker as c_int;
            h.resident_budget = a.budget as pg::Size;
        }
        a.home = ptr::from_mut(h).cast();
    };
    bm25_pg_init_parallel(a: &mut InitParallel) => {
        let (ldr, lay) = (&mut *a.leader.cast::<ParLeaderC>(), &*a.layout.cast::<BuildParLayout>());
        let sh = &mut *ldr.shared;
        ptr::write_bytes(ptr::from_mut(sh), 0, 1);
        sh.common = ParCommonC {
            heaprelid: (*a.heap.cast::<pg::RelationData>()).rd_id,
            indexrelid: (*a.index.cast::<pg::RelationData>()).rd_id,
            isconcurrent: a.leader_participates, ..ParCommonC::default()
        };
        (sh.nparticipants, sh.scan_budget, sh.budget) = (lay.participants as c_int, a.budget as pg::Size, lay.budget);
        (sh.unique_offset, sh.spool_offset, sh.queue_offset, sh.resident_budget) = (lay.unique_offset, lay.spool_offset, lay.queue_offset, lay.resident_budget);
        (sh.unique_partitions, sh.f21) = (lay.partitions as c_int, a.concurrent);
        #[cfg(feature = "testing")]
        { sh.part_live_offset = lay.parts_offset; }
        ptr::write_bytes(ptr::from_mut(sh).cast::<u8>().add(lay.unique_offset), 0, lay.spool_offset - lay.unique_offset);
        pg::ConditionVariableInit(&raw mut sh.ranges.cv);
        pg::ConditionVariableInit(&raw mut sh.scan_cv);
        pg::SharedFileSetInit(&raw mut sh.fileset, (*ldr.pcxt).seg);
        pg::SpinLockInit(&raw mut sh.mutex);
        *a = InitParallel {
            concurrent: false, leader_participates: false, heap: ptr::null_mut(), index: ptr::null_mut(),
            leader: ptr::null_mut(), layout: ptr::null_mut(), shared: ptr::from_mut(sh).cast(),
            scan: ldr.pcxt.cast(), fileset: sift_build_spool_arena(sh).cast(), budget: 0,
        };
    };
    bm25_pg_parallel_size(a: &mut ParallelSize) => {
        let ldr = &*a.leader.cast::<ParLeaderC>();
        let est = pg::table_parallelscan_estimate(a.heap.cast(), ldr.snapshot);
        *a = ParallelSize {
            heap: ptr::null_mut(), leader: ptr::null_mut(),
            size: align_up(buffer_align_shared() + est, 8) as u64, offset: size_of::<CSiftSpoolRef>() as u64,
        };
    };
    bm25_pg_partition_size(a: &mut PartitionSizeReq) => { a.size = size_of::<Bm25BuildPart>() as u64; };
    bm25_pg_parallel_scan(a: &mut ParallelScan) => {
        let ldr = &*a.scan.cast::<ParLeaderC>();
        let nest = pg::NewGUCNestLevel();
        let _ = pg::set_config_option(c"synchronize_seqscans".as_ptr(), c"off".as_ptr(), pg::GucContext::PGC_USERSET, pg::GucSource::PGC_S_SESSION, pg::GucAction::GUC_ACTION_SAVE, true, 0, false);
        let pscan = ldr.shared.cast::<u8>().add(buffer_align_shared()).cast::<pg::ParallelTableScanDescData>();
        pg::table_parallelscan_initialize(a.heap.cast(), pscan, ldr.snapshot);
        pg::AtEOXact_GUC(false, nest);
    };
    bm25_pg_adopt_runs(a: &mut AdoptRuns) => {
        let ldr = &*a.leader.cast::<ParLeaderC>();
        rwait_shared!(ldr.shared, 6, (*ldr.pcxt).nworkers_launched);
        pg::read_parallel_messages();
        #[cfg(feature = "testing")]
        sift_pg_base::pg::externs::sift_test_phase_wait(59);
        *a = AdoptRuns {
            leader: a.leader, home: ldr.shared.cast(), runs: ldr.parts.cast(),
            workers: i64::from((*ldr.pcxt).nworkers_launched),
        };
    };
    bm25_pg_shared_info(a: &mut SharedInfoReq) => {
        let sh = &*a.shared;
        *a.info = Bm25aSharedInfo {
            nparticipants: sh.nparticipants, budget: sh.budget, scan_budget: sh.scan_budget,
            resident_budget: sh.resident_budget, unique_partitions: sh.unique_partitions,
            f21: sh.f21, reltuples: sh.reltuples, indexed: sh.indexed, peak_kb: sh.peak_kb,
        };
    };
    bm25_pg_add_counts(a: &mut AddCountsReq) => {
        let sh = &mut *a.shared;
        pg::SpinLockAcquire(&raw mut sh.mutex);
        if !a.count_worker { sh.reltuples += a.tuples; sh.indexed += a.indexed; } else { sh.nscanned += 1; }
        pg::SpinLockRelease(&raw mut sh.mutex);
        if a.count_worker { pg::ConditionVariableSignal(&raw mut sh.scan_cv); }
    };
    #[cfg(feature = "testing")]
    bm25_pg_finish_parallel(a: &mut crate::index_access::requests::FinishParallel) => {
        let pk = (*(*a.leader.cast::<ParLeaderC>()).shared).peak_kb;
        sift_test_build_peak = sift_test_build_peak.max(pk);
    };
    bm25_pg_begin_worker(a: &mut BeginWorker) => {
        let w = pg_alloc_arr!(zero ParWorkerC, 1);
        sift_par_worker_begin(&mut *w, &*a.toc.cast());
        pg::SharedFileSetAttach(&raw mut (*(*w).shared).fileset, a.segment.cast());
        let wn = pg::ParallelWorkerNumber;
        *a = BeginWorker {
            segment: ptr::null_mut(), toc: ptr::null_mut(), worker: w.cast(), shared: (*w).shared.cast(),
            part: (*w).parts.add(wn as usize).cast(), heap: (*w).heap.cast(), index: (*w).index.cast(),
            info: (*w).info.cast(), worker_id: i64::from(wn),
        };
    };
    bm25_pg_ranges_info(a: &mut RangesInfoReq) => {
        let sh = &mut *a.shared;
        pg::SpinLockAcquire(&raw mut sh.mutex);
        let rg = &sh.ranges;
        *a.info = Bm25aRangesInfo {
            seg_gen: rg.gen_id, closed: rg.closed, nruns: rg.nruns, nsegs: rg.nsegs, nranges: rg.nranges,
            writers: rg.writers, stream: rg.stream, external_fst: rg.external_fst, writer_mem: rg.writer_mem,
            fst_estimate: rg.fst_estimate, is_worker: pg::IsParallelWorker(), worker_num: pg::ParallelWorkerNumber,
        };
        pg::SpinLockRelease(&raw mut sh.mutex);
    };
    bm25_pg_wait_ranges(a: &mut WaitRangesReq) => rwait_shared!(a.shared, a.kind as c_int, a.argument as c_int);
    bm25_pg_range_lock(a: &mut RangeLockReq) => {
        let sh = &mut *a.shared;
        let (sub, arg) = (a.action as c_int, a.argument as c_int);
        #[cfg(feature = "testing")]
        let skip = sub == 0 && sift_test_fail_merge > 0 && !(if sift_test_fail_who == 1 { !pg::IsParallelWorker() } else if sift_test_fail_who == 2 { pg::IsParallelWorker() } else { true });
        #[cfg(not(feature = "testing"))]
        let skip = false;
        let mut r: c_int = 0;
        if skip { r = -1; } else {
            pg::SpinLockAcquire(&raw mut sh.mutex);
            let rg = &mut sh.ranges;
            if sub == 1 && rg.gen_id == arg && rg.external_fst && !rg.fst_claimed { rg.fst_claimed = true; r = 1; }
            else if sub == 3 { sh.unique_done += 1; }
            else if sub == 4 { rg.closed = true; }
            else if sub == 7 { sh.unique_sources = arg; }
            else {
                r = match sub {
                    0 if rg.gen_id == arg && rg.next < rg.nranges => { let cur = rg.next; rg.next += 1; cur }
                    0 => -1,
                    2 => { let cur = sh.unique_next; sh.unique_next += 1; cur }
                    5 => c_int::from(rg.range[arg as usize].fin),
                    6 => c_int::from(rg.next > arg),
                    _ => 0,
                };
            }
            pg::SpinLockRelease(&raw mut sh.mutex);
            if sub == 3 || sub == 4 || sub == 7 { pg::ConditionVariableBroadcast(&raw mut sh.ranges.cv); }
        }
        a.result = i64::from(r);
    };
    bm25_pg_publish_range(a: &mut PublishRangeReq) => {
        let sh = &mut *a.shared;
        #[cfg(feature = "testing")]
        let fst = if sift_test_create_format1 { false } else if sift_test_segfmt > 0 {
            sift_test_segfmt.min(c_int::from(if sh.f21 { SIFT_SEGFMT_FMT11 } else { SIFT_WRITE_SEGFMT })) >= c_int::from(SIFT_SEGFMT_F21)
        } else { sh.f21 };
        #[cfg(not(feature = "testing"))]
        let fst = sh.f21;
        pg::SpinLockAcquire(&raw mut sh.mutex);
        let rg = &mut sh.ranges;
        rg.gen_id += 1;
        (rg.next, rg.stream_done, rg.nranges) = (0, 0, a.start as c_int + 1);
        (rg.fst_claimed, rg.fst_finished, rg.writers, rg.stream, rg.external_fst) = (false, false, a.end as c_int, a.ready, fst && !a.ready);
        ptr::write_bytes(rg.range.as_mut_ptr(), 0, MAX_RANGES);
        let nr = rg.nranges;
        pg::SpinLockRelease(&raw mut sh.mutex);
        pg::ConditionVariableBroadcast(&raw mut sh.ranges.cv);
        #[cfg(feature = "testing")]
        { sift_test_range_pieces += nr; }
        #[cfg(not(feature = "testing"))]
        let _ = nr;
    };
    bm25_pg_range_field(a: &mut RangeFieldReq) => {
        let sh = &mut *a.shared;
        let (sub, idx) = (a.action as c_int, a.index as c_int);
        if sub == 6 && (idx < 0 || idx >= sh.nparticipants || a.field < 0 || a.field >= i64::from(sh.unique_partitions)) {
            pg::raise(|| { let _ = pg::errmsg_internal(c"no part %d of the unique keys of participant %d".as_ptr(), a.field as c_int, idx); });
        }
        let u = idx as usize;
        match sub {
            1 | 2 | 6 => {
                let slot = if sub == 1 { &raw mut sh.ranges.starts } else if sub == 2 { &raw mut sh.ranges.fst } else {
                    ptr::from_mut(sh).cast::<u8>().add(sh.unique_offset).cast::<CSiftSpoolRef>().add(u * sh.unique_partitions as usize + a.field as usize)
                };
                if a.flag { *slot = *a.data.cast::<CSiftSpoolRef>(); } else { *a.data.cast::<CSiftSpoolRef>() = *slot; }
                if sub == 2 { if a.flag { sh.ranges.fst_estimate = a.value; } else { a.value = sh.ranges.fst_estimate; } }
            }
            3 if a.flag => {
                (sh.ranges.range[u].post, sh.ranges.range[u].ent) = (*a.data.cast(), *a.output.cast());
                pg::SpinLockAcquire(&raw mut sh.mutex);
                sh.ranges.range[u].nterms = a.value;
                #[cfg(feature = "testing")]
                if sh.ranges.nsegs == 0 && pg::IsParallelWorker() { sh.ranges.range[u].worker_postings = a.size; }
                sh.ranges.range[u].fin = true;
                pg::SpinLockRelease(&raw mut sh.mutex);
                pg::ConditionVariableBroadcast(&raw mut sh.ranges.cv);
            }
            3 => {
                if !a.data.is_null() { *a.data.cast::<CSiftSpoolRef>() = sh.ranges.range[u].post; }
                if !a.output.is_null() { *a.output.cast::<CSiftSpoolRef>() = sh.ranges.range[u].ent; }
                a.value = sh.ranges.range[u].nterms;
                #[cfg(feature = "testing")]
                { a.size = sh.ranges.range[u].worker_postings; }
                #[cfg(not(feature = "testing"))]
                { a.size = 0; }
            }
            4 if a.flag => { sh.ranges.run[u] = BuildRangeRun { worker: a.field as c_int, id: a.number as c_int, storage: *a.data.cast() }; }
            4 => {
                *a.data.cast::<CSiftSpoolRef>() = sh.ranges.run[u].storage;
                (a.field, a.number) = (i64::from(sh.ranges.run[u].worker), i64::from(sh.ranges.run[u].id));
            }
            5 => {
                (sh.ranges.nruns, sh.ranges.nsegs, sh.ranges.writer_mem, sh.ranges.score_ref) = (idx, a.field as c_int, a.value as pg::Size, *a.score);
            }
            7 if sh.ranges.external_fst => {
                pg::SpinLockAcquire(&raw mut sh.mutex);
                a.flag = sh.ranges.range[u].ent_read;
                sh.ranges.range[u].ent_read = true;
                pg::SpinLockRelease(&raw mut sh.mutex);
            }
            7 => a.flag = true,
            8 => {
                pg::SpinLockAcquire(&raw mut sh.mutex);
                sh.ranges.fst_finished |= idx == 0;
                sh.ranges.stream_done += c_int::from(idx != 0);
                pg::SpinLockRelease(&raw mut sh.mutex);
                pg::ConditionVariableBroadcast(&raw mut sh.ranges.cv);
            }
            9 => {
                #[cfg(feature = "testing")]
                match idx {
                    0 => sift_test_build_worker_postings = (sift_test_build_worker_postings as u64 + a.value).min(c_int::MAX as u64) as c_int,
                    1 if a.flag => {
                        a.value = sh.ranges.range[a.field as usize].start_bytes as u64;
                        a.size = (size_of_val(&sh.ranges.cut) + size_of_val(&sh.ranges.starts)) as u64;
                    }
                    1 => sh.ranges.range[a.field as usize].start_bytes = a.value as pg::Size,
                    2 => sift_pg_base::pg::externs::sift_test_phase_wait(48),
                    3 => sift_pg_base::pg::externs::sift_test_phase_wait(56),
                    4 => sift_test_build_peak = sift_test_build_peak.max(sh.peak_kb),
                    _ => {}
                }
            }
            _ => {}
        }
    };
    bm25_pg_attach_queue(a: &mut AttachQueue) => {
        let sh = a.shared.cast::<Bm25BuildShared>();
        let w = if a.action == 0 { a.worker as usize } else { pg::ParallelWorkerNumber as usize };
        let pcxt = if a.action == 0 { a.leader.cast::<ParallelContext>() } else { ptr::null_mut() };
        let q = sh.cast::<u8>().add((*sh).queue_offset + w * RANGE_QUEUE_BYTES);
        *a = AttachQueue {
            action: 0, worker: 0, shared: ptr::null_mut(), leader: ptr::null_mut(), queue: q,
            process: pg::MyProc.cast(),
            segment: if !pcxt.is_null() { (*pcxt).seg.cast() } else { a.leader.cast() },
            handle: if !pcxt.is_null() { (*(*pcxt).worker.add(w)).bgwhandle } else { ptr::null_mut() },
            size: RANGE_QUEUE_BYTES as u64,
        };
    };
}
