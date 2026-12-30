use super::ffi;
use crate::am::index_options::CSiftColRel;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED,
    cm_peek_format, cm_rel_info, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_rel_name,
    sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open, sift_r3_lock_conditional_oid_try,
    sift_r3_lock_rel_name_try, sift_r3_lock_unlock_oid_try, sift_r3_proj_quote_ident,
    sift_r3_raise_err_try,
};
use crate::am::tramps::{sift_col_is_index, sift_col_options_row_key};
use crate::host::f1::{sift_conn_keys_free, sift_conn_tags_add};
use crate::host::table::{sift_rs_col_build_rel, sift_rs_col_drain_writers};
use crate::host::types::SiftConnTagsC;
use crate::leaves::access;
use crate::pg_prim::{sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_ereport_msg};
use crate::scope::decl::sift_rs_scope_path_index;
use crate::scope::declaration::read_spec;
use crate::scope::journal_helpers::{
    ACCESS_EXCLUSIVE_LOCK, NOTICE_ELEVEL, SHARE_ROW_EXCLUSIVE_LOCK, SIFT_SEG_SCOPE, cstr_lossy,
    jstmt_str, resolve_tagatt_rs, sc_attnames2,
};
use crate::scope::make::sift_rs_scope_hop_journal;
use crate::scope::tramps::sift_scope_fact_oid;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use std::format;
pub(super) unsafe fn specs_info(
    arg_index: *mut c_void,
    arg_scope: i64,
) -> Result<(i64, i64, bool, u64), SiftError> {
    let (mut out_count, mut out_paths, mut out_joined, mut out_fact) = (0i64, 0i64, false, 0u64);
    call_host(|eb| {
        let (idx, sc_i) = (arg_index, arg_scope);
        let (mut count, mut spec_ptr) = (0, ptr::null_mut());
        crate::try_status!(unsafe {
            ffi::sift_sc_spec(idx.cast(), -1, &mut count, &mut spec_ptr, eb)
        });
        let n = i64::from(count);
        out_count = n;
        for i in 0..n {
            crate::try_status!(unsafe {
                ffi::sift_sc_spec(idx.cast(), i as i32, &mut count, &mut spec_ptr, eb)
            });
            let sv = unsafe { read_spec(spec_ptr.cast(), 0) };
            if sv.has_joined {
                out_joined = true;
            }
            if i == sc_i {
                out_paths = if sv.has_joined { 3 } else { 1 };
                out_fact = unsafe { sift_scope_fact_oid(idx.cast()) } as u64;
            }
        }
        SiftStatus::Ok
    })?;
    Ok((out_count, out_paths, out_joined, out_fact))
}
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct ResolvedHop {
    pub(super) relation: *mut c_void,
    pub(super) btree: u64,
    pub(super) journal: u64,
    pub(super) member: i64,
    pub(super) key: i64,
}
pub(super) unsafe fn resolve_hop(
    arg_heap: *mut c_void,
    arg_index: *mut c_void,
    arg_scope: i64,
    arg_hop: i64,
) -> Result<ResolvedHop, SiftError> {
    let (heap, idx) = (arg_heap, arg_index);
    let (mut count, mut spec_ptr) = (0, ptr::null_mut());
    call_host(|eb| unsafe {
        ffi::sift_sc_spec(idx.cast(), arg_scope as i32, &mut count, &mut spec_ptr, eb)
    })?;
    let j = arg_hop as c_int;
    // SAFETY: caller passes valid heap, index, and spec pointers.
    let (rel, a, b, bt) =
        unsafe { sift_rs_scope_path_index(heap.cast(), idx.cast(), spec_ptr.cast(), j) }?;
    let jrnl = if bt != 0 {
        // SAFETY: `rel` is a valid opened relation.
        unsafe { sift_rs_scope_hop_journal(rel, j, a, b, bt) }?
    } else {
        0u32
    };
    Ok(ResolvedHop {
        relation: rel.cast(),
        btree: bt as u64,
        journal: jrnl as u64,
        member: a as i64,
        key: b as i64,
    })
}
pub(super) unsafe fn conn_keys_free(arg_keys: *mut c_void) {
    unsafe { sift_conn_keys_free(arg_keys.cast()) };
}
pub(super) unsafe fn tags_add(arg_tags: *mut c_void, arg_keys: *mut c_void, arg_count: u64) {
    unsafe { sift_conn_tags_add(arg_tags.cast(), arg_keys.cast(), arg_count as u32) };
}
pub(super) unsafe fn tags_make(
    arg_hop: i64,
    arg_att: i64,
    arg_keys: *mut c_void,
    arg_km: *mut c_void,
    arg_count: u64,
) -> Result<*mut c_void, SiftError> {
    let mut out_tags: *mut c_void = ptr::null_mut();
    call_host(|eb| {
        if arg_hop == 2 {
            unsafe {
                ffi::sift_sc_lazy_tags(
                    arg_att as i16,
                    arg_keys,
                    core::ptr::from_mut(&mut out_tags).cast(),
                    eb,
                )
            }
        } else {
            unsafe {
                ffi::sift_sc_tags(
                    arg_att as i16,
                    arg_keys.cast(),
                    arg_count as u32,
                    arg_km.cast(),
                    core::ptr::from_mut(&mut out_tags).cast(),
                    eb,
                )
            }
        }
    })?;
    Ok(out_tags)
}
pub(super) unsafe fn tags_via_added(arg_tags: *mut SiftConnTagsC, out_added: &mut bool) {
    let vt = arg_tags.cast::<SiftConnTagsC>();
    *out_added =
        !vt.is_null() && unsafe { (*vt).fill.is_none() && !(*vt).all && !(*vt).saw_untagged };
}
pub(super) unsafe fn stale_open(
    arg_index: *mut sift_abi::HostRel,
) -> Result<(i64, *mut sift_abi::HostRel, *mut sift_abi::HostSnap), SiftError> {
    let (mut out_count, mut out_heap, mut out_snapshot) = (0i64, ptr::null_mut(), ptr::null_mut());
    call_host(|eb| {
        let idx = arg_index;
        if !unsafe { sift_col_is_index(idx) } {
            return SiftStatus::Ok;
        }
        let info = unsafe { cm_rel_info(idx) };
        let mut rel_p = info.cache;
        if rel_p.is_null() {
            crate::try_status!(unsafe {
                sift_rs_col_build_rel(idx, info.index_context, &mut rel_p, eb)
            });
            unsafe { access::sift_cm_set_cache(idx.cast(), rel_p) };
        }
        let nscope = unsafe { (*(rel_p.cast::<CSiftColRel>())).nscope };
        out_count = nscope as i64;
        if nscope == 0 {
            return SiftStatus::Ok;
        }
        let mut heap = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_cpg_table_open(info.heap_oid, ACCESS_SHARE_LOCK, &mut heap, eb)
        });
        let st = unsafe { ffi::sift_sc_snapshot(&mut out_snapshot, eb) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_table_close(heap, NO_LOCK) };
            return st;
        }
        out_heap = heap;
        SiftStatus::Ok
    })?;
    Ok((out_count, out_heap, out_snapshot))
}
pub(super) unsafe fn stale_close(
    arg_heap: *mut sift_abi::HostRel,
    arg_snap: *mut sift_abi::HostSnap,
) {
    // SAFETY: closes heap and releases snapshot opened by `stale_open`.
    unsafe {
        sift_cpg_table_close(arg_heap.cast(), NO_LOCK);
        ffi::sift_sc_release_snapshot(arg_snap);
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct DirSummary {
    pub(super) paid: u64,
    pub(super) rows: u64,
    pub(super) entries: u64,
    pub(super) columns: f64,
    pub(super) stored: bool,
}
pub(super) unsafe fn dir_summary(
    arg_index: *mut sift_abi::HostRel,
    arg_count: i64,
    arg_mask: u64,
) -> Result<DirSummary, SiftError> {
    let mut out = DirSummary::default();
    call_host(|eb| unsafe {
        let (idx, nsc, mask) = (arg_index, arg_count as i32, arg_mask);
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut());
        crate::try_status!(sift_cpg_dir_read(
            idx.cast(),
            &mut snap,
            &mut segs,
            &mut nsegs,
            &mut ver,
            &mut meta,
            eb,
        ));
        let seg_arr = segs;
        let (mut paid, mut rows, mut entries, mut ecol, mut stored) =
            (0u64, 0u64, 0u64, 0.0f64, false);
        for s in sift_pg_base::guard::opt_slice(seg_arr, nsegs.max(0) as usize) {
            if s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_SCOPE) == 0 {
                rows += s.ndocs;
                stored = true;
            }
        }
        let mut run_st = SiftStatus::Ok;
        for i in 0..nsc {
            if ((mask >> i) & 1) != 0 {
                let mut part_paid = 0;
                run_st = ffi::sift_sc_paid(idx.cast(), meta.cast(), i, &mut part_paid, eb);
                if run_st != SiftStatus::Ok {
                    break;
                }
                paid += part_paid;
            }
            let mut kept = 0;
            run_st = ffi::sift_sc_kept(idx.cast(), i, &mut kept, eb);
            if run_st != SiftStatus::Ok {
                break;
            }
            let kept = f64::from(kept);
            for s in sift_pg_base::guard::opt_slice(seg_arr, nsegs.max(0) as usize) {
                if (s.flags & SIFT_SEG_SCOPE) != 0 && ((s.flags >> 8) & 0xff) as i32 == i {
                    entries += s.ndocs;
                    ecol += s.ndocs as f64 * kept;
                }
            }
        }
        sift_cpg_dir_free(snap.cast());
        if run_st == SiftStatus::Ok {
            out = DirSummary {
                paid,
                rows,
                entries,
                columns: ecol,
                stored,
            };
        }
        run_st
    })?;
    Ok(out)
}
pub(super) unsafe fn scope_floor_get(
    arg_index: *mut sift_abi::HostRel,
    arg_stamp: *mut c_void,
    arg_scope: i64,
) -> Result<(), SiftError> {
    call_host(|eb| {
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut());
        crate::try_status!(unsafe {
            sift_cpg_dir_read(
                arg_index.cast(),
                &mut snap,
                &mut segs,
                &mut nsegs,
                &mut ver,
                &mut meta,
                eb,
            )
        });
        unsafe {
            ffi::sift_sc_floor(meta.cast(), arg_scope as i32, arg_stamp.cast());
            sift_cpg_dir_free(snap.cast())
        };
        SiftStatus::Ok
    })
}
pub(super) unsafe fn tagatt(
    arg_owner: u64,
    arg_heap: *mut sift_abi::HostRel,
    arg_index: *mut sift_abi::HostRel,
) -> Result<i64, SiftError> {
    let mut out_att = 0i64;
    call_host(|eb| {
        match unsafe { resolve_tagatt_rs(arg_owner as u32, arg_heap.cast(), arg_index.cast(), eb) }
        {
            Ok(a) => {
                out_att = a as i64;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    })?;
    Ok(out_att)
}
pub(super) fn memo_hit() {
    crate::settings::SIFT_CATALOG_MEMO_HITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}
pub(super) unsafe fn step_err(arg_steps: i64) -> Result<(), SiftError> {
    let msg = sift_pg_base::cstr::cstring_lossy(format!(
        "injected error before open {} of the journals",
        arg_steps
    ));
    let hint = c"Raised by sift._test_scope_journals_open, which asks for it.";
    call_host(|eb| unsafe {
        sift_r3_raise_err_try(11, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
    })
}
pub(super) fn refresh_price(
    arg_rows: u64,
    arg_entries: u64,
    arg_columns: f64,
    out_price: &mut f64,
) {
    let (rows, entries, ecol) = (arg_rows as f64, arg_entries as f64, arg_columns);
    *out_price = 1500.0 * rows + 680.0 * ecol + 600.0 * 7.0 * entries;
}
pub(super) fn scope_refresh_pct(out_percent: &mut i64) {
    unsafe extern "C" {
        pub(crate) static sift_col_scope_refresh_pct: c_int;
    }
    *out_percent = i64::from(unsafe { sift_col_scope_refresh_pct });
}
pub(super) unsafe fn journal_managed_precheck(arg_index: u64) -> Result<bool, SiftError> {
    let mut flags = access::CmIndexFlags::default();
    call_host(|eb| unsafe { access::sift_cm_index_flags(arg_index as u32, 0, &mut flags, eb) })?;
    Ok(flags.pair)
}
pub(super) unsafe fn journal_make_lock_check(
    arg_spec: *mut c_void,
    arg_rel: *mut c_void,
    arg_member: i64,
    arg_key: i64,
) -> Result<(), SiftError> {
    call_host(|eb| {
        let rel = arg_rel;
        let relid = unsafe { sift_cpg_rel_oid(rel.cast()) };
        let (m, k) = match unsafe { sc_attnames2(relid, arg_member as i16, arg_key as i16, eb) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut owner = false;
        crate::try_status!(unsafe { ffi::sift_sc_owner(relid, &mut owner, eb) });
        if !owner {
            let sv = unsafe { read_spec(arg_spec.cast(), 0) };
            let js = match unsafe { jstmt_str(rel.cast(), m, k, false, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let rname = unsafe { cstr_lossy(sift_cpg_rel_name(rel.cast())) };
            let msg = sift_pg_base::cstr::cstring_lossy(format!(
                "scope \"{kn}\": \"{rname}\" has no sift_col index that journals its changes, and this role cannot make one: it does not own the table"
            ));
            let hint = sift_pg_base::cstr::cstring_lossy(format!(
                "The owner of the table makes it: {js}."
            ));
            return unsafe {
                sift_r3_raise_err_try(17, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
            };
        }
        crate::try_status!(unsafe {
            sift_rs_col_drain_writers(relid, SHARE_ROW_EXCLUSIVE_LOCK, eb)
        });
        crate::try_status!(unsafe {
            access::sift_cm_lock_oid(relid as u64, SHARE_ROW_EXCLUSIVE_LOCK as i64, eb)
        });
        #[cfg(feature = "testing")]
        {
            crate::try_status!(unsafe { ffi::sift_sc_wait_lock(eb) });
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn journal_make_build_and_finish(
    arg_spec: *mut c_void,
    arg_rel: *mut c_void,
    arg_member: i64,
    arg_key: i64,
    arg_empty: bool,
) -> Result<u32, SiftError> {
    let mut out_journal = 0u32;
    call_host(|eb| {
        let rel = arg_rel;
        let relid = unsafe { sift_cpg_rel_oid(rel.cast()) };
        let (m, k) = match unsafe { sc_attnames2(relid, arg_member as i16, arg_key as i16, eb) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let (js_plain, js_conc) = match (|| -> Result<_, SiftStatus> {
            Ok(
                (unsafe { jstmt_str(rel.cast(), m, k, false, eb) }?, unsafe {
                    jstmt_str(rel.cast(), m, k, true, eb)
                }?),
            )
        })() {
            Ok(v) => v,
            Err(s) => return s,
        };
        let js_plain_c = sift_pg_base::cstr::cstring_lossy(js_plain);
        let mut journal_name = ptr::null_mut();
        crate::try_status!(unsafe {
            ffi::sift_sc_journal_name(rel.cast(), m, k, &mut journal_name, eb)
        });
        let sv = unsafe { read_spec(arg_spec.cast(), 0) };
        let (kn, rname, name, ms) = unsafe {
            (
                cstr_lossy(sv.key_name),
                cstr_lossy(sift_cpg_rel_name(rel.cast())),
                cstr_lossy(journal_name),
                cstr_lossy(m),
            )
        };
        let ks = unsafe { cstr_lossy(k) };
        let (msg, det, hint) = if arg_empty {
            (
                format!(
                    "scope \"{kn}\": making the journal index \"{name}\" of \"{rname}\" ({ms}, {ks}) in the validation of this statement"
                ),
                format!(
                    "The writers of \"{rname}\" wait only until this transaction ends; the index is filled while they go on and is valid when the statement ends. The index goes with the last scope index that uses it."
                ),
                format!("To name it, place it or keep it, make it first: {js_conc}."),
            )
        } else {
            (
                format!(
                    "scope \"{kn}\": making the journal index \"{name}\" of \"{rname}\" ({ms}, {ks})"
                ),
                format!(
                    "The writers of \"{rname}\" wait until the build of this index ends, as for CREATE INDEX on it, for as long as it takes to read the relation. The index goes with the last scope index that uses it."
                ),
                format!(
                    "To build it without blocking the writers, name it, place it or keep it, make it first: {js_conc}."
                ),
            )
        };
        let (mc, dc, hc) = (
            sift_pg_base::cstr::cstring_lossy(msg),
            sift_pg_base::cstr::cstring_lossy(det),
            sift_pg_base::cstr::cstring_lossy(hint),
        );
        crate::try_status!(unsafe {
            sift_cpg_ereport_msg(NOTICE_ELEVEL, mc.as_ptr(), dc.as_ptr(), hc.as_ptr(), eb)
        });
        unsafe {
            ffi::sift_sc_create_journal(
                rel.cast(),
                m,
                k,
                js_plain_c.as_ptr(),
                journal_name,
                arg_empty,
                &mut out_journal,
                eb,
            )
        }
    })?;
    Ok(out_journal)
}
pub(super) unsafe fn journal_drop_one(arg_index: u64) -> Result<(), SiftError> {
    call_host(|eb| {
        let idx = arg_index as u32;
        let mut edge_heap = 0;
        let st = unsafe { ffi::sift_sc_index_heap(idx, true, &mut edge_heap, eb) };
        if st != SiftStatus::Ok || edge_heap == 0 {
            return st;
        }
        let heap = edge_heap;
        let mut used = false;
        let st = unsafe { ffi::sift_sc_journal_used(idx, &mut used, eb) };
        if st != SiftStatus::Ok || used {
            return st;
        }
        let mut got = false;
        let st =
            unsafe { sift_r3_lock_conditional_oid_try(heap, ACCESS_EXCLUSIVE_LOCK, &mut got, eb) };
        if st != SiftStatus::Ok || !got {
            return st;
        }
        let mut st = unsafe { ffi::sift_sc_index_heap(idx, true, &mut edge_heap, eb) };
        if st == SiftStatus::Ok {
            st = unsafe { ffi::sift_sc_journal_used(idx, &mut used, eb) };
        }
        sift_pg_base::try_status!(st);
        if edge_heap != heap || used {
            return unsafe { sift_r3_lock_unlock_oid_try(heap, ACCESS_EXCLUSIVE_LOCK, eb) };
        }
        unsafe { crate::ks::sift_ks_drop_relation(idx, eb) }
    })
}
pub(super) unsafe fn journal_rel_index_list(
    arg_rel: *mut sift_abi::HostRel,
) -> Result<(*mut u32, u64), SiftError> {
    let (mut lc_i1, mut lc_p1) = (0i64, ptr::null_mut());
    call_host(|eb| unsafe {
        access::sift_cm_index_oids(arg_rel.cast(), &mut lc_p1, &mut lc_i1, eb)
    })?;
    Ok((lc_p1.cast(), lc_i1 as u64))
}
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct JournalCandCheck {
    pub(super) loaded: bool,
    pub(super) predicate: *mut c_void,
    pub(super) index: *mut c_void,
    pub(super) valid: bool,
}
pub(super) unsafe fn journal_cand_check(
    arg_oid: u64,
    arg_btree: u64,
    attrs: (i64, i64),
    arg_pending: bool,
    pred_state: (bool, *mut c_void),
) -> Result<JournalCandCheck, SiftError> {
    let mut out = JournalCandCheck::default();
    call_host(|eb| {
        let (arg_member, arg_key) = attrs;
        let (arg_have_pred, arg_pred) = pred_state;
        let mut idx = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_cpg_index_open(arg_oid as u32, ACCESS_SHARE_LOCK, &mut idx, eb)
        });
        let info = unsafe { cm_rel_info(idx) };
        let mut ok = unsafe { sift_col_is_index(idx) }
            && info.ready_and_live
            && (info.valid || arg_pending)
            && unsafe { sift_pg_base::cstr::cstr_bytes(sift_col_options_row_key(idx)) == b"ctid" }
            && unsafe { *(info.keys) } == arg_member as i16;
        if ok {
            let mut ic_res: i64 = arg_key;
            let st = unsafe { access::sift_cm_index_column(idx.cast(), &mut ic_res, eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                return st;
            }
            ok = ic_res != 0;
        }
        if ok && !unsafe { crate::ks::sift_ks_binary_upgrade() } {
            let quar = unsafe { crate::host::agg::sift_index_quarantined(idx) };
            if quar {
                ok = false;
            } else {
                match unsafe { cm_peek_format(idx, eb) } {
                    Ok((st_k, maj, fl)) => {
                        ok = st_k == SIFT_FMT_KNOWN as u64
                            && maj == SIFT_FORMAT_MAJOR as u16
                            && (fl & u64::from(SIFT_META_QUARANTINED)) == 0;
                    }
                    Err(s) => {
                        unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                        return s;
                    }
                }
            }
        }
        out.predicate = arg_pred;
        out.loaded = arg_have_pred;
        if ok {
            if !arg_have_pred {
                let st = unsafe {
                    ffi::sift_sc_predicate(
                        arg_btree as u32,
                        core::ptr::from_mut(&mut out.predicate).cast(),
                        eb,
                    )
                };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                    return st;
                }
                out.loaded = true;
            }
            let st = unsafe { ffi::sift_sc_implied(idx, out.predicate.cast(), &mut ok, eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                return st;
            }
        }
        if !ok {
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
        }
        out.index = if ok { idx.cast() } else { ptr::null_mut() };
        out.valid = ok;
        SiftStatus::Ok
    })?;
    Ok(out)
}
pub(super) unsafe fn journal_cand_rank(
    arg_oid: u64,
    arg_open_index: *mut sift_abi::HostRel,
) -> Result<i64, SiftError> {
    let mut out_att = 0i64;
    call_host(|eb| {
        let (open_here, mut idx) = (arg_open_index.is_null(), arg_open_index);
        if open_here {
            crate::try_status!(unsafe {
                sift_cpg_index_open(arg_oid as u32, ACCESS_SHARE_LOCK, &mut idx, eb)
            });
        }
        let mut att = 0;
        let st = unsafe { ffi::sift_sc_tagatt(idx, &mut att, eb) };
        if open_here {
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
        }
        if st == SiftStatus::Ok {
            out_att = i64::from(att);
        }
        st
    })?;
    Ok(out_att)
}
pub(super) unsafe fn journal_close(arg_index: *mut sift_abi::HostRel) {
    // SAFETY: closes index relation opened by `journal_cand_check`.
    unsafe { sift_cpg_index_close(arg_index.cast(), ACCESS_SHARE_LOCK) };
}
pub(super) unsafe fn journal_alter_check(
    arg_index: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    call_host(|eb| unsafe {
        if crate::am::tramps::sift_col_track_ctid(arg_index.cast()) {
            return SiftStatus::Ok;
        }
        let users =
            match crate::scope::tramps::scope_users_vec(sift_cpg_rel_oid(arg_index.cast()), eb) {
                Ok(v) => v,
                Err(s) => return s,
            };
        let Some(&user) = users.first() else {
            return SiftStatus::Ok;
        };
        let (un, qun) = match (|| -> Result<(*mut c_char, *const c_char), SiftStatus> {
            let (mut un, mut qun) = (ptr::null_mut(), ptr::null());
            let st = sift_r3_lock_rel_name_try(user, &mut un, eb);
            st.into_result()?;
            let st = sift_r3_proj_quote_ident(un, &mut qun, eb);
            st.into_result()?;
            Ok((un, qun))
        })() {
            Ok(v) => v,
            Err(st) => return st,
        };
        let (iname, uns, quns) = (
            cstr_lossy(sift_cpg_rel_name(arg_index.cast())),
            cstr_lossy(un),
            cstr_lossy(qun),
        );
        let msg = sift_pg_base::cstr::cstring_lossy(format!(
            "index \"{iname}\" is the journal of a scope of index \"{uns}\""
        ));
        let hint = sift_pg_base::cstr::cstring_lossy(format!(
            "The journal keeps track_changes = 'ctid': a read of the scope index learns from it which pairs changed. DROP INDEX {quns} first to give the scope up."
        ));
        sift_r3_raise_err_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
    })
}
