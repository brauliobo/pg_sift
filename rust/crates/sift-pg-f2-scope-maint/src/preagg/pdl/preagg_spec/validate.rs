use crate::preagg::pdl::preagg_spec::*;
use sift_pg_base::zero::FromZeros;
pub(super) fn preagg_spec(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    s: *mut CPreaggIndexSpec,
) -> Result<Option<String>, SiftError> {
    unsafe {
        let opt = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>();
        let measures = pa_opt_str(opt, |o| o.measures);
        let sketches = pa_opt_str(opt, |o| o.sketches);
        let grouping_sets = pa_opt_str(opt, |o| o.grouping_sets);
        let base_ref = &*base;
        let store = base_ref.store.cast();
        let mut phys_schema = *(sift_pdl_schema(store) as *const CColSchema);
        phys_schema.ncols = sift_pdl_store_ncols(store) as i32;
        let schema_v = crate::f2::preagg::views::PreaggSchemaView::new(&phys_schema);
        let schema: *const CColSchema = &phys_schema;
        let mut d = PreaggDecl::default();
        if let Some(why) = read_decl(opt, &mut d)? {
            return Ok(Some(why));
        }
        d.paths.measures = d.measures.as_ptr();
        d.paths.dims = d.dims.as_ptr();
        let pr = sift_pdl_pg_relation_get_index_predicate(index.cast())?;
        if !sift_derived_predicate_ok(pr.cast(), true) {
            return Ok(Some(
                "A preaggregate predicate must use immutable, leakproof built-in functions."
                    .to_owned(),
            ));
        }
        let mut paths = <CPdlPaths as FromZeros>::new_zeroed();
        let why_p = sift_preagg_paths_validate(
            schema.cast(),
            (&raw const d.paths).cast(),
            (&raw mut paths).cast(),
        );
        if !why_p.is_null() {
            return Ok(Some(cstr_to_str(why_p).to_owned()));
        }
        let keys = sift_pdl_index_nkeys(index.cast()) as usize;
        let ex = sift_pdl_pg_relation_get_index_expressions(index.cast())?;
        let exprs = ex as *const u8;
        let indkey = sift_pdl_indkey(index.cast());
        let base_leaf = base_ref.leaf;
        let indkey_s = sift_pg_base::guard::opt_slice(indkey, keys);
        let mut expr_iter = sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(exprs.cast());
        for i in 0..keys {
            let mut att = indkey_s[i];
            let kind = if att > 0 {
                let lf = i32::from(*base_leaf.add(att as usize));
                schema_v.col_i32(lf).map_or(0, |col| {
                    sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as i32
                })
            } else {
                let e = expr_iter.next().unwrap_or(core::ptr::null_mut());
                expression_dimension(e.cast(), &mut att)?
            };
            if att <= 0
                || !sift_rs_preagg_spec_add_dim(
                    s,
                    i32::from(*base_leaf.add(att as usize)),
                    kind as u8,
                )
            {
                return Ok(Some(
                    "Index keys must be supported scalar dimensions or date_trunc of a timestamp."
                        .to_owned(),
                ));
            }
        }
        let mut elem_dims = [0; SIFT_PREAGG_MAX_DIMS];
        let mut nelem_dims = 0usize;
        for pass in 0..2 {
            for i in 0..(d.paths.ndims as usize) {
                let lf = paths.dim[i];
                let col_opt = schema_v.col_i32(lf);
                let is_fact = col_opt.is_some_and(|col| col.parent < 0);
                if is_fact != (pass == 0) {
                    continue;
                }
                let kind = col_opt.map_or(PDL_PDIM_DICT32, |col| {
                    sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as u8
                });
                if !sift_rs_preagg_spec_add_dim(s, lf, kind) {
                    return Ok(Some("Too many dimensions.".to_owned()));
                }
                if !is_fact {
                    elem_dims[nelem_dims] = lf;
                    nelem_dims += 1;
                }
            }
        }
        let s_ref = &mut *s;
        let nbase_dims = s_ref.plan.cube[0].ndims;
        let measure_s = sift_pg_base::guard::opt_slice(paths.measure, d.paths.nmeasures as usize);
        for m in 0..(d.paths.nmeasures as usize) {
            if d.filter_expr[m].is_null() {
                continue;
            }
            let func = d.measures[m].func;
            let mleaf = if func == SPM_COUNT_STAR {
                SIFT_PREAGG_COND_COUNT_STAR as i32
            } else {
                measure_s[m]
            };
            let mkind = if func == SPM_COUNT_STAR {
                0
            } else {
                schema_v.col_i32(mleaf).map_or(0, |col| {
                    sift_rs_preagg_spec_measure_kind(core::ptr::from_ref(col))
                })
            };
            let mut cp = <SiftPreaggCondPredC as FromZeros>::new_zeroed();
            if paths.group < 0
                && func != SPM_COUNT_DISTINCT
                && (func == SPM_COUNT_STAR || mkind != 0)
                && preagg_cond_parse_raw_rs(d.filter_expr[m], heap, base_leaf, schema, &mut cp)?
            {
                let cur_n = s_ref.ncond_streams;
                let found = sift_preagg_cond_find_stream(
                    s_ref.cond_streams.as_ptr().cast(),
                    cur_n,
                    &cp,
                    mleaf,
                    func == SPM_COUNT_STAR,
                );
                if found < 0 && (cur_n as usize) < SIFT_PREAGG_COND_MAX_STREAMS {
                    let mut desc = [0u8; 344];
                    sift_pg_base::guard::copy_opt(
                        (&raw const cp).cast::<u8>(),
                        desc.as_mut_ptr(),
                        size_of::<SiftPreaggCondPredC>(),
                    );
                    core::ptr::write_unaligned(
                        desc.as_mut_ptr().add(336).cast::<u16>(),
                        mleaf as u16,
                    );
                    desc[338] = mkind;
                    s_ref.cond_streams[cur_n as usize] = desc;
                    s_ref.ncond_streams += 1;
                    for t in 0..(cp.nterms as usize) {
                        let nb = bms_add_pg(s_ref.input_leaves, i32::from(cp.terms[t].leaf))?;
                        s_ref.input_leaves = nb;
                    }
                    if func != SPM_COUNT_STAR {
                        let nb = bms_add_pg(s_ref.input_leaves, mleaf)?;
                        s_ref.input_leaves = nb;
                    }
                    continue;
                }
                if found >= 0 {
                    continue;
                }
            }
            let _ = walk_filter_columns(d.filter_expr[m].cast(), (&raw mut d.filters).cast());
        }
        let heap_oid = rel_oid(heap.cast());
        for &name in &d.filters {
            let an = sift_pdl_pg_get_attnum(name.cast(), u64::from(heap_oid))?;
            let att = an as i16;
            let lf = if att > 0 {
                i32::from(*base_leaf.add(att as usize))
            } else {
                -1
            };
            if let Some(col) = schema_v.col_i32(lf) {
                if !sift_rs_preagg_spec_add_dim(
                    s,
                    lf,
                    sift_preagg_filter_kind(core::ptr::from_ref(col).cast()) as u8,
                ) {
                    return Ok(Some(
                        "FILTER must read supported base columns that fit in the index dimensions."
                            .to_owned(),
                    ));
                }
            } else {
                return Ok(Some(
                    "FILTER must read supported base columns that fit in the index dimensions."
                        .to_owned(),
                ));
            }
        }
        if !sketches.is_null() {
            let items = option_items(sketches)?;
            for item in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(items.cast()) {
                let mut kll = false;
                let lf = sketch_leaf(item, &mut kll);
                let s_ref = &mut *s;
                let nsk = s_ref.plan.cube[0].nsketches as usize;
                if lf.is_null() || nsk == SIFT_PREAGG_MAX_SKETCHES {
                    return Ok(Some(
                        "Expected hll(column) or kll(column) in sketches.".to_owned(),
                    ));
                }
                let why_sk = sift_preagg_sketch_path(
                    schema.cast(),
                    paths.group,
                    lf,
                    kll,
                    SIFT_KLL_K_DEFAULT,
                    (&raw mut s_ref.plan.sketches[0][nsk]),
                );
                if !why_sk.is_null() {
                    return Ok(Some(cstr_to_str(why_sk).to_owned()));
                }
                s_ref.plan.cube[0].nsketches += 1;
                s_ref.stream_caps.sketch_flags |= SIFT_PSTREAM_MERGE_ONLY;
                s_ref.stream_caps.summary_flags |= SIFT_PSTREAM_MERGE_ONLY;
            }
        }
        let mut include_leaves = [0; SIFT_PREAGG_MAX_MEAS];
        let mut ninclude = 0usize;
        if measures.is_null() {
            let natts = sift_pdl_index_natts(index.cast()) as usize;
            for i in keys..natts {
                if ninclude >= SIFT_PREAGG_MAX_MEAS {
                    return Ok(Some(
                        "INCLUDE columns must be supported numeric measures.".to_owned(),
                    ));
                }
                let att = *indkey.add(i);
                include_leaves[ninclude] = i32::from(*base_leaf.add(att as usize));
                ninclude += 1;
            }
        }
        let fin_why = sift_rs_preagg_spec_finalize_body(
            s,
            index,
            base,
            schema,
            (&raw const d.paths).cast(),
            (&raw const paths).cast(),
            !measures.is_null(),
            include_leaves.as_ptr(),
            ninclude as i32,
            elem_dims.as_ptr(),
            nelem_dims as i32,
        );
        if !fin_why.is_null() {
            return Ok(Some(cstr_to_str(fin_why).to_owned()));
        }
        if !grouping_sets.is_null() {
            if !d.paths.unnest.is_null()
                || !d.paths.list_lookup.is_null()
                || !d.paths.element_enum.is_null()
            {
                return Ok(Some(
                    "grouping_sets is not supported with unnest, list_lookup, or element_enum."
                        .to_owned(),
                ));
            }
            let mut dim_names =
                [ptr::null::<c_char>(); SIFT_PREAGG_MAX_CUBES * SIFT_PREAGG_MAX_DIMS];
            let mut set_ndims = [0; SIFT_PREAGG_MAX_CUBES];
            let mut set_idx = [0; SIFT_PREAGG_MAX_CUBES * SIFT_PREAGG_MAX_DIMS];
            let (mut nsets, mut why_gs) = (0, ptr::null());
            sift_rs_preagg_parse_grouping_sets(
                grouping_sets,
                dim_names.as_mut_ptr(),
                set_ndims.as_mut_ptr(),
                &mut nsets,
                &mut why_gs,
            )?;
            if !why_gs.is_null() {
                return Ok(Some(cstr_to_str(why_gs).to_owned()));
            }
            let tmpl = (*s).plan.cube[0];
            for k in 0..(nsets as usize) {
                for j in 0..(set_ndims[k] as usize) {
                    let name = dim_names[k * SIFT_PREAGG_MAX_DIMS + j];
                    let an = sift_pdl_pg_get_attnum(name.cast(), u64::from(heap_oid))?;
                    let att = an as i16;
                    let lf = if att > 0 {
                        i32::from(*base_leaf.add(att as usize))
                    } else {
                        -1
                    };
                    let mut at = -1i32;
                    if lf >= 0 {
                        for idx in 0..(nbase_dims as usize) {
                            if i32::from(tmpl.dim_leaf[idx]) == lf {
                                at = idx as i32;
                                break;
                            }
                        }
                    }
                    if at < 0 {
                        return Ok(Some(format!(
                            "grouping_sets dimension \"{}\" is not an index key or dims column.",
                            cstr_to_str(name)
                        )));
                    }
                    set_idx[k * SIFT_PREAGG_MAX_DIMS + j] = at;
                }
            }
            let gs_why = sift_rs_preagg_spec_apply_grouping_sets(
                s,
                schema,
                (&raw const d.paths).cast(),
                (&raw const paths).cast(),
                c_int::from(nbase_dims),
                set_ndims.as_ptr(),
                set_idx.as_ptr(),
                nsets,
            );
            if !gs_why.is_null() {
                return Ok(Some(cstr_to_str(gs_why).to_owned()));
            }
        }
        Ok(None)
    }
}
pub(crate) fn preagg_index_uses_part_partials_rs(
    base: *const CDerivedBase,
    index: *mut sift_abi::HostRel,
) -> Result<bool, SiftError> {
    unsafe {
        if preagg_index_granularity_rs(index.cast()) != PDL_PREAGG_PART {
            return Ok(false);
        }
        if !base.is_null()
            && !((*base).rel).is_null()
            && rel_kind((*base).rel.cast()) == PDL_RELKIND_RELATION
        {
            return Ok(true);
        }
        let opt = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>();
        if opt.is_null() {
            return Ok(false);
        }
        let mut d = PreaggDecl::default();
        if read_decl(opt, &mut d)?.is_some() {
            return Ok(false);
        }
        if !d.paths.list_lookup.is_null()
            || (!d.paths.unnest.is_null() && (!d.paths.element_enum.is_null() || d.paths.per_fact))
        {
            return Ok(true);
        }
        for m in 0..(d.paths.nmeasures as usize) {
            if d.measures[m].func == SPM_MIN || d.measures[m].func == SPM_MAX {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
/* ---- C-ABI Exports ---- */
pub unsafe extern "C" fn sift_preagg_validate_measures(value: *const c_char) {
    pg_call(|| {
        let mut decl = PreaggDecl::default();
        if !read_measures(&mut decl, value)? {
            ereport_err(
                PDL_ERR_INVALID_PARAM,
                "invalid preaggregate measures",
                Some(
                    "Expected count, sum, avg, min, max, count(DISTINCT ...), buckets, or per_fact.",
                ),
                None,
            )?;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_preagg_validate_dims(value: *const c_char) {
    pg_call(|| {
        let _ = dimension_names(value)?;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_preagg_validate_unnest(value: *const c_char) {
    if !value.is_null() && unsafe { cstr_to_str(value) }.trim().is_empty() {
        pg_call(|| {
            ereport_err(
                PDL_ERR_INVALID_PARAM,
                "empty preaggregate unnest path",
                None,
                None,
            )
        });
    }
}
pub unsafe extern "C" fn sift_preagg_validate_grouping_sets(value: *const c_char) {
    unsafe {
        if value.is_null() {
            return;
        }
        pg_call(|| {
            let mut why = ptr::null();
            (sift_rs_preagg_parse_grouping_sets(
                value,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut why,
            ))?;
            if !why.is_null() {
                ereport_err(
                    PDL_ERR_INVALID_PARAM,
                    "invalid preaggregate grouping_sets",
                    Some(cstr_to_str(why)),
                    None,
                )?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_preagg_validate_sketches(value: *const c_char) {
    pg_call(|| {
        let items = option_items(value)?;
        let it = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(items.cast()) };
        let n = it.len();
        for item in it {
            let mut kll = false;
            if sketch_leaf(item, &mut kll).is_null() || n > SIFT_PREAGG_MAX_SKETCHES {
                ereport_err(
                    PDL_ERR_INVALID_PARAM,
                    "invalid preaggregate sketches",
                    Some("Expected hll(column) or kll(column)."),
                    None,
                )?;
            }
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_preagg_index_base_error(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
) -> *const c_char {
    pg_call_val(|| {
        let mut spec = <CPreaggIndexSpec as FromZeros>::new_zeroed();
        match preagg_spec(heap, index, base, &mut spec)? {
            Some(why) => Ok(pstrdup_str(&why)?.cast_const()),
            None => Ok(ptr::null()),
        }
    })
}
pub unsafe extern "C" fn sift_preagg_index_prepare(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    creating: bool,
) -> *mut c_void {
    unsafe {
        pg_call_val(|| {
            let s = palloc_pg(size_of::<CPreaggIndexSpec>(), true)?.cast::<CPreaggIndexSpec>();
            if let Some(why) = preagg_spec(heap, index, base, s)? {
                if creating {
                    ereport_err(
                        PDL_ERR_INVALID_OBJ_DEF,
                        "unsupported sift_preagg index definition",
                        Some(&why),
                        None,
                    )?;
                }
                return Ok(ptr::null_mut());
            }
            if creating && sift_pdl_parallel_mode() == 0 {
                sift_list_lookup_ddl(&(*s).lookup);
            }
            let pr = sift_pdl_pg_relation_get_index_predicate(index.cast())?;
            sift_rs_preagg_spec_prepare_finish(
                s,
                base,
                preagg_index_granularity_rs(index.cast()),
                pr.cast(),
            );
            Ok(s.cast())
        })
    }
}
