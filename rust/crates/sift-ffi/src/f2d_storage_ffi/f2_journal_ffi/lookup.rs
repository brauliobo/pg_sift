//! Format 2 key journal lookup-map capture and dirty-set extraction
//! (replaces `src/host_pg/f2_journal_pg_lookup.c` and `flip3_f2_storage/journal_lookup_ffi.rs`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::key_journal::dirty::{
    DirtyCollector, JournalMapSpec, MAP_SPECS_MAX, MapSpecMemo, MapSpecSet, capture_map_mode,
    classify_map_edit, spec_key_mask,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::{copy_slice_to_pg, pg_rs_call, pg_rs_call_out};

use super::identity::resolve_identity;
use super::prims::{
    CConnKeys, CConnStamp, CJournalDirty, CJrnlRelMeta, SIFT_CONN_OK, SIFT_JID_OK, SIFT_KJ_ADD,
    SIFT_KJ_CHG, SIFT_KJ_DOM_ENTITY, SIFT_KJ_DOM_MAPPING, SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_AFTER,
    SIFT_KJ_FL_BEFORE, SIFT_KJ_FL_COMPLETE, SIFT_KJ_INS, SIFT_KJ_MAP, SIFT_KJ_MAP_COV,
    SIFT_KJ_MULTI_SPEC, SIFT_KJ_OP_DELETE, SIFT_KJ_OP_INSERT, SIFT_KJ_OP_UPDATE, journal_attr_bit,
    kj_make_kind, sift_f2s3_jrnl_added_extract_try, sift_f2s3_jrnl_catmemo_try,
    sift_f2s3_jrnl_changed_attrs_try, sift_f2s3_jrnl_discover_specs_try,
    sift_f2s3_jrnl_ended_keys_try, sift_f2s3_jrnl_heap_fetch_map_try, sift_f2s3_jrnl_rel_meta_try,
    sift_f2s3_jrnl_tuple_map_hash_try, sift_f2s3_jrnl_visit,
};
use super::{hold_edit_impl, journal_on_impl, unaffected_impl, walk_edits_rust};

thread_local! {
    static MAP_SPEC_MEMO: RefCell<MapSpecMemo> = const { RefCell::new(MapSpecMemo::new()) };
}

unsafe fn tuple_map_hash(
    heap: *mut c_void,
    tup: *mut c_void,
    spec: *const JournalMapSpec,
) -> Result<(i64, bool), SiftError> {
    unsafe { sift_f2s3_jrnl_visit(18, 1) };
    let mut h = 0i64;
    let mut has = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_jrnl_tuple_map_hash_try(
            heap,
            ptr::null_mut(),
            tup,
            ptr::null(),
            ptr::null(),
            spec,
            ptr::null_mut(),
            &mut h,
            &mut has,
            &mut eb,
        )
    };
    check_eb(st, &eb)?;
    Ok((h, has))
}

unsafe fn map_specs(heap: *mut c_void, index_oid: u32) -> Result<MapSpecSet, SiftError> {
    unsafe { sift_f2s3_jrnl_visit(17, 1) };
    let mut eb = SiftErrBuf::zeroed();
    let mut gen_val = 0u64;
    let mut ok = false;
    check_eb(
        unsafe { sift_f2s3_jrnl_catmemo_try(1, false, 0, &mut gen_val, &mut ok, &mut eb) },
        &eb,
    )?;
    let mut meta = CJrnlRelMeta::default();
    check_eb(
        unsafe { sift_f2s3_jrnl_rel_meta_try(heap, ptr::null_mut(), false, &mut meta, &mut eb) },
        &eb,
    )?;
    let heap_oid = meta.relid;
    if let Some(set) = MAP_SPEC_MEMO.with(|m| m.borrow().get(heap_oid, index_oid, gen_val)) {
        return Ok(set);
    }

    // SAFETY: testing phase counter (`discover_specs_visits`).
    unsafe { sift_f2s3_jrnl_visit(16, 1) };
    let mut lk = [0i16; 64];
    let mut k0 = [0i16; 64];
    let mut k1 = [0i16; 64];
    let mut sig = [0u32; 64];
    let mut n_raw: c_int = 0;
    let mut ovf_raw = false;
    let st = unsafe {
        sift_f2s3_jrnl_discover_specs_try(
            heap,
            index_oid,
            lk.as_mut_ptr(),
            k0.as_mut_ptr(),
            k1.as_mut_ptr(),
            sig.as_mut_ptr(),
            64,
            &mut n_raw,
            &mut ovf_raw,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut set = MapSpecSet {
        specs: [JournalMapSpec::default(); MAP_SPECS_MAX],
        n: 0,
        overflow: ovf_raw,
    };
    let nr = usize::try_from(n_raw).unwrap_or(0).min(64);
    for i in 0..nr {
        // SAFETY: testing phase counter (`add_spec_visits`).
        unsafe { sift_f2s3_jrnl_visit(15, 1) };
        set.add(lk[i], k0[i], k1[i], sig[i]);
    }

    let mut valid = false;
    let st =
        unsafe { sift_f2s3_jrnl_catmemo_try(1, true, gen_val, &mut gen_val, &mut valid, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if valid {
        MAP_SPEC_MEMO.with(|m| m.borrow_mut().put(heap_oid, index_oid, gen_val, set));
    }
    Ok(set)
}

unsafe fn capture_maps(
    heap: *mut c_void,
    index_oid: u32,
    old: *mut c_void,
    repl: *mut c_void,
    attrs: u64,
) -> Result<(u32, u64, bool), SiftError> {
    // SAFETY: testing phase counter (`journal_capture_maps_visits`).
    unsafe { sift_f2s3_jrnl_visit(19, 1) };
    let set = unsafe { map_specs(heap, index_oid)? };
    let op = if !repl.is_null() {
        SIFT_KJ_OP_UPDATE
    } else {
        SIFT_KJ_OP_DELETE
    };
    if set.overflow {
        unsafe {
            hold_edit_impl(index_oid, 0, op, SIFT_KJ_DOM_MAPPING, 0, 0, 0, 0, 0, attrs)?;
        }
        return Ok((0, 0, false));
    }
    if set.n == 0 {
        return Ok((0, 0, false));
    }
    let _eb = SiftErrBuf::zeroed();
    for spec in set.as_slice() {
        let km = spec_key_mask(spec);
        let mode = capture_map_mode(!old.is_null(), !repl.is_null(), attrs, km) as u8;
        let mut has_old = false;
        let mut has_new = false;
        let mut h_old = 0i64;
        let mut h_new = 0i64;
        if mode == 1 {
            (h_old, has_old) = unsafe { tuple_map_hash(heap, old, spec)? };
            has_new = has_old;
            h_new = h_old;
        } else if mode == 2 {
            if !old.is_null() {
                (h_old, has_old) = unsafe { tuple_map_hash(heap, old, spec)? };
            }
            if !repl.is_null() {
                (h_new, has_new) = unsafe { tuple_map_hash(heap, repl, spec)? };
            }
        }
        let (kind, eflags) =
            classify_map_edit(has_old, has_new, !repl.is_null(), attrs, km, spec.sig);
        unsafe {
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
    }
    let tag = if set.n == 1 {
        set.specs[0].sig
    } else {
        SIFT_KJ_MULTI_SPEC
    };
    let spec64 = if set.n == 1 { set.specs[0].spec64 } else { 0 };
    Ok((tag, spec64, true))
}

/// # Safety
/// `heap` and `old` must be valid; `replacement` may be null.
pub(crate) unsafe fn journal_ended_inner(
    index_oid: u32,
    att: i16,
    heap: *mut c_void,
    old: *mut c_void,
    replacement: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut ceb = SiftErrBuf::zeroed();
        let mut attrs = u64::MAX;
        if !replacement.is_null() {
            sift_f2s3_jrnl_visit(2, 1);
            // Read `heap->rd_att` via `ended_keys`? Better: pass heap via a quick attr check!
            // Wait: `sift_f2s3_jrnl_changed_attrs_try` takes `TupleDesc`, let's fetch `changed_attrs` cleanly via `sift_f2s3_jrnl_ended_keys_try` or `heap`!
            // Let's call `sift_f2s3_jrnl_changed_attrs_try` with `heap`? No, check signature: it expects `TupleDesc`!
            // We'll fix `sift_f2s3_jrnl_changed_attrs_try` to take `Relation heap` when `desc` is heap!
            let st = sift_f2s3_jrnl_changed_attrs_try(heap, old, replacement, &mut attrs, &mut ceb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &ceb));
            }
        }
        let mut old_null = false;
        let mut old_ok = false;
        let mut old_k = 1i64;
        let mut new_null = false;
        let mut new_ok = false;
        let mut new_k = 0i64;
        let mut tid = 0u64;
        let st = sift_f2s3_jrnl_ended_keys_try(
            heap,
            old,
            replacement,
            att,
            attrs,
            &mut old_null,
            &mut old_ok,
            &mut old_k,
            &mut new_null,
            &mut new_ok,
            &mut new_k,
            &mut tid,
            &mut ceb,
        );
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &ceb));
        }
        let (tag, spec64, map_complete) = capture_maps(heap, index_oid, old, replacement, attrs)?;
        let op = if !replacement.is_null() {
            SIFT_KJ_OP_UPDATE
        } else {
            SIFT_KJ_OP_DELETE
        };
        let complete_fl = if map_complete { SIFT_KJ_FL_COMPLETE } else { 0 };
        if old_null {
            hold_edit_impl(
                index_oid,
                SIFT_KJ_ADD,
                op,
                SIFT_KJ_DOM_UNKEYED,
                SIFT_KJ_FL_BEFORE,
                0,
                1,
                0,
                tid,
                attrs,
            )?;
        } else if old_ok {
            let mut after = old_k;
            let mut eflags = SIFT_KJ_FL_BEFORE | complete_fl;
            if !replacement.is_null() {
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
                kj_make_kind(SIFT_KJ_CHG, tag),
                op,
                SIFT_KJ_DOM_ENTITY,
                eflags,
                spec64,
                old_k,
                if (eflags & SIFT_KJ_FL_AFTER) != 0 {
                    after
                } else {
                    0
                },
                tid,
                attrs,
            )?;
        }
        Ok(())
    }
}

/// # Safety
/// `heap` and `old` must be valid; `replacement` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_ended(
    index_oid: u32,
    att: i16,
    heap: *mut c_void,
    old: *mut c_void,
    replacement: *mut c_void,
) {
    unsafe {
        pg_rs_call(heap, |eb| {
            run_ffi(eb, || {
                journal_ended_inner(index_oid, att, heap, old, replacement)
            })
        });
    }
}

/// # Safety
/// `index`, `heap`, `values`, `isnull`, and `heap_tid` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_added(
    index: *mut c_void,
    heap: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    heap_tid: *const c_void,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                sift_f2s3_jrnl_visit(20, 1);
                if !journal_on_impl(index)? {
                    return Ok(());
                }
                let mut ceb = SiftErrBuf::zeroed();
                let mut meta = CJrnlRelMeta::default();
                let st =
                    sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, false, &mut meta, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let index_oid = meta.relid;
                let id = resolve_identity(heap, index, 0, true)?;
                let key_att = if id.status == SIFT_JID_OK {
                    id.attnum
                } else {
                    0
                };
                let mut has_key = false;
                let mut k = 0i64;
                let mut tid = 0u64;
                let st = sift_f2s3_jrnl_added_extract_try(
                    heap,
                    index,
                    values,
                    isnull,
                    heap_tid,
                    key_att,
                    &mut has_key,
                    &mut k,
                    &mut tid,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let set = map_specs(heap, index_oid)?;
                let mut tag = 0u32;
                let mut spec64 = 0u64;
                let mut map_complete = false;
                if set.overflow {
                    hold_edit_impl(
                        index_oid,
                        0,
                        SIFT_KJ_OP_INSERT,
                        SIFT_KJ_DOM_MAPPING,
                        0,
                        0,
                        0,
                        0,
                        tid,
                        u64::MAX,
                    )?;
                } else if set.n > 0 {
                    let mut fetched = false;
                    let mut fetch_ok = false;
                    let mut fetched_has = [false; MAP_SPECS_MAX];
                    let mut fetched_h = [0i64; MAP_SPECS_MAX];
                    let mut all_ok = true;
                    for i in 0..set.n {
                        let spec = &set.specs[i];
                        let mut h = 0i64;
                        let mut covered = false;
                        let mut has_map = false;
                        sift_f2s3_jrnl_visit(18, 1);
                        let st = sift_f2s3_jrnl_tuple_map_hash_try(
                            heap,
                            index,
                            ptr::null_mut(),
                            values,
                            isnull,
                            spec,
                            &mut covered,
                            &mut h,
                            &mut has_map,
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        if !covered {
                            if !fetched {
                                let st = sift_f2s3_jrnl_heap_fetch_map_try(
                                    heap,
                                    heap_tid,
                                    set.specs.as_ptr(),
                                    set.n as c_int,
                                    i as c_int,
                                    fetched_has.as_mut_ptr(),
                                    fetched_h.as_mut_ptr(),
                                    &mut fetch_ok,
                                    &mut ceb,
                                );
                                if st != SiftStatus::Ok {
                                    return Err(err_from_buf(st, &ceb));
                                }
                                fetched = true;
                            }
                            if !fetch_ok {
                                hold_edit_impl(
                                    index_oid,
                                    0,
                                    SIFT_KJ_OP_INSERT,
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
                            has_map = fetched_has[i];
                            h = fetched_h[i];
                        }
                        let eflags =
                            SIFT_KJ_FL_COMPLETE | if has_map { SIFT_KJ_FL_AFTER } else { 0 };
                        let kind = kj_make_kind(
                            if has_map {
                                SIFT_KJ_MAP
                            } else {
                                SIFT_KJ_MAP_COV
                            },
                            spec.sig,
                        );
                        hold_edit_impl(
                            index_oid,
                            kind,
                            SIFT_KJ_OP_INSERT,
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
                        tag = if set.n == 1 {
                            set.specs[0].sig
                        } else {
                            SIFT_KJ_MULTI_SPEC
                        };
                        spec64 = if set.n == 1 { set.specs[0].spec64 } else { 0 };
                        map_complete = true;
                    }
                }
                if has_key {
                    hold_edit_impl(
                        index_oid,
                        kj_make_kind(SIFT_KJ_INS, tag),
                        SIFT_KJ_OP_INSERT,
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
                        SIFT_KJ_OP_INSERT,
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

/// # Safety
/// `heap`, `index`, `stamp`, `snap`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_dirty(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CConnStamp,
    snap: *mut c_void,
    attrs: u64,
    spec_sig: u32,
    spec64: u64,
    out: *mut CJournalDirty,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        *out = CJournalDirty::default();
        pg_rs_call_out(index, SIFT_CONN_OK, |why_out, eb| {
            run_ffi(eb, || {
                if unaffected_impl(heap, index, &*stamp, snap, attrs)? {
                    (*out).ok = true;
                    (*out).unchanged = true;
                    (*out).map_exact = true;
                    *why_out = SIFT_CONN_OK;
                    return Ok(());
                }
                let mut col = DirtyCollector::new(spec_sig, spec64);
                let why = walk_edits_rust(heap, index, &*stamp, snap, |edit| {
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
                let kv = copy_slice_to_pg(&res.keys, false)?;
                let mv = copy_slice_to_pg(&res.maps, false)?;
                (*out).ok = true;
                (*out).has_unkeyed_add = res.has_unkeyed_add;
                (*out).map_exact = res.map_exact;
                (*out).unchanged = res.unchanged;
                (*out).keys = CConnKeys {
                    keys: kv,
                    n: res.keys.len() as u32,
                    cap: res.keys.len() as u32,
                    ..CConnKeys::default()
                };
                (*out).map_hashes = CConnKeys {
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
