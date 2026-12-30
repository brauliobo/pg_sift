use crate::am::index_api::sift_col_is_index;
use crate::am::index_options::CSiftColRel;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FORMAT_MAJOR, cm_col_ops, cm_opt_str_raw, cm_rel_info,
    sift_cpg_index_close, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_nblocks, sift_cpg_rel_oid, sift_cpg_table_close,
    sift_r3_raise_err_try,
};
use crate::am::sql::conn_fill_none_try;
use crate::am::tramps::{CChainRootsPrefix, SIFT_KLL_COLUMNS_PER_PART};
use crate::host::f1::sift_col_row_key_check;
use crate::host::table::{
    sift_rs_col_build_rel, sift_rs_col_ops_of_major, sift_rs_col_option_error,
    sift_rs_col_sketch_validate, sift_rs_conn_route_alter, sift_rs_conn_route_check_parents,
};
use crate::leaves::access;
use crate::scope::decl::sift_rs_scope_alter;
use crate::scope::make::sift_rs_scope_journal_alter;
use crate::track::hear::sift_rs_col_open_heap_briefly;
use crate::track::swap::sift_rs_col_track_trigger_index;
use crate::{pg_rs_call, pg_rs_call_out};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::{SiftCheck, SiftIxScan};
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_core::codec_policy::{SiftCcPolicy, sift_cc_policy_for_columns};
use sift_pg_core::kll::SiftKllSpecCol as CSiftKllSpecCol;
use sift_pg_core::kll_wire::sift_kll_spec_parse;
use sift_pg_core::sys::shm::col_track::{CColTrackEntry, sift_rs_col_track_get};
pub unsafe extern "C" fn sift_conn_route_check_parents(
    h: *mut sift_abi::HostRel,
    idx: *mut HostRel,
    m: u16,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(idx, || sift_rs_conn_route_check_parents(h, idx, m))
    };
}
pub unsafe extern "C" fn sift_conn_fill_none(
    idx: *mut HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    unsafe { sift_pg_base::pg::frame::pg_result(idx, || conn_fill_none_try(idx, fcinfo)) };
    0
}
pub unsafe extern "C" fn sift_attr_is_fk(heap: *mut HostRel, attno: i16) -> bool {
    unsafe {
        pg_rs_call_out(heap, false, |out, eb| {
            access::sift_cm_foreign_key(heap.cast(), attno as i64, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_attr_is_unique(heap: *mut HostRel, attno: i16) -> bool {
    unsafe {
        pg_result_out(heap, false, |out| {
            let (oids, n) = crate::common::rel_index_oids(heap)?;
            let res = (|| -> Result<bool, SiftError> {
                let mut found = false;
                for &oid in sift_pg_base::guard::opt_slice(oids, n) {
                    let mut flags = access::CmIndexFlags::default();
                    host_result!(access::sift_cm_index_flags(oid, attno, &mut flags))?;
                    found |= flags.unique;
                }
                Ok(found)
            })();
            if !oids.is_null() {
                sift_cpg_pfree(oids.cast());
            }
            *out = res?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_parse_compression(
    index: *mut HostRel,
    names: *mut *mut c_char,
    n: c_int,
    policies: *mut SiftCcPolicy,
) {
    unsafe {
        pg_result(index, || {
            let (opt, _) = cm_opt_str_raw(index, 1);
            let opt = if opt.is_null() { c"".as_ptr() } else { opt };
            let dst = if !policies.is_null() {
                policies
            } else {
                host_out(ptr::null_mut(), |o, eb| {
                    sift_cpg_palloc(
                        sift_cpg_mcxt_current().cast(),
                        core::mem::size_of::<SiftCcPolicy>() * (n.max(1) as usize),
                        false,
                        o,
                        eb,
                    )
                })?
                .cast()
            };
            let err_str = sift_cc_policy_for_columns(opt, names.cast(), n, dst, ptr::null_mut());
            if policies.is_null() {
                sift_cpg_pfree(dst.cast());
            }
            if !err_str.is_null() {
                return host_result!(sift_rs_col_option_error(
                    c"compression".as_ptr(),
                    opt,
                    err_str
                ));
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_col_sketch_columns(
    sketches: *const c_char,
    cols: *mut CSiftKllSpecCol,
) -> u32 {
    unsafe {
        pg_global::call_out(0, |out, eb| {
            let mut n = 0u32;
            let err_str = sift_kll_spec_parse(
                sketches,
                cols,
                (2 * SIFT_KLL_COLUMNS_PER_PART) as u32,
                &mut n,
            );
            if !err_str.is_null() {
                let sk = sift_pg_base::cstr::cstr_lossy(sketches);
                let em = core::ffi::CStr::from_ptr(err_str).to_string_lossy();
                let msg = sift_pg_base::cstr::cstring_lossy(std::format!(
                    "invalid sketches option \"{sk}\": {em}"
                ));
                return sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), eb);
            }
            let mut flags = [false; 2 * SIFT_KLL_COLUMNS_PER_PART];
            let mut ks = [0u16; 2 * SIFT_KLL_COLUMNS_PER_PART];
            for i in 0..n as usize {
                flags[i] = (*cols.add(i)).kll;
                ks[i] = (*cols.add(i)).k;
            }
            let st = crate::guard::run_ffi(eb, || {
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
        pg_result(index, || {
            let nblks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(index, o, eb))?;
            let ops = cm_col_ops(index)?;
            if nblks == 0 {
                return host_result!(access::sift_cm_reconcile(
                    (ops as *mut u8).cast(),
                    index.cast(),
                ));
            }
            host_result!(access::sift_cm_alter_check(
                (ops as *mut u8).cast(),
                index.cast(),
                before as u64,
            ))
        });
    }
}
pub unsafe extern "C" fn sift_col_alter_reconcile(index: *mut HostRel) {
    unsafe { sift_col_row_key_check(index) };
    unsafe {
        pg_result(index, || {
            let ops = cm_col_ops(index)?;
            sift_rs_scope_journal_alter(index)?;
            host_result!(access::sift_cm_reconcile(
                (ops as *mut u8).cast(),
                index.cast()
            ))?;
            let mut heap = ptr::null_mut();
            sift_rs_col_open_heap_briefly(
                index,
                ACCESS_SHARE_LOCK,
                c"resolve its connections and scopes".as_ptr(),
                &mut heap,
            )?;
            let alter_res = (|| -> Result<(), SiftError> {
                host_result!(sift_rs_conn_route_alter(heap, index))?;
                sift_rs_scope_alter(heap, index)?;
                host_result!(access::sift_cm_alter_base(index.cast(), heap.cast()))
            })();
            sift_cpg_table_close(heap, NO_LOCK);
            alter_res?;
            let info = cm_rel_info(index);
            let mut rel = info.cache;
            if rel.is_null() {
                rel = host_out(ptr::null_mut(), |o, eb| {
                    sift_rs_col_build_rel(index, info.index_context, o, eb)
                })?;
                access::sift_cm_set_cache(index.cast(), rel);
            }
            if (*(rel.cast::<CSiftColRel>())).stale {
                let tc_res = host_out(false, |o, eb| {
                    access::sift_cm_take_leaves((ops as *mut u8).cast(), index.cast(), o, eb)
                })?;
                if !tc_res {
                    return host_result!(access::sift_cm_refuse_alter(
                        index.cast(),
                        c"column definitions".as_ptr().cast_mut().cast(),
                    ));
                }
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_col_check(ck: *mut SiftCheck, indexoid: u32, heapallindexed: bool) {
    unsafe {
        pg_global::call(|eb| {
            access::sift_cm_check_relation(
                indexoid as u64,
                c"sift_col".as_ptr().cast_mut().cast(),
                true,
                ck.cast(),
                heapallindexed,
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_col_track_reconcile(index: *mut HostRel) {
    unsafe {
        pg_result(index, || {
            let ops = cm_col_ops(index)?;
            host_result!(access::sift_cm_reconcile(
                (ops as *mut u8).cast(),
                index.cast()
            ))
        });
    }
}
pub unsafe extern "C" fn sift_col_track_index_live(indexoid: u32) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            let mut flags = access::CmIndexFlags::default();
            let st = access::sift_cm_index_flags(indexoid, 0, &mut flags, eb);
            if st == SiftStatus::Ok {
                *out = flags.live;
            }
            st
        })
    }
}
pub unsafe fn col_track_entry_try(trigger: u32) -> Result<*mut CColTrackEntry, SiftError> {
    unsafe {
        let served_cx = host_out(ptr::null_mut(), |o, eb| {
            access::sift_cm_track_context(o, eb)
        })?;
        let sq_snapshot = access::sift_cm_snapshot(ptr::null_mut());
        let (mut needs, mut generation) = (false, 0u64);
        let entry = sift_rs_col_track_get(
            trigger,
            sq_snapshot.invalidation,
            &mut needs,
            &mut generation,
        );
        if needs {
            let idx_oid = host_out(0u32, |o, eb| {
                sift_rs_col_track_trigger_index(trigger, o, eb)
            })?;
            let mut ops = host_out(ptr::null(), |o, eb| {
                sift_rs_col_ops_of_major(SIFT_FORMAT_MAJOR as u16, o, eb)
            })?;
            if idx_oid != 0 {
                let mut flags = access::CmIndexFlags::default();
                host_result!(access::sift_cm_index_flags(idx_oid, 0, &mut flags))?;
                if flags.live {
                    let idx = host_out(ptr::null_mut(), |o, eb| {
                        access::sift_cm_try_open(idx_oid as u64, ACCESS_SHARE_LOCK as i64, o, eb)
                    })?;
                    if !idx.is_null() {
                        let ops_res = if sift_col_is_index(idx.cast()) {
                            if crate::host::agg::sift_index_quarantined(idx.cast()) {
                                Ok(ptr::null())
                            } else {
                                cm_col_ops(idx.cast())
                            }
                        } else {
                            Ok(ops)
                        };
                        sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK);
                        ops = ops_res?;
                    }
                }
            }
            let e = &mut *entry;
            e.index = idx_oid;
            e.ops = ops;
            e.generation = generation;
            #[cfg(feature = "testing")]
            {
                e.muted = false;
            }
            if e.cx.is_null() {
                e.cx = host_out(ptr::null_mut(), |o, eb| {
                    sift_cpg_mcxt_create(
                        served_cx.cast(),
                        c"sift_col track trigger".as_ptr(),
                        true,
                        o,
                        eb,
                    )
                })?;
            }
        }
        Ok(entry)
    }
}
pub unsafe extern "C" fn sift_col_track_entry(trigger: u32) -> *mut CColTrackEntry {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = col_track_entry_try(trigger)?;
            Ok(())
        })
    }
}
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
    if !sift_col_am::am_orch::chain_root_memo_hit(
        m.roots_read,
        sift_col_am::am_orch::ChainRootKey {
            rel: m.rel,
            relnum: m.relnumber,
            blk: m.blk,
            cid: m.cid,
        },
        sift_col_am::am_orch::ChainRootKey {
            rel: hoid,
            relnum: hrelnum,
            blk,
            cid,
        },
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
pub unsafe extern "C" fn sift_col_options_preagg(index: *mut HostRel) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 2) };
    if p.is_null() { c"".as_ptr() } else { p }
}
pub unsafe extern "C" fn sift_col_options_paths(index: *mut HostRel) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 0) };
    let s = if p.is_null() { c"".as_ptr() } else { p };
    unsafe { crate::host::table::sift_rs_col_paths_strip(s) }
}
pub unsafe extern "C" fn sift_col_track_ctid(index: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |out| {
            *out = crate::track::host::th_track_ctid(index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_ixscan_end(s: *mut SiftIxScan) {
    unsafe {
        pg_global::result(|| crate::admin::sift_rs_ixscan_end(s.cast()));
    }
}
pub unsafe extern "C" fn sift_col_plan_memo(p: *mut u64) -> *mut sift_abi::HostMemCtx {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |o, eb| {
            crate::host::table::sift_rs_col_plan_memo(p, o, eb)
        })
    }
}
pub unsafe extern "C" fn xtime_bound(
    ct: u32,
    at: u32,
    d: usize,
    s: *mut c_int,
    v: *mut i64,
) -> c_int {
    unsafe {
        pg_global::result_out(0, |o| {
            crate::host::table::sift_rs_col_xtime_bound(ct, at, d, s, v, o)
        })
    }
}
