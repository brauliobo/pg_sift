use super::decl::{spec_at, specs_count};
use super::ffi;
use crate::am::index_options::CSiftColRel;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED, cm_peek_format, cm_rel_info,
    sift_cpg_table_close, sift_cpg_table_open, sift_r3_lock_conditional_oid_try, sift_r3_lock_rel_name_try,
    sift_r3_lock_unlock_oid_try, sift_r3_proj_quote_ident, sift_r3_raise_err_try,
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
    ACCESS_EXCLUSIVE_LOCK, NOTICE_ELEVEL, SHARE_ROW_EXCLUSIVE_LOCK, SIFT_SEG_SCOPE, cstr_lossy, jstmt_str,
    resolve_tagatt_rs, sc_attnames2,
};
use crate::scope::make::sift_rs_scope_hop_journal;
use crate::scope::tramps::sift_scope_fact_oid;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use std::format;
pub(super) unsafe fn specs_info(idx: &sift_abi::HostRel, sc_i: i64) -> Result<(i64, i64, bool, u64), SiftError> {
    unsafe {
        let n = i64::from(specs_count(idx)?);
        let (mut out_paths, mut out_joined, mut out_fact) = (0i64, false, 0u64);
        for i in 0..n {
            let sv = read_spec(spec_at(idx, i as i32)?, 0);
            if sv.has_joined {
                out_joined = true;
            }
            if i == sc_i {
                out_paths = if sv.has_joined { 3 } else { 1 };
                out_fact = sift_scope_fact_oid(idx.as_ptr().cast()) as u64;
            }
        }
        Ok((n, out_paths, out_joined, out_fact))
    }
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
    heap: &sift_abi::HostRel,
    idx: &sift_abi::HostRel,
    arg_scope: i64,
    arg_hop: i64,
) -> Result<ResolvedHop, SiftError> {
    // SAFETY: path resolution uses this declaration before looking up any other scope.
    let spec = unsafe { spec_at(idx, arg_scope as i32) }?;
    let j = arg_hop as c_int;
    // SAFETY: caller passes valid heap, index, and spec pointers.
    let (rel, a, b, bt) = unsafe { sift_rs_scope_path_index(heap, idx, spec, j) }?;
    let jrnl = if bt != 0 {
        // SAFETY: `rel` is a valid opened relation.
        unsafe { sift_rs_scope_hop_journal(&*rel, j, a, b, bt) }?
    } else {
        0u32
    };
    Ok(ResolvedHop { relation: rel.cast(), btree: bt as u64, journal: jrnl as u64, member: a as i64, key: b as i64 })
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
    arg_km: *mut sift_abi::handles::SiftKeyMap,
    arg_count: u64,
) -> Result<*mut c_void, SiftError> {
    host_out(ptr::null_mut(), |out, eb| unsafe {
        if arg_hop == 2 {
            ffi::sift_sc_lazy_tags(arg_att as i16, arg_keys, ptr::from_mut(out).cast(), eb)
        } else {
            ffi::sift_sc_tags(arg_att as i16, arg_keys.cast(), arg_count as u32, arg_km, ptr::from_mut(out).cast(), eb)
        }
    })
}
pub(super) unsafe fn tags_via_added(arg_tags: *mut SiftConnTagsC, out_added: &mut bool) {
    let vt = arg_tags.cast::<SiftConnTagsC>();
    *out_added = !vt.is_null() && unsafe { (*vt).fill.is_none() && !(*vt).all && !(*vt).saw_untagged };
}
pub(super) unsafe fn stale_open(
    idx: &sift_abi::HostRel,
) -> Result<(i64, *mut sift_abi::HostRel, *mut sift_abi::HostSnap), SiftError> {
    unsafe {
        if !sift_col_is_index(idx.as_ptr()) {
            return Ok((0, ptr::null_mut(), ptr::null_mut()));
        }
        let info = cm_rel_info(idx.as_ptr());
        let mut rel_p = info.cache;
        if rel_p.is_null() {
            rel_p = host_out(ptr::null_mut(), |o, eb| sift_rs_col_build_rel(idx.as_ptr(), info.index_context, o, eb))?;
            access::sift_cm_set_cache(idx.as_ptr().cast(), rel_p);
        }
        let nscope = (*(rel_p.cast::<CSiftColRel>())).nscope;
        if nscope == 0 {
            return Ok((0, ptr::null_mut(), ptr::null_mut()));
        }
        let heap = host_out(ptr::null_mut(), |o, eb| sift_cpg_table_open(info.heap_oid, ACCESS_SHARE_LOCK, o, eb))?;
        match host_out(ptr::null_mut(), |o, eb| ffi::sift_sc_snapshot(o, eb)) {
            Ok(snap) => Ok((nscope as i64, heap, snap)),
            Err(e) => {
                sift_cpg_table_close(heap, NO_LOCK);
                Err(e)
            }
        }
    }
}
pub(super) unsafe fn stale_close(arg_heap: &sift_abi::HostRel, arg_snap: &sift_abi::HostSnap) {
    // SAFETY: closes heap and releases snapshot opened by `stale_open`.
    unsafe {
        sift_cpg_table_close(arg_heap.as_ptr().cast(), NO_LOCK);
        ffi::sift_sc_release_snapshot(arg_snap.as_ptr());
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
pub(super) unsafe fn dir_summary(idx: &sift_abi::HostRel, arg_count: i64, mask: u64) -> Result<DirSummary, SiftError> {
    unsafe {
        let nsc = arg_count as i32;
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut());
        host_result!(sift_cpg_dir_read(idx.as_ptr().cast(), &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta,))?;
        let res = (|| -> Result<DirSummary, SiftError> {
            let seg_slice = sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize);
            let (mut paid, mut rows, mut entries, mut ecol, mut stored) = (0u64, 0u64, 0u64, 0.0f64, false);
            for s in seg_slice {
                if s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_SCOPE) == 0 {
                    rows += s.ndocs;
                    stored = true;
                }
            }
            for i in 0..nsc {
                if ((mask >> i) & 1) != 0 {
                    paid += host_out(0u64, |o, eb| ffi::sift_sc_paid(idx.as_ptr().cast(), meta.cast(), i, o, eb))?;
                }
                let kept = f64::from(host_out(0i32, |o, eb| ffi::sift_sc_kept(idx.as_ptr().cast(), i, o, eb))?);
                for s in seg_slice {
                    if (s.flags & SIFT_SEG_SCOPE) != 0 && ((s.flags >> 8) & 0xff) as i32 == i {
                        entries += s.ndocs;
                        ecol += s.ndocs as f64 * kept;
                    }
                }
            }
            Ok(DirSummary { paid, rows, entries, columns: ecol, stored })
        })();
        sift_cpg_dir_free(snap.cast());
        res
    }
}
pub(super) fn scope_floor_get(
    arg_index: &sift_abi::HostRel,
    scope: i32,
) -> Result<super::journal::ScopeStamps, SiftError> {
    unsafe {
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut());
        host_result!(sift_cpg_dir_read(
            arg_index.as_ptr().cast(),
            &mut snap,
            &mut segs,
            &mut nsegs,
            &mut ver,
            &mut meta,
        ))?;
        let mut stamps = super::journal::ScopeStamps::default();
        ffi::sift_sc_floor(meta.cast(), scope, stamps.as_mut_ptr().cast());
        sift_cpg_dir_free(snap.cast());
        Ok(stamps)
    }
}
pub(super) unsafe fn tagatt(
    arg_owner: u64,
    arg_heap: *mut sift_abi::HostRel,
    arg_index: *mut sift_abi::HostRel,
) -> Result<i64, SiftError> {
    Ok(unsafe {
        resolve_tagatt_rs(
            arg_owner as u32,
            &*arg_heap.cast::<sift_abi::HostRel>(),
            &*arg_index.cast::<sift_abi::HostRel>(),
        )
    }? as i64)
}
pub(super) fn memo_hit() {
    crate::settings::SIFT_CATALOG_MEMO_HITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}
pub(super) unsafe fn step_err(arg_steps: i64) -> Result<(), SiftError> {
    let msg = sift_pg_base::cstr::cstring_lossy(format!("injected error before open {arg_steps} of the journals"));
    let hint = c"Raised by sift._test_scope_journals_open, which asks for it.";
    unsafe { host_result!(sift_r3_raise_err_try(11, msg.as_ptr(), ptr::null(), hint.as_ptr())) }
}
pub(super) fn refresh_price(arg_rows: u64, arg_entries: u64, arg_columns: f64, out_price: &mut f64) {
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
    unsafe { host_result!(access::sift_cm_index_flags(arg_index as u32, 0, &mut flags))? };
    Ok(flags.pair)
}
pub(super) unsafe fn journal_make_lock_check(
    kn: &str,
    rel: &sift_abi::HostRel,
    arg_member: i64,
    arg_key: i64,
) -> Result<(), SiftError> {
    unsafe {
        let relid = rel.oid();
        let (m, k) = sc_attnames2(relid, arg_member as i16, arg_key as i16)?;
        let owner = host_out(false, |o, eb| ffi::sift_sc_owner(relid, o, eb))?;
        if !owner {
            let js = jstmt_str(rel, m, k, false)?;
            let rname = rel.name();
            let msg = sift_pg_base::cstr::cstring_lossy(format!(
                "scope \"{kn}\": \"{rname}\" has no sift_col index that journals its changes, and this role cannot make one: it does not own the table"
            ));
            let hint = sift_pg_base::cstr::cstring_lossy(format!("The owner of the table makes it: {js}."));
            return host_result!(sift_r3_raise_err_try(17, msg.as_ptr(), ptr::null(), hint.as_ptr(),));
        }
        host_result!(sift_rs_col_drain_writers(relid, SHARE_ROW_EXCLUSIVE_LOCK))?;
        host_result!(access::sift_cm_lock_oid(relid as u64, SHARE_ROW_EXCLUSIVE_LOCK as i64,))?;
        #[cfg(feature = "testing")]
        host_result!(ffi::sift_sc_wait_lock())?;
        Ok(())
    }
}
pub(super) unsafe fn journal_make_build_and_finish(
    kn: &str,
    rel: &sift_abi::HostRel,
    arg_member: i64,
    arg_key: i64,
    arg_empty: bool,
) -> Result<u32, SiftError> {
    unsafe {
        let relid = rel.oid();
        let (m, k) = sc_attnames2(relid, arg_member as i16, arg_key as i16)?;
        let js_plain = jstmt_str(rel, m, k, false)?;
        let js_conc = jstmt_str(rel, m, k, true)?;
        let js_plain_c = sift_pg_base::cstr::cstring_lossy(js_plain);
        let journal_name =
            host_out(ptr::null_mut(), |o, eb| ffi::sift_sc_journal_name(rel.as_ptr().cast(), m, k, o, eb))?;
        let (rname, name, ms, ks) = (rel.name(), cstr_lossy(journal_name), cstr_lossy(m), cstr_lossy(k));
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
                format!("scope \"{kn}\": making the journal index \"{name}\" of \"{rname}\" ({ms}, {ks})"),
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
        host_result!(sift_cpg_ereport_msg(NOTICE_ELEVEL, mc.as_ptr(), dc.as_ptr(), hc.as_ptr(),))?;
        host_out(0u32, |o, eb| {
            ffi::sift_sc_create_journal(rel.as_ptr().cast(), m, k, js_plain_c.as_ptr(), journal_name, arg_empty, o, eb)
        })
    }
}
pub(super) unsafe fn journal_drop_one(arg_index: u64) -> Result<(), SiftError> {
    unsafe {
        let idx = arg_index as u32;
        let heap = ffi::sift_sc_index_heap(idx, true)?;
        if heap == 0 || host_out(false, |o, eb| ffi::sift_sc_journal_used(idx, o, eb))? {
            return Ok(());
        }
        if !host_out(false, |o, eb| sift_r3_lock_conditional_oid_try(heap, ACCESS_EXCLUSIVE_LOCK, o, eb))? {
            return Ok(());
        }
        let edge_heap = ffi::sift_sc_index_heap(idx, true)?;
        let used = host_out(false, |o, eb| ffi::sift_sc_journal_used(idx, o, eb))?;
        if edge_heap != heap || used {
            return sift_r3_lock_unlock_oid_try(heap, ACCESS_EXCLUSIVE_LOCK);
        }
        host_result!(crate::ks::sift_ks_drop_relation(idx))
    }
}
pub(super) fn journal_candidate(
    index: &sift_pg_base::pg::IndexRel,
    member: i16,
    key: i16,
    pending: bool,
) -> Result<bool, SiftError> {
    let idx = index.as_ptr();
    unsafe {
        let info = cm_rel_info(idx);
        if !sift_col_is_index(idx)
            || !info.ready_and_live
            || !(info.valid || pending)
            || sift_pg_base::cstr::cstr_bytes(sift_col_options_row_key(idx)) != b"ctid"
            || index.index_attno(0) != Some(member)
        {
            return Ok(false);
        }
        let mut column = i64::from(key);
        host_result!(access::sift_cm_index_column(idx.cast(), &mut column))?;
        if column == 0 {
            return Ok(false);
        }
        if crate::ks::sift_ks_binary_upgrade() {
            return Ok(true);
        }
        if crate::host::agg::sift_index_quarantined(idx) {
            return Ok(false);
        }
        let (status, major, flags) = cm_peek_format(index)?;
        Ok(status == SIFT_FMT_KNOWN as u64
            && major == SIFT_FORMAT_MAJOR as u16
            && flags & u64::from(SIFT_META_QUARANTINED) == 0)
    }
}
pub(super) unsafe fn journal_alter_check(arg_index: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe {
        if crate::am::tramps::sift_col_track_ctid(arg_index.as_ptr().cast()) {
            return Ok(());
        }
        let users = crate::scope::tramps::scope_users_vec(arg_index.oid())?;
        let Some(&user) = users.first() else {
            return Ok(());
        };
        let un = sift_r3_lock_rel_name_try(user)?;
        let qun = sift_r3_proj_quote_ident(un)?;
        let (iname, uns, quns) = (arg_index.name(), cstr_lossy(un), cstr_lossy(qun));
        crate::common::raise_err_with_hint(
            2,
            &format!("index \"{iname}\" is the journal of a scope of index \"{uns}\""),
            &format!(
                "The journal keeps track_changes = 'ctid': a read of the scope index learns from it which pairs changed. DROP INDEX {quns} first to give the scope up."
            ),
        )
    }
}
