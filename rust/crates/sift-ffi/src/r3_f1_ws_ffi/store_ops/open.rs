use super::*;
use crate::guard::host_try;

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_close(base: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: closes delta reader, PG resources, relation, and deletes context.
            unsafe { r3_a_delta_close_try(base, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: cleans up PG slots/estate/rels/cx via `SIFT_HOST_TRY`.
            unsafe { r3_a_f1_close_pg_try(base, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_open_reader(
    s: *mut c_void,
    range: *const SiftF1RangeC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let sp = s as *const SiftF1SrcC;
        // SAFETY: `sp` points to a valid `SiftF1Src`.
        let (is_table, rd, rels, snap, cx, quals) = unsafe {
            (
                (*sp).r#in.is_table,
                (*sp).rd,
                (*sp).rels,
                (*sp).snap,
                (*sp).cx,
                (*sp).quals as *const c_void,
            )
        };
        let view = if range.is_null() {
            ptr::null()
        } else {
            // SAFETY: `range` is non-null.
            unsafe { (*range).view }
        };
        if is_table {
            // SAFETY: opens table reader via `SIFT_HOST_TRY`.
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            host_try(|eb| unsafe {
                r3_a_rd_open_try(rd, rels.heap, ptr::null_mut(), snap, cx, view, out, eb)
            })?;
            return Ok(());
        }
        // SAFETY: zero-init bounds array.
        let mut bounds: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = unsafe { core::mem::zeroed() };
        let mut nbound: c_int = 0;
        if !quals.is_null() && range.is_null() {
            // SAFETY: extracts bounds via `SIFT_HOST_TRY`.
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            host_try(|eb| unsafe {
                r3_a_srcfold_bounds_try(quals, bounds.as_mut_ptr(), &mut nbound, eb)
            })?;
        }
        // SAFETY: zero-init `SiftKeyRangeC`.
        let mut keys: SiftKeyRangeC = unsafe { core::mem::zeroed() };
        let mut has_keys = false;
        if nbound > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: builds key range via `SIFT_HOST_TRY`.
                unsafe {
                    r3_a_open_reader_key_range_try(
                        rels.rel,
                        bounds.as_ptr(),
                        nbound,
                        s,
                        &mut keys,
                        &mut has_keys,
                        eb,
                    )
                }
            })?;
        }
        let keys_ptr = if has_keys {
            &keys as *const SiftKeyRangeC
        } else {
            ptr::null()
        };
        // SAFETY: opens index reader.
        let impl_ptr =
            unsafe { f1_idx_open_keys_impl(rels.heap, rels.rel, snap, cx, view, keys_ptr)? };
        // SAFETY: `out` is valid.
        unsafe { *out = impl_ptr };
        Ok(())
    })
}

unsafe fn read_slot(sp: *mut SiftF1SrcC, l: &SiftSrcLeafC) -> c_int {
    // SAFETY: `sp` points to a valid `SiftF1Src` and `nread < SIFT_F1_MAX_READ`.
    unsafe {
        let nread = (*sp).nread;
        for k in 0..nread {
            if (*sp).read_leaf[k as usize] == l.id {
                return k;
            }
        }
        (*sp).read_leaf[nread as usize] = l.id;
        (*sp).nread = nread + 1;
        nread
    }
}

unsafe fn alloc_column(sp: *mut SiftF1SrcC, i: usize, width: usize) -> Result<(), SiftError> {
    // SAFETY: allocates aligned per-column buffers in CurrentMemoryContext.
    let dp = unsafe {
        pg_alloc(
            ptr::null_mut(),
            (SIFT_VEC_LEN + SIFT_VEC_PAD) * width,
            SIFT_VEC_ALIGN,
            true,
        )?
    };
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    let vp = unsafe {
        pg_alloc(
            ptr::null_mut(),
            SIFT_VEC_WORDS * size_of::<u64>(),
            SIFT_VEC_ALIGN,
            true,
        )?
    } as *mut u64;
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    let np = unsafe {
        pg_alloc(
            ptr::null_mut(),
            SIFT_VEC_WORDS * size_of::<u64>(),
            SIFT_VEC_ALIGN,
            true,
        )?
    } as *mut u64;
    // SAFETY: `sp` points to a valid `SiftF1Src` and `i < SIFT_AGG_MAX_COLS`.
    unsafe {
        (*sp).data[i] = dp;
        (*sp).valid[i] = vp;
        (*sp).nan[i] = np;
    }
    Ok(())
}

unsafe fn input_leaf(
    sp: *const SiftF1SrcC,
    att: c_int,
    cls: c_int,
) -> Result<*const SiftSrcLeafC, SiftError> {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (lay_ptr, indexoid) = unsafe { ((*sp).lay, (*sp).r#in.indexoid) };
    // SAFETY: `lay_ptr` is valid.
    let lay = unsafe { &*lay_ptr };
    let l = if (cls as u32) == SAGG_C_DATUM {
        // SAFETY: `lay` is valid.
        unsafe { datum_head(lay, att) }
    } else {
        // SAFETY: `lay` is valid.
        unsafe { sift_f1_att_leaf(lay, att) }
    };
    let ok = if l.is_null() {
        false
    } else {
        // SAFETY: `l` and `lay` are valid.
        let lr = unsafe { &*l };
        let j_f8_i64 =
            att >= SIFT_AGG_JLEAF_VATT && lr.vtype == SCV_F64 && (cls as u32) == SAGG_C_I64;
        if j_f8_i64 {
            true
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            let typid = unsafe { att_typid_impl(lay, att)? };
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { leaf_serves(lr, typid, cls)? }
        }
    };
    if !ok {
        return Err(invariant_err(format!(
            "attribute {att} of relation {indexoid} is not a leaf Format 1 decodes as class {cls}"
        )));
    }
    Ok(l)
}

unsafe fn bind_columns(sp: *mut SiftF1SrcC) -> Result<(), SiftError> {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (ncols, nmasks, indexoid, is_table, lay_ptr, rels, rd, cx) = unsafe {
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
    // SAFETY: `lay_ptr` is valid.
    let lay = unsafe { &*lay_ptr };

    for i in 0..ncols {
        // SAFETY: `i < ncols <= SIFT_AGG_MAX_COLS`.
        let col = unsafe { (*sp).r#in.col[i] };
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
            // SAFETY: `sp` points to a valid `SiftF1Src`.
            let bridge = unsafe { (*sp).bridge };
            if bridge.is_null() || (col_type as u32) != SVEC_F64 {
                return Err(invariant_err(format!(
                    "relation {indexoid} was asked for scores of a scan without a text bridge"
                )));
            }
            // SAFETY: records score column and allocates f64 buffer.
            unsafe {
                (*sp).score_col = i as c_int;
                alloc_column(sp, i, size_of::<f64>())?;
            }
            continue;
        }
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        if !path.is_null()
            // SAFETY: `lay.leaf.add` is valid and within bounds per caller contract.
            && unsafe { (*lay.leaf.add((attno - SIFT_AGG_JLEAF_VATT) as usize)).parent } >= 0
        {
            // bind_member
            // SAFETY: creates `SiftF1MemberC` and binds its 3 read slots.
            unsafe {
                let m = f1_member_new_impl(
                    cx,
                    lay,
                    attno - SIFT_AGG_JLEAF_VATT,
                    path,
                    typid,
                    num_match,
                    jsonb_cast,
                )?;
                for part in 0..3 {
                    let lf = sift_f1_member_leaf(m, part);
                    let slot = read_slot(sp, &*lay.leaf.add(lf as usize));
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
                alloc_column(sp, i, w)?;
                let rp = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                    as *mut u64;
                (*sp).raises[i] = rp;
            }
            continue;
        }
        if (col_type as u32) == SVEC_DATUM {
            let mut base_ty = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: queries `getBaseType` via `SIFT_HOST_TRY`.
                unsafe { r3_a_get_base_type_try(typid, &mut base_ty, eb) }
            })?;
            if base_ty == JSONBOID {
                // bind_doc
                let holds = attno >= 1
                    && attno <= lay.natts
                    // SAFETY: `lay` is valid.
                    && unsafe { att_typid_impl(lay, attno)? } == JSONBOID
                    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                    && unsafe { sift_f1_att_heap_column(lay, attno) } != 0;
                if !holds {
                    return Err(invariant_err(format!(
                        "attribute {attno} of relation {indexoid} is not a jsonb document Format 1 reads from the heap row"
                    )));
                }
                let mut tl = 0i16;
                let mut tbv = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: queries `get_typlenbyval` via `SIFT_HOST_TRY`.
                    unsafe { r3_a_get_typlenbyval_try(JSONBOID, &mut tl, &mut tbv, eb) }
                })?;
                // SAFETY: updates `in.col[i]`, `typlen`, `typbyval`, `doc_col`, `doc_att`.
                unsafe {
                    (*sp).r#in.col[i].typid = JSONBOID;
                    (*sp).typlen[i] = tl;
                    (*sp).typbyval[i] = tbv;
                    let nd = (*sp).ndocs;
                    (*sp).doc_col[nd as usize] = i as c_int;
                    (*sp).doc_att[nd as usize] = sift_f1_att_heap_column(lay, attno);
                    (*sp).ndocs = nd + 1;
                    alloc_column(sp, i, size_of::<usize>())?;
                }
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
            // SAFETY: `jleaf_idx` indexes `lay.leaf`.
            let jl = unsafe { lay.leaf.add(jleaf_idx) };
            // SAFETY: writes `jkind[i]` and `jleaf[i]`.
            unsafe {
                (*sp).jkind[i] = if present {
                    SIFT_F1_JSON_PRESENT
                } else {
                    SIFT_F1_JSON_TYPE
                };
                (*sp).jleaf[i] = jl;
            }
            if present {
                // SAFETY: zero-init `SiftSrcStatsC`.
                let mut st_src: SiftSrcStatsC = unsafe { core::mem::zeroed() };
                // SAFETY: reads stats via `SIFT_HOST_TRY`.
                host_try(|eb| unsafe { r3_a_rd_stats_try(rd, rels.rel, &mut st_src, eb) })?;
                // SAFETY: writes `jrootless[i]`.
                unsafe {
                    let lid = (*jl).id as usize;
                    (*sp).jrootless[i] = st_src.rootless[lid] > 0.0;
                }
            }
            let w = if present {
                size_of::<i64>()
            } else {
                size_of::<SiftStrViewC>()
            };
            // SAFETY: allocates column buffers.
            unsafe { alloc_column(sp, i, w)? };
            continue;
        }
        let att = if held {
            SIFT_AGG_JLEAF_VATT + vatt_leaf(attno)
        } else {
            attno
        };
        // SAFETY: resolves optional JSON leaf directly from `SiftAggInCol` and `SiftSrcLayout`.
        let mut l: *const SiftSrcLeafC = unsafe {
            let col = &(*sp).r#in.col[i];
            if !col.numeric_match.is_null() {
                (*lay)
                    .leaf
                    .add((c_int::from(col.attno) - SIFT_AGG_JLEAF_VATT) as usize)
            } else if att >= SIFT_AGG_JLEAF_VATT
                && (col.r#type as u32) == SVEC_STRVIEW
                && (*(*lay).leaf.add((att - SIFT_AGG_JLEAF_VATT) as usize)).typid == BOOLOID
            {
                (*lay).leaf.add((att - SIFT_AGG_JLEAF_VATT) as usize)
            } else {
                ptr::null()
            }
        };
        if l.is_null() {
            if attno_found(attno) >= 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: resolves connected found leaf via `SIFT_HOST_TRY`.
                    unsafe { r3_a_f1_found_leaf_try(rels.rel, lay, attno, &mut l, eb) }
                })?;
            } else {
                // SAFETY: resolves standard input leaf.
                l = unsafe { input_leaf(sp, att, vec_class(col_type))? };
            }
        }
        // SAFETY: `l` is non-null.
        let lr = unsafe { &*l };
        if (col_type as u32) == SVEC_NUM64 && lr.scale != c_int::from(scale) {
            return Err(invariant_err(format!(
                "numeric attribute {attno} of relation {indexoid} is stored at scale {}, not {scale}",
                lr.scale
            )));
        }
        if (col_type as u32) == SVEC_DATUM {
            // SAFETY: `lay` is valid.
            let t = unsafe { att_typid_impl(lay, attno)? };
            let mut tl = 0i16;
            let mut tbv = false;
            crate::guard::host_try(|eb| {
                // SAFETY: queries `get_typlenbyval` via `SIFT_HOST_TRY`.
                unsafe { r3_a_get_typlenbyval_try(t, &mut tl, &mut tbv, eb) }
            })?;
            // SAFETY: writes `in.col[i].typid`, `typlen[i]`, `typbyval[i]`.
            unsafe {
                (*sp).r#in.col[i].typid = t;
                (*sp).typlen[i] = tl;
                (*sp).typbyval[i] = tbv;
            }
        }
        let width = match col_type as u32 {
            SVEC_STRVIEW => size_of::<SiftStrViewC>(),
            SVEC_I32 => size_of::<i32>(),
            SVEC_BOOL => 1,
            _ => size_of::<i64>(),
        };
        // SAFETY: writes `col_leaf[i]`, `col_read[i]`, allocates column buffers and optional bitmaps.
        unsafe {
            (*sp).col_leaf[i] = l;
            let slot = read_slot(sp, lr);
            (*sp).col_read[i] = slot;
            alloc_column(sp, i, width)?;
            if !num_match.is_null() {
                (*sp).jkind[i] = SIFT_F1_JSON_NUM_MATCH;
                let up = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)?
                    as *mut u64;
                (*sp).unheld[i] = up;
            } else if held {
                (*sp).jkind[i] = SIFT_F1_JSON_HELD;
            } else if att >= SIFT_AGG_JLEAF_VATT {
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
        // SAFETY: `m < nmasks <= SIFT_AGG_MAX_MASKS`.
        let mask_in = unsafe { (*sp).r#in.mask[m] };
        if !mask_in.key.is_null() {
            return Err(invariant_err(format!(
                "a source of relation {indexoid} was asked for the keys of a document"
            )));
        }
        // SAFETY: binds mask leaf and buffers.
        unsafe {
            let ml = input_leaf(sp, c_int::from(mask_in.attno), SAGG_C_BOOL as c_int)?;
            let slot = read_slot(sp, &*ml);
            let mb =
                pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)? as *mut u64;
            let mv =
                pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), 8, true)? as *mut u64;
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

unsafe fn bind_elems(
    sp: *mut SiftF1SrcC,
    spec: *const SiftF1ElemSpecC,
    n: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (cx, lay) = unsafe {
        (*sp).nelem = n;
        ((*sp).cx, &*(*sp).lay)
    };
    for a in 0..(n.max(0) as usize) {
        // SAFETY: `spec[a]` is valid.
        let esp = unsafe { &*spec.add(a) };
        // SAFETY: allocates `SiftF1ElemsC` and binds read slots.
        unsafe {
            let elems = f1_elems_new_impl(cx, esp, lay)?;
            let group = read_slot(sp, &*lay.leaf.add(esp.group_leaf as usize));
            let mut se = SiftF1SrcElemsC {
                elems: elems.cast(),
                group,
                nchild: esp.nchild,
                child: [0; 16],
            };
            for c in 0..(esp.nchild as usize) {
                se.child[c] = read_slot(sp, &*lay.leaf.add(esp.child_leaf[c] as usize));
            }
            (*sp).elem[a] = se;
        }
    }
    Ok(())
}

pub(crate) unsafe fn f1_source_open_impl(
    parent: *mut HostMemCtx,
    snap: *mut c_void,
    in_ptr: *const c_void,
    quals: *const c_void,
    scan_ptr: *const SiftF1ScanC,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: zero-init fallback `SiftF1ScanC`.
    let none: SiftF1ScanC = unsafe { core::mem::zeroed() };
    let scan = if scan_ptr.is_null() {
        &none
    } else {
        // SAFETY: `scan_ptr` is non-null.
        unsafe { &*scan_ptr }
    };
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates child AllocSet under `parent`.
        unsafe { r3_a_allocset_create(parent, c"sift f1 source".as_ptr(), &mut cx, eb) }
    })?;
    // SAFETY: allocates `SiftF1Src` zeroed in `cx`.
    let s = unsafe { pg_alloc(cx, size_of::<SiftF1SrcC>(), 8, true)? };
    let sp = s as *mut SiftF1SrcC;
    // SAFETY: switches into `cx` and always restores `old`.
    let old = unsafe { sift_r3_mcxt_switch(cx) };
    let res = (|| -> Result<(), SiftError> {
        let mut unit_cx: *mut HostMemCtx = ptr::null_mut();
        let mut batch_cx: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: creates unit and batch child contexts.
            unsafe { r3_a_allocset_create(cx, c"sift f1 source unit".as_ptr(), &mut unit_cx, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { r3_a_allocset_create(cx, c"sift f1 source batch".as_ptr(), &mut batch_cx, eb) }
        })?;
        // SAFETY: `sp` points to a freshly allocated `SiftF1Src`; `in_ptr` is a valid `SiftAggInput`.
        let (indexoid, is_table) = unsafe {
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
        crate::guard::host_try(|eb| {
            // SAFETY: opens F1 relation via `SIFT_HOST_TRY`.
            unsafe { r3_a_f1_rel_open_try(indexoid, is_table, &mut rels, eb) }
        })?;
        let rd = sift_f1_reader_of(is_table);
        let mut lay: *const SiftSrcLayoutC = ptr::null();
        let target_rel = if is_table { rels.heap } else { rels.rel };
        // SAFETY: writes `rels` and `rd`, and fetches layout.
        unsafe {
            (*sp).rels = rels;
            (*sp).rd = rd;
            host_try(|eb| r3_a_rd_layout_try(rd, target_rel, &mut lay, eb))?;
            (*sp).lay = lay;
        }
        // SAFETY: initializes bridge, binds columns/elems, dups quals, opens delta, binds PG state, prunes.
        unsafe {
            host_try(|eb| r3_a_src_open_pre_try(s, scan.bridge, eb))?;
            bind_columns(sp)?;
            bind_elems(sp, scan.elem, scan.nelem)?;
            host_try(|eb| r3_a_src_open_mid_try(s, quals, eb))?;
            (*sp).delta.snapshot = snap;
            (*sp).delta.source = s;
            host_try(|eb| r3_a_delta_open_try(s, scan.range, eb))?;
            let view = if scan.range.is_null() {
                ptr::null()
            } else {
                (*scan.range).view
            };
            (*sp).view = view;
            let src = (*sp).src;
            if !scan.cube.is_null() {
                r3_a_rd_super(rd, src, true);
            }
            host_try(|eb| r3_a_src_open_post_try(s, scan, eb))?;
            if !scan.keep.is_null() {
                r3_a_rd_select(rd, src, scan.keep);
            }
            if !scan.elems.is_null() {
                r3_a_rd_elems(rd, src, scan.elems);
            }
            f1_src_prune_begin_impl(s, scan)?;
        }
        Ok(())
    })();
    // SAFETY: restores caller MemoryContext.
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    // SAFETY: initializes `s->base` function pointers.
    unsafe { r3_a_f1_init_source_base(s) };
    Ok(s)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_source_open(
    parent: *mut HostMemCtx,
    snap: *mut c_void,
    in_ptr: *const c_void,
    quals: *const c_void,
    scan: *const SiftF1ScanC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let s = unsafe { f1_source_open_impl(parent, snap, in_ptr, quals, scan)? };
        // SAFETY: `out` is valid.
        unsafe { *out = s };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_open(
    estate: *const c_void,
    in_ptr: *const c_void,
    quals: *const c_void,
    sorted: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if sorted {
            // SAFETY: `in_ptr` points to a valid `SiftAggInput`.
            let indexoid = unsafe { (*(in_ptr as *const SiftAggInputC)).indexoid };
            return Err(invariant_err(format!(
                "Format 1 sorts nothing: a sorted source of relation {indexoid} was asked for"
            )));
        }
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let mut snap: *mut c_void = ptr::null_mut();
        // SAFETY: extracts `es_query_cxt` and `es_snapshot`.
        unsafe { r3_a_f1_open_estate(estate, &mut cx, &mut snap) };
        // SAFETY: opens source.
        let s = unsafe { f1_source_open_impl(cx, snap, in_ptr, quals, ptr::null())? };
        // SAFETY: `out` is valid.
        unsafe { *out = s };
        Ok(())
    })
}
