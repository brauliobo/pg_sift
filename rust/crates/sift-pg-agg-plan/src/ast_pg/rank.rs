//! Rank-sort executor PostgreSQL leaves (ported from `postgres/ast/rank.c`).
use crate::plan::order::rank::CRankKeyInit;
use crate::plan::order::rank_ops::RankInputs;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgExecutorState, PgExplainState, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{PgMcxtGuard, pg_try_call};
use sift_pg_sys::pg;

const SIFT_MEM_INIT_BLOCK: usize = 8 * 1024;
const SIFT_MEM_MAX_BLOCK: usize = 256 * 1024;
const RK_RANKED: u32 = 0;
const RK_DIRECT_I32: u32 = 1;
const RK_DIRECT_I64: u32 = 2;
const RK_DIRECT_U64: u32 = 3;

#[repr(C)]
struct RankPgState {
    css: pg::CustomScanState,
    rs: *mut u8,
    owned: *mut sift_abi::handles::SiftRsOwned,
    cxt: pg::MemoryContext,
    tupcxt: pg::MemoryContext,
    rowcxt: pg::MemoryContext,
    ssup: *mut pg::SortSupportData,
    nkeys: c_int,
}

#[inline]
fn list_elems<'a>(l: *mut pg::List, n: usize) -> &'a [pg::ListCell] {
    // SAFETY: Caller passes a live PostgreSQL List pointer (or null) with at least `n` elements.
    if l.is_null() { &[] } else { unsafe { crate::guard::opt_slice((*l).elements, n) } }
}

macro_rules! finish_status {
    ($err:expr, $res:expr) => {
        match $res {
            Ok(Ok(())) => SiftStatus::Ok,
            Ok(Err(e)) | Err(e) => sift_pg_base::guard::write_error($err, &e),
        }
    };
}

macro_rules! rank_leaf_fns {
    ($(pub $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub unsafe fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: Caller passes live rank-sort executor handles and output buffers.
                unsafe { $body }
            }
        )*
    };
}

macro_rules! rank_status {
    ($err:expr, $body:expr) => {
        finish_status!(
            $err,
            pg_try_call(|| -> Result<(), SiftError> {
                $body;
                Ok(())
            })
        )
    };
}

rank_leaf_fns! {
    pub apply_cmp(ssup: *mut pg::SortSupportData, da: usize, db: usize, cmp_out: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus =>
        rank_status!(err, { *cmp_out = pg::apply_sort_comparator(da, false, db, false, ssup); });

    pub detoast(cxt: *mut HostMemCtx, d: usize, out: *mut usize, err: *mut SiftErrBuf) -> SiftStatus =>
        rank_status!(err, {
            let _mcxt = PgMcxtGuard::switch(cxt);
            *out = pg::pg_detoast_datum_packed(pg::DatumGetPointer::<pg::varlena>(d)).addr();
        });

    pub toast_raw_size(d: usize, out: *mut usize, err: *mut SiftErrBuf) -> SiftStatus =>
        rank_status!(err, { *out = pg::toast_raw_datum_size(d); });

    pub slot_getattr(slot: *mut HostSlot, tup: *mut u8, att: i16, val_out: *mut usize, null_out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus =>
        rank_status!(err, {
            let sl = slot.cast::<pg::TupleTableSlot>();
            pg::ExecStoreMinimalTuple(tup.cast(), sl, false);
            *val_out = pg::slot_getattr(sl, i32::from(att), &mut *null_out);
        });

    pub exec_child(
        child: *mut pg::PlanState,
        maxatt: i16,
        tupcxt: *mut HostMemCtx,
        ts: *mut sift_abi::handles::SiftBlockSort,
        nkeys: c_int,
        atts: *const i16,
        tup_out: *mut *mut u8,
        tup_len_out: *mut u32,
        vals_out: *mut usize,
        nulls_out: *mut bool,
        got_row_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus => rank_status!(err, {
        if !(*child).chgParam.is_null() {
            pg::ExecReScan(child);
        }
        let in_slot = match (*child).ExecProcNode {
            Some(f) => f(child),
            None => ptr::null_mut(),
        };
        let got = !in_slot.is_null() && ((*in_slot).tts_flags & (pg::TTS_FLAG_EMPTY as u16)) == 0;
        *got_row_out = got;
        if got && !ts.is_null() {
            crate::plan::order::bsort_cursor::sift_bsort_put_slot(ts.cast(), in_slot.cast());
        } else if got {
            let tup = {
                let _mcxt = PgMcxtGuard::switch(tupcxt);
                pg::slot_getsomeattrs(in_slot, i32::from(maxatt));
                pg::ExecCopySlotMinimalTuple(in_slot)
            };
            *tup_out = tup.cast();
            *tup_len_out = (*tup).t_len;
            let n = nkeys.max(0) as usize;
            let natts = (*(*in_slot).tts_tupleDescriptor).natts.max(0) as usize;
            let (att_s, vals_s, nulls_s) = (
                crate::guard::opt_slice(atts, n),
                crate::guard::opt_slice_mut(vals_out, n),
                crate::guard::opt_slice_mut(nulls_out, n),
            );
            let (tts_v, tts_n) = (
                crate::guard::opt_slice((*in_slot).tts_values, natts),
                crate::guard::opt_slice((*in_slot).tts_isnull, natts),
            );
            for k in 0..n {
                let idx = (i32::from(att_s[k]) - 1) as usize;
                (vals_s[k], nulls_s[k]) = (tts_v[idx], tts_n[idx]);
            }
        }
    });

    pub rank_begin_pg(
        node: *mut PgNode,
        estate: *mut PgExecutorState,
        flags: c_int,
        init: *mut CRankKeyInit,
        out: *mut RankInputs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus => finish_status!(err, pg_try_call(|| -> Result<(), SiftError> {
        let p = &mut *node.cast::<RankPgState>();
        let cs = p.css.ss.ps.plan.cast::<pg::CustomScan>();
        let desc = (*p.css.ss.ss_ScanTupleSlot).tts_tupleDescriptor;
        let priv_list = (*cs).custom_private;
        if priv_list.is_null() || (*priv_list).length < 4 {
            return Err(SiftError::invariant("incomplete rank sort keys"));
        }
        let pe = crate::guard::opt_slice((*priv_list).elements, (*priv_list).length as usize);
        let (att, op_l, coll, nf) = (
            pe[0].ptr_value.cast::<pg::List>(),
            pe[1].ptr_value.cast::<pg::List>(),
            pe[2].ptr_value.cast::<pg::List>(),
            pe[3].ptr_value.cast::<pg::List>(),
        );
        let pcxt = sift_pg_base::pg::externs::CurrentMemoryContext.cast::<pg::MemoryContextData>();
        p.cxt = crate::hooks::sift_mem_allocset_create_export(pcxt.cast(), c"sift rank sort".as_ptr()).cast();
        p.tupcxt = pg::BumpContextCreate(
            pcxt,
            c"sift rank sort tuples".as_ptr(),
            pg::ALLOCSET_DEFAULT_MINSIZE as usize,
            SIFT_MEM_INIT_BLOCK,
            SIFT_MEM_MAX_BLOCK,
        );
        p.rowcxt = pg::AllocSetContextCreateInternal(
            pcxt,
            c"sift rank sort row".as_ptr(),
            pg::ALLOCSET_SMALL_MINSIZE as usize,
            pg::ALLOCSET_SMALL_INITSIZE as usize,
            pg::ALLOCSET_SMALL_MAXSIZE as usize,
        );
        let nkeys = if att.is_null() { 0 } else { (*att).length };
        p.nkeys = nkeys;
        p.ssup = pg::palloc0((nkeys.max(1) as usize) * size_of::<pg::SortSupportData>()).cast();
        let child_flags = flags & !((pg::EXEC_FLAG_REWIND | pg::EXEC_FLAG_BACKWARD | pg::EXEC_FLAG_MARK) as c_int);
        p.css.ss.ps.lefttree = pg::ExecInitNode((*cs).scan.plan.lefttree, estate.cast(), child_flags);
        let cmp_i32 = pg::ssup_datum_int32_cmp as *const () as usize;
        let cmp_i64 = pg::ssup_datum_signed_cmp as *const () as usize;
        let cmp_u64 = pg::ssup_datum_unsigned_cmp as *const () as usize;
        let nk = nkeys.max(0) as usize;
        let (att_e, op_e, coll_e, nf_e) = (list_elems(att, nk), list_elems(op_l, nk), list_elems(coll, nk), list_elems(nf, nk));
        let (ssups, inits) = (crate::guard::opt_slice_mut(p.ssup, nk), crate::guard::opt_slice_mut(init, nk));
        for k in 0..nk {
            let a = att_e[k].int_value as i16;
            let op = op_e[k].oid_value;
            let co = coll_e[k].oid_value;
            let null_first = nf_e[k].int_value != 0;
            let (mut typlen, mut byval) = (0i16, false);
            pg::get_typlenbyval((*pg::TupleDescAttr(desc, (a - 1) as usize)).atttypid, &mut typlen, &mut byval);
            let ss = &mut ssups[k];
            ss.ssup_cxt = pcxt;
            ss.ssup_collation = co;
            ss.ssup_nulls_first = null_first;
            pg::PrepareSortSupportFromOrderingOp(op, ss);
            let cmp_addr = ss.comparator.map_or(0, |f| f as *const () as usize);
            let init_kind = if byval && cmp_addr == cmp_i32 {
                RK_DIRECT_I32
            } else if byval && cmp_addr == cmp_i64 {
                RK_DIRECT_I64
            } else if byval && cmp_addr == cmp_u64 {
                RK_DIRECT_U64
            } else {
                RK_RANKED
            };
            inits[k] = CRankKeyInit {
                att: a,
                typlen,
                sortop: op,
                collation: ss.ssup_collation,
                init_kind,
                nulls_first: ss.ssup_nulls_first,
                reverse: ss.ssup_reverse,
                byval,
                ssup: ptr::from_mut(ss).cast(),
            };
        }
        let o = &mut *out;
        o.parent = pcxt.cast();
        o.context = p.cxt.cast();
        o.tuples = p.tupcxt.cast();
        o.row = p.rowcxt.cast();
        o.desc = desc.cast();
        o.child = p.css.ss.ps.lefttree;
        o.slot = p.css.ss.ss_ScanTupleSlot.cast();
        o.random = (flags & ((pg::EXEC_FLAG_REWIND | pg::EXEC_FLAG_BACKWARD | pg::EXEC_FLAG_MARK) as c_int)) != 0;
        o.nkeys = p.nkeys;
        Ok(())
    }));

    pub rank_own(
        node: *mut u8,
        parent: *mut u8,
        state: *mut u8,
        release: unsafe extern "C" fn(*mut core::ffi::c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus => rank_status!(err, {
        let p = &mut *node.cast::<RankPgState>();
        p.rs = state;
        p.owned = sift_pg_base::pg::server::sift_rs_own(parent.cast(), state.cast(), release).cast();
    });

    pub rank_state(node: *mut PgNode) -> *mut u8 => (*node.cast::<RankPgState>()).rs;

    pub rank_scan(node: *mut PgNode, slot: *mut *mut HostSlot) -> bool => {
        let p = &*node.cast::<RankPgState>();
        *slot = p.css.ss.ss_ScanTupleSlot.cast();
        !p.css.ss.ps.state.is_null() && (*p.css.ss.ps.state).es_direction == pg::ScanDirection::ForwardScanDirection
    };

    pub rank_end_pg(node: *mut PgNode, err: *mut SiftErrBuf) -> SiftStatus => rank_status!(err, {
        let p = &mut *node.cast::<RankPgState>();
        pg::ExecEndNode(p.css.ss.ps.lefttree);
        if !p.owned.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(p.owned);
        }
        p.owned = ptr::null_mut();
        p.rs = ptr::null_mut();
        pg::MemoryContextDelete(p.cxt);
        pg::MemoryContextDelete(p.tupcxt);
        pg::MemoryContextDelete(p.rowcxt);
    });

    pub rank_rescan_pg(node: *mut PgNode, reuse: *mut bool, err: *mut SiftErrBuf) -> SiftStatus => rank_status!(err, {
        let p = &mut *node.cast::<RankPgState>();
        let child = p.css.ss.ps.lefttree;
        *reuse = (*child).chgParam.is_null() && !pg::bms_overlap(p.css.ss.ps.chgParam, (*(*child).plan).allParam);
        pg::ExecScanReScan(&mut p.css.ss);
    });

    pub rank_rescan_child(node: *mut PgNode, err: *mut SiftErrBuf) -> SiftStatus => rank_status!(err, {
        let p = &mut *node.cast::<RankPgState>();
        crate::ile::keys_src::sift_agg_rescan_child(&mut p.css.ss.ps, p.css.ss.ps.lefttree);
    });

    pub rank_explain_keys(
        node: *mut PgNode,
        ancestors: *mut PgList,
        es: *mut PgExplainState,
        analyze: *mut bool,
        text_fmt: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus => finish_status!(err, pg_try_call(|| -> Result<(), SiftError> {
        let p = &*node.cast::<RankPgState>();
        let cs = p.css.ss.ps.plan.cast::<pg::CustomScan>();
        let ch = (*cs).scan.plan.lefttree;
        let priv_list = (*cs).custom_private;
        if priv_list.is_null() || (*priv_list).length < 4 {
            return Err(SiftError::invariant("incomplete rank sort keys"));
        }
        let pe = crate::guard::opt_slice((*priv_list).elements, (*priv_list).length as usize);
        let (att, coll, nf) = (
            pe[0].ptr_value.cast::<pg::List>(),
            pe[2].ptr_value.cast::<pg::List>(),
            pe[3].ptr_value.cast::<pg::List>(),
        );
        let es_ref = es.cast::<pg::ExplainState>();
        let ca = pg::lcons(
            cs.cast(),
            sift_pg_base::pg::server::list_copy(ancestors.cast()).cast(),
        );
        let ctx = pg::set_deparse_context_plan((*es_ref).deparse_cxt, ch, ca.cast());
        let mut keys: *mut pg::List = ptr::null_mut();
        let rtable = (*es_ref).rtable;
        let up = (!rtable.is_null() && (*rtable).length > 1) || (*es_ref).verbose;
        let natt = if att.is_null() { 0 } else { (*att).length.max(0) as usize };
        let (att_e, coll_e, nf_e) = (list_elems(att, natt), list_elems(coll, natt), list_elems(nf, natt));
        let ssups = crate::guard::opt_slice(p.ssup, natt);
        for k in 0..natt {
            let resno = att_e[k].int_value as i16;
            let tle = pg::get_tle_by_resno((*ch).targetlist, resno);
            let mut buf = pg::StringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 };
            pg::initStringInfo(&mut buf);
            let deparsed = pg::deparse_expression((*tle).expr.cast(), ctx, up, true);
            pg::appendStringInfoString(&mut buf, deparsed);
            let co = coll_e[k].oid_value;
            if co != 0 && co != pg::exprCollation((*tle).expr.cast()) {
                pg::appendStringInfoString(&mut buf, c" COLLATE ".as_ptr());
                pg::appendStringInfoString(&mut buf, pg::generate_collation_name(co));
            }
            let rev = ssups[k].ssup_reverse;
            if rev {
                pg::appendStringInfoString(&mut buf, c" DESC".as_ptr());
            }
            let nf_k = nf_e[k].int_value != 0;
            if nf_k != rev {
                pg::appendStringInfoString(
                    &mut buf,
                    if nf_k { c" NULLS FIRST".as_ptr() } else { c" NULLS LAST".as_ptr() },
                );
            }
            keys = sift_pg_base::pg::server::lappend(keys.cast(), buf.data.cast()).cast();
        }
        pg::list_free(ca);
        pg::ExplainPropertyList(c"Sort Key".as_ptr(), keys, es_ref);
        *analyze = (*es_ref).analyze;
        *text_fmt = (*es_ref).format == pg::ExplainFormat::EXPLAIN_FORMAT_TEXT;
        Ok(())
    }));
}
