//! Test-only column/F1 PG leaf implementations ported from `postgres/test/col.c`.

mod callbacks;

use self::callbacks::*;
use core::ffi::{c_char, c_int};
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostRel, SIFT_BUF_LOCK_EXCLUSIVE, SIFT_BUF_LOCK_SHARE, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftParPlan;
use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, SHARE_LOCK};
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::guard;
use sift_pg_base::sys::pg as pg_sys;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::test_host::{CmTestTombInfo, ColTestHost};

pub(super) const COL_TEST: ColTestHost = ColTestHost {
    sift_cm_test_wait: |i1, eb| unsafe {
        leaf_try(eb, || {
            sift_test_wait(i1 as c_int);
            Ok(())
        })
    },
    sift_cm_test_clear_floor: |idx, eb| unsafe {
        leaf_try(eb, || {
            let chg = sift_pg_f1::store::ops::CSiftDirChange { fn_cb: Some(clear_floor), ..Default::default() };
            sift_pg_f1::store::abi::sift_dir_update(idx.cast(), &chg);
            Ok(())
        })
    },
    sift_cm_test_damage_switch: |u0, raw, p3, idx, eb| unsafe {
        leaf_try(eb, || {
            let mut d = PartDamage {
                generation: u0,
                entry: raw.cast::<sift_pg_col::host::types::agg::SiftSegEntry>().read(),
                lo: [0; SIFT_BOUND_BYTES],
            };
            copy_opt(p3.cast::<u8>(), d.lo.as_mut_ptr(), SIFT_BOUND_BYTES);
            sift_maint_lock(idx, true);
            let chg = sift_pg_f1::store::ops::CSiftDirChange {
                fn_cb: Some(damage_switch),
                arg: NonNull::new((&raw mut d).cast()),
                ..Default::default()
            };
            sift_pg_f1::store::abi::sift_dir_update(idx.cast(), &chg);
            sift_maint_unlock(idx);
            Ok(())
        })
    },
    sift_cm_test_dir_parts: |p0, p1, out_i0, out_p2, out_p3, out_p4, eb| unsafe {
        leaf_try(eb, || {
            let (mut segs, mut part) = (ptr::null_mut(), ptr::null_mut());
            *out_i0 = i64::from(sift_pg_runtime::crt::test::f1_dir::sift_test_dir_parts_srf(
                p0.cast(),
                p1.cast(),
                &mut segs,
                &mut part,
            ));
            *out_p2 = (*p0.cast::<pg_sys::FunctionCallInfoBaseData>()).resultinfo.cast();
            *out_p3 = segs.cast();
            *out_p4 = part.cast();
            Ok(())
        })
    },
    sift_cm_test_eq_selectivity: |p0, out, eb| unsafe {
        leaf_try(eb, || {
            let fc = p0.cast::<pg_sys::FunctionCallInfoBaseData>();
            let args = opt_slice((&raw const (*fc).args).cast::<pg_sys::NullableDatum>(), 4);
            sift_test_eq_sel_cnt += 1;
            *out = pg_sys::DirectFunctionCall4Coll(
                Some(pg_sys::eqsel),
                (*fc).fncollation,
                args[0].value,
                args[1].value,
                args[2].value,
                args[3].value,
            ) as u64;
            Ok(())
        })
    },
    sift_cm_test_flip_refused: |p0, entry, off, u1, which, out, eb| unsafe {
        leaf_try(eb, || {
            let cx = sift_pg_base::pg::mcxt::mcxt_create_small_here(c"segment damage")?;
            let mut errctx = <sift_pg_base::abi::engine::CErrCtx as FromZeros>::new_zeroed();
            let mut ctx = FlipCtx { index: p0, entry, at: off, mask: u1 as u8, cx, super_only: which };
            let res = guard(|| {
                sift_errctx_push_diagnostic((&raw mut errctx).cast(), (*p0.cast::<pg_sys::RelationData>()).rd_id);
                let e = sift_run_in_subxact(sift_test_flip_segment, (&raw mut ctx).cast(), cx, ptr::null_mut(), 0);
                sift_pg_runtime::crt::errctx_extlock::sift_errctx_pop(&mut errctx);
                e
            });
            sift_test_seg_flip_at = u64::MAX;
            let e = res?;
            *out = !e.is_null();
            if !e.is_null() {
                sift_pg_base::pg::externs::FreeErrorData(e.cast());
            }
            sift_pg_base::pg::mcxt::host_mcxt_delete(cx)?;
            Ok(())
        })
    },
    sift_cm_test_group_begin: |u0, b0, i0, i1, i2, i3, out_p1, out_p2, out_u1, out_i4, out_i5, eb| unsafe {
        leaf_try(eb, || {
            let q = ParQuery {
                relid: u0 as u32,
                is_table: b0,
                key_att: i0 as c_int,
                sum_att: i1 as c_int,
                qual_att: i2 as c_int,
                qual_gt: i3,
            };
            let ops_p = sift_pg_runtime::crt::host::store::sift_store_ops_for_oid(q.relid, q.is_table);
            if ops_p.is_null() || (*ops_p).zone.is_null() {
                return Err(SiftError::invalid(format!(
                    "no storage format with a zone scan owns relation {}",
                    q.relid
                )));
            }
            let ops = &*ops_p;
            let ops_head = &*ops_p.cast::<CSiftStoreOpsHead>();
            let zone = &*ops.zone.cast::<CSiftZoneOps>();
            let spec = par_make_spec(&q)?;
            let desc = pg_sys::tuple_desc(1 + (*spec).calls.count(), |td| {
                pg_sys::TupleDescInitEntry(td, 1, c"k".as_ptr(), (&(*spec).keys)[0].typid, -1, 0);
                for j in 0..(*spec).calls.count() {
                    pg_sys::TupleDescInitEntry(td, (2 + j) as i16, c"a".as_ptr(), sift_abi::pg::INT8OID, -1, 0);
                }
            });
            let desc = pg_sys::BlessTupleDesc(desc);
            let g = sift_pg_agg_plan::plan::group::node::sift_agg_group_new(
                spec.cast(),
                sift_pg_base::pg::mcxt_current(),
                desc.cast(),
            );
            let mut stats = <sift_pg_agg_exec::abi::spec::CSiftAggScanStats as FromZeros>::new_zeroed();
            let rel = pg_sys::relation_open(q.relid, ACCESS_SHARE_LOCK);
            if q.is_table {
                if q.qual_att > 0 {
                    let mut sc_slot = core::mem::MaybeUninit::<sift_pg_f1::abi::ws::SiftStoreSchemaC>::zeroed();
                    let sc = &mut *sc_slot.as_mut_ptr();
                    if let Some(schema_fn) = ops_head.schema {
                        let _ = schema_fn(q.relid, true, (&raw mut *sc).cast());
                    }
                    let t = (*sc.atts.add((q.qual_att - 1) as usize)).typid;
                    let dv = match t {
                        sift_abi::pg::INT2OID => (q.qual_gt as i16) as usize,
                        sift_abi::pg::INT4OID => (q.qual_gt as i32) as usize,
                        _ => q.qual_gt as usize,
                    };
                    let typlen = match t {
                        sift_abi::pg::INT2OID => 2,
                        sift_abi::pg::INT4OID => 4,
                        _ => 8,
                    };
                    let opr = pg_sys::OpernameGetOprid(
                        pg_sys::list_make1_impl(
                            pg_sys::NodeTag::T_List,
                            pg_sys::ListCell { ptr_value: pg_sys::makeString(c">".as_ptr().cast_mut()).cast() },
                        ),
                        t,
                        t,
                    );
                    let var = pg_sys::makeVar(INDEX_VAR, q.qual_att as i16, t, -1, 0, 0);
                    let con = pg_sys::makeConst(t, -1, 0, typlen, dv, false, true);
                    let opx = pg_sys::make_opclause(opr, sift_abi::pg::BOOLOID, false, var.cast(), con.cast(), 0, 0);
                    (*spec).indexqual =
                        pg_sys::list_make1_impl(pg_sys::NodeTag::T_List, pg_sys::ListCell { ptr_value: opx.cast() })
                            .cast();
                }
                let cq = (zone.compile_quals)(
                    rel.cast(),
                    (*spec).indexqual,
                    (*spec).jsonqual,
                    sift_pg_base::pg::mcxt_current(),
                );
                (zone.scan_table)(
                    spec.cast(),
                    g.cast(),
                    rel.cast(),
                    cq,
                    pg_sys::GetActiveSnapshot().cast(),
                    ptr::null(),
                    0,
                    (&raw mut stats).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            } else {
                let mut key = core::mem::MaybeUninit::<pg_sys::ScanKeyData>::zeroed();
                let nkeys = par_index_keys(&q, key.as_mut_ptr());
                let heap = pg_sys::relation_open((*(*rel).rd_index).indrelid, ACCESS_SHARE_LOCK);
                (zone.scan_run)(
                    spec.cast(),
                    g.cast(),
                    heap.cast(),
                    rel.cast(),
                    key.as_mut_ptr().cast(),
                    nkeys,
                    pg_sys::GetActiveSnapshot().cast(),
                    ptr::null(),
                    0,
                    ptr::null(),
                    (&raw mut stats).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                pg_sys::relation_close(heap, ACCESS_SHARE_LOCK);
            }
            sift_pg_agg_plan::plan::group::node::sift_agg_group_finish(g);
            let (mut outfn, mut iv) = (0u32, false);
            pg_sys::getTypeOutputInfo((&(*spec).keys)[0].typid, &mut outfn, &mut iv);
            *out_p1 = g.cast();
            *out_p2 = rel.cast();
            *out_u1 = u64::from(outfn);
            *out_i4 = stats.batches as i64;
            *out_i5 = i64::from((*spec).calls.count());
            Ok(())
        })
    },
    sift_cm_test_group_next: |p0, outfn, out_b0, out_u0, out_u2, out_u3, out_b1, eb| unsafe {
        leaf_try(eb, || {
            let mut values = [0usize; 3];
            let mut nulls = [false; 3];
            let has = sift_pg_agg_plan::plan::group::node::sift_agg_group_next(
                p0.cast(),
                values.as_mut_ptr(),
                nulls.as_mut_ptr(),
            );
            *out_b0 = has;
            if has {
                *out_u0 = if nulls[0] {
                    0
                } else {
                    let s = pg_sys::OidOutputFunctionCall(outfn as u32, values[0]);
                    let b = cstr_bytes(s);
                    sift_pg_base::pg::server::cstring_to_text_with_len(s, b.len() as c_int).addr() as u64
                };
            }
            *out_u2 = values[1] as u64;
            *out_u3 = values[2] as u64;
            *out_b1 = nulls[0];
            Ok(())
        })
    },
    sift_cm_test_has_dict: |u0, b0, i1, out, eb| unsafe {
        leaf_try(eb, || {
            let ops = sift_pg_runtime::crt::host::store::sift_store_ops_for_oid(u0 as u32, b0);
            *out = !ops.is_null()
                && !(*ops).dict.is_null()
                && ((*(*ops).dict.cast::<CSiftDictOps>()).has_dict32)(u0 as u32, b0, i1 as c_int);
            Ok(())
        })
    },
    sift_cm_test_json_arg: |p0, out, eb| unsafe {
        leaf_try(eb, || {
            let fc = p0.cast::<pg_sys::FunctionCallInfoBaseData>();
            let arg0 = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>();
            *out = pg_sys::pg_detoast_datum(ptr::with_exposed_provenance_mut(arg0.value)).cast();
            Ok(())
        })
    },
    sift_cm_test_json_array: |p0, out_p1, out_p2, out_p3, out_p4, out_p5, out_i1, eb| unsafe {
        leaf_try(eb, || {
            let fc = p0.cast::<pg_sys::FunctionCallInfoBaseData>();
            if (*fc).resultinfo.is_null() {
                return Err(SiftError::unsupported(
                    "set-valued function called in context that cannot accept a set",
                    "",
                ));
            }
            sift_pg_base::pg::server::InitMaterializedSRF(fc.cast(), 0);
            let arg0 = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>();
            let arr =
                pg_sys::pg_detoast_datum(ptr::with_exposed_provenance_mut(arg0.value)).cast::<pg_sys::ArrayType>();
            let (mut elems, mut nulls, mut nelems) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            pg_sys::deconstruct_array(
                arr,
                sift_abi::pg::JSONBOID,
                -1,
                false,
                b'i' as c_char,
                &mut elems,
                &mut nulls,
                &mut nelems,
            );
            let n = nelems.max(1) as usize;
            let cx = sift_pg_base::pg::mcxt_current();
            let jbs = sift_pg_base::pg::server::MemoryContextAllocZero(cx, n * core::mem::size_of::<*const u8>())
                .cast::<*const u8>();
            let jblens =
                sift_pg_base::pg::server::MemoryContextAllocZero(cx, n * core::mem::size_of::<usize>()).cast::<usize>();
            let elem_s = opt_slice(elems, nelems.max(0) as usize);
            let null_s = opt_slice(nulls, nelems.max(0) as usize);
            for i in 0..(nelems.max(0) as usize) {
                if !null_s[i] {
                    let jb =
                        pg_sys::pg_detoast_datum(ptr::with_exposed_provenance_mut(elem_s[i])).cast::<pg_sys::Jsonb>();
                    let b0 = *jb.cast::<u8>();
                    let len = if (b0 & 0x01) != 0 {
                        usize::from((b0 >> 1) - 1)
                    } else {
                        ((jb.cast::<u32>().read_unaligned() >> 2) - 4) as usize
                    };
                    *jbs.add(i) = (&raw const (*jb).root).cast();
                    *jblens.add(i) = len;
                }
            }
            *out_p1 = jbs.cast();
            *out_p2 = jblens.cast();
            *out_p3 = nulls.cast();
            *out_p4 = dyn_jsonb_eq_cb as *const () as Handle;
            *out_p5 = (*fc).resultinfo.cast();
            *out_i1 = i64::from(nelems);
            Ok(())
        })
    },
    sift_cm_test_key_range: |idx, top, ntop, keys_buf, out, eb| unsafe {
        leaf_try(eb, || {
            *out = sift_pg_f1::store::eng_tbl::sift_col_key_range(
                &*idx.cast::<HostRel>(),
                sift_pg_base::pg::borrow::PgRef::from_raw(top.cast()),
                ntop as c_int,
                keys_buf.cast::<sift_abi::handles::SiftKeyRange>().as_mut(),
            );
            Ok(())
        })
    },
    sift_cm_test_keyed_load: |uv, eb| unsafe {
        leaf_try(eb, || {
            sift_cunit_keyed_load(uv);
            Ok(())
        })
    },
    sift_cm_test_memory_used: |cx, out, eb| unsafe {
        leaf_try(eb, || {
            #[repr(C)]
            #[derive(Default)]
            struct MemCounters {
                nblocks: usize,
                freechunks: usize,
                totalspace: usize,
                freespace: usize,
            }
            let mut mc = MemCounters::default();
            pg_sys::MemoryContextMemConsumed(cx.cast(), (&raw mut mc).cast());
            *out = (mc.totalspace - mc.freespace) as i64;
            Ok(())
        })
    },
    sift_cm_test_numeric_input: |p0, out, eb| unsafe {
        leaf_try(eb, || {
            *out = pg_sys::DirectFunctionCall3Coll(Some(pg_sys::numeric_in), 0, p0.addr(), 0, (-1i32) as usize) as u64;
            Ok(())
        })
    },
    sift_cm_test_index_open: |oid, lock, am_only, out, eb| unsafe {
        leaf_try(eb, || {
            let idx = sift_pg_runtime::crt::test::f1_store::sift_test_open_index_am(oid, lock, c"sift_col".as_ptr());
            if !am_only {
                let maj = sift_pg_col::am::index_api::sift_col_format_major(idx.as_ref());
                if maj != SIFT_FORMAT_MAJOR {
                    let name = cstr_bytes((*(*idx.cast::<pg_sys::RelationData>()).rd_rel).relname.data.as_ptr());
                    let nstr = String::from_utf8_lossy(name);
                    return Err(SiftError::unsupported(
                        format!(
                            "sift_col index \"{nstr}\" is an index of Format {maj}.0, which this function does not read"
                        ),
                        "The function reads the storage of a sift_col index of Format 1.",
                    ));
                }
            }
            *out = idx.cast();
            Ok(())
        })
    },
    sift_cm_test_parallel_run: |u0, i0, sum_att, i2, i3, i4, parts, out, eb| unsafe {
        leaf_try(eb, || {
            let q = ParQuery {
                relid: u0 as u32,
                is_table: false,
                key_att: i0 as c_int,
                sum_att: sum_att as c_int,
                qual_att: i2 as c_int,
                qual_gt: i3,
            };
            let workers = i4 as c_int;
            let ops = &*sift_pg_runtime::crt::host::store::sift_store_ops_for_oid(q.relid, false);
            let par = &*ops.par.cast::<CSiftStoreParOps>();
            let idx = pg_sys::index_open(q.relid, ACCESS_SHARE_LOCK);
            let heap = pg_sys::table_open((*(*idx).rd_index).indrelid, ACCESS_SHARE_LOCK);
            let mut stats = <sift_pg_agg_exec::abi::spec::CSiftAggScanStats as FromZeros>::new_zeroed();
            let mut key = core::mem::MaybeUninit::<pg_sys::ScanKeyData>::zeroed();
            let nkeys = par_index_keys(&q, key.as_mut_ptr());
            let spec = par_make_spec(&q)?;
            let scan = (par.begin)(
                spec.cast(),
                heap.cast(),
                idx.cast(),
                key.as_mut_ptr().cast(),
                nkeys,
                ptr::null(),
                pg_sys::GetActiveSnapshot().cast(),
                (&raw mut stats).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                None,
                ptr::null_mut(),
            );
            let mut plan_slot = core::mem::MaybeUninit::<CSiftParPlan>::zeroed();
            let plan = &mut *plan_slot.as_mut_ptr();
            (par.plan)(scan, ptr::null(), (&raw mut *plan).cast());
            let nparts = (workers + 1) as usize;
            let base = core::mem::offset_of!(ParShared, part) + nparts * core::mem::size_of::<Participant>();
            let ref_bytes = if plan.nrefs > 0 { plan.ref_bytes } else { 0 };
            let sz = base + (plan.nstaged as usize) * core::mem::size_of::<u64>() + ref_bytes;
            pg_sys::EnterParallelMode();
            let pcxt =
                pg_sys::CreateParallelContext(c"pg_sift".as_ptr(), c"sift_store_par_test_worker".as_ptr(), workers);
            (*pcxt).estimator.space_for_chunks += buffer_align(sz);
            (*pcxt).estimator.number_of_keys += 1;
            pg_sys::InitializeParallelDSM(pcxt);
            if (*pcxt).seg.is_null() {
                return Err(SiftError::oom("no shared memory for the parallel test", ""));
            }
            let raw = pg_sys::shm_toc_allocate((*pcxt).toc, sz).cast::<u8>();
            opt_slice_mut(raw, sz).fill(0);
            let s = raw.cast::<ParShared>();
            (*s).q = q;
            (*s).next_run.store(0, Ordering::Relaxed);
            (*s).ngranules = if plan.nrefs > 0 { *plan.refs.cast::<u32>() } else { 0 };
            (*s).nstaged = plan.nstaged;
            (*s).nparticipants = workers + 1;
            (*s).staged_off = base;
            if plan.nstaged > 0 {
                copy_opt(plan.staged_dead.cast::<u8>(), raw.add(base), (plan.nstaged as usize) * 8);
            }
            if plan.nrefs > 0 {
                copy_opt(plan.refs.cast::<u8>(), raw.add(base + (plan.nstaged as usize) * 8), plan.ref_bytes);
            }
            pg_sys::shm_toc_insert((*pcxt).toc, KEY_SHARED, s.cast());
            pg_sys::LaunchParallelWorkers(pcxt);
            *out = i64::from((*pcxt).nworkers_launched);
            par_participate(s, 0);
            pg_sys::WaitForParallelWorkersToFinish(pcxt);
            copy_opt(
                (&raw const (*s).part).cast::<u8>(),
                parts.cast::<u8>(),
                nparts * core::mem::size_of::<Participant>(),
            );
            pg_sys::DestroyParallelContext(pcxt);
            pg_sys::ExitParallelMode();
            (par.end)(scan);
            pg_sys::table_close(heap, ACCESS_SHARE_LOCK);
            pg_sys::index_close(idx, ACCESS_SHARE_LOCK);
            Ok(())
        })
    },
    sift_cm_test_probe_journals: |idx, i1, i2, out_i3, out_b0, eb| unsafe {
        leaf_try(eb, || {
            let mut failed = false;
            *out_i3 = sift_scope_journals_probe(idx, i1 as c_int, i2 as c_int, &mut failed);
            *out_b0 = failed;
            Ok(())
        })
    },
    sift_cm_test_read_parts: |idx, b0, out_i1, out_p2, out_p3, eb| unsafe {
        leaf_try(eb, || {
            let snap = sift_pg_f1::store::abi::sift_dir_read(idx.cast());
            let mut segs = ptr::null_mut();
            let mut part = ptr::null_mut();
            if b0 {
                *out_i1 = i64::from(sift_pg_f1::store::eng::sift_dir_parts_read(
                    &*idx.cast::<HostRel>(),
                    &*snap,
                    &mut segs,
                    &mut part,
                ));
                *out_p2 = segs.cast();
                *out_p3 = part.cast();
            } else {
                if (*snap).nchain == 0 {
                    let name = cstr_bytes((*(*idx.cast::<pg_sys::RelationData>()).rd_rel).relname.data.as_ptr());
                    let nstr = String::from_utf8_lossy(name);
                    return Err(SiftError::invariant(format!(
                        "sift test: the directory of \"{nstr}\" has no partitions"
                    )));
                }
                let mut chain_slot = core::mem::MaybeUninit::<sift_pg_f1::store::types::CSiftDirChain>::zeroed();
                let chain = &mut *chain_slot.as_mut_ptr();
                sift_pg_f1::store::entry::sift_dirchain_read(
                    &*idx.cast::<HostRel>(),
                    *(*snap).chain,
                    u64::from((*snap).version),
                    0,
                    &mut segs,
                    chain,
                );
                let mut part_raw = ptr::null_mut();
                *out_i1 = sift_dirchain_parts((&raw const *chain).cast(), &mut part_raw);
                *out_p2 = segs.cast();
                *out_p3 = part_raw;
            }
            Ok(())
        })
    },
    sift_cm_test_record_keys: |st, raw, slots, out_u1, out_p3, eb| unsafe {
        leaf_try(eb, || {
            let mut keys = ptr::null_mut();
            *out_u1 = sift_col_dv_record_keys(st, raw, slots as u32, &mut keys);
            *out_p3 = keys;
            Ok(())
        })
    },
    sift_cm_test_scan_info: |idx, schema, pagg, callbacks, ncols, shift, eb| unsafe {
        leaf_try(eb, || {
            let cr = &*sift_pg_col::am::index_api::sift_col_rel(idx.cast())
                .cast::<sift_pg_col::am::index_options::CSiftColRel>();
            *schema = cr.schema.cast();
            *pagg = if cr.f1.is_null() {
                ptr::null_mut()
            } else {
                (&raw mut (*cr.f1.cast::<CSiftColF1RelHead>()).pagg).cast()
            };
            *callbacks = (&raw const SIFT_QT_CBS).cast_mut().cast();
            *ncols = (*cr.schema).ncols() as i64;
            *shift = SIFT_SB_SHIFT;
            Ok(())
        })
    },
    sift_cm_test_wait_scan: |eb| unsafe {
        leaf_try(eb, || {
            let mut tag = pg_sys::LOCKTAG {
                locktag_field1: pg_sys::MyDatabaseId,
                locktag_field2: WAIT_KEY,
                locktag_field3: 1,
                locktag_field4: 2,
                locktag_type: pg_sys::LOCKTAG_ADVISORY as u8,
                locktag_lockmethodid: 1,
            };
            let _ = pg_sys::LockAcquire(&mut tag, SHARE_LOCK, false, false);
            pg_sys::LockRelease(&tag, SHARE_LOCK, false);
            Ok(())
        })
    },
    sift_cm_test_scope_check: |p0, idx, out, eb| unsafe {
        leaf_try(eb, || {
            let fc = p0.cast::<pg_sys::FunctionCallInfoBaseData>();
            let arg1 = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(1);
            let arr =
                pg_sys::pg_detoast_datum(ptr::with_exposed_provenance_mut(arg1.value)).cast::<pg_sys::ArrayType>();
            let ndim = (*arr).ndim;
            let dims = arr.add(1).cast::<c_int>();
            let data_off = if (*arr).dataoffset != 0 {
                (*arr).dataoffset as usize
            } else {
                let base = core::mem::size_of::<pg_sys::ArrayType>() + 2 * (ndim.max(0) as usize) * 4;
                (base + 7) & !7
            };
            let n = pg_sys::ArrayGetNItems(ndim, dims).max(0) as usize;
            let units = opt_slice(arr.cast::<u8>().add(data_off).cast::<i32>(), n);
            let mut recut = 0u64;
            for &u in units {
                recut |= 1u64 << (u as u32);
            }
            *out = sift_pg_runtime::crt::test::f1_store_ops::sift_maint_relocate_test(
                idx.cast::<HostRel>().as_ref(),
                recut,
            );
            Ok(())
        })
    },
    sift_cm_test_scope_floor: |meta, i1, floors, eb| unsafe {
        leaf_try(eb, || {
            sift_pg_f1::scope::floor_sample::sift_scope_floor_get(&*meta.cast(), i1 as c_int, &mut *floors.cast());
            Ok(())
        })
    },
    sift_cm_test_scope_members: |heap, idx, kname, keys, i1, out_p4, out_u0, eb| unsafe {
        leaf_try(eb, || {
            let mut n = 0u32;
            *out_p4 = sift_pg_f1::leaf::reader_exports::sift_scope_members(
                heap.cast(),
                idx.cast(),
                kname.cast(),
                ptr::null_mut(),
                pg_sys::GetActiveSnapshot().cast(),
                keys.cast(),
                i1 as c_int,
                &mut n,
            )
            .cast();
            *out_u0 = u64::from(n);
            Ok(())
        })
    },
    sift_cm_test_scope_rows: |p1, b0, rsi, eb| unsafe {
        leaf_try(eb, || {
            let idx = p1.cast::<pg_sys::RelationData>();
            let heap =
                if b0 { pg_sys::table_open((*(*idx).rd_index).indrelid, ACCESS_SHARE_LOCK) } else { ptr::null_mut() };
            let slot = if !heap.is_null() { pg_sys::table_slot_create(heap, ptr::null_mut()) } else { ptr::null_mut() };
            let dir = sift_pg_f1::store::abi::sift_dir_read(idx.cast());
            let mut vis = <sift_pg_base::abi::engine::CSiftVis as FromZeros>::new_zeroed();
            let mut vctx = ScopeVisCtx { vis: (&raw mut vis).cast(), slot };
            if !heap.is_null() {
                sift_pg_runtime::csys::vis_entry::sift_vis_begin(
                    &mut vis,
                    heap.cast(),
                    pg_sys::GetActiveSnapshot().cast(),
                    idx.cast(),
                    0,
                );
            }
            let cr = &*sift_pg_col::am::index_api::sift_col_rel(idx.cast())
                .cast::<sift_pg_col::am::index_options::CSiftColRel>();
            let cx = sift_pg_base::pg::mcxt_current();
            let batch = sift_pg_f1::core::batch::sift_cbatch_create(cx, cr.schema);
            let mut sub_eb = SiftErrBuf::default();
            let st = sift_pg_f1::root::test_scope_sql::sift_rs_test_scope_entries(
                rsi.cast(),
                idx.cast(),
                cx,
                dir.add(1).cast(),
                (*dir).nsegs,
                batch.cast(),
                b0,
                if !heap.is_null() { Some(scope_vis_fetch_cb) } else { None },
                (&raw mut vctx).cast(),
                &mut sub_eb,
            );
            sift_dir_free(dir.cast());
            if !heap.is_null() {
                pg_sys::ExecDropSingleTupleTableSlot(slot);
                sift_pg_runtime::csys::vis_entry::sift_vis_end(&mut vis);
                pg_sys::table_close(heap, ACCESS_SHARE_LOCK);
            }
            sift_pg_base::pg::error::check_status(st, &sub_eb)?;
            Ok(())
        })
    },
    sift_cm_test_scope_spec: |idx, i2, out_i1, out_p2, out_i3, eb| unsafe {
        leaf_try(eb, || {
            let sp = sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(&*idx.cast::<HostRel>())
                .cast::<sift_pg_agg_plan::plan::fuse::scope::CScopeSpecsHead>();
            let n = if sp.is_null() { 0 } else { (*sp).n };
            *out_i1 = i64::from(n);
            if !sp.is_null() && i2 >= 0 && i2 < i64::from(n) {
                let s = (*sp).s[i2 as usize];
                *out_p2 = (*s).key_name.cast_mut().cast();
                *out_i3 = sift_scope_njournals(s.cast());
            }
            Ok(())
        })
    },
    sift_cm_test_segment_bound: |p1, lo, out, eb| unsafe {
        leaf_try(eb, || {
            *out = sift_pg_f1::store::eng::sift_colk_segment_bound_pack(&*p1.cast(), lo.cast());
            Ok(())
        })
    },
    sift_cm_test_set_hash: |u0, idx, eb| unsafe {
        leaf_try(eb, || {
            let mut hash = u0 as u32;
            let chg = sift_pg_f1::store::ops::CSiftDirChange {
                fn_cb: Some(set_hash),
                arg: NonNull::new((&raw mut hash).cast()),
                ..Default::default()
            };
            sift_pg_f1::store::abi::sift_dir_update(idx.cast(), &chg);
            Ok(())
        })
    },
    sift_cm_test_settle_begin: |idx, out, eb| unsafe {
        leaf_try(eb, || {
            *out = sift_pg_f1::maint::fold_hooks::sift_col_dv_settle_begin(&*idx.cast::<HostRel>()).cast();
            Ok(())
        })
    },
    sift_cm_test_settle_end: |st, eb| unsafe {
        leaf_try(eb, || {
            sift_col_dv_settle_end(st);
            Ok(())
        })
    },
    sift_cm_test_shift_partition: |pk, u1, pn, idx, eb| unsafe {
        leaf_try(eb, || {
            let mut ps = PartShift { first: pk as u32, n: u1 as u32, lo: [0; SIFT_BOUND_BYTES] };
            copy_opt(pn.cast::<u8>(), ps.lo.as_mut_ptr(), SIFT_BOUND_BYTES);
            sift_maint_lock(idx, false);
            let chg = sift_pg_f1::store::ops::CSiftDirChange {
                fn_cb: Some(shift_partition),
                arg: NonNull::new((&raw mut ps).cast()),
                ..Default::default()
            };
            sift_pg_f1::store::abi::sift_dir_update(idx.cast(), &chg);
            sift_maint_unlock(idx);
            Ok(())
        })
    },
    sift_cm_test_snapshot_key: |p0, out_u0, out_u1, out_u2, out_i1, eb| unsafe {
        leaf_try(eb, || {
            let fc = p0.cast::<pg_sys::FunctionCallInfoBaseData>();
            let snap = pg_sys::GetActiveSnapshot();
            let fkty = pg_sys::get_fn_expr_argtype((*fc).flinfo, 2);
            let arg2 = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(2);
            *out_u0 = u64::from((*snap).xmin);
            *out_u1 = u64::from((*snap).xmax);
            *out_u2 = u64::from((*snap).curcid);
            *out_i1 = match fkty {
                sift_abi::pg::INT2OID => i64::from(arg2.value as i16),
                sift_abi::pg::INT4OID => i64::from(arg2.value as i32),
                _ => arg2.value as i64,
            };
            Ok(())
        })
    },
    sift_cm_test_source_stats: |p1, b0, out_b1, out_d0, out_i1, out_p2, eb| unsafe {
        leaf_try(eb, || {
            let cx = sift_pg_base::pg::mcxt_current();
            let st = sift_pg_base::pg::server::MemoryContextAllocZero(
                cx,
                core::mem::size_of::<sift_pg_f1::core::store_card::SiftSrcStatsC>(),
            )
            .cast::<sift_pg_f1::core::store_card::SiftSrcStatsC>();
            let rel = p1.cast::<pg_sys::RelationData>();
            let is_idx = (*(*rel).rd_rel).relkind == RELKIND_INDEX;
            if b0 {
                *out_b1 = sift_pg_f1::leaf::reader_exports::sift_f1_idx_scope_stats(
                    p1.cast::<HostRel>().as_ref(),
                    st.cast::<core::mem::MaybeUninit<sift_pg_f1::core::store_card::SiftSrcStatsC>>().as_mut(),
                );
                *out_d0 = (*st).exact_frac;
            } else {
                *out_i1 = i64::from(if is_idx {
                    (*sift_f1_idx_layout(p1)).nleaves
                } else {
                    (*sift_pg_f1::dml::reader_exec::sift_f1_tbl_layout(&*p1.cast::<HostRel>())).nleaves
                });
                if is_idx {
                    sift_f1_idx_stats(p1, st.cast());
                } else {
                    sift_pg_f1::dml::reader_io::sift_f1_tbl_stats(&*p1.cast::<HostRel>(), &mut *st);
                }
                *out_p2 = st.cast();
            }
            Ok(())
        })
    },
    sift_cm_test_stats_column: |stats, col, dst| unsafe {
        let st = &*stats.cast::<sift_pg_f1::core::store_card::SiftSrcStatsC>();
        let c = col as usize;
        let out = opt_slice_mut(dst, 5);
        out[0] = st.ndistinct[c];
        out[1] = st.min[c];
        out[2] = st.max[c];
        out[3] = st.elems_per_row[c];
        out[4] = st.allvisible_frac;
    },
    sift_cm_test_tomb_channel: |p2, b0, u0, b1, u1, has_b3, b3, idx, out_u2, out_u3, eb| unsafe {
        leaf_try(eb, || {
            let log = &mut *p2.cast::<sift_pg_f1::tomb::abi::CSiftTombLog>();
            let mut ch = log.chan_copy();
            if b0 {
                ch.flags = u0 as u32;
            }
            if b1 {
                ch.base_xid = u1 as u32;
            }
            if has_b3 {
                ch.witness[0] ^= 1;
                ch.witness[1] ^= 1;
            }
            if b0 || b1 || b3 {
                sift_pg_f1::tomb::page_access::sift_tomb_set_chan(&*idx.cast::<HostRel>(), log, &ch);
            }
            let cur = log.chan_copy();
            *out_u2 = u64::from(cur.flags);
            *out_u3 = u64::from(cur.base_xid);
            Ok(())
        })
    },
    sift_cm_test_tomb_info: |p1| unsafe {
        if p1.is_null() {
            return CmTestTombInfo::default();
        }
        let (entries, recent, nentries, nrecent, generation) =
            (*p1.cast::<sift_pg_f1::tomb::abi::CSiftTombLog>()).test_info();
        CmTestTombInfo { entries, recent, nentries, nrecent, generation }
    },
    sift_cm_test_tomb_page: |rel, u0, b0, b1, out_b2, out_i1, eb| unsafe {
        leaf_try(eb, || {
            let buf = pg_sys::ReadBuffer(rel.cast(), u0 as u32);
            pg_sys::LockBuffer(
                buf,
                pg_sys::BufferLockMode(if b0 {
                    c_int::from(SIFT_BUF_LOCK_EXCLUSIVE)
                } else {
                    c_int::from(SIFT_BUF_LOCK_SHARE)
                }),
            );
            let pg = pg_sys::BufferGetPage(buf).cast::<u8>();
            let wbuf_aligned = (core::mem::size_of::<sift_pg_f1::lane::lane::CSiftWbufHeaderData>() + 7) & !7;
            let hdr_p = pg.add(24 + wbuf_aligned).cast::<CSiftTombHdr>();
            if b0 {
                let chan_off = core::mem::offset_of!(CSiftTombHdr, chan);
                pg.add(12).cast::<u16>().write_unaligned((24 + wbuf_aligned + chan_off) as u16);
                if !b1 {
                    let chan_p = (&raw mut (*hdr_p).chan).cast::<u8>();
                    opt_slice_mut(chan_p, core::mem::size_of::<sift_pg_f1::tomb::write::CSiftTombChan>()).fill(0xFF);
                }
                pg_sys::MarkBufferDirty(buf);
            }
            let used = pg.add(12).cast::<u16>().read_unaligned().saturating_sub(24) as usize;
            *out_b2 = used >= wbuf_aligned + core::mem::size_of::<CSiftTombHdr>();
            *out_i1 = i64::from((*hdr_p).chan.flags);
            pg_sys::UnlockReleaseBuffer(buf);
            Ok(())
        })
    },
    sift_cm_test_unit_page: |uv, uref, i2, p2, out, eb| unsafe {
        leaf_try(eb, || {
            *out = u64::from(sift_cunit_page_block(uv, uref as u32, i2 as u32));
            sift_cunit_page_offmask(uv, i2 as u32, p2);
            Ok(())
        })
    },
    sift_cm_test_update_dir: |p1, eb| unsafe {
        leaf_try(eb, || {
            let chg = sift_pg_f1::store::ops::CSiftDirChange::default();
            sift_pg_f1::store::abi::sift_dir_update(p1.cast(), &chg);
            Ok(())
        })
    },
    sift_cm_test_value_output: |p1, i1, i2, i3, p2, len0, out, eb| unsafe {
        leaf_try(eb, || {
            let def = &*p1.cast::<sift_pg_base::abi::sift_types::SiftColDef>();
            let d = if def.kind == SIFT_COLT_INTERVAL {
                let iv = sift_col_lanes_interval(i1, i2, i3);
                pg_sys::DirectFunctionCall1Coll(Some(pg_sys::interval_out), 0, iv.addr())
            } else {
                let num = if def.store == SIFT_COLS_STR {
                    sift_col_image_numeric(p2, len0 as u32, i2 as i32)
                } else {
                    let wide = (i128::from(i1) << 64) | i128::from(i2 as u64);
                    sift_col_w128_numeric(wide, i32::from(def.scale))
                };
                pg_sys::DirectFunctionCall1Coll(Some(pg_sys::numeric_out), 0, num)
            };
            *out = ptr::with_exposed_provenance_mut(d);
            Ok(())
        })
    },
    sift_cm_test_visibility_count: |rel, nblocks, out_u1, out_u2, eb| unsafe {
        leaf_try(eb, || {
            let (mut vis, mut cln) = (0u32, 0u32);
            sift_pg_runtime::csys::vis_entry::sift_vis_count(rel.cast(), nblocks as u32, &mut vis, &mut cln);
            *out_u1 = u64::from(vis);
            *out_u2 = u64::from(cln);
            Ok(())
        })
    },
    sift_cm_test_walk_end: |walk, eb| unsafe {
        leaf_try(eb, || {
            sift_pg_f1::tomb::entry::sift_tomb_walk_end(sift_pg_base::pg::borrow::PgRef::from_raw(walk.cast()));
            Ok(())
        })
    },
    sift_cm_test_walk_next: |log, walk, rec, n, eb| unsafe {
        leaf_try(eb, || {
            if (*walk).is_null() {
                *walk = sift_pg_f1::tomb::entry::sift_tomb_walk_begin(
                    log.cast::<sift_pg_f1::tomb::abi::CSiftTombLog>().as_mut(),
                )
                .cast();
            }
            let mut nslots = 0u32;
            let e = sift_pg_f1::tomb::entry::sift_tomb_walk_next_rec(&mut *(*walk).cast(), &mut nslots);
            if nslots > 1 {
                sift_pg_f1::dml::tomb_dv::sift_dv_decode(e, nslots, rec.cast());
            }
            *n = u64::from(nslots);
            Ok(())
        })
    },
    sift_cm_wbuf_callbacks: || (&raw const WT_CBS).cast_mut().cast(),
};
