use crate::c::sift_host_free;
use crate::f2::storage::abi::base::CColValue;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::build::du::{DeleteMetadata, UniqueIndex, WriteDeletes, reset_mcxt};
use crate::f2::storage::l0::uniq::pg::{
    BTEQUAL_STRATEGY, INDEX_MAX_KEYS, NUMERICOID, PublishedProbe, Row, SIFT_BUDGET_MAINT_MEM,
    SIFT_CELL_INT, SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SK_ISNULL, SNAPSHOT_DIRTY,
    UniqueBuild, UniqueInsert, UniqueKey, eq_keys, index_meta, item_ptr_eq, judge, key_equal,
    key_has_null, key_hash, key_init, probe_staged, published_plan, registry_key, row_has_key,
    warm_probe,
};
use crate::f2::storage::l0::uniq::unique::sift_f2_unique_key_exact;
use crate::f2::storage::l0::uniq::{
    CItemPointerData, CUniqConflict, CUniqHits, CUniqKey, CUniqLookup, SIZEOF_PART_TAIL_VIEW,
    SIZEOF_PARTITION_ENTRY, plan_npartitions, plan_partitions, plan_partlists, plan_tails,
    tv_l0_head,
};
use crate::f2::storage::root::cache::sift_f2_manifest_meta;
use crate::host::sift_mem_budget_bytes;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
pub unsafe fn sift_r3_uniq_insert_state_try(
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let ir = DeleteMetadata::run(8, 2, info);
        let mut u = ir.state;
        if u.is_null() {
            let ii_cx = ir.context;
            let has_exprs = ir.mode != 0;
            u = {
                let _mcxt = PgMcxtGuard::switch(ii_cx.cast());
                let mut ar = UniqueIndex {
                    value: size_of::<UniqueInsert>() as u64,
                    ..UniqueIndex::new(0, 5, ii_cx)
                };
                ar.executor_result()?;
                let ui = ar.heap.cast::<UniqueInsert>();
                let mut pcx = WriteDeletes {
                    page: crate::host::input_ptr(c"sift unique probe".as_ptr()),
                    ..WriteDeletes::new(13, 0, ii_cx)
                };
                pcx.delete_result()?;
                (*ui).probe_cx = pcx.snapshot.cast();
                key_init(&mut (*ui).k, index)?;
                let estate = if has_exprs {
                    let mut er = UniqueIndex::default();
                    er.executor_result()?;
                    er.heap
                } else {
                    ptr::null_mut()
                };
                (*ui).row = Row {
                    index,
                    info,
                    estate: estate.cast(),
                };
                ui.cast()
            };
            let mut sr = DeleteMetadata {
                kind: 3,
                relation: info.cast(),
                state: u.cast(),
                ..Default::default()
            };
            sr.inspect(8);
        }
        Ok(u)
    }
}

pub unsafe fn sift_r3_uniq_insert_prep_try(
    u_ptr: *mut c_void,
    index: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
    hash_out: &mut u32,
    rk_out: &mut CUniqKey,
) -> Result<bool, SiftError> {
    unsafe {
        let u = &*u_ptr.cast::<UniqueInsert>();
        let skip = key_has_null(&u.k, isnull) && !u.k.nulls_not_distinct;
        if !skip {
            let h = key_hash(&u.k, values, isnull)?;
            *hash_out = h;
            registry_key(&u.k, index, h, values, isnull, rk_out)?;
        }
        Ok(skip)
    }
}
pub unsafe fn sift_r3_uniq_stage_row_try(
    index: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
    heap_tid: *const CItemPointerData,
) -> Result<(), SiftError> {
    let mut r = UniqueIndex {
        heap: crate::host::input_ptr(values),
        key: crate::host::input_ptr(isnull),
        slot: crate::host::input_ptr(heap_tid),
        ..UniqueIndex::new(4, 0, index)
    };
    unsafe { r.executor_result() }
}

pub unsafe fn sift_r3_uniq_warm_probe_try(
    u_ptr: *mut c_void,
    heap: *mut HostRel,
    rk: &CUniqKey,
    values: *const usize,
    isnull: *const bool,
    allow_cover: bool,
    warm_buf: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let u = &mut *u_ptr.cast::<UniqueInsert>();
        *warm_buf.cast::<PublishedProbe>() = warm_probe(
            &mut u.k,
            &u.row,
            heap,
            rk,
            values,
            isnull,
            allow_cover,
            u.probe_cx,
        )?;
        Ok(())
    }
}
pub unsafe fn sift_r3_uniq_reset_probe_cx(u_ptr: *mut c_void) {
    unsafe {
        let u = &*u_ptr.cast::<UniqueInsert>();
        reset_mcxt(u.probe_cx);
    }
}
pub unsafe fn sift_r3_uniq_wait_conflict_try(
    heap: *mut HostRel,
    c: &CUniqConflict,
) -> Result<(), SiftError> {
    let mut r = UniqueIndex {
        heap: crate::host::input_ptr(&raw const c.at),
        oid: c.xwait,
        block: c.token,
        ..UniqueIndex::new(5, 0, heap)
    };
    unsafe { r.executor_result() }
}

pub unsafe fn sift_r3_uniq_find_conflict_try(
    u_ptr: *mut c_void,
    heap: *mut HostRel,
    rk: &CUniqKey,
    values: *const usize,
    isnull: *const bool,
    self_tid: *const CItemPointerData,
    warm_buf: *mut c_void,
    c_out: &mut CUniqConflict,
) -> Result<(), SiftError> {
    unsafe {
        *c_out = CUniqConflict::default();
        let u = &mut *u_ptr.cast::<UniqueInsert>();
        let warm = &mut *warm_buf.cast::<PublishedProbe>();
        let c = &mut *c_out;
        let self_t = *self_tid;
        let mut hits = CUniqHits {
            n: 0,
            _pad: 0,
            hit: ptr::null_mut(),
        };

        probe_staged(u.row.index, rk, &mut hits)?;
        let staged_res = (|| -> Result<(), SiftError> {
            let mut dirty = [0u64; 32];
            DeleteMetadata::run(8, 0, dirty.as_mut_ptr());
            let mut br = UniqueIndex::new(0, 0, heap);
            br.publish_result()?;
            let fetch = br.heap;
            let slot = br.key;
            let loop_res = (|| -> Result<(), SiftError> {
                for i in 0..hits.n as usize {
                    if c.found != 0 {
                        break;
                    }
                    let hit = *hits.hit.add(i);
                    let mut at = hit.tid;
                    let mut fr = UniqueIndex {
                        heap: (&raw mut at).cast(),
                        key: dirty.as_mut_ptr().cast(),
                        slot: slot.cast(),
                        ..UniqueIndex::new(1, 0, fetch)
                    };
                    while c.found == 0 {
                        fr.publish_result()?;
                        if fr.mode == 0 {
                            break;
                        }
                        if !item_ptr_eq(self_t, at)
                            && (!hit.external || {
                                row_has_key(&u.k, &u.row, slot.cast(), values, isnull)?
                            })
                        {
                            judge(c, dirty.as_mut_ptr().cast(), at, true);
                        }
                        if fr.result_code == 0 {
                            break;
                        }
                    }
                }
                Ok(())
            })();
            crate::storage::l0::uniq::pg::du_drop_fetch_slot(fetch.cast(), slot.cast());
            loop_res
        })();
        if !hits.hit.is_null() {
            sift_host_free(hits.hit);
        }
        staged_res?;
        if c.found == 0 {
            let meta = sift_f2_manifest_meta(u.row.index);
            if meta.manifest_version != warm.version || meta.scope_dir_gen != warm.scope_gen {
                *warm = warm_probe(
                    &mut u.k, &u.row, heap, rk, values, isnull, false, u.probe_cx,
                )?;
            }
            let plan = published_plan(&mut u.k, &u.row, heap, rk, warm, u.probe_cx)?;
            let np = plan_npartitions(plan);
            let tails = plan_tails(plan);
            let parts = plan_partitions(plan);
            let plists = plan_partlists(plan);
            let mut empty = true;
            for i in 0..np as usize {
                let l0 = if !tails.is_null() {
                    tv_l0_head(tails.add(i * SIZEOF_PART_TAIL_VIEW))
                } else {
                    parts
                        .add(i * SIZEOF_PARTITION_ENTRY + 104)
                        .cast::<u32>()
                        .read_unaligned()
                };
                if l0 != INVALID_BLOCK_NUMBER || { (*plists.add(i)).nparts > 0 } {
                    empty = false;
                    break;
                }
            }
            if !empty {
                let mut dirty = [0u64; 32];
                DeleteMetadata::run(8, 0, dirty.as_mut_ptr());
                let mut keys_buf = [0u64; INDEX_MAX_KEYS * 10];

                eq_keys(&u.k, values, isnull, keys_buf.as_mut_ptr().cast())?;
                let mut br = UniqueIndex::new(0, 0, heap);
                br.publish_result()?;
                let fetch_unused = br.heap;
                let slot = br.key;
                let mut sr = UniqueIndex {
                    heap: u.row.index.cast(),
                    key: dirty.as_mut_ptr().cast(),
                    slot: keys_buf.as_mut_ptr().cast(),
                    context: crate::host::input_ptr(plan),
                    ..UniqueIndex::new(5, u.k.n, heap)
                };
                let scan_res = sr.publish_result();
                if let Err(e) = scan_res {
                    crate::storage::l0::uniq::pg::du_drop_fetch_slot(
                        fetch_unused.cast(),
                        slot.cast(),
                    );
                    return Err(e);
                }
                let scan = sr.values;
                let scan_loop = (|| -> Result<(), SiftError> {
                    while c.found == 0 {
                        let mut nr = UniqueIndex {
                            heap: slot.cast(),
                            ..UniqueIndex::new(6, 0, scan)
                        };
                        nr.publish_result()?;
                        if nr.mode == 0 {
                            break;
                        }
                        let mut tid = CItemPointerData::default();
                        let mut tr = DeleteMetadata {
                            relation: slot.cast(),
                            descriptor: (&raw mut tid).cast(),
                            ..Default::default()
                        };
                        tr.inspect(7);
                        if !item_ptr_eq(self_t, tid) && {
                            row_has_key(&u.k, &u.row, slot.cast(), values, isnull)?
                        } {
                            judge(c, dirty.as_mut_ptr().cast(), tid, false);
                        }
                    }
                    Ok(())
                })();
                let _ = UniqueIndex::new(7, 0, scan).publish_result();

                crate::storage::l0::uniq::pg::du_drop_fetch_slot(fetch_unused.cast(), slot.cast());
                scan_loop?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_uniq_key_violation_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
    building: bool,
) -> Result<(), SiftError> {
    let mut r = UniqueIndex {
        heap: heap.cast(),
        key: crate::host::input_ptr(values),
        slot: crate::host::input_ptr(isnull),
        ..UniqueIndex::new(4, i32::from(building), index)
    };
    unsafe { r.conflict_result() }
}
pub unsafe fn sift_r3_uniq_lookup_try(
    scan: *mut sift_abi::HostIndexScan,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CUniqLookup,
) -> Result<bool, SiftError> {
    unsafe {
        let sr = DeleteMetadata::run(6, -1, scan);
        let index = sr.state;
        let heap = sr.context;
        let snap = sr.descriptor;
        let snap_type = sr.mode;
        let want_itup = sr.result_code != 0;
        let nkeys = sr.count;
        let im = index_meta(index.cast(), -1);
        if snap.is_null()
            || snap_type != SNAPSHOT_DIRTY
            || heap.is_null()
            || want_itup
            || im.count == 0
            || nkeys != im.mode
        {
            return Ok(false);
        }
        let mut values = [0usize; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        for i in 0..nkeys as usize {
            let kr = DeleteMetadata::run(6, i as i32, scan);
            if kr.mode != (i as i32) + 1 || kr.result_code != BTEQUAL_STRATEGY {
                return Ok(false);
            }
            isnull[i] = (kr.count & SK_ISNULL) != 0;
            values[i] = if isnull[i] { 0 } else { kr.value as usize };
        }
        let mut k = <UniqueKey as sift_pg_base::zero::FromZeros>::new_zeroed();

        key_init(&mut k, index.cast())?;
        if { key_has_null(&k, isnull.as_ptr()) } && !k.nulls_not_distinct {
            return Ok(false);
        }
        let mut rk = CUniqKey::default();
        let h = key_hash(&k, values.as_ptr(), isnull.as_ptr())?;

        registry_key(
            &k,
            index.cast(),
            h,
            values.as_ptr(),
            isnull.as_ptr(),
            &mut rk,
        )?;

        probe_staged(index.cast(), &rk, &mut (*out).hits)?;
        let mut bir = UniqueIndex::new(0, 2, index);
        bir.executor_result()?;
        let info = bir.heap;
        let iir = DeleteMetadata::run(8, 2, info);
        let estate = if iir.mode != 0 {
            let mut er = UniqueIndex::default();

            er.executor_result()?;
            er.heap
        } else {
            ptr::null_mut()
        };
        let row = Row {
            index: index.cast(),
            info: info.cast(),
            estate: estate.cast(),
        };
        let p_res = (|| -> Result<*const c_void, SiftError> {
            let warm = warm_probe(
                &mut k,
                &row,
                heap.cast(),
                &rk,
                values.as_ptr(),
                isnull.as_ptr(),
                true,
                cx,
            )?;
            published_plan(&mut k, &row, heap.cast(), &rk, &warm, cx)
        })();
        if !estate.is_null() {
            let _ = UniqueIndex::new(1, 0, estate).executor_result();
        }
        (*out).plan = p_res?;
        Ok(true)
    }
}
pub unsafe fn sift_r3_uniq_order_violation_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    f_ptr: *const c_void,
    key: *const u8,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let mut sr = UniqueIndex::new(4, 0, index);
            sr.probe_result()?;
            let schema = &*sr.heap.cast::<CSiftColSchema>();
            let f = &*f_ptr.cast::<CSiftF2Rel>();
            let mut values = [0usize; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            let mut p = key;
            let n = { index_meta(index, -1).mode } as usize;
            for k in 0..n {
                let mi = index_meta(index, k as i32);
                let col = usize::from(f.key_cols[k]);
                let len = u32::from_ne_bytes(*(p.cast::<[u8; 4]>()));
                p = p.add(4);
                isnull[k] = len == u32::MAX;
                if isnull[k] {
                    continue;
                }
                let mut cell = <CColValue as sift_pg_base::zero::FromZeros>::new_zeroed();
                if { *f.kinds.add(col) } == SIFT_CELL_INT as i32 {
                    cell.v_bits = u64::from_ne_bytes(*(p.cast::<[u8; 8]>()));
                } else {
                    cell.v_bits = p as usize as u64;
                    cell.len = len;
                }
                let mut vr = UniqueIndex {
                    kind: 2,
                    mode: mi.detail,
                    result_code: mi.ordinal,
                    oid: mi.oid,
                    index: (schema.cols.add(col)).cast(),
                    heap: crate::host::input_ptr(&raw const cell),
                    ..Default::default()
                };

                vr.probe_result()?;
                values[k] = vr.value as usize;
                p = p.add(len as usize);
            }
            sift_r3_uniq_key_violation_try(index, heap, values.as_ptr(), isnull.as_ptr(), true)
        })()
    }
}
pub unsafe fn sift_r3_uniq_build_begin_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    npart: c_int,
    sort: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        let im = index_meta(index, -1);
        if im.count == 0 {
            return Ok(());
        }
        let n = im.mode;
        for i in 0..n as usize {
            let mi = index_meta(index, i as i32);
            if !sift_f2_unique_key_exact(mi.oid, mi.block) {
                let mut er = UniqueIndex {
                    oid: mi.oid,
                    ..UniqueIndex::new(5, 0, mi.state)
                };
                er.conflict_result()?;
            }
        }
        let mut ar = UniqueIndex {
            mode: 5,
            index: (sift_r3_mcxt_current()).cast(),
            value: size_of::<UniqueBuild>() as u64,
            ..Default::default()
        };
        ar.executor_result()?;
        let u = ar.heap.cast::<UniqueBuild>();
        (*u).heap = heap;
        (*u).index = index;
        key_init(&mut (*u).key, index)?;
        let kb = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, npart, 2) / 1024) as i32;
        let mut tr = UniqueIndex {
            mode: (*u).key.n,
            result_code: kb,
            index: index.cast(),
            heap: ((*u).key.lt.as_mut_ptr()).cast(),
            key: ((*u).key.collation.as_mut_ptr()).cast(),
            values: sort,
            ..Default::default()
        };
        tr.sort_result()?;
        (*u).desc = tr.slot.cast();
        (*u).sort = tr.context.cast();
        (*u).put = tr.nulls.cast();
        *out = u.cast();
        Ok(())
    }
}
pub unsafe fn sift_r3_uniq_build_add_try(
    u_ptr: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let u = &*u_ptr.cast::<UniqueBuild>();
        if key_has_null(&u.key, isnull) && !u.key.nulls_not_distinct {
            return Ok(());
        }
        let mut r = UniqueIndex {
            heap: u.put.cast(),
            key: crate::host::input_ptr(values),
            slot: crate::host::input_ptr(isnull),
            ..UniqueIndex::new(1, u.key.n, u.sort)
        };
        r.sort_result()
    }
}
pub unsafe fn sift_r3_uniq_build_end_try(
    u_ptr: *mut c_void,
    partial: bool,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let u = &*u_ptr.cast::<UniqueBuild>();
            let mut pr = UniqueIndex::new(2, 0, u.sort);
            pr.sort_result()?;
            if !partial {
                let make_slot = |desc: *mut c_void| -> Result<*mut c_void, SiftError> {
                    let mut sr = UniqueIndex::new(3, 0, desc);
                    sr.sort_result()?;
                    Ok(sr.heap.cast())
                };
                let mut prev = make_slot(u.desc.cast())?;
                let mut cur = make_slot(u.desc.cast())?;
                let loop_res = (|| -> Result<(), SiftError> {
                    loop {
                        let mut gr = UniqueIndex {
                            heap: cur.cast(),
                            ..UniqueIndex::new(4, 0, u.sort)
                        };
                        gr.sort_result()?;
                        if gr.mode == 0 {
                            break;
                        }
                        let pi = DeleteMetadata::run(7, 0, prev);
                        let ci = DeleteMetadata::run(7, 0, cur);
                        if pi.kind == 0 && {
                            key_equal(
                                &u.key,
                                pi.state.cast(),
                                pi.context.cast(),
                                ci.state.cast(),
                                ci.context.cast(),
                            )?
                        } {
                            sift_r3_uniq_key_violation_try(
                                u.index,
                                u.heap,
                                ci.state.cast(),
                                ci.context.cast(),
                                true,
                            )?;
                        }
                        core::mem::swap(&mut prev, &mut cur);
                    }
                    Ok(())
                })();

                crate::storage::l0::uniq::pg::du_drop_fetch_slot(ptr::null_mut(), prev.cast());
                crate::storage::l0::uniq::pg::du_drop_fetch_slot(ptr::null_mut(), cur.cast());

                loop_res?;
            }
            let mut er = UniqueIndex {
                heap: u.put.cast(),
                ..UniqueIndex::new(5, 0, u.sort)
            };
            er.sort_result()
        })()
    }
}
pub unsafe fn sift_r3_uniq_order_matches_try(
    index: *mut HostRel,
    f_ptr: *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let im = index_meta(index, -1);
        let n = im.mode;
        let f = &*f_ptr.cast::<CSiftF2Rel>();
        if im.count == 0 || f.nkey < n {
            return Ok(false);
        }
        let mut sr = UniqueIndex::new(4, 0, index);
        sr.probe_result()?;
        let schema = &*sr.heap.cast::<CSiftColSchema>();
        for k in 0..n as usize {
            let d = &*schema.cols.add(usize::from(f.key_cols[k]));
            let mi = index_meta(index, k as i32);
            let mut br = UniqueIndex {
                kind: 3,
                oid: mi.oid,
                ..Default::default()
            };
            br.conflict_result()?;
            let path_first = if d.path.is_null() {
                0
            } else {
                *(d.path as *const u8)
            };
            if d.attno != (k as i16) + 1
                || path_first != 0
                || d.lane != 0
                || d.kind != SIFT_COLK_SCALAR
                || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0
                || br.block == NUMERICOID
                || !{ sift_f2_unique_key_exact(mi.oid, mi.block) }
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub unsafe fn sift_r3_uniq_check_live_self_try(
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    tid: *const CItemPointerData,
    skip_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *skip_out = false;
        let iir = DeleteMetadata::run(8, 2, info);
        if iir.result_code == 0 {
            return Ok(());
        }
        let mut cand = *tid;
        let mut cr = UniqueIndex {
            heap: (&raw mut cand).cast(),
            ..UniqueIndex::new(3, 0, heap)
        };
        cr.publish_result()?;
        if cr.mode == 0 {
            *skip_out = true;
        }
        Ok(())
    }
}
pub fn sift_r3_uniq_index_nkeyatts(index: *mut HostRel) -> c_int {
    unsafe { index_meta(index, -1).mode }
}
pub fn sift_r3_uniq_index_nulls_not_distinct(index: *mut HostRel) -> bool {
    unsafe { index_meta(index, -1).result_code != 0 }
}
