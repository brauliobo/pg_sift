use super::host::{
    JournalRow, jrnl_added_extract, jrnl_ended_keys, sift_f2s3_jrnl_heap_fetch_map_try,
    sift_f2s3_jrnl_tuple_map_hash_try,
};
use super::identity::resolve_identity;
use super::prims::{
    CConnKeys, CConnStamp, CJournalDirty, SIFT_CONN_OK, SIFT_JID_OK, SIFT_KJ_ACT_DELETE, SIFT_KJ_ACT_INSERT,
    SIFT_KJ_ACT_UPDATE, SIFT_KJ_ADD, SIFT_KJ_CHG, SIFT_KJ_DOM_ENTITY, SIFT_KJ_DOM_MAPPING, SIFT_KJ_DOM_UNKEYED,
    SIFT_KJ_FL_AFTER, SIFT_KJ_FL_BEFORE, SIFT_KJ_FL_COMPLETE, SIFT_KJ_INS, SIFT_KJ_MAP, SIFT_KJ_MAP_COV,
    SIFT_KJ_MULTI_SPEC, journal_attr_bit, jrnl_changed_attrs, jrnl_memo_begin, jrnl_memo_valid, jrnl_rel_meta,
    jrnl_visit, sift_f2s3_jrnl_discover_specs_try,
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
fn tuple_map_hash(heap: &HostRel, tup: &HeapTupleData, spec: &JournalMapSpec) -> Result<(i64, bool), SiftError> {
    jrnl_visit(18, 1);
    let (hash, _) = sift_f2s3_jrnl_tuple_map_hash_try(heap, JournalRow::heap(tup), spec)?;
    Ok((hash.unwrap_or_default(), hash.is_some()))
}
fn map_specs(heap: &HostRel, index_oid: u32) -> Result<MapSpecSet, SiftError> {
    jrnl_visit(17, 1);
    let gen_val = jrnl_memo_begin(true)?;
    let meta = jrnl_rel_meta(Some(heap), None, false)?;
    let heap_oid = meta.relid;
    if let Some(set) = MAP_SPEC_MEMO.with(|m| m.borrow().get(heap_oid, index_oid, gen_val)) {
        return Ok(set);
    }
    jrnl_visit(16, 1);
    let set = sift_f2s3_jrnl_discover_specs_try(heap, index_oid)?;
    if jrnl_memo_valid(true, gen_val) {
        MAP_SPEC_MEMO.with(|m| m.borrow_mut().put(heap_oid, index_oid, gen_val, set));
    }
    Ok(set)
}
fn capture_maps(
    heap: &HostRel,
    index_oid: u32,
    old: &HeapTupleData,
    repl: Option<&HeapTupleData>,
    attrs: u64,
) -> Result<(u32, u64, bool), SiftError> {
    jrnl_visit(19, 1);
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
pub(crate) fn journal_ended_inner(
    index_oid: u32,
    att: i16,
    heap: &HostRel,
    old: &HeapTupleData,
    replacement: Option<&HeapTupleData>,
) -> Result<(), SiftError> {
    let attrs = if let Some(repl) = replacement {
        jrnl_visit(2, 1);
        jrnl_changed_attrs(heap, old, repl)?
    } else {
        u64::MAX
    };
    let ended = jrnl_ended_keys(heap, old, replacement, att, attrs)?;
    let (tag, spec64, map_complete) = capture_maps(heap, index_oid, old, replacement, attrs)?;
    let op = if replacement.is_some() { SIFT_KJ_ACT_UPDATE } else { SIFT_KJ_ACT_DELETE };
    let complete_fl = if map_complete { SIFT_KJ_FL_COMPLETE } else { 0 };
    if ended.old_null {
        hold_edit_impl(index_oid, SIFT_KJ_ADD, op, SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_BEFORE, 0, 1, 0, ended.tid, attrs)?;
    } else if ended.old_ok {
        let mut after = ended.old_k;
        let mut eflags = SIFT_KJ_FL_BEFORE | complete_fl;
        if replacement.is_some() {
            if (attrs & journal_attr_bit(att)) != 0 {
                if !ended.new_null && ended.new_ok {
                    after = ended.new_k;
                    eflags |= SIFT_KJ_FL_AFTER;
                } else if ended.new_null {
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
            ended.old_k,
            if (eflags & SIFT_KJ_FL_AFTER) != 0 { after } else { 0 },
            ended.tid,
            attrs,
        )?;
    }
    Ok(())
}
fn journal_added_inner(
    index: &HostRel,
    heap: &HostRel,
    row: JournalRow<'_>,
    heap_tid: &sift_abi::ffi::CItemPointerData,
) -> Result<(), SiftError> {
    jrnl_visit(20, 1);
    if !journal_on_impl(index)? {
        return Ok(());
    }
    let meta = jrnl_rel_meta(None, Some(index), false)?;
    let index_oid = meta.relid;
    let id = resolve_identity(heap, index, 0, true)?;
    let key_att = if id.status == SIFT_JID_OK { id.attnum } else { 0 };
    let (has_key, k, tid) = jrnl_added_extract(heap, row, heap_tid, key_att);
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
        let mut all_ok = true;
        for i in 0..set.n {
            let spec = &set.specs[i];
            jrnl_visit(18, 1);
            let (mut hash, covered) = sift_f2s3_jrnl_tuple_map_hash_try(heap, row, spec)?;
            if !covered {
                if !fetched {
                    fetch_ok =
                        sift_f2s3_jrnl_heap_fetch_map_try(heap, heap_tid, &set.as_slice()[i..], &mut hashes[i..set.n])?;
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
                jrnl_visit(18, 1);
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
                let index = &*index;
                let columns = index.column_count();
                let row = JournalRow::index(
                    index,
                    sift_pg_base::guard::opt_slice(values.cast(), columns),
                    sift_pg_base::guard::opt_slice(isnull, columns),
                )?;
                journal_added_inner(index, &*heap, row, &*heap_tid)
            })
        });
    }
}
pub fn sift_f2_journal_dirty(
    heap: &HostRel,
    index: &HostRel,
    stamp: &CConnStamp,
    snap: &sift_abi::HostSnap,
    attrs: u64,
    spec_sig: u32,
    spec64: u64,
    out: &mut CJournalDirty,
) -> c_int {
    *out = CJournalDirty::default();
    unsafe {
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
                    jrnl_visit(21, 1);
                    col.push_edit(edit);
                    Ok(())
                })?;
                if why != SIFT_CONN_OK {
                    *why_out = why;
                    return Ok(());
                }
                jrnl_visit(22, 1);
                if spec_sig != 0 || spec64 != 0 {
                    jrnl_visit(23, 1);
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
