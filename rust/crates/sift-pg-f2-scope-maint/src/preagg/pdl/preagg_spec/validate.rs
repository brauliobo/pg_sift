use crate::preagg::pdl::preagg_spec::*;
use sift_pg_base::zero::FromZeros;
pub(super) fn preagg_spec(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    s: &mut CPreaggIndexSpec,
) -> Result<Option<String>, SiftError> {
    unsafe {
        let heap = heap.as_ptr();
        let index = index.as_ptr();
        let opt = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>().as_ref();
        let measures = pa_opt_str(opt, |o| o.measures);
        let sketches = pa_opt_str(opt, |o| o.sketches);
        let grouping_sets = pa_opt_str(opt, |o| o.grouping_sets);
        let base_ref = base;
        let base = ptr::from_ref(base);
        let s: *mut CPreaggIndexSpec = ptr::from_mut(s);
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
        if !sift_derived_predicate_ok(sift_pg_base::pg::borrow::PgRef::from_raw(pr.cast()), true) {
            return Ok(Some("A preaggregate predicate must use immutable, leakproof built-in functions.".to_owned()));
        }
        let mut paths = <CPdlPaths as FromZeros>::new_zeroed();
        let why_p = sift_preagg_paths_validate(
            schema.cast::<crate::preagg::decl::SiftColSchema>().as_ref(),
            &*(&raw const d.paths).cast(),
            &mut *(&raw mut paths).cast(),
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
                schema_v.col_i32(lf).map_or(0, |col| sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as i32)
            } else {
                let e = expr_iter.next().unwrap_or(core::ptr::null_mut());
                expression_dimension(e.cast::<sift_abi::PgNode>().as_ref(), &mut att)?
            };
            if att <= 0 || !sift_rs_preagg_spec_add_dim(&mut *s, i32::from(*base_leaf.add(att as usize)), kind as u8) {
                return Ok(Some(
                    "Index keys must be supported scalar dimensions or date_trunc of a timestamp.".to_owned(),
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
                let kind = col_opt
                    .map_or(PDL_PDIM_DICT32, |col| sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as u8);
                if !sift_rs_preagg_spec_add_dim(&mut *s, lf, kind) {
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
            let mleaf = if func == SPM_COUNT_STAR { SIFT_PREAGG_COND_COUNT_STAR as i32 } else { measure_s[m] };
            let mkind = if func == SPM_COUNT_STAR {
                0
            } else {
                schema_v.col_i32(mleaf).map_or(0, |col| sift_rs_preagg_spec_measure_kind(col))
            };
            let mut cp = <SiftPreaggCondPredC as FromZeros>::new_zeroed();
            if paths.group < 0
                && func != SPM_COUNT_DISTINCT
                && (func == SPM_COUNT_STAR || mkind != 0)
                && preagg_cond_parse_raw_rs(d.filter_expr[m], &*heap, base_leaf, &*schema, &mut cp)?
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
                    core::ptr::write_unaligned(desc.as_mut_ptr().add(336).cast::<u16>(), mleaf as u16);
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
            let _ = walk_filter_columns(d.filter_expr[m].cast::<sift_abi::PgNode>().as_ref(), &mut d.filters);
        }
        let heap_oid = rel_oid(heap.cast());
        for name in &d.filters {
            let an = sift_pdl_pg_get_attnum(name.as_ptr(), u64::from(heap_oid))?;
            let att = an as i16;
            let lf = if att > 0 { i32::from(*base_leaf.add(att as usize)) } else { -1 };
            if let Some(col) = schema_v.col_i32(lf) {
                if !sift_rs_preagg_spec_add_dim(
                    &mut *s,
                    lf,
                    sift_preagg_filter_kind(core::ptr::from_ref(col).cast::<crate::preagg::decl::SiftColDef>().as_ref())
                        as u8,
                ) {
                    return Ok(Some(
                        "FILTER must read supported base columns that fit in the index dimensions.".to_owned(),
                    ));
                }
            } else {
                return Ok(Some(
                    "FILTER must read supported base columns that fit in the index dimensions.".to_owned(),
                ));
            }
        }
        if sketches.is_some() {
            let items = option_items(sketches)?;
            for item in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(items.as_ptr().cast()) {
                let mut kll = false;
                let lf = sketch_leaf(item, &mut kll);
                let s_ref = &mut *s;
                let nsk = s_ref.plan.cube[0].nsketches as usize;
                if lf.is_null() || nsk == SIFT_PREAGG_MAX_SKETCHES {
                    return Ok(Some("Expected hll(column) or kll(column) in sketches.".to_owned()));
                }
                let why_sk = sift_preagg_sketch_path(
                    schema.cast::<crate::preagg::decl::SiftColSchema>().as_ref(),
                    paths.group,
                    sift_pg_base::pg::borrow::PgRef::from_raw(lf.cast_mut()).unwrap(),
                    kll,
                    SIFT_KLL_K_DEFAULT,
                    &mut s_ref.plan.sketches[0][nsk],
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
        if measures.is_none() {
            let natts = sift_pdl_index_natts(index.cast()) as usize;
            for i in keys..natts {
                if ninclude >= SIFT_PREAGG_MAX_MEAS {
                    return Ok(Some("INCLUDE columns must be supported numeric measures.".to_owned()));
                }
                let att = *indkey.add(i);
                include_leaves[ninclude] = i32::from(*base_leaf.add(att as usize));
                ninclude += 1;
            }
        }
        let fin_why = sift_rs_preagg_spec_finalize_body(
            &mut *s,
            &*index,
            &*base,
            &*schema,
            &*((&raw const d.paths).cast()),
            &*((&raw const paths).cast()),
            measures.is_some(),
            &include_leaves[..ninclude],
            &elem_dims[..nelem_dims],
        );
        if !fin_why.is_null() {
            return Ok(Some(cstr_to_str(fin_why).to_owned()));
        }
        if let Some(grouping_sets) = grouping_sets {
            if !d.paths.unnest.is_null() || !d.paths.list_lookup.is_null() || !d.paths.element_enum.is_null() {
                return Ok(Some(
                    "grouping_sets is not supported with unnest, list_lookup, or element_enum.".to_owned(),
                ));
            }
            let sets = match parse_grouping_sets(sift_pg_base::guard::cstr_or_empty(grouping_sets.as_ptr())) {
                Ok(sets) => sets,
                Err(why) => return Ok(Some(why)),
            };
            let cube = &(*s).plan.cube[0];
            let base_dims = &cube.dim_leaf[..usize::from(nbase_dims)];
            let mut set_dims = Vec::with_capacity(sets.len());
            for names in &sets {
                let mut dims = Vec::with_capacity(names.len());
                for name in names {
                    let att = sift_pdl_pg_get_attnum(pstrdup_str(name)?.cast(), u64::from(heap_oid))? as i16;
                    let leaf = if att > 0 { i32::from(*base_leaf.add(att as usize)) } else { -1 };
                    let Some(at) = base_dims.iter().position(|&dim| i32::from(dim) == leaf) else {
                        return Ok(Some(format!(
                            "grouping_sets dimension \"{name}\" is not an index key or dims column."
                        )));
                    };
                    dims.push(at);
                }
                set_dims.push(dims);
            }
            let why = sift_rs_preagg_spec_apply_grouping_sets(
                &mut *s,
                &*schema,
                &*((&raw const d.paths).cast()),
                &*((&raw const paths).cast()),
                base_dims.len(),
                &set_dims,
            )?;
            if let Some(why) = why {
                return Ok(Some(why.to_owned()));
            }
        }
        Ok(None)
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) preagg_index_uses_part_partials_rs(base: Option<&CDerivedBase>, index: &sift_abi::HostRel,) -> Result<bool, SiftError> => { { let index = index.as_ptr(); if preagg_index_granularity_rs(&*index.cast::<sift_abi::HostRel>()) != PDL_PREAGG_PART { return Ok(false); } if base.is_some_and(|base| !base.rel.is_null() && rel_kind(base.rel.cast()) == PDL_RELKIND_RELATION) { return Ok(true); } let Some(opt) = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>().as_ref() else { return Ok(false); }; let mut d = PreaggDecl::default(); if read_decl(Some(opt), &mut d)?.is_some() { return Ok(false); } if !d.paths.list_lookup.is_null() || (!d.paths.unnest.is_null() && (!d.paths.element_enum.is_null() || d.paths.per_fact)) { return Ok(true); } for m in 0..(d.paths.nmeasures as usize) { if d.measures[m].func == SPM_MIN || d.measures[m].func == SPM_MAX { return Ok(true); } } Ok(false) } };
}
/* ---- C-ABI Exports ---- */
pub extern "C" fn sift_preagg_validate_measures(value: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) {
    pg_call(|| {
        let mut decl = PreaggDecl::default();
        if !read_measures(&mut decl, unsafe { opt_c_str(value.map_or(ptr::null(), |p| p.as_ptr().cast_const())) })? {
            ereport_err(
                PDL_ERR_INVALID_PARAM,
                "invalid preaggregate measures",
                Some("Expected count, sum, avg, min, max, count(DISTINCT ...), buckets, or per_fact."),
                None,
            )?;
        }
        Ok(())
    });
}
pub extern "C" fn sift_preagg_validate_dims(value: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) {
    pg_call(|| {
        let _ = dimension_names(unsafe { opt_c_str(value.map_or(ptr::null(), |p| p.as_ptr().cast_const())) })?;
        Ok(())
    });
}
pub extern "C" fn sift_preagg_validate_unnest(value: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) {
    if let Some(value) = value
        && unsafe { cstr_to_str(value.as_ptr().cast_const()) }.trim().is_empty()
    {
        pg_call(|| ereport_err(PDL_ERR_INVALID_PARAM, "empty preaggregate unnest path", None, None));
    }
}
pub extern "C" fn sift_preagg_validate_grouping_sets(value: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) {
    let Some(value) = value else { return };
    pg_call(|| {
        if let Err(why) =
            parse_grouping_sets(unsafe { sift_pg_base::guard::cstr_or_empty(value.as_ptr().cast_const()) })
        {
            ereport_err(PDL_ERR_INVALID_PARAM, "invalid preaggregate grouping_sets", Some(&why), None)?;
        }
        Ok(())
    });
}
pub extern "C" fn sift_preagg_validate_sketches(value: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) {
    pg_call(|| {
        let items = option_items(unsafe { opt_c_str(value.map_or(ptr::null(), |p| p.as_ptr().cast_const())) })?;
        let it = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(items.as_ptr().cast()) };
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
pub extern "C" fn sift_preagg_index_base_error(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
) -> *const c_char {
    pg_call_val(|| {
        let mut spec = <CPreaggIndexSpec as FromZeros>::new_zeroed();
        match preagg_spec(heap, index, base, &mut spec)? {
            Some(why) => Ok(pstrdup_str(&why)?.cast_const()),
            None => Ok(ptr::null()),
        }
    })
}
pub extern "C" fn sift_preagg_index_prepare(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    creating: bool,
) -> *mut c_void {
    unsafe {
        pg_call_val(|| {
            let s = palloc_pg(size_of::<CPreaggIndexSpec>(), true)?.cast::<CPreaggIndexSpec>();
            if let Some(why) = preagg_spec(heap, index, base, &mut *s)? {
                if creating {
                    ereport_err(PDL_ERR_INVALID_OBJ_DEF, "unsupported sift_preagg index definition", Some(&why), None)?;
                }
                return Ok(ptr::null_mut());
            }
            if creating && !sift_pg_sys::pg::IsInParallelMode() {
                sift_list_lookup_ddl(&(*s).lookup);
            }
            let pr = sift_pdl_pg_relation_get_index_predicate(index.as_ptr().cast())?;
            sift_rs_preagg_spec_prepare_finish(s, base, preagg_index_granularity_rs(index), pr.cast());
            Ok(s.cast())
        })
    }
}
