//! Split submodule of `am_tramps`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::am::host_b::CSiftColRel;
use crate::am::tramps_b::sift_col_is_index;
use crate::host::agg::sift_rs_col_chain_root_hit;
use crate::host::f1::sift_col_row_key_check;
use crate::host::table::sift_rs_col_build_rel;
use crate::host::table::sift_rs_col_ops_of_major;
use crate::host::table::sift_rs_col_option_error;
use crate::host::table::sift_rs_col_sketch_validate;
use crate::pg_prim::CpgCall;
use crate::scope::decl::sift_rs_scope_alter;
use crate::scope::make::sift_rs_scope_journal_alter;
use crate::track::hear::sift_rs_col_open_heap_briefly;
use crate::track::swap::sift_rs_col_track_trigger_index;
use crate::{
    am::host_a::ACCESS_SHARE_LOCK, am::host_a::NO_LOCK, am::host_a::SIFT_FORMAT_MAJOR,
    am::host_a::cm_col_ops, am::host_a::cm_op, am::host_a::cm_q, am::host_a::cm_rel_info,
    am::host_a::sift_cpg_index_close, am::host_a::sift_cpg_mcxt_create,
    am::host_a::sift_cpg_mcxt_current, am::host_a::sift_cpg_palloc, am::host_a::sift_cpg_pfree,
    am::host_a::sift_cpg_rel_nblocks, am::host_a::sift_cpg_rel_oid,
    am::host_a::sift_cpg_table_close, am::host_a::sift_r3_raise_err_try,
};
use crate::{am::sql::conn_fill_none_try, am::sql::sql_resolve_major};
use crate::{
    am::tramps::CChainRootsPrefix, am::tramps::SIFT_KLL_COLUMNS_PER_PART,
    am::tramps::sift_col_options_compression,
};
use crate::{host::table::sift_rs_conn_route_alter, host::table::sift_rs_conn_route_check_parents};
use crate::{pg_rs_call, pg_rs_call_out};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_core::kll::SiftKllSpecCol as CSiftKllSpecCol;
use sift_pg_core::kll_wire::sift_kll_spec_parse;
use sift_pg_core::{codec_policy::SiftCcPolicy, codec_policy::sift_cc_policy_for_columns};
use sift_pg_core::{
    sys::shm::col_am_rest::CColTrackEntry, sys::shm::col_am_rest::sift_rs_col_track_get,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_route_check_parents(h: *mut c_void, idx: *mut c_void, m: u16) {
    unsafe { pg_rs_call(idx, |eb| sift_rs_conn_route_check_parents(h, idx, m, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_route_alter(h: *mut c_void, idx: *mut c_void) {
    unsafe { pg_rs_call(idx, |eb| sift_rs_conn_route_alter(h, idx, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_fill_none(idx: *mut c_void, fcinfo: *mut c_void) -> usize {
    unsafe { pg_rs_call(idx, |eb| conn_fill_none_try(idx, fcinfo, eb)) };
    0
}

// ---- Misc col_am_pg.c functions ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_is_fk(heap: *mut c_void, attno: i16) -> bool {
    unsafe {
        pg_rs_call_out(heap, false, |out, eb| {
            let mut c = CpgCall::default();
            c.i[0] = 17;
            c.p[0] = heap;
            c.i[1] = attno as i64;
            let st = cm_op(12, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.b[0];
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_is_unique(heap: *mut c_void, attno: i16) -> bool {
    unsafe {
        pg_rs_call_out(heap, false, |out, eb| {
            let mut lc = CpgCall::default();
            lc.i[0] = 7;
            lc.p[0] = heap;
            crate::try_status!(cm_op(13, &mut lc, eb));
            let n = lc.i[1] as usize;
            let oids = lc.p[1].cast::<u32>();
            let mut found = false;
            for i in 0..n {
                let mut sc = CpgCall::default();
                sc.i[0] = 16;
                sc.u[0] = *oids.add(i) as u64;
                sc.i[1] = attno as i64;
                let st = cm_op(12, &mut sc, eb);
                if st != SiftStatus::Ok {
                    if !oids.is_null() {
                        sift_cpg_pfree(oids.cast());
                    }
                    return st;
                }
                found |= sc.b[0] && sc.b[2];
            }
            if !oids.is_null() {
                sift_cpg_pfree(oids.cast());
            }
            *out = found;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_parse_compression(
    index: *mut c_void,
    names: *mut *mut c_char,
    n: c_int,
    policies: *mut SiftCcPolicy,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            let opt = sift_col_options_compression(index);
            let dst = if !policies.is_null() {
                policies
            } else {
                let mut p = ptr::null_mut();
                crate::try_status!(sift_cpg_palloc(
                    sift_cpg_mcxt_current(),
                    core::mem::size_of::<SiftCcPolicy>() * (n.max(1) as usize),
                    false,
                    &mut p,
                    eb,
                ));
                p.cast()
            };
            let err_str = sift_cc_policy_for_columns(opt, names.cast(), n, dst, ptr::null_mut());
            if policies.is_null() {
                sift_cpg_pfree(dst.cast());
            }
            if !err_str.is_null() {
                return sift_rs_col_option_error(c"compression".as_ptr(), opt, err_str, eb);
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sketch_columns(
    sketches: *const c_char,
    cols: *mut CSiftKllSpecCol,
) -> u32 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            let mut n = 0u32;
            let err_str = sift_kll_spec_parse(
                sketches,
                cols,
                (2 * SIFT_KLL_COLUMNS_PER_PART) as u32,
                &mut n,
            );
            if !err_str.is_null() {
                let sk = core::ffi::CStr::from_ptr(sketches).to_string_lossy();
                let em = core::ffi::CStr::from_ptr(err_str).to_string_lossy();
                let msg =
                    std::ffi::CString::new(std::format!("invalid sketches option \"{sk}\": {em}"))
                        .unwrap();
                return sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), eb);
            }
            let mut flags = [false; 2 * SIFT_KLL_COLUMNS_PER_PART];
            let mut ks = [0u16; 2 * SIFT_KLL_COLUMNS_PER_PART];
            for i in 0..n as usize {
                flags[i] = (*cols.add(i)).kll;
                ks[i] = (*cols.add(i)).k;
            }
            let st = sift_rs_col_sketch_validate(n, flags.as_ptr(), ks.as_ptr(), eb);
            if st == SiftStatus::Ok {
                *out = n;
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_alter_check(index: *mut c_void, before: usize) {
    if !unsafe { sift_col_is_index(index) } {
        return;
    }
    unsafe {
        pg_rs_call(index, |eb| {
            let mut nblks = 0u32;
            crate::try_status!(sift_cpg_rel_nblocks(index, &mut nblks, eb));
            let ops = match cm_col_ops(index, eb) {
                Ok(o) => o,
                Err(s) => return s,
            };
            let mut c = CpgCall::default();
            c.p[0] = ops as *mut c_void;
            c.p[1] = index;
            if nblks == 0 {
                c.i[0] = 26;
            } else {
                c.i[0] = 23;
                c.u[0] = before as u64;
            }
            cm_op(11, &mut c, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_alter_reconcile(index: *mut c_void) {
    unsafe { sift_col_row_key_check(index) };
    unsafe {
        pg_rs_call(index, |eb| {
            let ops = match cm_col_ops(index, eb) {
                Ok(o) => o,
                Err(s) => return s,
            };
            crate::try_status!(sift_rs_scope_journal_alter(index, eb));
            let mut rc = CpgCall::default();
            rc.i[0] = 26;
            rc.p[0] = ops as *mut c_void;
            rc.p[1] = index;
            crate::try_status!(cm_op(11, &mut rc, eb));
            let mut heap = ptr::null_mut();
            crate::try_status!(sift_rs_col_open_heap_briefly(
                index,
                ACCESS_SHARE_LOCK,
                c"resolve its connections and scopes".as_ptr(),
                &mut heap,
                eb,
            ));
            let mut st = sift_rs_conn_route_alter(heap, index, eb);
            if st == SiftStatus::Ok {
                let mut ac = CpgCall::default();
                ac.i[0] = 7;
                ac.p[0] = index;
                ac.p[1] = heap;
                st = cm_op(16, &mut ac, eb);
            }
            if st == SiftStatus::Ok {
                st = sift_rs_scope_alter(heap, index, eb);
            }
            sift_cpg_table_close(heap, NO_LOCK);
            if st != SiftStatus::Ok {
                return st;
            }
            let info = cm_rel_info(index);
            let mut rel = info.p[3];
            if rel.is_null() {
                crate::try_status!(sift_rs_col_build_rel(index, info.p[5].cast(), &mut rel, eb));
                let mut sc = CpgCall::default();
                sc.p[0] = index;
                sc.p[2] = rel;
                cm_q(21, &mut sc);
            }
            if (*(rel.cast::<CSiftColRel>())).stale {
                let mut tc = CpgCall::default();
                tc.i[0] = 24;
                tc.p[0] = ops as *mut c_void;
                tc.p[1] = index;
                crate::try_status!(cm_op(11, &mut tc, eb));
                if !tc.b[0] {
                    let mut lc = CpgCall::default();
                    lc.i[0] = 8;
                    lc.p[0] = index;
                    lc.p[1] = c"column definitions".as_ptr() as *mut c_void;
                    return cm_op(16, &mut lc, eb);
                }
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let maj = match sql_resolve_major(indexoid, eb) {
                Ok(m) => m,
                Err(s) => return s,
            };
            let mut c = CpgCall::default();
            c.i[0] = 4;
            c.u[0] = indexoid as u64;
            c.u[1] = maj as u64;
            c.p[0] = ck;
            c.p[1] = c"sift_col".as_ptr() as *mut c_void;
            c.b[0] = heapallindexed;
            c.b[1] = true;
            cm_op(16, &mut c, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_reconcile(index: *mut c_void) {
    unsafe {
        pg_rs_call(index, |eb| {
            let ops = match cm_col_ops(index, eb) {
                Ok(o) => o,
                Err(s) => return s,
            };
            let mut c = CpgCall::default();
            c.i[0] = 26;
            c.p[0] = ops as *mut c_void;
            c.p[1] = index;
            cm_op(11, &mut c, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_index_live(indexoid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut c = CpgCall::default();
            c.i[0] = 16;
            c.u[0] = indexoid as u64;
            let st = cm_op(12, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.b[0] && c.b[1];
            }
            st
        })
    }
}

pub unsafe fn col_track_entry_try(
    trigger: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CColTrackEntry, SiftStatus> {
    let mut hc = CpgCall::default();
    hc.i[0] = 5;
    let st = unsafe { cm_op(16, &mut hc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let served_cx = hc.p[0];
    let mut sq = CpgCall::default();
    unsafe { cm_q(9, &mut sq) };
    let mut needs = false;
    let mut generation = 0u64;
    let entry = unsafe { sift_rs_col_track_get(trigger, sq.u[0], &mut needs, &mut generation) };
    if needs {
        let mut idx_oid = 0u32;
        let st = unsafe { sift_rs_col_track_trigger_index(trigger, &mut idx_oid, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut ops = ptr::null();
        let st = unsafe { sift_rs_col_ops_of_major(SIFT_FORMAT_MAJOR as u16, &mut ops, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if idx_oid != 0 {
            let mut live_c = CpgCall::default();
            live_c.i[0] = 16;
            live_c.u[0] = idx_oid as u64;
            let st = unsafe { cm_op(12, &mut live_c, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if live_c.b[0] && live_c.b[1] {
                let mut oc = CpgCall::default();
                oc.i[0] = 15;
                oc.u[0] = idx_oid as u64;
                oc.i[1] = ACCESS_SHARE_LOCK as i64;
                let st = unsafe { cm_op(12, &mut oc, err) };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                if !oc.p[1].is_null() {
                    let idx = oc.p[1];
                    if unsafe { sift_col_is_index(idx) } {
                        if unsafe { crate::host::agg::sift_index_quarantined(idx) } {
                            ops = ptr::null();
                        } else {
                            match unsafe { cm_col_ops(idx, err) } {
                                Ok(o) => ops = o,
                                Err(s) => {
                                    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                                    return Err(s);
                                }
                            }
                        }
                    }
                    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                }
            }
        }
        let e = unsafe { &mut *entry };
        e.index = idx_oid;
        e.ops = ops;
        e.generation = generation;
        #[cfg(feature = "testing")]
        {
            e.muted = false;
        }
        if e.cx.is_null() {
            let st = unsafe {
                sift_cpg_mcxt_create(
                    served_cx,
                    c"sift_col track trigger".as_ptr(),
                    true,
                    &mut e.cx,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
    }
    Ok(entry)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_entry(trigger: u32) -> *mut CColTrackEntry {
    unsafe {
        pg_rs_call_out(
            ptr::null_mut(),
            ptr::null_mut(),
            |out, eb| match col_track_entry_try(trigger, eb) {
                Ok(e) => {
                    *out = e;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chain_root(
    memo: *mut CChainRootsPrefix,
    heap: *mut c_void,
    tid: *const CItemPointerData,
) -> u16 {
    let t = unsafe { &*tid };
    let blk = ((t.bi_hi as u32) << 16) | (t.bi_lo as u32);
    let off = t.ip_posid;
    let mut sq = CpgCall::default();
    unsafe { cm_q(9, &mut sq) };
    let cid = sq.u[1] as u32;
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let hrelnum = unsafe { cm_rel_info(heap) }.u[3] as u32;
    let m = unsafe { &mut *memo };
    if !sift_rs_col_chain_root_hit(
        m.roots_read,
        m.rel,
        hoid,
        m.relnumber,
        hrelnum,
        m.blk,
        blk,
        m.cid,
        cid,
    ) {
        unsafe {
            pg_rs_call(heap, |eb| {
                let mut c = CpgCall::default();
                c.i[0] = 6;
                c.p[0] = heap;
                c.u[0] = blk as u64;
                c.p[1] = m.roots.as_mut_ptr().cast();
                cm_op(16, &mut c, eb)
            });
        }
        m.rel = hoid;
        m.relnumber = hrelnum;
        m.blk = blk;
        m.cid = cid;
        m.roots_read = true;
    }
    let root = unsafe { *m.roots.as_ptr().add((off - 1) as usize) };
    if root != 0 { root } else { off }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_preagg(index: *mut c_void) -> *const c_char {
    let (p, _) = unsafe { crate::am::host_a::cm_opt_str_raw(index, 2) };
    if p.is_null() { c"".as_ptr() } else { p }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_paths(index: *mut c_void) -> *const c_char {
    let (p, _) = unsafe { crate::am::host_a::cm_opt_str_raw(index, 0) };
    let s = if p.is_null() { c"".as_ptr() } else { p };
    unsafe { crate::host::table::sift_rs_col_paths_strip(s) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_ctid(index: *mut c_void) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(index, |eb| {
            crate::track::host::sift_r3_th_track_ctid(index, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_end(s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::admin::sift_rs_ixscan_end(s.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_memo(p: *mut u64) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |o, eb| {
            crate::host::table::sift_rs_col_plan_memo(p, (o as *mut *mut c_void).cast(), eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn xtime_bound(
    ct: u32,
    at: u32,
    d: usize,
    s: *mut c_int,
    v: *mut i64,
) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |o, eb| {
            crate::host::table::sift_rs_col_xtime_bound(ct, at, d, s, v, o, eb)
        })
    }
}
