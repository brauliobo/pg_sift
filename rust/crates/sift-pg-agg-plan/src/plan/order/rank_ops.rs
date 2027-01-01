use super::host::{sift_apc_rank_clear_slot, sift_apc_rank_store_tuple};
use super::rank::{CRankKeyInit, RankKeyState, RankState, kind_from_u32, rank_fill, rank_free};
use crate::hooks::{explain_group, explain_int, explain_text, explain_uint};
use crate::pg::NodeOpt;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostSlot, PgExecutorState, PgExplainState, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_core::st_try;
use sift_planner::sort_layout::RANK_MAX_KEYS;

#[repr(C)]
#[derive(Default)]
struct RankInputs {
    parent: *mut sift_abi::HostMemCtx,
    context: *mut sift_abi::HostMemCtx,
    tuples: *mut sift_abi::HostMemCtx,
    row: *mut sift_abi::HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    child: *mut sift_pg_sys::pg::PlanState,
    slot: *mut sift_abi::HostSlot,
    random: bool,
    nkeys: c_int,
}

unsafe extern "C" {
    fn sift_rank_own(
        node: *mut c_void,
        parent: *mut c_void,
        state: *mut c_void,
        release: unsafe extern "C" fn(*mut c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_rank_scan(node: *mut PgNode, slot: *mut *mut HostSlot) -> bool;
    fn sift_rank_state(node: *mut PgNode) -> *mut c_void;
}

sift_pg_base::pg_status! {
    fn sift_rank_begin_pg(
        node: *mut PgNode,
        estate: *mut PgExecutorState,
        flags: c_int,
        keys: *mut CRankKeyInit,
        out: *mut RankInputs,
    );
    fn sift_rank_end_pg(node: *mut PgNode);
    fn sift_rank_rescan_pg(node: *mut PgNode, reuse: *mut bool);
    fn sift_rank_rescan_child(node: *mut PgNode);
    fn sift_rank_explain_keys(
        node: *mut PgNode,
        ancestors: *mut sift_abi::PgList,
        es: *mut PgExplainState,
        analyze: *mut bool,
        text: *mut bool,
    );
}

/// # Safety
/// Each `ssup` is the live sort support of its key for `'cx`.
unsafe fn rank_keys<'cx>(keys_init: &[CRankKeyInit]) -> Result<Vec<RankKeyState<'cx>>, SiftError> {
    keys_init
        .iter()
        .map(|ki| {
            let ik = kind_from_u32(ki.init_kind);
            // SAFETY: the caller upholds it.
            let ssup = unsafe { PgRef::from_raw(ki.ssup.cast()) };
            Ok(RankKeyState {
                att: ki.att,
                sortop: ki.sortop,
                collation: ki.collation,
                nulls_first: ki.nulls_first,
                reverse: ki.reverse,
                typlen: ki.typlen,
                byval: ki.byval,
                ssup: ssup.ok_or_else(|| SiftError::invariant("rank key without sort support"))?,
                init_kind: ik,
                kind: ik,
                slot: Vec::new(),
                mask: 0,
                val_u64: Vec::new(),
                val_arena: Vec::new(),
                val_spans: Vec::new(),
                hash: Vec::new(),
                nd: 0,
                cap: 0,
                ids: Vec::new(),
                u32_vals: Vec::new(),
                u64_vals: Vec::new(),
                nullbits: Vec::new(),
                min_u: 0,
                max_u: 0,
                has_null: false,
                has_val: false,
                row_bytes: 0,
                hash_bytes: 0,
            })
        })
        .collect()
}

/// # Safety
/// `inputs` and `keys` are what `sift_rank_begin_pg` filled in, and `'cx` ends with the scan.
unsafe fn rank_new<'cx>(inputs: &RankInputs, keys: &[CRankKeyInit]) -> Result<RankState<'cx>, SiftError> {
    // SAFETY: the contexts, descriptor, child and slot of the scan live as long as its state.
    unsafe {
        let child = PgRef::from_raw(inputs.child.cast());
        Ok(RankState {
            keys: rank_keys(keys)?,
            parent: McxtRef::from_raw(inputs.parent),
            cxt: McxtRef::from_raw(inputs.context),
            tupcxt: McxtRef::from_raw(inputs.tuples),
            rowcxt: McxtRef::from_raw(inputs.row),
            desc: &*inputs.desc,
            child: child.ok_or_else(|| SiftError::invariant("rank scan without a child"))?,
            scan_slot: &*inputs.slot,
            tups: Vec::new(),
            nrows: 0,
            cap: 0,
            bytes: 0,
            key_bytes: 0,
            perm: Vec::new(),
            prefix_keys: 0,
            ntie_groups: 0,
            done: false,
            ts: None,
            why_code: 0,
            random: inputs.random,
            current: 0,
            eof: false,
            mark: 0,
            mark_eof: false,
            mem: 0,
        })
    }
}

unsafe extern "C" fn sift_rs_rank_drop(ptr: *mut c_void) {
    // SAFETY: `sift_rank_own` registered this callback with `Box::into_raw(Box::new(RankState))`.
    unsafe { sift_pg_base::guard::drop_raw_box(ptr.cast::<RankState<'_>>()) };
}

unsafe fn rank_exec(ex: &mut RankState<'_>, forward: bool) -> Result<(), SiftError> {
    // SAFETY: `ex` holds live PG handles from `sift_tgv_rank_begin`.
    unsafe {
        if !ex.done {
            rank_fill(ex)?;
        }
        if let Some(ts) = ex.ts.as_mut() {
            let _ = ts.get_mut()?.get_slot(forward, ex.scan_slot.as_ptr())?;
            return Ok(());
        }
        sift_apc_rank_clear_slot(ex.scan_slot.as_ptr());
        if forward {
            if ex.current >= ex.nrows {
                ex.eof = true;
                return Ok(());
            }
            let idx = ex.perm[ex.current as usize] as usize;
            ex.current += 1;
            sift_apc_rank_store_tuple(ex.scan_slot.as_ptr(), ex.tups[idx]);
            return Ok(());
        }
        if ex.current == 0 {
            return Ok(());
        }
        if ex.eof {
            ex.eof = false;
        } else {
            ex.current -= 1;
            if ex.current == 0 {
                return Ok(());
            }
        }
        let idx = ex.perm[(ex.current - 1) as usize] as usize;
        sift_apc_rank_store_tuple(ex.scan_slot.as_ptr(), ex.tups[idx]);
        Ok(())
    }
}

fn rank_end_bsort(ex: &mut RankState<'_>) {
    if let Some(ts) = ex.ts.take() {
        ts.end();
    }
}

unsafe fn rank_rescan(ex: &mut RankState<'_>, can_reuse: bool) -> Result<bool, SiftError> {
    if ex.done && ex.random && can_reuse {
        if let Some(ts) = ex.ts.as_mut() {
            ts.get_mut()?.rescan()?;
        }
        ex.current = 0;
        ex.eof = false;
        return Ok(true);
    }
    rank_end_bsort(ex);
    // SAFETY: `ex.tupcxt` and `ex.cxt` are live PG memory contexts.
    unsafe { rank_free(ex) };
    ex.done = false;
    ex.why_code = 0;
    ex.mem = 0;
    Ok(false)
}

fn rank_mark(ex: &mut RankState<'_>) {
    if let Some(ts) = ex.ts.as_mut()
        && let Ok(s) = ts.get_mut()
    {
        s.mark();
    }
    ex.mark = ex.current;
    ex.mark_eof = ex.eof;
}

fn rank_restore(ex: &mut RankState<'_>) {
    if let Some(ts) = ex.ts.as_mut()
        && let Ok(s) = ts.get_mut()
    {
        s.restore();
    }
    ex.current = ex.mark;
    ex.eof = ex.mark_eof;
}

#[derive(Copy, Clone, Debug)]
struct CRankExplainInfo {
    done: bool,
    has_ts: bool,
    ts_spilled: bool,
    ts_spilled_bytes: u64,
    why_code: u8,
    prefix_keys: i32,
    nkeys: i32,
    ntie_groups: u64,
    mem: usize,
    key_kind: [u32; RANK_MAX_KEYS],
    key_nd: [u32; RANK_MAX_KEYS],
}

fn rank_explain_info(ex: &RankState<'_>) -> CRankExplainInfo {
    let ts_ref = ex.ts.as_ref().and_then(|ts| ts.get().ok());
    let mut info = CRankExplainInfo {
        done: ex.done,
        has_ts: ex.ts.is_some(),
        ts_spilled: ts_ref.is_some_and(|s| s.spilled()),
        ts_spilled_bytes: ts_ref.map_or(0, |s| s.spilled_bytes),
        why_code: ex.why_code,
        prefix_keys: ex.prefix_keys,
        nkeys: ex.keys.len() as i32,
        ntie_groups: ex.ntie_groups,
        mem: ex.mem,
        key_kind: [0; RANK_MAX_KEYS],
        key_nd: [0; RANK_MAX_KEYS],
    };
    for (i, k) in ex.keys.iter().enumerate().take(RANK_MAX_KEYS) {
        info.key_kind[i] = k.kind as u32;
        info.key_nd[i] = k.nd;
    }
    info
}

pub unsafe extern "C" fn sift_tgv_rank_begin(node: *mut PgNode, estate: *mut PgExecutorState, eflags: c_int) {
    // SAFETY: PostgreSQL CustomScan begin callback; `node` and `estate` are valid.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut init = [CRankKeyInit {
                att: 0,
                sortop: 0,
                collation: 0,
                nulls_first: false,
                reverse: false,
                typlen: 0,
                byval: false,
                init_kind: 0,
                ssup: ptr::null_mut(),
            }; RANK_MAX_KEYS];
            let mut inputs = RankInputs::default();
            st_try!(sift_rank_begin_pg(node, estate, eflags, init.as_mut_ptr(), &mut inputs, eb));
            let nkeys = (inputs.nkeys.max(0) as usize).min(RANK_MAX_KEYS);
            let rs = match rank_new(&inputs, &init[..nkeys]) {
                Ok(state) => Box::into_raw(Box::new(state)),
                Err(e) => return write_error(eb, &e),
            };
            sift_rank_own(node.cast(), inputs.parent.cast(), rs.cast(), sift_rs_rank_drop, eb)
        });
    }
}

pub unsafe extern "C" fn sift_tgv_rank_exec(node: *mut PgNode) -> *mut HostSlot {
    let mut slot = ptr::null_mut();
    // SAFETY: PostgreSQL CustomScan exec callback; `node` holds an initialized `RankState`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let forward = sift_rank_scan(node, &mut slot);
            let ex = &mut *sift_rank_state(node.cast()).cast::<RankState<'_>>();
            match rank_exec(ex, forward) {
                Ok(()) => SiftStatus::Ok,
                Err(e) => write_error(eb, &e),
            }
        });
    }
    slot.cast()
}

pub unsafe extern "C" fn sift_tgv_rank_end(node: *mut PgNode) {
    // SAFETY: PostgreSQL CustomScan end callback; `node` holds an optional `RankState`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            if let Some(ex) = sift_rank_state(node.cast()).cast::<RankState<'_>>().as_mut() {
                rank_end_bsort(ex);
            }
            sift_rank_end_pg(node, eb)
        });
    }
}

pub unsafe extern "C" fn sift_tgv_rank_rescan(node: *mut PgNode) {
    // SAFETY: PostgreSQL CustomScan rescan callback; `node` holds an initialized `RankState`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut reuse = false;
            st_try!(sift_rank_rescan_pg(node, &mut reuse, eb));
            let ex = &mut *sift_rank_state(node.cast()).cast::<RankState<'_>>();
            let rewound = match rank_rescan(ex, reuse) {
                Ok(v) => v,
                Err(e) => return write_error(eb, &e),
            };
            if !rewound {
                st_try!(sift_rank_rescan_child(node, eb));
            }
            SiftStatus::Ok
        });
    }
}

pub unsafe extern "C" fn sift_tgv_rank_mark(node: *mut PgNode) {
    // SAFETY: PostgreSQL CustomScan mark callback; `node` holds an initialized `RankState`.
    rank_mark(unsafe { &mut *sift_rank_state(node.cast()).cast::<RankState<'_>>() });
}

pub unsafe extern "C" fn sift_tgv_rank_restore(node: *mut PgNode) {
    // SAFETY: PostgreSQL CustomScan restore callback; `node` holds an initialized `RankState`.
    rank_restore(unsafe { &mut *sift_rank_state(node.cast()).cast::<RankState<'_>>() });
}

unsafe fn rank_explain_inner(
    node: NodeOpt<'_>,
    ancestors: NodeOpt<'_>,
    es: *mut PgExplainState,
) -> Result<(), SiftError> {
    // SAFETY: `node`, `ancestors`, and `es` are valid PostgreSQL EXPLAIN handles.
    unsafe {
        let (mut analyze, mut text_fmt) = (false, false);
        host_result!(sift_rank_explain_keys(
            node.as_ptr(),
            ancestors.as_ptr().cast(),
            es,
            &mut analyze,
            &mut text_fmt
        ))?;
        let info = rank_explain_info(&*sift_rank_state(node.as_ptr().cast()).cast::<RankState<'_>>());
        if !analyze || !info.done {
            return Ok(());
        }
        if info.has_ts {
            let m = if info.ts_spilled { c"External block sort" } else { c"Block sort" };
            let why = if info.why_code == 1 { c"memory" } else { c"distinct values" };
            host_result!(explain_text(es, c"Sort Method".as_ptr(), m.as_ptr()))?;
            host_result!(explain_text(es, c"Sort Fallback".as_ptr(), why.as_ptr()))?;
            return host_result!(explain_uint(es, c"Sort Spill Bytes".as_ptr(), ptr::null(), info.ts_spilled_bytes));
        }
        if info.prefix_keys < info.nkeys {
            host_result!(explain_text(es, c"Sort Method".as_ptr(), c"Value ranks (prefix)".as_ptr()))?;
            host_result!(explain_int(es, c"Prefix Sort Keys".as_ptr(), ptr::null(), i64::from(info.prefix_keys)))?;
            host_result!(explain_uint(es, c"Tie Groups".as_ptr(), ptr::null(), info.ntie_groups))?;
        } else {
            host_result!(explain_text(es, c"Sort Method".as_ptr(), c"Value ranks".as_ptr()))?;
        }
        let nk = (info.nkeys.max(0) as usize).min(RANK_MAX_KEYS);
        if text_fmt {
            let mut s = String::new();
            for i in 0..nk {
                if i > 0 {
                    s.push_str(", ");
                }
                if info.key_kind[i] == 0 {
                    use core::fmt::Write;
                    let _ = write!(s, "{}", info.key_nd[i]);
                } else if info.key_kind[i] == 4 {
                    s.push_str("raw");
                } else {
                    s.push_str("direct");
                }
            }
            s.push('\0');
            host_result!(explain_text(es, c"Distinct Values Per Sort Key".as_ptr(), s.as_ptr().cast::<c_char>()))?;
        } else {
            let grp = c"Distinct Values Per Sort Key".as_ptr();
            host_result!(explain_group(true, es, grp, grp, true))?;
            for i in 0..nk {
                let lbl = format!("Key {}\0", i + 1);
                let lp = lbl.as_ptr().cast::<c_char>();
                if info.key_kind[i] == 0 {
                    host_result!(explain_uint(es, lp, ptr::null(), u64::from(info.key_nd[i])))?;
                } else {
                    let txt = if info.key_kind[i] == 4 { c"raw" } else { c"direct" };
                    host_result!(explain_text(es, lp, txt.as_ptr()))?;
                }
            }
            host_result!(explain_group(false, es, grp, grp, true))?;
        }
        host_result!(explain_int(es, c"Sort Memory".as_ptr(), c"kB".as_ptr(), ((info.mem + 1023) / 1024) as i64))
    }
}

pub unsafe extern "C" fn sift_tgv_rank_explain(
    node: *mut PgNode,
    ancestors: *mut sift_abi::PgList,
    es: *mut PgExplainState,
) {
    // SAFETY: PostgreSQL CustomScan explain callback; forwards valid EXPLAIN pointers.
    unsafe {
        crate::plan::node::rs_void(|| rank_explain_inner(PgRef::from_raw(node), PgRef::from_raw(ancestors.cast()), es))
    };
}
