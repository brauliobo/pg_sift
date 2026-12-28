use super::bsort::sift_bsort_end;
use super::bsort_cursor::sift_rs_bsort_get_slot;
use super::rank::{
    CRankKeyInit, RankKeyState, RankState, kind_from_u32, rank_fill, rank_free,
    sift_apc_rank_clear_slot, sift_apc_rank_store_tuple,
};
use crate::hooks::{explain_group, explain_int, explain_text, explain_uint};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostSlot, PgExecutorState, PgExplainState, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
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
    child: *mut sift_abi::handles::PlanState,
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
    fn sift_rank_scan(node: *mut sift_abi::PgNode, slot: *mut *mut HostSlot) -> bool;
    fn sift_rank_state(node: *mut sift_abi::PgNode) -> *mut c_void;
}
sift_pg_base::pg_status! {
    fn sift_rank_begin_pg(node: *mut sift_abi::PgNode, estate: *mut PgExecutorState, flags: c_int, keys: *mut CRankKeyInit, out: *mut RankInputs);
    fn sift_rank_end_pg(node: *mut sift_abi::PgNode);
    fn sift_rank_rescan_pg(node: *mut sift_abi::PgNode, reuse: *mut bool);
    fn sift_rank_rescan_child(node: *mut sift_abi::PgNode);
    fn sift_rank_explain_keys(node: *mut sift_abi::PgNode, ancestors: *mut sift_abi::PgList, es: *mut PgExplainState, analyze: *mut bool, text: *mut bool);
}
#[derive(Debug)]
pub struct SiftRsRankNewArgs<'a0> {
    pub pcxt: *mut sift_abi::PgNode,
    pub cxt: *mut sift_abi::HostMemCtx,
    pub tupcxt: *mut sift_abi::PgNode,
    pub rowcxt: *mut sift_abi::PgNode,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub child: *mut sift_abi::PgNode,
    pub scan_slot: *mut sift_abi::PgNode,
    pub random: bool,
    pub keys_init: &'a0 [CRankKeyInit],
}
pub unsafe fn sift_rs_rank_new(
    SiftRsRankNewArgs {
        pcxt,
        cxt,
        tupcxt,
        rowcxt,
        desc,
        child,
        scan_slot,
        random,
        keys_init,
    }: SiftRsRankNewArgs<'_>,
) -> *mut RankState {
    let init_slice = keys_init;
    let mut keys = Vec::with_capacity(init_slice.len());
    for ki in init_slice {
        let ik = kind_from_u32(ki.init_kind);
        keys.push(RankKeyState {
            att: ki.att,
            sortop: ki.sortop,
            collation: ki.collation,
            nulls_first: ki.nulls_first,
            reverse: ki.reverse,
            typlen: ki.typlen,
            byval: ki.byval,
            ssup: ki.ssup.cast(),
            init_kind: ik,
            kind: ik,
            valcxt: ptr::null_mut(),
            slot: Vec::new(),
            mask: 0,
            val: Vec::new(),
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
        });
    }
    Box::into_raw(Box::new(RankState {
        keys,
        pcxt,
        cxt,
        tupcxt,
        rowcxt,
        desc,
        child,
        scan_slot,
        tups: Vec::new(),
        nrows: 0,
        cap: 0,
        bytes: 0,
        key_bytes: 0,
        perm: Vec::new(),
        prefix_keys: 0,
        ntie_groups: 0,
        done: false,
        ts: ptr::null_mut(),
        why_code: 0,
        random,
        current: 0,
        eof: false,
        mark: 0,
        mark_eof: false,
        mem: 0,
    }))
}
pub unsafe extern "C" fn sift_rs_rank_drop(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let _ = unsafe { Box::from_raw(ptr.cast::<RankState>()) };
}
pub unsafe fn sift_rs_rank_exec(
    st: *mut RankState,
    forward: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ex = &mut *st;
        if !ex.done {
            if let Err(rc) = rank_fill(ex, err) {
                return rc;
            }
        }
        if !ex.ts.is_null() {
            let mut has_row = false;
            return sift_rs_bsort_get_slot(ex.ts, forward, ex.scan_slot.cast(), &mut has_row, err);
        }
        sift_apc_rank_clear_slot(ex.scan_slot.cast());
        if forward {
            if ex.current >= ex.nrows {
                ex.eof = true;
                return SiftStatus::Ok;
            }
            let idx = ex.perm[ex.current as usize] as usize;
            ex.current += 1;
            sift_apc_rank_store_tuple(ex.scan_slot.cast(), ex.tups[idx]);
            return SiftStatus::Ok;
        }
        if ex.current == 0 {
            return SiftStatus::Ok;
        }
        if ex.eof {
            ex.eof = false;
        } else {
            ex.current -= 1;
            if ex.current == 0 {
                return SiftStatus::Ok;
            }
        }
        let idx = ex.perm[(ex.current - 1) as usize] as usize;
        sift_apc_rank_store_tuple(ex.scan_slot.cast(), ex.tups[idx]);
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_rank_end_bsort(st: *mut RankState) {
    unsafe {
        if st.is_null() {
            return;
        }
        let ex = &mut *st;
        if !ex.ts.is_null() {
            sift_bsort_end(ex.ts);
            ex.ts = ptr::null_mut();
        }
    }
}
pub unsafe fn sift_rs_rank_rescan(
    st: *mut RankState,
    can_reuse: bool,
    rewound_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ex = &mut *st;
        if ex.done && ex.random && can_reuse {
            if !ex.ts.is_null() {
                st_try!(super::bsort_cursor::sift_rs_bsort_rescan(ex.ts, err));
            }
            ex.current = 0;
            ex.eof = false;
            *rewound_out = true;
            return SiftStatus::Ok;
        }
        if !ex.ts.is_null() {
            sift_bsort_end(ex.ts);
            ex.ts = ptr::null_mut();
        }
        rank_free(ex);
        ex.done = false;
        ex.why_code = 0;
        ex.mem = 0;
        *rewound_out = false;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_rank_mark(st: &mut RankState) {
    unsafe {
        let ex = &mut *st;
        if !ex.ts.is_null() {
            super::bsort_cursor::sift_bsort_mark(ex.ts);
        }
        ex.mark = ex.current;
        ex.mark_eof = ex.eof;
    }
}
pub unsafe fn sift_rs_rank_restore(st: &mut RankState) {
    unsafe {
        let ex = &mut *st;
        if !ex.ts.is_null() {
            super::bsort_cursor::sift_bsort_restore(ex.ts);
        }
        ex.current = ex.mark;
        ex.eof = ex.mark_eof;
    }
}
#[derive(Copy, Clone, Debug)]
pub struct CRankExplainInfo {
    pub done: bool,
    pub has_ts: bool,
    pub ts_spilled: bool,
    pub ts_spilled_bytes: u64,
    pub why_code: u8,
    pub prefix_keys: i32,
    pub nkeys: i32,
    pub ntie_groups: u64,
    pub mem: usize,
    pub key_kind: [u32; RANK_MAX_KEYS],
    pub key_nd: [u32; RANK_MAX_KEYS],
}
pub unsafe fn sift_rs_rank_explain_info(st: *const RankState, out: &mut CRankExplainInfo) {
    unsafe {
        let ex = &*st;
        let mut info = CRankExplainInfo {
            done: ex.done,
            has_ts: !ex.ts.is_null(),
            ts_spilled: if !ex.ts.is_null() {
                super::bsort::sift_bsort_spilled(ex.ts)
            } else {
                false
            },
            ts_spilled_bytes: if !ex.ts.is_null() {
                super::bsort::sift_bsort_spilled_bytes(ex.ts)
            } else {
                0
            },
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
        *out = info;
    }
}
pub unsafe extern "C" fn sift_tgv_rank_begin(
    node: *mut sift_abi::PgNode,
    estate: *mut PgExecutorState,
    eflags: c_int,
) {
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
            st_try!(sift_rank_begin_pg(
                node,
                estate,
                eflags,
                init.as_mut_ptr(),
                &mut inputs,
                eb
            ));
            let rs = sift_rs_rank_new(SiftRsRankNewArgs {
                pcxt: inputs.parent.cast(),
                cxt: inputs.context,
                tupcxt: inputs.tuples.cast(),
                rowcxt: inputs.row.cast(),
                desc: inputs.desc,
                child: inputs.child.cast(),
                scan_slot: inputs.slot.cast(),
                random: inputs.random,
                keys_init: opt_slice(init.as_ptr(), inputs.nkeys as usize),
            });
            sift_rank_own(
                node.cast(),
                inputs.parent.cast(),
                rs.cast(),
                sift_rs_rank_drop,
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_tgv_rank_exec(
    node: *mut sift_abi::PgNode,
) -> *mut sift_abi::HostSlot {
    let mut slot = ptr::null_mut();
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let forward = sift_rank_scan(node, &mut slot);
            sift_rs_rank_exec(sift_rank_state(node).cast(), forward, eb)
        });
    }
    slot.cast()
}
pub unsafe extern "C" fn sift_tgv_rank_end(node: *mut sift_abi::PgNode) {
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_rank_end_bsort(sift_rank_state(node).cast());
            sift_rank_end_pg(node, eb)
        });
    }
}
pub unsafe extern "C" fn sift_tgv_rank_rescan(node: *mut sift_abi::PgNode) {
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut reuse = false;
            st_try!(sift_rank_rescan_pg(node, &mut reuse, eb));
            let mut rewound = false;
            st_try!(sift_rs_rank_rescan(
                sift_rank_state(node).cast(),
                reuse,
                &mut rewound,
                eb
            ));
            if !rewound {
                st_try!(sift_rank_rescan_child(node, eb));
            }
            SiftStatus::Ok
        });
    }
}
pub unsafe extern "C" fn sift_tgv_rank_mark(node: *mut sift_abi::PgNode) {
    unsafe { sift_rs_rank_mark(&mut *sift_rank_state(node.cast()).cast()) };
}
pub unsafe extern "C" fn sift_tgv_rank_restore(node: *mut sift_abi::PgNode) {
    unsafe { sift_rs_rank_restore(&mut *sift_rank_state(node.cast()).cast()) };
}
unsafe fn rank_explain_inner(
    node: *mut sift_abi::PgNode,
    ancestors: *mut sift_abi::PgNode,
    es: *mut PgExplainState,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut analyze, mut text_fmt) = (false, false);
        st_try!(sift_rank_explain_keys(
            node,
            ancestors.cast(),
            es,
            &mut analyze,
            &mut text_fmt,
            eb
        ));
        let mut info = CRankExplainInfo {
            done: false,
            has_ts: false,
            ts_spilled: false,
            ts_spilled_bytes: 0,
            why_code: 0,
            prefix_keys: 0,
            nkeys: 0,
            ntie_groups: 0,
            mem: 0,
            key_kind: [0; RANK_MAX_KEYS],
            key_nd: [0; RANK_MAX_KEYS],
        };
        sift_rs_rank_explain_info(sift_rank_state(node).cast(), &mut info);
        if !analyze || !info.done {
            return SiftStatus::Ok;
        }
        if info.has_ts {
            let m = if info.ts_spilled {
                c"External block sort"
            } else {
                c"Block sort"
            };
            let why = if info.why_code == 1 {
                c"memory"
            } else {
                c"distinct values"
            };
            st_try!(explain_text(es, c"Sort Method".as_ptr(), m.as_ptr(), eb));
            st_try!(explain_text(
                es,
                c"Sort Fallback".as_ptr(),
                why.as_ptr(),
                eb
            ));
            return explain_uint(
                es,
                c"Sort Spill Bytes".as_ptr(),
                ptr::null(),
                info.ts_spilled_bytes,
                eb,
            );
        }
        if info.prefix_keys < info.nkeys {
            st_try!(explain_text(
                es,
                c"Sort Method".as_ptr(),
                c"Value ranks (prefix)".as_ptr(),
                eb
            ));
            st_try!(explain_int(
                es,
                c"Prefix Sort Keys".as_ptr(),
                ptr::null(),
                i64::from(info.prefix_keys),
                eb
            ));
            st_try!(explain_uint(
                es,
                c"Tie Groups".as_ptr(),
                ptr::null(),
                info.ntie_groups,
                eb
            ));
        } else {
            st_try!(explain_text(
                es,
                c"Sort Method".as_ptr(),
                c"Value ranks".as_ptr(),
                eb,
            ));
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
            st_try!(explain_text(
                es,
                c"Distinct Values Per Sort Key".as_ptr(),
                s.as_ptr().cast::<c_char>(),
                eb,
            ));
        } else {
            let grp = c"Distinct Values Per Sort Key".as_ptr();
            st_try!(explain_group(true, es, grp, grp, true, eb));
            for i in 0..nk {
                let lbl = format!("Key {}\0", i + 1);
                let lp = lbl.as_ptr().cast::<c_char>();
                if info.key_kind[i] == 0 {
                    st_try!(explain_uint(
                        es,
                        lp,
                        ptr::null(),
                        u64::from(info.key_nd[i]),
                        eb
                    ));
                } else {
                    let txt = if info.key_kind[i] == 4 {
                        c"raw"
                    } else {
                        c"direct"
                    };
                    st_try!(explain_text(es, lp, txt.as_ptr(), eb));
                }
            }
            st_try!(explain_group(false, es, grp, grp, true, eb));
        }
        explain_int(
            es,
            c"Sort Memory".as_ptr(),
            c"kB".as_ptr(),
            ((info.mem + 1023) / 1024) as i64,
            eb,
        )
    }
}
pub unsafe extern "C" fn sift_tgv_rank_explain(
    node: *mut sift_abi::PgNode,
    ancestors: *mut sift_abi::PgList,
    es: *mut PgExplainState,
) {
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            rank_explain_inner(node, ancestors.cast(), es, eb)
        });
    }
}
