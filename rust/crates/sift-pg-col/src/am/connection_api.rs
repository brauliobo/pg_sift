use crate::am::index_api::sift_col_is_index;
use crate::am::index_options::CSiftColRel;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, SIFT_FORMAT_MAJOR, cm_col_ops, cm_rel_info, option_text, sift_cpg_mcxt_create,
    sift_r3_raise_err_try,
};
use crate::am::sql::conn_fill_none_try;
use crate::am::tramps::{CChainRootsPrefix, SIFT_KLL_COLUMNS_PER_PART};
use crate::host::f1::sift_col_row_key_check;
use crate::host::table::{
    sift_rs_col_build_rel, sift_rs_col_ops_of_major, sift_rs_col_option_error, sift_rs_col_sketch_validate,
    sift_rs_conn_route_alter, sift_rs_conn_route_check_parents,
};
use crate::leaves::access;
use crate::pg_prim::sift_cpg_palloc;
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
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_core::codec_policy::{SiftCcPolicy, sift_cc_policy_for_columns};
use sift_pg_core::kll::SiftKllSpecCol as CSiftKllSpecCol;
use sift_pg_core::kll_wire::sift_kll_spec_parse;
use sift_pg_core::sys::shm::col_track::{CColTrackEntry, sift_rs_col_track_get};
use sift_pg_sys::pg::pfree;
pub extern "C" fn sift_conn_route_check_parents(h: Option<&HostRel>, idx: Option<&HostRel>, m: u16) {
    let (Some(h), Some(idx)) = (h, idx) else { return };
    unsafe { sift_pg_base::pg::frame::pg_result(idx.as_ptr(), || sift_rs_conn_route_check_parents(h, idx, m)) };
}
pub unsafe extern "C" fn sift_conn_fill_none(idx: *mut HostRel, fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { sift_pg_base::pg::frame::pg_result(idx, || conn_fill_none_try(&*idx, &*fcinfo)) };
    0
}
pub unsafe extern "C" fn sift_attr_is_fk(heap: *mut HostRel, attno: i16) -> bool {
    unsafe { pg_rs_call_out(heap, false, |out, eb| access::sift_cm_foreign_key(heap.cast(), attno as i64, out, eb)) }
}
pub unsafe extern "C" fn sift_attr_is_unique(heap: *mut HostRel, attno: i16) -> bool {
    unsafe {
        pg_result_out(heap, false, |out| {
            for oid in crate::common::rel_index_oids(&*heap)? {
                let mut flags = access::CmIndexFlags::default();
                host_result!(access::sift_cm_index_flags(oid, attno, &mut flags))?;
                *out |= flags.unique;
            }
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
            let opt = option_text(&*index, 1).0.unwrap_or(c"").as_ptr();
            let dst = if !policies.is_null() {
                policies
            } else {
                sift_cpg_palloc(None, core::mem::size_of::<SiftCcPolicy>() * (n.max(1) as usize), false)?.cast()
            };
            let err_str = sift_cc_policy_for_columns(opt, names.cast(), n, dst, ptr::null_mut());
            if policies.is_null() {
                pfree(dst.cast());
            }
            if !err_str.is_null() {
                return host_result!(sift_rs_col_option_error(c"compression".as_ptr(), opt, err_str));
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_col_sketch_columns(sketches: *const c_char, cols: *mut CSiftKllSpecCol) -> u32 {
    unsafe {
        pg_global::call_out(0, |out, eb| {
            let mut n = 0u32;
            let err_str = sift_kll_spec_parse(sketches, cols, (2 * SIFT_KLL_COLUMNS_PER_PART) as u32, &mut n);
            if !err_str.is_null() {
                let sk = sift_pg_base::cstr::cstr_lossy(sketches);
                let em = core::ffi::CStr::from_ptr(err_str).to_string_lossy();
                let msg = sift_pg_base::cstr::cstring_lossy(std::format!("invalid sketches option \"{sk}\": {em}"));
                return sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), eb);
            }
            let mut flags = [false; 2 * SIFT_KLL_COLUMNS_PER_PART];
            let mut ks = [0u16; 2 * SIFT_KLL_COLUMNS_PER_PART];
            for i in 0..n as usize {
                flags[i] = (*cols.add(i)).kll;
                ks[i] = (*cols.add(i)).k;
            }
            let st = crate::guard::run_ffi(eb, || sift_rs_col_sketch_validate(&flags[..n as usize], &ks[..n as usize]));
            if st == SiftStatus::Ok {
                *out = n;
            }
            st
        })
    }
}
pub unsafe fn sift_col_alter_check(index: &HostRel, before: usize) {
    if !unsafe { sift_col_is_index(index.as_ptr()) } {
        return;
    }
    unsafe {
        pg_result(index.as_ptr(), || {
            let nblks = guard(|| RelationGetNumberOfBlocksInFork(index.as_ptr(), 0))?;
            let ops = cm_col_ops(index)?;
            if nblks == 0 {
                return host_result!(access::sift_cm_reconcile((ops as *mut u8).cast(), index.as_ptr().cast(),));
            }
            host_result!(access::sift_cm_alter_check((ops as *mut u8).cast(), index.as_ptr().cast(), before as u64,))
        });
    }
}
pub extern "C" fn sift_col_alter_reconcile(index: Option<&HostRel>) {
    let Some(index_ref) = index else { return };
    let index = index_ref.as_ptr();
    unsafe { sift_col_row_key_check(index_ref) };
    unsafe {
        pg_result(index, || {
            let ops = cm_col_ops(index_ref)?;
            sift_rs_scope_journal_alter(index_ref)?;
            host_result!(access::sift_cm_reconcile((ops as *mut u8).cast(), index.cast()))?;
            let heap =
                sift_rs_col_open_heap_briefly(index_ref, ACCESS_SHARE_LOCK, c"resolve its connections and scopes")?;
            host_result!(sift_rs_conn_route_alter(&heap, index_ref))?;
            sift_rs_scope_alter(&heap, index_ref)?;
            host_result!(access::sift_cm_alter_base(index.cast(), heap.as_ptr().cast()))?;
            drop(heap);
            let info = cm_rel_info(index);
            let mut rel = info.cache;
            if rel.is_null() {
                rel = host_out(ptr::null_mut(), |o, eb| sift_rs_col_build_rel(&*index, &*info.index_context, o, eb))?;
                access::sift_cm_set_cache(index.cast(), rel);
            }
            if (*(rel.cast::<CSiftColRel>())).stale {
                let tc_res =
                    host_out(false, |o, eb| access::sift_cm_take_leaves((ops as *mut u8).cast(), index.cast(), o, eb))?;
                if !tc_res {
                    return host_result!(access::sift_cm_refuse_alter(
                        index.cast(),
                        c"column definitions".as_ptr() as *mut _,
                    ));
                }
            }
            Ok(())
        });
    }
}
pub fn sift_col_check(ck: Option<&mut SiftCheck>, indexoid: u32, heapallindexed: bool) {
    let ck = ck.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        pg_global::call(|eb| {
            access::sift_cm_check_relation(
                indexoid as u64,
                c"sift_col".as_ptr() as *mut _,
                true,
                ck.cast(),
                heapallindexed,
                eb,
            )
        });
    }
}
pub fn sift_col_track_reconcile(index: &HostRel) {
    unsafe {
        pg_result(index.as_ptr(), || {
            let ops = cm_col_ops(index)?;
            host_result!(access::sift_cm_reconcile((ops as *mut u8).cast(), index.as_ptr().cast()))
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
pub fn col_track_entry_try(trigger: u32) -> Result<*mut CColTrackEntry, SiftError> {
    unsafe {
        let served_cx = host_out(ptr::null_mut(), |o, eb| access::sift_cm_track_context(o, eb))?;
        let sq_snapshot = access::sift_cm_snapshot(ptr::null_mut());
        let (mut needs, mut generation) = (false, 0u64);
        let entry = sift_rs_col_track_get(trigger, sq_snapshot.invalidation, &mut needs, &mut generation);
        if needs {
            let idx_oid = sift_rs_col_track_trigger_index(trigger)?;
            let mut ops = host_out(ptr::null(), |o, eb| sift_rs_col_ops_of_major(SIFT_FORMAT_MAJOR as u16, o, eb))?;
            if idx_oid != 0 {
                let mut flags = access::CmIndexFlags::default();
                host_result!(access::sift_cm_index_flags(idx_oid, 0, &mut flags))?;
                if flags.live {
                    if let Some(idx) = sift_pg_base::pg::OpenRel::<sift_abi::HostRel>::existing(
                        idx_oid,
                        sift_pg_base::pg::LockMode::ACCESS_SHARE,
                    )? {
                        ops = if sift_col_is_index(idx.as_ptr().cast()) {
                            if crate::host::agg::sift_index_quarantined(idx.as_ptr().cast()) {
                                Ok(ptr::null())
                            } else {
                                cm_col_ops(&idx)
                            }
                        } else {
                            Ok(ops)
                        }?;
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
                        served_cx.cast::<sift_abi::HostMemCtx>().as_ref(),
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
pub extern "C" fn sift_col_track_entry(trigger: u32) -> *mut CColTrackEntry {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = col_track_entry_try(trigger)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_chain_root(
    memo: *mut CChainRootsPrefix,
    heap: Option<&HostRel>,
    tid: Option<&CItemPointerData>,
) -> u16 {
    let (Some(m), Some(heap_ref), Some(t)) = (unsafe { memo.as_mut() }, heap, tid) else { return 0 };
    let heap = heap_ref.as_ptr();
    let blk = ((t.bi_hi as u32) << 16) | (t.bi_lo as u32);
    let off = t.ip_posid;
    let sq_p0: *mut c_void = ptr::null_mut();
    let sq_snapshot = unsafe { access::sift_cm_snapshot(sq_p0) };
    let cid = sq_snapshot.command as u32;
    let hoid = heap_ref.oid();
    let hrelnum = unsafe { cm_rel_info(heap) }.file_number;
    if !sift_col_am::am_orch::chain_root_memo_hit(
        m.roots_read,
        sift_col_am::am_orch::ChainRootKey { rel: m.rel, relnum: m.relnumber, blk: m.blk, cid: m.cid },
        sift_col_am::am_orch::ChainRootKey { rel: hoid, relnum: hrelnum, blk, cid },
    ) {
        unsafe {
            pg_rs_call(heap, |eb| {
                access::sift_cm_root_tuples(heap.cast(), blk as u64, m.roots.as_mut_ptr().cast(), eb)
            });
        }
        m.rel = hoid;
        m.relnumber = hrelnum;
        m.blk = blk;
        m.cid = cid;
        m.roots_read = true;
    }
    let root = if off > 0 { unsafe { *m.roots.as_ptr().add((off - 1) as usize) } } else { 0 };
    if root != 0 { root } else { off }
}
pub unsafe extern "C" fn sift_col_options_preagg(index: *mut HostRel) -> *const c_char {
    let (p, _) = unsafe { option_text(&*index, 2) };
    p.unwrap_or(c"").as_ptr()
}
pub extern "C" fn sift_col_options_paths(index: Option<&HostRel>) -> *const c_char {
    let Some(index) = index else { return c"".as_ptr() };
    let (p, _) = unsafe { option_text(index, 0) };
    crate::host::table::sift_rs_col_paths_strip(p.unwrap_or(c"")).as_ptr()
}
pub unsafe extern "C" fn sift_col_track_ctid(index: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |out| {
            *out = crate::track::host::th_track_ctid(&*index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_ixscan_end(s: *mut SiftIxScan) {
    unsafe {
        pg_global::result(|| crate::admin::sift_rs_ixscan_end(&mut *s.cast()));
    }
}
pub unsafe extern "C" fn sift_col_plan_memo(p: *mut u64) -> *mut sift_abi::HostMemCtx {
    unsafe { pg_global::call_out(ptr::null_mut(), |o, eb| crate::host::table::sift_rs_col_plan_memo(p, o, eb)) }
}
pub unsafe extern "C" fn xtime_bound(ct: u32, at: u32, d: usize, s: *mut c_int, v: *mut i64) -> c_int {
    unsafe { pg_global::result_out(0, |o| crate::host::table::sift_rs_col_xtime_bound(ct, at, d, s, v, o)) }
}
