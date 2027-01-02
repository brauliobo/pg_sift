use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_bounds(q: *const SiftAggVexpr, o: *mut CSiftSrcBound) -> c_int {
    unsafe {
        let q = &*q.cast::<CSiftAggVexprFull>();
        let nb = q.nbounds.max(0) as usize;
        let ni = q.ninsets.max(0) as usize;
        let bounds = opt_slice(q._bounds.as_ptr().cast::<CSiftAggBound>(), nb);
        let out_s = opt_slice_mut(o, nb + ni);
        for (dst, b) in out_s[..nb].iter_mut().zip(bounds) {
            *dst = CSiftSrcBound {
                slot: b.slot,
                has_lo: b.has_lo,
                has_hi: b.has_hi,
                lo: b.lo,
                hi: b.hi,
                nvals: 0,
                vals: ptr::null(),
                isnull: false,
            };
        }
        for (dst, ins) in out_s[nb..].iter_mut().zip(&q.inset[..ni]) {
            *dst = CSiftSrcBound {
                slot: ins.slot,
                has_lo: true,
                has_hi: true,
                lo: ins.vmin,
                hi: ins.vmax,
                nvals: ins.n,
                vals: ins.vals,
                isnull: false,
            };
        }
        (nb + ni) as c_int
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_input(f: *const SiftSrcFold) -> *const SiftAggInput {
    unsafe { (&raw const (*f.cast::<SiftSrcFoldData>()).input).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_joins_none(f: *const SiftSrcFold) -> bool {
    unsafe {
        let f = &*f.cast::<SiftSrcFoldData>();
        !f.pipe.is_null() && sift_agg_star_joins_none(f.a.star.cast())
    }
}

pub unsafe fn sift_srcfold_nranges(quals: *const SiftAggVexpr, set: c_int) -> c_int {
    unsafe {
        let q = &*quals.cast::<CSiftAggVexprFull>();
        opt_slice(q._sets.as_ptr().cast::<CSiftAggRangeSet>(), q.nsets.max(0) as usize)[set as usize].nranges
    }
}

pub unsafe fn sift_srcfold_nsets(quals: *const SiftAggVexpr) -> c_int {
    unsafe { (*quals.cast::<CSiftAggVexprFull>()).nsets }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_range(
    quals: *const SiftAggVexpr,
    set: c_int,
    range: c_int,
    out: *mut CSiftSrcBound,
) -> c_int {
    unsafe {
        let q = &*quals.cast::<CSiftAggVexprFull>();
        let s = &opt_slice(q._sets.as_ptr().cast::<CSiftAggRangeSet>(), q.nsets.max(0) as usize)[set as usize];
        let r = &opt_slice(s.range.cast::<CSiftAggRange>(), s.nranges.max(0) as usize)[range as usize];
        let nb = r.nbounds.max(0) as usize;
        for (dst, b) in opt_slice_mut(out, nb).iter_mut().zip(&r.bound[..nb]) {
            *dst = CSiftSrcBound {
                slot: b.slot,
                has_lo: b.has_lo,
                has_hi: b.has_hi,
                lo: b.lo,
                hi: b.hi,
                nvals: 0,
                vals: ptr::null(),
                isnull: b.isnull,
            };
        }
        r.nbounds
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_set_into(f: *mut SiftSrcFold, into: *mut SiftAggGroup) {
    unsafe { (*f.cast::<SiftSrcFoldData>()).into = into };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_tags(f: *const SiftSrcFold) -> *const u64 {
    unsafe { (*f.cast::<SiftSrcFoldData>()).tag }
}

pub unsafe fn sift_cm_fold_chunk(stats: *mut SiftAggScanStats, p1: *const SiftTidBridge) {
    unsafe {
        let s = &mut *stats.cast::<CSiftAggScanStats>();
        s.chunks += 1;
        s.bridge_tids += u64::from((*p1.cast::<CTidBridge>()).ntids);
    }
}

pub unsafe fn sift_cm_fold_arm_count(cohort: *mut SiftAggFuseCohort) -> i64 {
    unsafe { i64::from((*cohort.cast::<CSiftAggFuseCohort>()).narms) }
}

pub unsafe fn sift_cm_fold_batch(p0: *mut SiftSrcFold, p1: *const SiftAggBatch) -> CmFoldBatch {
    unsafe {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        let b = &*p1.cast::<CSiftAggBatch>();
        (*f.a.stats).batches += 1;
        f.tag = b.tag;
        CmFoldBatch {
            selection: (&raw mut f.bs).cast(),
            mask: b.mask,
            state: f.rs,
            vectors: f.vec.as_mut_ptr().cast(),
            rows: u64::from(b.n),
            ncols: i64::from(f.input.ncols),
            count_only: f.count_only,
            prefix: !f.bq_prefix.is_null(),
            qualified: !f.bq.is_null(),
            gated: !f.a.gate.is_null(),
        }
    }
}

pub unsafe fn sift_cm_fold_columns(p0: *mut SiftSrcFold, p1: *const SiftAggBatch) -> CmFoldColumns {
    unsafe {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        let b = &*p1.cast::<CSiftAggBatch>();
        CmFoldColumns {
            columns: b.col.cast(),
            raises: b.raises,
            tags: f.tag,
            scratch: f.gated_scratch.as_mut_ptr(),
            uncast: !f.bq_uncast.is_null(),
        }
    }
}

pub unsafe fn sift_cm_fold_drain_info(p0: *mut SiftSrcFold) -> CmFoldDrainInfo {
    unsafe {
        let f = &*p0.cast::<SiftSrcFoldData>();
        CmFoldDrainInfo { no_joins: !f.pipe.is_null() && sift_agg_star_joins_none(f.a.star.cast()), state: f.rs }
    }
}

pub unsafe fn sift_cm_fold_state(p0: *mut SiftSrcFold) -> *mut SiftSrcFoldState {
    unsafe { (*p0.cast::<SiftSrcFoldData>()).rs }
}

pub unsafe fn sift_cm_fold_update_stats(p0: *mut SiftSrcFold, p1: *const u64) {
    unsafe {
        let s = &mut *(*p0.cast::<SiftSrcFoldData>()).a.stats;
        let v = opt_slice(p1, 10);
        (
            s.grans,
            s.grans_pruned_zone,
            s.grans_pruned_skip,
            s.grans_pruned_search,
            s.bridge_rows,
            s.rows,
            s.heap_vet_rows,
            s.log_vet_rows,
            s.heap_reread_rows,
            s.point_rows,
        ) = (v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8], v[9]);
    }
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cm_fold_arm(
        arms: *const SiftAggScanArm,
        i0: i64,
        common: *const SiftSrcFoldArgs,
        open_fn: SiftSrcOpen,
        open_arg: *mut SiftSrcOpenArg,
    ) => {
        let idx = i0 as usize;
        let arm = &opt_slice(arms.cast::<CSiftAggScanArm>(), idx + 1)[idx];
        let cm = &*common.cast::<CSiftSrcFoldArgs>();
        let mut a = *cm;
        a.spec = arm.spec;
        a.group = arm.group.cast();
        a.stats = arm.stats;
        a.gate = if cm.is_table { ptr::null() } else { arm.gate.cast() };
        a.star = arm.star.cast();
        if cm.is_table {
            a.quals = sift_srcfold_heap_quals(cm.host, (*arm.spec).indexqual.cast());
        }
        let cx = sift_pg_agg_exec::host::sift_mem_allocset_create(
            pg_externs::CurrentMemoryContext,
            c"sift source fold arm".as_ptr(),
        );
        let af = sift_srcfold_new((&raw const a).cast::<SiftSrcFoldArgs>().as_ref(), cx.as_ref());
        sift_srcfold_run(af.as_ref(), open_fn, open_arg.as_ref());
        sift_srcfold_finish(af.as_ref());
        sift_pg_agg_exec::host::sift_cache_delete_context((*af.cast::<SiftSrcFoldData>()).cx);
    };
    pub sift_cm_fold_bind(p0: *mut SiftSrcFold, out: *mut bool) => {
        let f = p0.cast::<SiftSrcFoldData>();
        fold_bind_cols(&mut *f);
        *out = !(*f).bq.is_null();
    };
    pub sift_cm_fold_union_rows(f: *mut SiftSrcFold, rows: u64) => {
        let f = &mut *f.cast::<SiftSrcFoldData>();
        let fv = spec_fvec(&*f.a.spec) as usize;
        let av = opt_slice(f.argvec, fv + 1)[fv..].as_ptr();
        sift_clause_union_rows(f.gate_clause, av.cast(), u32::from(f.bs.n_raw), f.bs.mask.as_ptr(), rows, 0, f.gated_scratch.as_mut_ptr());
    };
    pub sift_cm_fold_refuse_nan(f: *mut SiftSrcFold, column: u64) => {
        let f = &mut *f.cast::<SiftSrcFoldData>();
        sift_agg_refuse_nan((&raw const f.vec[column as usize]).cast(), (&raw const f.bs).cast());
    };
    pub sift_cm_fold_close(src: *mut SiftAggSource) => {
        let s = src.cast::<CSiftAggSourceFull>();
        if let Some(close) = (*s).close {
            close(s);
        }
    };
    pub sift_cm_fold_count(p0: *mut SiftSrcFold, u0: u64) => {
        let f = &*p0.cast::<SiftSrcFoldData>();
        sift_agg_group_add_rows(f.a.group.cast(), u0);
    };
    pub sift_cm_fold_counts(
        p0: *mut SiftSrcFold,
        p1: *mut SiftAggSource,
        has_raise: bool,
        rcol: i64,
        rtag: u64,
        p2: *mut u64,
        cur: *mut u64,
        out: *mut bool,
    ) => {
        let f = &*p0.cast::<SiftSrcFoldData>();
        let src = p1.cast::<CSiftAggSourceFull>();
        if has_raise && let Some(raise) = (*src).raise {
            raise(src, rcol as c_int, rtag);
        }
        *out = (*src).granules.is_some();
        if let Some(granules) = (*src).granules {
            let mut g = CSiftAggGranCounts::default();
            let s = &*f.a.stats;
            let st = [
                s.grans,
                s.grans_pruned_zone,
                s.grans_pruned_skip,
                s.grans_pruned_search,
                s.bridge_rows,
                s.rows,
                s.heap_vet_rows,
                s.log_vet_rows,
                s.heap_reread_rows,
                s.point_rows,
            ];
            granules(src, &mut g);
            let cu = [
                g.read,
                g.pruned_zone,
                g.pruned_skip,
                g.pruned_search,
                g.bridge_rows,
                g.rows,
                g.vetted,
                g.log_vetted,
                g.reread,
                g.point_rows,
            ];
            opt_slice_mut(p2, 10).copy_from_slice(&st);
            opt_slice_mut(cur, 10).copy_from_slice(&cu);
        }
    };
    pub sift_cm_fold_create(
        args: *const SiftSrcFoldArgs,
        p1: *mut HostMemCtx,
        p2: *mut SiftSrcFoldState,
        own: *mut SiftRsOwned,
        out_p4: *mut *mut SiftSrcFold,
        out_p5: *mut *mut HostMemCtx,
        out_b0: *mut bool,
    ) => {
        let a = &*args.cast::<CSiftSrcFoldArgs>();
        let old = pg_externs::CurrentMemoryContext;
        pg_externs::CurrentMemoryContext = p1;
        let f = pg::MemoryContextAllocAligned(
            p1.cast(),
            size_of::<SiftSrcFoldData>(),
            core::mem::align_of::<SiftSrcFoldData>(),
            pg::MCXT_ALLOC_ZERO as c_int,
        )
        .cast::<SiftSrcFoldData>();
        (*f).a = *a;
        (*f).cx = p1;
        (*f).rs = p2;
        (*f).own = own;
        fold_setup_quals(&mut *f);
        let spec = &*a.spec;
        (*f).count_only = a.gate.is_null()
            && spec.scope_weights.is_null()
            && a.emit.is_none()
            && !spec.rows
            && spec.ext.is_null()
            && spec.vqual.is_null()
            && (*f).residual.is_null()
            && sift_agg_spec_count_only(a.spec.cast());
        (*f).keyvec = pg_server::MemoryContextAllocZero(
            p1,
            spec.keys.len().max(1) * size_of::<*mut CSiftVec>(),
        )
        .cast();
        (*f).argvec = pg_server::MemoryContextAllocZero(
            p1,
            (spec_nvec(spec).max(1) as usize) * size_of::<*mut CSiftVec>(),
        )
        .cast();
        *out_p4 = f.cast();
        *out_p5 = old;
        *out_b0 = (*f).count_only;
    };
    pub sift_cm_fold_derive(p0: *mut SiftSrcFold) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        let target = if !f.pipe.is_null() {
            ptr::null_mut()
        } else if f.a.emit.is_none() {
            f.a.group
        } else {
            f.into
        };
        sift_agg_derive_batch(target.cast(), f.derived, f.nderived, &mut f.bs, f.argvec.cast());
        let spec = &*f.a.spec;
        if spec.affine && !sift_vx_affine_check_range((*f.keyvec).as_ref(), Some(&f.bs), spec.aff_lo, spec.aff_hi) {
            raise_pg_err(
                pg::ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE,
                if spec.aff_type == INT8OID { "bigint out of range" } else { "integer out of range" },
                None,
            );
        }
    };
    pub sift_cm_fold_drain(p0: *mut SiftSrcFold, p1: *mut SiftAggSource) => {
        let f = p0.cast::<SiftSrcFoldData>();
        let src = p1.cast::<CSiftAggSourceFull>();
        let mut b = CSiftAggBatch::new_zeroed();
        let mut ctx = [0u64; 16];
        let relid = (*(*f).a.host.cast::<pg::RelationData>()).rd_id;
        sift_pg_col::host::sys::sift_errctx_push_diagnostic(ctx.as_mut_ptr().cast(), relid);
        let res = sift_pg_base::pg::guard(|| {
            if let Some(next) = (*src).next {
                while next(src, &mut b) {
                    sift_srcfold_batch(p0.as_ref(), (&raw const b).cast::<SiftAggBatch>().as_ref());
                }
            }
        });
        sift_pg_col::host::sys::sift_errctx_pop(ctx.as_mut_ptr().cast());
        if let Err(e) = res {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(sift_host::SiftError::from(e)));
        }
    };
    pub sift_cm_fold_emit(p0: *mut SiftSrcFold, b_n: u64) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        for bn in opt_slice_mut(f.bins, f.nbins.max(0) as usize) {
            let mut er = 0u32;
            let st = sift_datebin_batch(&bn.bin, &f.bs, &*bn.src, bn.out, &mut er);
            sift_datebin_raise(st);
            bn.vec = pg_unwrap(CSiftVec::from_parts(CSiftVecParts {
                data: bn.out.cast(),
                r#type: SVEC_I64,
                ..(*bn.src).parts()
            }));
        }
        if let Some(emit) = f.a.emit {
            if !f.scope_member.is_null() {
                sift_agg_scope_emit(
                    (*f.a.spec).scope_weights.cast(),
                    f.scope_member.cast(),
                    (&raw const f.bs).cast(),
                    f.keyvec.cast(),
                    f.argvec.cast(),
                    Some(emit),
                    f.a.emit_arg,
                );
            } else {
                emit(f.a.emit_arg, &f.bs, f.keyvec, f.argvec);
            }
        } else if !f.pipe.is_null() {
            if !f.a.rows.is_null() {
                let n = b_n as usize;
                opt_slice_mut(f.tidvec.data_mut_ptr().cast::<u64>(), n).copy_from_slice(opt_slice(f.tag, n));
                f.tidvec.truncate(b_n as u16);
            }
            sift_agg_pipe_run(f.pipe, f.fact.cast_const().cast(), &mut f.bs);
        } else if !f.scope_member.is_null() {
            sift_agg_scope_fold(
                (*f.a.spec).scope_weights.cast(),
                f.scope_member.cast(),
                f.a.group.cast(),
                (&raw const f.bs).cast(),
                f.keyvec.cast(),
                f.argvec.cast(),
            );
        } else {
            sift_agg_group_update(f.a.group.cast(), (&raw const f.bs).cast(), f.keyvec.cast(), f.argvec.cast());
        }
    };
    pub sift_cm_fold_filter(p0: *mut SiftSrcFold) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        sift_agg_bq_filter(f.bq.cast(), (&raw mut f.bs).cast());
    };
    pub sift_cm_fold_finish(p0: *mut SiftSrcFold) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        sift_agg_pipe_finish(f.pipe);
    };
    pub sift_cm_fold_gate(p0: *mut SiftSrcFold, allowed: *mut u64) => {
        let f = &*p0.cast::<SiftSrcFoldData>();
        let fv = spec_fvec(&*f.a.spec) as usize;
        let av = opt_slice(f.argvec, fv + 1)[fv..].as_ptr();
        sift_clause_eval(f.a.gate, av.cast(), u32::from(f.bs.n_raw), ptr::null(), allowed);
    };
    pub sift_cm_fold_gates(fold: *mut SiftSrcFold) => {
        let f = &mut *fold.cast::<SiftSrcFoldData>();
        let spec = &*f.a.spec;
        let nf = spec.nfilters.max(0) as usize;
        f.gate_clause = pg_server::MemoryContextAlloc(f.cx, nf.max(1) * size_of::<CSiftClause>()).cast();
        let flts = PgListRef::<pg::Node>::from_raw(spec.filter.cast());
        let gates = opt_slice_mut(f.gate_clause, nf);
        for (g, cl) in flts.iter().take(nf).enumerate() {
            let cl_ptr = cl.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
            if !sift_agg_clause_bind(f.cx.cast(), cl_ptr, (spec as *const CSiftAggSpec).cast(), (&raw mut gates[g]).cast()) {
                let lbl = rel_label(spec.relid);
                raise_pg_err(
                    pg::ERRCODE_INTERNAL_ERROR,
                    &format!("the FILTER clause {g} of the aggregate scan of {lbl} is not compiled"),
                    None,
                );
            }
        }
    };
    pub sift_cm_fold_heap_quals(indexqual: *const PgList, host: *mut HostRel, out: *mut *mut PgList) => {
        let mut q: *mut PgList = ptr::null_mut();
        for n in PgListRef::<pg::Node>::from_raw(indexqual.cast()).iter().flatten() {
            q = pg_server::lappend(q, fold_heap_vars_mut(n.as_ptr(), host.cast()).cast());
        }
        *out = q;
    };
    pub sift_cm_fold_open(
        p0: *mut SiftSrcFold,
        open_fn: SiftSrcOpen,
        open_arg: *mut SiftSrcOpenArg,
        out: *mut *mut SiftAggSource,
    ) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        let texts = if !f.bq_prefix.is_null() { f.bq_prefix } else { f.bq };
        let src = open_fn(open_arg, (&raw const f.input).cast(), f.quals.cast(), texts);
        f.src = src;
        *out = src;
    };
    pub sift_cm_fold_prefix(p0: *mut SiftSrcFold) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        sift_agg_bq_filter(f.bq_prefix.cast(), (&raw mut f.bs).cast());
    };
    pub sift_cm_fold_scan_end(p0: *mut SiftSrcFold) => {
        let f = &*p0.cast::<SiftSrcFoldData>();
        if !f.pipe.is_null() {
            sift_agg_star_scan_end(f.a.star.cast(), f.pipe.cast());
        }
    };
    pub sift_cm_fold_scan_quals(nkeys: i64, keys: *mut pg::ScanKeyData, p0: *mut HostRel, out: *mut *mut PgList) => {
        let mut q: *mut PgList = ptr::null_mut();
        for k in opt_slice(keys, nkeys.max(0) as usize) {
            if k.sk_strategy != COL_STRAT_JSONB_EXISTS && k.sk_strategy != COL_STRAT_JSONB_TYPE {
                q = pg_server::lappend(q, fold_key_clause(&*p0.cast::<pg::RelationData>(), k).cast());
            }
        }
        *out = q;
    };
    pub sift_cm_fold_uncast(p0: *mut SiftSrcFold, p1: *mut CSiftBatchSel) => {
        let f = &*p0.cast::<SiftSrcFoldData>();
        sift_agg_bq_filter(f.bq_uncast.cast(), p1.cast());
    };
    pub sift_cm_fold_vectors(p0: *mut SiftSrcFold, old_cx: *mut HostMemCtx) => {
        let f = &mut *p0.cast::<SiftSrcFoldData>();
        for i in 0..f.input.ncols.max(0) as usize {
            f.vec[i] = pg_unwrap(CSiftVec::from_parts(CSiftVecParts { r#type: f.input.col[i].r#type, ..f.vec[i].parts() }));
            if !f.input.col[i].path.is_null() && !f.residual.is_null() {
                let lbl = rel_label((*f.a.spec).relid);
                raise_pg_err(
                    pg::ERRCODE_INTERNAL_ERROR,
                    &format!("a member of a document of {lbl} is read for rows a qual of the fold leaves out"),
                    None,
                );
            }
        }
        pg_externs::CurrentMemoryContext = old_cx;
    };
}
