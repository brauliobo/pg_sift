use crate::common::host_out;
use crate::store_run::*;
use sift_pg_base::host_result;

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_close(base: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: closes delta reader, PG resources, relation, and deletes context.
    unsafe { delta_close_try(base) }?;
    // SAFETY: cleans up PG slots/estate/rels/cx via `SIFT_HOST_TRY`.
    unsafe { f1_close_pg_try(base) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_open_reader(
    s: *mut c_void,
    range: *const SiftF1RangeC,
    out: *mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = s as *const SiftF1SrcC;
        let (is_table, rd, rels, snap, cx, quals) = (
            (*sp).r#in.is_table,
            (*sp).rd,
            (*sp).rels,
            (*sp).snap,
            (*sp).cx,
            (*sp).quals as *const c_void,
        );
        let view = if range.is_null() {
            ptr::null()
        } else {
            (*range).view
        };
        if is_table {
            sift_pg_base::host_result!(rd_open_try(
                rd,
                rels.heap,
                ptr::null_mut(),
                snap,
                cx,
                view,
                out
            ))?;
            return Ok(());
        }
        let mut bounds: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = core::mem::zeroed();
        let mut nbound: c_int = 0;
        if !quals.is_null() && range.is_null() {
            nbound = srcfold_bounds_try(quals, bounds.as_mut_ptr())?;
        }
        let mut keys: SiftKeyRangeC = core::mem::zeroed();
        let mut has_keys = false;
        if nbound > 0 {
            host_result!(open_reader_key_range_try(
                rels.rel,
                bounds.as_ptr(),
                nbound,
                s,
                &mut keys,
                &mut has_keys
            ))?;
        }
        let keys_ptr = if has_keys {
            &keys as *const SiftKeyRangeC
        } else {
            ptr::null()
        };
        let impl_ptr = f1_idx_open_keys_impl(rels.heap, rels.rel, snap, cx, view, keys_ptr)?;
        *out = impl_ptr;
        Ok(())
    }
}

fn read_slot(sp: &mut SiftF1SrcC, l: &SiftSrcLeafC) -> c_int {
    // SAFETY: `sp` points to a valid `SiftF1Src` and `nread < SIFT_F1_MAX_READ`.
    {
        let nread = sp.nread;
        for k in 0..nread {
            if sp.read_leaf[k as usize] == l.id {
                return k;
            }
        }
        sp.read_leaf[nread as usize] = l.id;
        sp.nread = nread + 1;
        nread
    }
}

fn alloc_column(sp: &mut SiftF1SrcC, i: usize, width: usize) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dp = pg_alloc(
            ptr::null_mut(),
            (SIFT_VEC_LEN + SIFT_VEC_PAD) * width,
            SIFT_VEC_ALIGN,
            true,
        )?;
        let vp = pg_alloc(
            ptr::null_mut(),
            SIFT_VEC_WORDS * size_of::<u64>(),
            SIFT_VEC_ALIGN,
            true,
        )? as *mut u64;
        let np = pg_alloc(
            ptr::null_mut(),
            SIFT_VEC_WORDS * size_of::<u64>(),
            SIFT_VEC_ALIGN,
            true,
        )? as *mut u64;
        {
            sp.data[i] = dp;
            sp.valid[i] = vp;
            sp.nan[i] = np;
        }
        Ok(())
    }
}

fn input_leaf(sp: &SiftF1SrcC, att: c_int, cls: c_int) -> Result<*const SiftSrcLeafC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (lay_ptr, indexoid) = (sp.lay, sp.r#in.indexoid);
        let lay = &*lay_ptr;
        let l = if (cls as u32) == SAGG_C_DATUM {
            datum_head(lay, att)
        } else {
            sift_f1_att_leaf(lay, att)
        };
        let ok = if l.is_null() {
            false
        } else {
            let lr = &*l;
            let j_f8_i64 =
                att >= JSON_LEAF_ATTR_BASE && lr.vtype == SCV_F64 && (cls as u32) == SAGG_C_I64;
            if j_f8_i64 {
                true
            } else {
                let typid = att_typid_impl(lay, att)?;
                leaf_serves(lr, typid, cls)?
            }
        };
        if !ok {
            return Err(invariant_err(format!(
                "attribute {att} of relation {indexoid} is not a leaf Format 1 decodes as class {cls}"
            )));
        }
        Ok(l)
    }
}

unsafe fn bind_columns(sp: *mut SiftF1SrcC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ncols, nmasks, indexoid, is_table, lay_ptr, rels, rd, cx) = {
            (*sp).score_col = -1;
            (
                (*sp).r#in.ncols as usize,
                (*sp).r#in.nmasks as usize,
                (*sp).r#in.indexoid,
                (*sp).r#in.is_table,
                (*sp).lay,
                (*sp).rels,
                (*sp).rd,
                (*sp).cx,
            )
        };
        let lay = &*lay_ptr;

        for i in 0..ncols {
            let col = (*sp).r#in.col[i];
            let (attno_i16, typid, col_type, scale, path, num_match, jsonb_cast) = (
                col.attno,
                col.typid,
                col.r#type,
                col.scale,
                col.path,
                col.numeric_match,
                col.jsonb_cast,
            );
            let attno = c_int::from(attno_i16);
            if attno == SIFT_AGG_SCORE_ATTNO {
                let bridge = (*sp).bridge;
                if bridge.is_null() || (col_type as u32) != SVEC_F64 {
                    return Err(invariant_err(format!(
                        "relation {indexoid} was asked for scores of a scan without a text bridge"
                    )));
                }

                (*sp).score_col = i as c_int;
                alloc_column(&mut *(sp), i, size_of::<f64>())?;

                continue;
            }
            if !path.is_null()
                && (*lay.leaf.add((attno - JSON_LEAF_ATTR_BASE) as usize)).parent >= 0
            {
                // bind_member
                {
                    let m = f1_member_new_impl(
                        cx,
                        lay,
                        attno - JSON_LEAF_ATTR_BASE,
                        path,
                        typid,
                        num_match,
                        jsonb_cast,
                    )?;
                    for part in 0..3 {
                        let lf = sift_f1_member_leaf(m, part);
                        let slot = read_slot(&mut *(sp), &*lay.leaf.add(lf as usize));
                        sift_f1_member_bind(m, part, slot);
                    }
                    let gatt = (*lay.leaf.add(sift_f1_member_leaf(m, 0) as usize)).attno as i16;
                    (*sp).col_mem[i] = m;
                    (*sp).mem_att[i] = gatt;
                    let w = if sift_f1_member_text(m) {
                        size_of::<SiftStrViewC>()
                    } else {
                        size_of::<i64>()
                    };
                    alloc_column(&mut *(sp), i, w)?;
                    let rp = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                        as *mut u64;
                    (*sp).raises[i] = rp;
                }
                continue;
            }
            if (col_type as u32) == SVEC_DATUM {
                let base_ty = get_base_type_try(typid)?;
                if base_ty == JSONBOID {
                    // bind_doc
                    let holds = attno >= 1
                        && attno <= lay.natts
                        && att_typid_impl(lay, attno)? == JSONBOID
                        && sift_f1_att_heap_column(lay, attno) != 0;
                    if !holds {
                        return Err(invariant_err(format!(
                            "attribute {attno} of relation {indexoid} is not a jsonb document Format 1 reads from the heap row"
                        )));
                    }
                    let mut tl = 0i16;
                    let mut tbv = false;
                    get_typlenbyval_try(JSONBOID, &mut tl, &mut tbv)?;

                    (*sp).r#in.col[i].typid = JSONBOID;
                    (*sp).typlen[i] = tl;
                    (*sp).typbyval[i] = tbv;
                    let nd = (*sp).ndocs;
                    (*sp).doc_col[nd as usize] = i as c_int;
                    (*sp).doc_att[nd as usize] = sift_f1_att_heap_column(lay, attno);
                    (*sp).ndocs = nd + 1;
                    alloc_column(&mut *(sp), i, size_of::<usize>())?;

                    continue;
                }
            }
            let held = vatt_is_held(attno);
            if vatt_is_json(attno) && !held {
                // bind_type
                let present = vatt_is_presence(attno);
                let want_vt = if present { SVEC_I64 } else { SVEC_STRVIEW };
                if !vatt_is_type(attno) || (col_type as u32) != want_vt {
                    return Err(invariant_err(format!(
                        "attribute {attno} of relation {indexoid} is not the JSON type of a key of a document"
                    )));
                }
                let jleaf_idx = vatt_leaf(attno) as usize;
                let jl = lay.leaf.add(jleaf_idx);

                (*sp).jkind[i] = if present {
                    SIFT_F1_JSON_PRESENT
                } else {
                    SIFT_F1_JSON_TYPE
                };
                (*sp).jleaf[i] = jl;

                if present {
                    let mut st_src: SiftSrcStatsC = core::mem::zeroed();
                    rd_stats_try(rd, rels.rel, &mut st_src)?;

                    let lid = (*jl).id as usize;
                    (*sp).jrootless[i] = st_src.rootless[lid] > 0.0;
                }
                let w = if present {
                    size_of::<i64>()
                } else {
                    size_of::<SiftStrViewC>()
                };
                alloc_column(&mut *(sp), i, w)?;
                continue;
            }
            let att = if held {
                JSON_LEAF_ATTR_BASE + vatt_leaf(attno)
            } else {
                attno
            };
            let mut l: *const SiftSrcLeafC = {
                let col = &(*sp).r#in.col[i];
                if !col.numeric_match.is_null() {
                    (*lay)
                        .leaf
                        .add((c_int::from(col.attno) - JSON_LEAF_ATTR_BASE) as usize)
                } else if att >= JSON_LEAF_ATTR_BASE
                    && (col.r#type as u32) == SVEC_STRVIEW
                    && (*(*lay).leaf.add((att - JSON_LEAF_ATTR_BASE) as usize)).typid == BOOLOID
                {
                    (*lay).leaf.add((att - JSON_LEAF_ATTR_BASE) as usize)
                } else {
                    ptr::null()
                }
            };
            if l.is_null() {
                if attno_found(attno) >= 0 {
                    l = f1_found_leaf_try(rels.rel, lay, attno)?;
                } else {
                    l = input_leaf(&*(sp), att, vec_class(col_type))?;
                }
            }
            let lr = &*l;
            if (col_type as u32) == SVEC_NUM64 && lr.scale != c_int::from(scale) {
                return Err(invariant_err(format!(
                    "numeric attribute {attno} of relation {indexoid} is stored at scale {}, not {scale}",
                    lr.scale
                )));
            }
            if (col_type as u32) == SVEC_DATUM {
                let t = att_typid_impl(lay, attno)?;
                let mut tl = 0i16;
                let mut tbv = false;
                get_typlenbyval_try(t, &mut tl, &mut tbv)?;

                (*sp).r#in.col[i].typid = t;
                (*sp).typlen[i] = tl;
                (*sp).typbyval[i] = tbv;
            }
            let width = match col_type as u32 {
                SVEC_STRVIEW => size_of::<SiftStrViewC>(),
                SVEC_I32 => size_of::<i32>(),
                SVEC_BOOL => 1,
                _ => size_of::<i64>(),
            };
            {
                (*sp).col_leaf[i] = l;
                let slot = read_slot(&mut *(sp), lr);
                (*sp).col_read[i] = slot;
                alloc_column(&mut *(sp), i, width)?;
                if !num_match.is_null() {
                    (*sp).jkind[i] = SIFT_F1_JSON_NUM_MATCH;
                    let up = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                        as *mut u64;
                    (*sp).unheld[i] = up;
                } else if held {
                    (*sp).jkind[i] = SIFT_F1_JSON_HELD;
                } else if att >= JSON_LEAF_ATTR_BASE {
                    (*sp).jkind[i] = SIFT_F1_JSON_VALUE;
                    let up = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                        as *mut u64;
                    let rp = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                        as *mut u64;
                    (*sp).unheld[i] = up;
                    (*sp).raises[i] = rp;
                } else if is_table && (lr.typid == FLOAT4OID || lr.typid == FLOAT8OID) {
                    let up = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                        as *mut u64;
                    (*sp).unheld[i] = up;
                }
            }
        }

        for m in 0..nmasks {
            let mask_in = (*sp).r#in.mask[m];
            if !mask_in.key.is_null() {
                return Err(invariant_err(format!(
                    "a source of relation {indexoid} was asked for the keys of a document"
                )));
            }
            {
                let ml = input_leaf(&*(sp), c_int::from(mask_in.attno), SAGG_C_BOOL as c_int)?;
                let slot = read_slot(&mut *(sp), &*ml);
                let mb = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                    as *mut u64;
                let mv = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                    as *mut u64;
                (*sp).mask_leaf[m] = ml;
                (*sp).mask_read[m] = slot;
                (*sp).mbits[m] = mb;
                (*sp).mvalid[m] = mv;
                (*sp).masks[m] = SiftVexprMaskInC {
                    bits: mb,
                    valid: mv,
                };
            }
        }
        Ok(())
    }
}

unsafe fn bind_elems(
    sp: *mut SiftF1SrcC,
    spec: *const SiftF1ElemSpecC,
    n: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (cx, lay) = {
            (*sp).nelem = n;
            ((*sp).cx, &*(*sp).lay)
        };
        for (a, esp) in sift_pg_base::guard::opt_slice(spec, n.max(0) as usize)
            .iter()
            .enumerate()
        {
            let elems = f1_elems_new_impl(cx, esp, lay)?;
            let group = read_slot(&mut *(sp), &*lay.leaf.add(esp.group_leaf as usize));
            let mut se = SiftF1SrcElemsC {
                elems: elems.cast(),
                group,
                nchild: esp.nchild,
                child: [0; 16],
            };
            for c in 0..(esp.nchild as usize) {
                se.child[c] = read_slot(&mut *(sp), &*lay.leaf.add(esp.child_leaf[c] as usize));
            }
            (*sp).elem[a] = se;
        }
        Ok(())
    }
}

pub(crate) unsafe fn f1_source_open_impl(
    parent: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
    in_ptr: *const c_void,
    quals: *const c_void,
    scan_ptr: *const SiftF1ScanC,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let none: SiftF1ScanC = core::mem::zeroed();
        let scan = if scan_ptr.is_null() {
            &none
        } else {
            &*scan_ptr
        };
        let cx = host_out(ptr::null_mut(), |output, err| {
            allocset_create(parent, c"sift f1 source".as_ptr(), output, err)
        })?;
        let s = pg_alloc(cx, size_of::<SiftF1SrcC>(), 8, true)?;
        let sp = s as *mut SiftF1SrcC;
        let old = sift_r3_mcxt_switch(cx);
        let res = (|| -> Result<(), SiftError> {
            let mut batch_cx = ptr::null_mut();
            let unit_cx = host_out(ptr::null_mut(), |unit_cx, eb| {
                allocset_create(cx, c"sift f1 source unit".as_ptr(), unit_cx, eb)
            })?;

            sift_pg_base::host_result!(allocset_create(
                cx,
                c"sift f1 source batch".as_ptr(),
                &mut batch_cx
            ))?;
            let (indexoid, is_table) = {
                (*sp).cx = cx;
                (*sp).unit_cx = unit_cx;
                (*sp).batch_cx = batch_cx;
                ptr::copy_nonoverlapping(
                    in_ptr as *const SiftAggInputC,
                    ptr::addr_of_mut!((*sp).r#in),
                    1,
                );
                (*sp).snap = snap;
                (*sp).cube = scan.cube;
                (*sp).tid_range = scan.tid_range;
                (*sp).tid_lo = scan.tid_lo;
                (*sp).tid_hi = scan.tid_hi;
                ((*sp).r#in.indexoid, (*sp).r#in.is_table)
            };
            let mut rels = SiftF1RelC {
                rel: ptr::null_mut(),
                heap: ptr::null_mut(),
            };
            f1_rel_open_try(indexoid, is_table, &mut rels)?;
            let rd = sift_f1_reader_of(is_table);
            let target_rel = if is_table { rels.heap } else { rels.rel };

            (*sp).rels = rels;
            (*sp).rd = rd;
            let lay = rd_layout_try(rd, target_rel)?;
            (*sp).lay = lay;

            src_open_pre_try(s, scan.bridge)?;
            bind_columns(sp)?;
            bind_elems(sp, scan.elem, scan.nelem)?;
            src_open_mid_try(s, quals)?;
            (*sp).delta.snapshot = snap;
            (*sp).delta.source = s;
            delta_open_try(s, scan.range)?;
            let view = if scan.range.is_null() {
                ptr::null()
            } else {
                (*scan.range).view
            };
            (*sp).view = view;
            let src = (*sp).src;
            if !scan.cube.is_null() {
                rd_super(rd, src, true);
            }
            src_open_post_try(s, scan)?;
            if !scan.keep.is_null() {
                rd_select(rd, src, scan.keep);
            }
            if !scan.elems.is_null() {
                rd_elems(rd, src, scan.elems);
            }
            f1_src_prune_begin_impl(s, scan)?;

            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res?;
        f1_init_source_base(s);
        Ok(s)
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_source_open(
    parent: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
    in_ptr: *const c_void,
    quals: *const c_void,
    scan: *const SiftF1ScanC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: caller provides valid pointers.
        let s = unsafe { f1_source_open_impl(parent, snap, in_ptr, quals, scan)? };
        // SAFETY: `out` is valid.
        unsafe { *out = s };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_open(
    estate: *const sift_abi::PgExecutorState,
    in_ptr: *const c_void,
    quals: *const c_void,
    sorted: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if sorted {
                let indexoid = (*(in_ptr as *const SiftAggInputC)).indexoid;
                return Err(invariant_err(format!(
                    "Format 1 sorts nothing: a sorted source of relation {indexoid} was asked for"
                )));
            }
            let mut cx = ptr::null_mut();
            let mut snap = ptr::null_mut();
            f1_open_estate(estate, &mut cx, &mut snap);
            let s = f1_source_open_impl(cx, snap, in_ptr, quals, ptr::null())?;
            *out = s;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
