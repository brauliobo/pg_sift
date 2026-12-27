use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;

use crate::am::index_api::sift_col_is_index;
use crate::am::index_options::CSiftColRel;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FORMAT_MAJOR, cm_col_ops, cm_opt_str_raw, cm_rel_info,
    sift_cpg_index_close, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_nblocks, sift_cpg_rel_oid, sift_cpg_table_close,
    sift_r3_raise_err_try,
};
use crate::am::sql::{conn_fill_none_try, sql_resolve_major};
use crate::am::tramps::{CChainRootsPrefix, SIFT_KLL_COLUMNS_PER_PART};
use crate::host::agg::sift_rs_col_chain_root_hit;
use crate::host::f1::sift_col_row_key_check;
use crate::host::table::{
    sift_rs_col_build_rel, sift_rs_col_ops_of_major, sift_rs_col_option_error,
    sift_rs_col_sketch_validate, sift_rs_conn_route_alter, sift_rs_conn_route_check_parents,
};

use crate::scope::decl::sift_rs_scope_alter;
use crate::scope::make::sift_rs_scope_journal_alter;
use crate::track::hear::sift_rs_col_open_heap_briefly;
use crate::track::swap::sift_rs_col_track_trigger_index;
use crate::{pg_rs_call, pg_rs_call_out};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::codec_policy::{SiftCcPolicy, sift_cc_policy_for_columns};
use sift_pg_core::kll::SiftKllSpecCol as CSiftKllSpecCol;
use sift_pg_core::kll_wire::sift_kll_spec_parse;
use sift_pg_core::sys::shm::col_am_rest::{CColTrackEntry, sift_rs_col_track_get};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_route_check_parents(h: *mut c_void, idx: *mut HostRel, m: u16) {
    unsafe {
        pg_rs_call(idx, |eb| {
            sift_rs_conn_route_check_parents(h.cast(), idx, m, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_fill_none(
    idx: *mut HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    unsafe { pg_rs_call(idx, |eb| conn_fill_none_try(idx, fcinfo, eb)) };
    0
}

// ---- Misc col_am_pg.c functions ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_is_fk(heap: *mut HostRel, attno: i16) -> bool {
    unsafe {
        pg_rs_call_out(heap, false, |out, eb| {
            access::sift_cm_foreign_key(heap.cast(), attno as i64, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_is_unique(heap: *mut HostRel, attno: i16) -> bool {
    unsafe {
        pg_rs_call_out(heap, false, |out, eb| {
            let (oids, n) = match crate::common::rel_index_oids(heap, eb) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut found = false;
            for i in 0..n {
                let mut flags = access::CmIndexFlags::default();
                let st = access::sift_cm_index_flags(*oids.add(i), attno, &mut flags, eb);
                if st != SiftStatus::Ok {
                    if !oids.is_null() {
                        sift_cpg_pfree(oids.cast());
                    }
                    return st;
                }
                found |= flags.unique;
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
    index: *mut HostRel,
    names: *mut *mut c_char,
    n: c_int,
    policies: *mut SiftCcPolicy,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            let (opt, _) = cm_opt_str_raw(index, 1);
            let opt = if opt.is_null() { c"".as_ptr() } else { opt };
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
            let st = sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_col_sketch_validate(n, flags.as_ptr(), ks.as_ptr())
            });
            if st == SiftStatus::Ok {
                *out = n;
            }
            st
        })
    }
}

pub unsafe fn sift_col_alter_check(index: *mut HostRel, before: usize) {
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
            let mut c_before: u64 = 0;
            if nblks == 0 {
            } else {
                c_before = before as u64;
            }
            access::sift_cm_alter_check(ops as *mut c_void, index.cast(), c_before, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_alter_reconcile(index: *mut HostRel) {
    unsafe { sift_col_row_key_check(index) };
    unsafe {
        pg_rs_call(index, |eb| {
            let ops = match cm_col_ops(index, eb) {
                Ok(o) => o,
                Err(s) => return s,
            };
            crate::try_status!(sift_rs_scope_journal_alter(index, eb));
            crate::try_status!(access::sift_cm_reconcile(
                ops as *mut c_void,
                index.cast(),
                eb
            ));
            let mut heap = ptr::null_mut();
            crate::try_status!(sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_col_open_heap_briefly(
                    index,
                    ACCESS_SHARE_LOCK,
                    c"resolve its connections and scopes".as_ptr(),
                    &mut heap,
                )
            }));
            let mut st = sift_rs_conn_route_alter(heap, index, eb);
            if st == SiftStatus::Ok {
                st = access::sift_cm_alter_base(index.cast(), heap.cast(), eb);
            }
            if st == SiftStatus::Ok {
                st = sift_rs_scope_alter(heap, index, eb);
            }
            sift_cpg_table_close(heap, NO_LOCK);
            if st != SiftStatus::Ok {
                return st;
            }
            let info = cm_rel_info(index);
            let mut rel = info.cache;
            if rel.is_null() {
                crate::try_status!(sift_rs_col_build_rel(
                    index,
                    info.index_context,
                    &mut rel,
                    eb
                ));

                access::sift_cm_set_cache(index.cast(), rel);
            }
            if (*(rel.cast::<CSiftColRel>())).stale {
                let mut tc_res: bool = false;
                crate::try_status!(access::sift_cm_take_leaves(
                    ops as *mut c_void,
                    index.cast(),
                    &mut tc_res,
                    eb
                ));
                if !tc_res {
                    return access::sift_cm_refuse_alter(
                        index.cast(),
                        c"column definitions".as_ptr() as *mut c_void,
                        eb,
                    );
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
            access::sift_cm_check_relation(
                maj as u64,
                indexoid as u64,
                c"sift_col".as_ptr() as *mut c_void,
                true,
                ck,
                heapallindexed,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_reconcile(index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            let ops = match cm_col_ops(index, eb) {
                Ok(o) => o,
                Err(s) => return s,
            };
            access::sift_cm_reconcile(ops as *mut c_void, index.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_index_live(indexoid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut flags = access::CmIndexFlags::default();

            let st = access::sift_cm_index_flags(indexoid, 0, &mut flags, eb);
            if st == SiftStatus::Ok {
                *out = flags.live;
            }
            st
        })
    }
}

pub unsafe fn col_track_entry_try(
    trigger: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CColTrackEntry, SiftStatus> {
    let mut hc_res: *mut c_void = ptr::null_mut();
    let st = unsafe { access::sift_cm_track_context(&mut hc_res, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let served_cx = hc_res;
    let sq_p0: *mut c_void = ptr::null_mut();

    let sq_snapshot = unsafe { access::sift_cm_snapshot(sq_p0) };
    let mut needs = false;
    let mut generation = 0u64;
    let entry = unsafe {
        sift_rs_col_track_get(
            trigger,
            sq_snapshot.invalidation,
            &mut needs,
            &mut generation,
        )
    };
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
            let mut flags = access::CmIndexFlags::default();

            let st = unsafe { access::sift_cm_index_flags(idx_oid, 0, &mut flags, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if flags.live {
                let mut oc_res: *mut c_void = ptr::null_mut();
                let st = unsafe {
                    access::sift_cm_try_open(
                        idx_oid as u64,
                        ACCESS_SHARE_LOCK as i64,
                        &mut oc_res,
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                if !oc_res.is_null() {
                    let idx = oc_res;
                    if unsafe { sift_col_is_index(idx.cast()) } {
                        if unsafe { crate::host::agg::sift_index_quarantined(idx.cast()) } {
                            ops = ptr::null();
                        } else {
                            match unsafe { cm_col_ops(idx.cast(), err) } {
                                Ok(o) => ops = o,
                                Err(s) => {
                                    unsafe { sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK) };
                                    return Err(s);
                                }
                            }
                        }
                    }
                    unsafe { sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK) };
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
    heap: *mut HostRel,
    tid: *const CItemPointerData,
) -> u16 {
    let t = unsafe { &*tid };
    let blk = ((t.bi_hi as u32) << 16) | (t.bi_lo as u32);
    let off = t.ip_posid;
    let sq_p0: *mut c_void = ptr::null_mut();

    let sq_snapshot = unsafe { access::sift_cm_snapshot(sq_p0) };
    let cid = sq_snapshot.command as u32;
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let hrelnum = unsafe { cm_rel_info(heap) }.file_number;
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
                access::sift_cm_root_tuples(
                    heap.cast(),
                    blk as u64,
                    m.roots.as_mut_ptr().cast(),
                    eb,
                )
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
pub unsafe extern "C" fn sift_col_options_preagg(index: *mut sift_abi::HostRel) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 2) };
    if p.is_null() { c"".as_ptr() } else { p }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_paths(index: *mut sift_abi::HostRel) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 0) };
    let s = if p.is_null() { c"".as_ptr() } else { p };
    unsafe { crate::host::table::sift_rs_col_paths_strip(s) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_ctid(index: *mut HostRel) -> bool {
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
        pg_result(ptr::null_mut(), || {
            crate::admin::sift_rs_ixscan_end(s.cast())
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
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), 0, |o| {
            crate::host::table::sift_rs_col_xtime_bound(ct, at, d, s, v, o)
        })
    }
}
