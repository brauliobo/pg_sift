use super::host::{JournalRow, sift_f2s3_jrnl_heap_fetch_map_try, sift_f2s3_jrnl_tuple_map_hash_try};
use super::identity::resolve_identity;
use super::prims::{
    CConnKeys, CConnStamp, CJournalDirty, CJrnlRelMeta, SIFT_CONN_OK, SIFT_JID_OK, SIFT_KJ_ACT_DELETE,
    SIFT_KJ_ACT_INSERT, SIFT_KJ_ACT_UPDATE, SIFT_KJ_ADD, SIFT_KJ_CHG, SIFT_KJ_DOM_ENTITY, SIFT_KJ_DOM_MAPPING,
    SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_AFTER, SIFT_KJ_FL_BEFORE, SIFT_KJ_FL_COMPLETE, SIFT_KJ_INS, SIFT_KJ_MAP,
    SIFT_KJ_MAP_COV, SIFT_KJ_MULTI_SPEC, journal_attr_bit, sift_f2s3_jrnl_added_extract,
    sift_f2s3_jrnl_changed_attrs_try, sift_f2s3_jrnl_discover_specs_try, sift_f2s3_jrnl_ended_keys_try,
    sift_f2s3_jrnl_rel_meta_try, sift_f2s3_jrnl_visit, sift_jrnl_memo_begin, sift_jrnl_memo_valid,
};
use super::{hold_edit_impl, journal_on_impl, unaffected_impl, walk_edits_rust};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::guard::run_ffi;
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_wire::key_journal::dirty::{
    DirtyCollector, JournalMapSpec, MAP_SPECS_MAX, MapSpecMemo, MapSpecSet, capture_map_mode, classify_map_edit,
    make_kind, spec_key_mask,
};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_sys::pg::HeapTupleData;
sift_pg_base::pg_backend_local! {
    static MAP_SPEC_MEMO: RefCell<MapSpecMemo> = const { RefCell::new(MapSpecMemo::new()) };
}
unsafe fn tuple_map_hash(heap: &HostRel, tup: &HeapTupleData, spec: &JournalMapSpec) -> Result<(i64, bool), SiftError> {
    unsafe {
        sift_f2s3_jrnl_visit(18, 1);
        let (hash, _) = sift_f2s3_jrnl_tuple_map_hash_try(heap, JournalRow::Heap(tup), spec)?;
        Ok((hash.unwrap_or_default(), hash.is_some()))
    }
}
unsafe fn map_specs(heap: &HostRel, index_oid: u32) -> Result<MapSpecSet, SiftError> {
    unsafe {
        sift_f2s3_jrnl_visit(17, 1);
        let mut gen_val = 0u64;
        sift_pg_base::host_result!(sift_jrnl_memo_begin(true, &mut gen_val))?;
        let mut meta = CJrnlRelMeta::default();
        sift_pg_base::host_result!(sift_f2s3_jrnl_rel_meta_try(heap.as_ptr(), ptr::null_mut(), false, &mut meta))?;
        let heap_oid = meta.relid;
        if let Some(set) = MAP_SPEC_MEMO.with(|m| m.borrow().get(heap_oid, index_oid, gen_val)) {
            return Ok(set);
        }
        sift_f2s3_jrnl_visit(16, 1);
        let set = sift_f2s3_jrnl_discover_specs_try(heap, index_oid)?;
        let valid = sift_jrnl_memo_valid(true, gen_val);
        if valid {
            MAP_SPEC_MEMO.with(|m| m.borrow_mut().put(heap_oid, index_oid, gen_val, set));
        }
        Ok(set)
    }
}
unsafe fn capture_maps(
    heap: &HostRel,
    index_oid: u32,
    old: &HeapTupleData,
    repl: Option<&HeapTupleData>,
    attrs: u64,
) -> Result<(u32, u64, bool), SiftError> {
    unsafe {
        sift_f2s3_jrnl_visit(19, 1);
        let set = map_specs(heap, index_oid)?;
        let op = if repl.is_some() { SIFT_KJ_ACT_UPDATE } else { SIFT_KJ_ACT_DELETE };
        if set.overflow {
            hold_edit_impl(index_oid, 0, op, SIFT_KJ_DOM_MAPPING, 0, 0, 0, 0, 0, attrs)?;
            return Ok((0, 0, false));
        }
        if set.n == 0 {
            return Ok((0, 0, false));
        }
        for spec in set.as_slice() {
            let km = spec_key_mask(spec);
            let mode = capture_map_mode(true, repl.is_some(), attrs, km) as u8;
            let mut has_old = false;
            let mut has_new = false;
            let mut h_old = 0i64;
            let mut h_new = 0i64;
            if mode == 1 {
                (h_old, has_old) = tuple_map_hash(heap, old, spec)?;
                has_new = has_old;
                h_new = h_old;
            } else if mode == 2 {
                (h_old, has_old) = tuple_map_hash(heap, old, spec)?;
                if let Some(repl) = repl {
                    (h_new, has_new) = tuple_map_hash(heap, repl, spec)?;
                }
            }
            let (kind, eflags) = classify_map_edit(has_old, has_new, repl.is_some(), attrs, km, spec.sig);
            hold_edit_impl(
                index_oid,
                kind,
                op,
                SIFT_KJ_DOM_MAPPING,
                eflags,
                spec.spec64,
                if has_old { h_old } else { 0 },
                if has_new { h_new } else { 0 },
                0,
                attrs,
            )?;
        }
        let tag = if set.n == 1 { set.specs[0].sig } else { SIFT_KJ_MULTI_SPEC };
        let spec64 = if set.n == 1 { set.specs[0].spec64 } else { 0 };
        Ok((tag, spec64, true))
    }
}
pub(crate) unsafe fn journal_ended_inner(
    index_oid: u32,
    att: i16,
    heap: &HostRel,
    old: &HeapTupleData,
    replacement: Option<&HeapTupleData>,
) -> Result<(), SiftError> {
    unsafe {
        // The C takes mutable tuples, so it gets headers of its own.
        let (mut old_head, mut new_head) = (*old, replacement.copied());
        let old_arg = &raw mut old_head;
        let new_arg = new_head.as_mut().map_or(ptr::null_mut(), ptr::from_mut);
        let mut attrs = u64::MAX;
        if replacement.is_some() {
            sift_f2s3_jrnl_visit(2, 1);
            sift_pg_base::host_result!(sift_f2s3_jrnl_changed_attrs_try(heap.as_ptr(), old_arg, new_arg, &mut attrs))?;
        }
        let mut old_null = false;
        let mut old_ok = false;
        let mut old_k = 1i64;
        let mut new_null = false;
        let mut new_ok = false;
        let mut new_k = 0i64;
        let mut tid = 0u64;
        sift_pg_base::host_result!(sift_f2s3_jrnl_ended_keys_try(
            heap.as_ptr(),
            old_arg,
            new_arg,
            att,
            attrs,
            &mut old_null,
            &mut old_ok,
            &mut old_k,
            &mut new_null,
            &mut new_ok,
            &mut new_k,
            &mut tid
        ))?;
        let (tag, spec64, map_complete) = capture_maps(heap, index_oid, old, replacement, attrs)?;
        let op = if replacement.is_some() { SIFT_KJ_ACT_UPDATE } else { SIFT_KJ_ACT_DELETE };
        let complete_fl = if map_complete { SIFT_KJ_FL_COMPLETE } else { 0 };
        if old_null {
            hold_edit_impl(index_oid, SIFT_KJ_ADD, op, SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_BEFORE, 0, 1, 0, tid, attrs)?;
        } else if old_ok {
            let mut after = old_k;
            let mut eflags = SIFT_KJ_FL_BEFORE | complete_fl;
            if replacement.is_some() {
                if (attrs & journal_attr_bit(att)) != 0 {
                    if !new_null && new_ok {
                        after = new_k;
                        eflags |= SIFT_KJ_FL_AFTER;
                    } else if new_null {
                        hold_edit_impl(
                            index_oid,
                            SIFT_KJ_ADD,
                            op,
                            SIFT_KJ_DOM_UNKEYED,
                            SIFT_KJ_FL_AFTER,
                            0,
                            0,
                            1,
                            0,
                            attrs,
                        )?;
                    }
                } else {
                    eflags |= SIFT_KJ_FL_AFTER;
                }
            }
            hold_edit_impl(
                index_oid,
                make_kind(SIFT_KJ_CHG, tag),
                op,
                SIFT_KJ_DOM_ENTITY,
                eflags,
                spec64,
                old_k,
                if (eflags & SIFT_KJ_FL_AFTER) != 0 { after } else { 0 },
                tid,
                attrs,
            )?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_journal_added(
    index: *mut HostRel,
    heap: *mut HostRel,
    values: *const u64,
    isnull: *const bool,
    heap_tid: *const sift_abi::ffi::CItemPointerData,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                sift_f2s3_jrnl_visit(20, 1);
                let index = &*index;
                if !journal_on_impl(index)? {
                    return Ok(());
                }
                let mut meta = CJrnlRelMeta::default();
                sift_pg_base::host_result!(sift_f2s3_jrnl_rel_meta_try(
                    ptr::null_mut(),
                    index.as_ptr(),
                    false,
                    &mut meta
                ))?;
                let index_oid = meta.relid;
                let heap = &*heap;
                let id = resolve_identity(heap, index, 0, true)?;
                let key_att = if id.status == SIFT_JID_OK { id.attnum } else { 0 };
                let mut has_key = false;
                let mut k = 0i64;
                let mut tid = 0u64;
                sift_f2s3_jrnl_added_extract(
                    heap.as_ptr(),
                    index.as_ptr(),
                    values.cast(),
                    isnull,
                    heap_tid.cast(),
                    key_att,
                    &mut has_key,
                    &mut k,
                    &mut tid,
                );
                let set = map_specs(heap, index_oid)?;
                let mut tag = 0u32;
                let mut spec64 = 0u64;
                let mut map_complete = false;
                if set.overflow {
                    hold_edit_impl(index_oid, 0, SIFT_KJ_ACT_INSERT, SIFT_KJ_DOM_MAPPING, 0, 0, 0, 0, tid, u64::MAX)?;
                } else if set.n > 0 {
                    let mut fetched = false;
                    let mut fetch_ok = false;
                    let mut hashes = [None; MAP_SPECS_MAX];
                    let columns = index.column_count();
                    let row = JournalRow::Index(
                        index,
                        sift_pg_base::guard::opt_slice(values.cast(), columns),
                        sift_pg_base::guard::opt_slice(isnull, columns),
                    );
                    let mut all_ok = true;
                    for i in 0..set.n {
                        let spec = &set.specs[i];
                        sift_f2s3_jrnl_visit(18, 1);
                        let (mut hash, covered) = sift_f2s3_jrnl_tuple_map_hash_try(heap, row, spec)?;
                        if !covered {
                            if !fetched {
                                fetch_ok = sift_f2s3_jrnl_heap_fetch_map_try(
                                    heap,
                                    &*heap_tid,
                                    &set.as_slice()[i..],
                                    &mut hashes[i..set.n],
                                )?;
                                fetched = true;
                            }
                            if !fetch_ok {
                                hold_edit_impl(
                                    index_oid,
                                    0,
                                    SIFT_KJ_ACT_INSERT,
                                    SIFT_KJ_DOM_MAPPING,
                                    0,
                                    0,
                                    0,
                                    0,
                                    tid,
                                    u64::MAX,
                                )?;
                                all_ok = false;
                                break;
                            }
                            sift_f2s3_jrnl_visit(18, 1);
                            hash = hashes[i];
                        }
                        let has_map = hash.is_some();
                        let h = hash.unwrap_or_default();
                        let eflags = SIFT_KJ_FL_COMPLETE | if has_map { SIFT_KJ_FL_AFTER } else { 0 };
                        let kind = make_kind(if has_map { SIFT_KJ_MAP } else { SIFT_KJ_MAP_COV }, spec.sig);
                        hold_edit_impl(
                            index_oid,
                            kind,
                            SIFT_KJ_ACT_INSERT,
                            SIFT_KJ_DOM_MAPPING,
                            eflags,
                            spec.spec64,
                            0,
                            if has_map { h } else { 0 },
                            tid,
                            u64::MAX,
                        )?;
                    }
                    if all_ok {
                        tag = if set.n == 1 { set.specs[0].sig } else { SIFT_KJ_MULTI_SPEC };
                        spec64 = if set.n == 1 { set.specs[0].spec64 } else { 0 };
                        map_complete = true;
                    }
                }
                if has_key {
                    hold_edit_impl(
                        index_oid,
                        make_kind(SIFT_KJ_INS, tag),
                        SIFT_KJ_ACT_INSERT,
                        SIFT_KJ_DOM_ENTITY,
                        SIFT_KJ_FL_AFTER | if map_complete { SIFT_KJ_FL_COMPLETE } else { 0 },
                        spec64,
                        0,
                        k,
                        tid,
                        u64::MAX,
                    )?;
                } else {
                    hold_edit_impl(
                        index_oid,
                        SIFT_KJ_ADD,
                        SIFT_KJ_ACT_INSERT,
                        SIFT_KJ_DOM_UNKEYED,
                        SIFT_KJ_FL_AFTER,
                        0,
                        0,
                        1,
                        tid,
                        u64::MAX,
                    )?;
                }
                Ok(())
            })
        });
    }
}
pub unsafe fn sift_f2_journal_dirty(
    heap: &HostRel,
    index: &HostRel,
    stamp: &CConnStamp,
    snap: &sift_abi::HostSnap,
    attrs: u64,
    spec_sig: u32,
    spec64: u64,
    out: &mut CJournalDirty,
) -> c_int {
    unsafe {
        *out = CJournalDirty::default();
        pg_rs_call_out(index.as_ptr(), SIFT_CONN_OK, |why_out, eb| {
            run_ffi(eb, || {
                if unaffected_impl(heap, index, stamp, snap, attrs)? {
                    out.ok = true;
                    out.unchanged = true;
                    out.map_exact = true;
                    *why_out = SIFT_CONN_OK;
                    return Ok(());
                }
                let mut col = DirtyCollector::new(spec_sig, spec64);
                let why = walk_edits_rust(heap, index, stamp, snap, |edit| {
                    sift_f2s3_jrnl_visit(21, 1);
                    col.push_edit(edit);
                    Ok(())
                })?;
                if why != SIFT_CONN_OK {
                    *why_out = why;
                    return Ok(());
                }
                sift_f2s3_jrnl_visit(22, 1);
                if spec_sig != 0 || spec64 != 0 {
                    sift_f2s3_jrnl_visit(23, 1);
                }
                let res = col.finish();
                let kv = if res.keys.is_empty() {
                    ptr::null_mut()
                } else {
                    sift_pg_base::pg::mem::alloc_slice_current(&res.keys)?
                };
                let mv = if res.maps.is_empty() {
                    ptr::null_mut()
                } else {
                    sift_pg_base::pg::mem::alloc_slice_current(&res.maps)?
                };
                out.ok = true;
                out.has_unkeyed_add = res.has_unkeyed_add;
                out.map_exact = res.map_exact;
                out.unchanged = res.unchanged;
                out.keys = CConnKeys {
                    keys: kv,
                    n: res.keys.len() as u32,
                    cap: res.keys.len() as u32,
                    ..CConnKeys::default()
                };
                out.map_hashes = CConnKeys {
                    keys: mv,
                    n: res.maps.len() as u32,
                    cap: res.maps.len() as u32,
                    ..CConnKeys::default()
                };
                *why_out = SIFT_CONN_OK;
                Ok(())
            })
        })
    }
}
