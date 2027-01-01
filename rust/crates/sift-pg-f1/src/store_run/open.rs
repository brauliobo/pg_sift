use crate::common::{allocset_create, pg_alloc_aligned as pg_alloc};
use crate::store_run::*;
use sift_abi::HostRel;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox};
pub(crate) unsafe fn sift_rs_f1_close(src: PgBox<'_, SiftF1SrcC>) -> Result<(), SiftError> {
    let base = src.into_raw();
    unsafe { delta_close_try(base.cast()) }?;
    unsafe { f1_close_pg_try(base.cast()) }
}
pub(crate) unsafe fn sift_rs_f1_open_reader(
    sp: &mut SiftF1SrcC,
    range: Option<&SiftF1RangeC>,
) -> Result<(), SiftError> {
    unsafe {
        let (rd, rels, snap, cx) = (sp.reader(), sp.rels, sp.snap, sp.cx);
        let view = range.map_or(ptr::null(), |r| r.view);
        if sp.r#in.is_table {
            sp.src = rd_open_try(rd, rels.heap, ptr::null_mut(), snap, cx, view)?.cast();
            return Ok(());
        }
        let mut bounds: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut nbound: c_int = 0;
        if !sp.quals.is_null() && range.is_none() {
            nbound = srcfold_bounds_try(&*sp.quals.cast(), &mut bounds)?;
        }
        let mut keys: SiftKeyRangeC = sift_pg_base::zero::FromZeros::new_zeroed();
        let index = &*rels.rel;
        let has_keys = nbound > 0 && {
            let bound = &bounds[..nbound as usize];
            let (range, bounded) = key_range(index, bound, &sp.col_leaf)?;
            keys = range;
            bounded
        };
        sp.src = ptr::from_mut(f1_idx_open_keys_impl(
            &*rels.heap,
            index,
            snap.as_ref(),
            McxtRef::from_raw(cx),
            sift_pg_base::pg::borrow::PgRef::from_raw(view.cast()),
            has_keys.then_some(&keys),
        )?)
        .cast();
        Ok(())
    }
}
/// The key range that the bounds of the quals confine a scan of `index` to, and whether they bound it.
fn key_range(
    index: &HostRel,
    bounds: &[SiftSrcBoundC],
    leaves: &[*const SiftSrcLeafC],
) -> Result<(SiftKeyRangeC, bool), SiftError> {
    // SAFETY: the closure reads the index and the leaves of its layout.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let cuts = crate::store::host::col_rel_key_info(index);
            crate::core::misc_state::sift_rs_f1_key_range_build(cuts, |leaf| {
                let (mut lo, mut hi, mut found) = (i64::MIN, i64::MAX, false);
                for b in bounds {
                    let l = leaves[b.slot as usize].as_ref();
                    if !l.is_some_and(|l| l.id == leaf && !l.wide && matches!(l.vtype, SCV_I32 | SCV_I64)) {
                        continue;
                    }
                    lo = if b.has_lo { lo.max(b.lo) } else { lo };
                    hi = if b.has_hi { hi.min(b.hi) } else { hi };
                    found = true;
                }
                found.then_some((lo, hi, false))
            })
        })
    }
}
pub(super) fn read_slot(sp: &mut SiftF1SrcC, l: &SiftSrcLeafC) -> c_int {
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
fn alloc_column(sp: &mut SiftF1SrcC, i: usize, width: usize) -> Result<(), SiftError> {
    unsafe {
        let dp = pg_alloc(ptr::null_mut(), (SIFT_VEC_LEN + SIFT_VEC_PAD) * width, SIFT_VEC_ALIGN, true)?;
        let vp = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), SIFT_VEC_ALIGN, true)? as *mut u64;
        let np = pg_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), SIFT_VEC_ALIGN, true)? as *mut u64;
        {
            sp.data[i] = dp.cast();
            sp.valid[i] = vp;
            sp.nan[i] = np;
        }
        Ok(())
    }
}
fn input_leaf(lay: &SiftSrcLayoutC, indexoid: u32, att: c_int, cls: c_int) -> Result<&SiftSrcLeafC, SiftError> {
    if let Some((_, leaf)) = indexed_leaf(lay, att, cls as u32 == SAGG_C_DATUM) {
        if (att >= JSON_LEAF_ATTR_BASE && leaf.vtype == SCV_F64 && cls as u32 == SAGG_C_I64)
            || leaf_serves(leaf, att_typid_impl(lay, att)?, cls)?
        {
            return Ok(leaf);
        }
    }
    Err(invariant_err(format!("attribute {att} of relation {indexoid} is not a leaf Format 1 decodes as class {cls}")))
}
unsafe fn bind_columns(sp: &mut SiftF1SrcC) -> Result<(), SiftError> {
    unsafe {
        sp.score_col = -1;
        let (ncols, nmasks, indexoid, is_table, lay_ptr, rels, rd, cx) = (
            sp.r#in.ncols as usize,
            sp.r#in.nmasks as usize,
            sp.r#in.indexoid,
            sp.r#in.is_table,
            sp.lay,
            sp.rels,
            sp.reader(),
            McxtRef::from_raw(sp.cx),
        );
        let lay = &*lay_ptr;
        let leaves = opt_slice(lay.leaf, lay.nleaves.max(0) as usize);
        for i in 0..ncols {
            let col = sp.r#in.col[i];
            let (attno_i16, typid, col_type, scale, path, num_match) =
                (col.attno, col.typid, col.r#type, col.scale, col.path, col.numeric_match);
            let attno = c_int::from(attno_i16);
            if attno == SIFT_AGG_SCORE_ATTNO {
                if sp.bridge.is_null() || (col_type as u32) != SVEC_F64 {
                    return Err(invariant_err(format!(
                        "relation {indexoid} was asked for scores of a scan without a text bridge"
                    )));
                }
                sp.score_col = i as c_int;
                alloc_column(sp, i, size_of::<f64>())?;
                continue;
            }
            if !path.is_null() && leaves[(attno - JSON_LEAF_ATTR_BASE) as usize].parent >= 0 {
                let w = member::open_member(sp, i, leaves, (attno - JSON_LEAF_ATTR_BASE) as usize, cx)?;
                alloc_column(sp, i, w)?;
                sp.raises[i] = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
                continue;
            }
            if (col_type as u32) == SVEC_DATUM {
                let base_ty = get_base_type_try(typid)?;
                if base_ty == JSONBOID {
                    let holds = attno >= 1
                        && attno <= lay.natts
                        && att_typid_impl(lay, attno)? == JSONBOID
                        && sift_f1_att_heap_column(lay, attno) != 0;
                    if !holds {
                        return Err(invariant_err(format!(
                            "attribute {attno} of relation {indexoid} is not a jsonb document Format 1 reads from the heap row"
                        )));
                    }
                    let (tl, tbv) = get_typlenbyval_try(JSONBOID)?;
                    sp.r#in.col[i].typid = JSONBOID;
                    sp.typlen[i] = tl;
                    sp.typbyval[i] = tbv;
                    let nd = sp.ndocs;
                    sp.doc_col[nd as usize] = i as c_int;
                    sp.doc_att[nd as usize] = sift_f1_att_heap_column(lay, attno);
                    sp.ndocs = nd + 1;
                    alloc_column(sp, i, size_of::<usize>())?;
                    continue;
                }
            }
            let held = vatt_is_held(attno);
            if vatt_is_json(attno) && !held {
                let present = vatt_is_presence(attno);
                let want_vt = if present { SVEC_I64 } else { SVEC_STRVIEW };
                if !vatt_is_type(attno) || (col_type as u32) != want_vt {
                    return Err(invariant_err(format!(
                        "attribute {attno} of relation {indexoid} is not the JSON type of a key of a document"
                    )));
                }
                let jleaf_idx = vatt_leaf(attno) as usize;
                let jl = &leaves[jleaf_idx];
                sp.jkind[i] = if present { SIFT_F1_JSON_PRESENT } else { SIFT_F1_JSON_TYPE };
                sp.jleaf[i] = ptr::from_ref(jl);
                if present {
                    let mut st_src: SiftSrcStatsC = sift_pg_base::zero::FromZeros::new_zeroed();
                    rd_stats_try(rd, rels.rel, &mut st_src)?;
                    sp.jrootless[i] = st_src.rootless[jl.id as usize] > 0.0;
                }
                let w = if present { size_of::<i64>() } else { size_of::<SiftStrViewC>() };
                alloc_column(sp, i, w)?;
                continue;
            }
            let att = if held { JSON_LEAF_ATTR_BASE + vatt_leaf(attno) } else { attno };
            let lr = if !num_match.is_null() {
                &leaves[(attno - JSON_LEAF_ATTR_BASE) as usize]
            } else if att >= JSON_LEAF_ATTR_BASE
                && col_type as u32 == SVEC_STRVIEW
                && leaves[(att - JSON_LEAF_ATTR_BASE) as usize].typid == BOOLOID
            {
                &leaves[(att - JSON_LEAF_ATTR_BASE) as usize]
            } else if attno_found(attno) >= 0 {
                crate::conn::pg::walk::sift_f1_found_leaf(rels.rel.as_ref(), lay, attno)?
            } else {
                input_leaf(lay, indexoid, att, vec_class(col_type))?
            };
            if (col_type as u32) == SVEC_NUM64 && lr.scale != c_int::from(scale) {
                return Err(invariant_err(format!(
                    "numeric attribute {attno} of relation {indexoid} is stored at scale {}, not {scale}",
                    lr.scale
                )));
            }
            if (col_type as u32) == SVEC_DATUM {
                let t = att_typid_impl(lay, attno)?;
                let (tl, tbv) = get_typlenbyval_try(t)?;
                sp.r#in.col[i].typid = t;
                sp.typlen[i] = tl;
                sp.typbyval[i] = tbv;
            }
            let width = match col_type as u32 {
                SVEC_STRVIEW => size_of::<SiftStrViewC>(),
                SVEC_I32 => size_of::<i32>(),
                SVEC_BOOL => 1,
                _ => size_of::<i64>(),
            };
            sp.col_leaf[i] = lr;
            sp.col_read[i] = read_slot(sp, lr);
            alloc_column(sp, i, width)?;
            if !num_match.is_null() {
                sp.jkind[i] = SIFT_F1_JSON_NUM_MATCH;
                sp.unheld[i] = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
            } else if held {
                sp.jkind[i] = SIFT_F1_JSON_HELD;
            } else if att >= JSON_LEAF_ATTR_BASE {
                sp.jkind[i] = SIFT_F1_JSON_VALUE;
                sp.unheld[i] = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
                sp.raises[i] = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
            } else if is_table && (lr.typid == FLOAT4OID || lr.typid == FLOAT8OID) {
                sp.unheld[i] = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
            }
        }
        for m in 0..nmasks {
            let mask_in = sp.r#in.mask[m];
            if !mask_in.key.is_null() {
                return Err(invariant_err(format!(
                    "a source of relation {indexoid} was asked for the keys of a document"
                )));
            }
            let ml = input_leaf(lay, indexoid, c_int::from(mask_in.attno), SAGG_C_BOOL as c_int)?;
            let slot = read_slot(sp, ml);
            let mb = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
            let mv = alloc_typed_in::<u64>(ptr::null_mut(), SIFT_VEC_WORDS, true)?;
            sp.mask_leaf[m] = ml;
            sp.mask_read[m] = slot;
            sp.mbits[m] = mb;
            sp.mvalid[m] = mv;
            sp.masks[m] = SiftVexprMaskInC { bits: mb, valid: mv };
        }
        Ok(())
    }
}
unsafe fn bind_elems(sp: &mut SiftF1SrcC, spec: &[SiftF1ElemSpecC], n: c_int) -> Result<(), SiftError> {
    unsafe {
        sp.nelem = n;
        let (cx, lay) = (McxtRef::from_raw(sp.cx), &*sp.lay);
        let leaves = opt_slice(lay.leaf, lay.nleaves.max(0) as usize);
        for (a, esp) in spec.iter().enumerate() {
            let elems = f1_elems_new_impl(cx, esp, lay)?;
            let group = read_slot(sp, &leaves[esp.group_leaf as usize]);
            let mut se =
                SiftF1SrcElemsC { elems: core::ptr::from_mut(elems).cast(), group, nchild: esp.nchild, child: [0; 16] };
            for c in 0..(esp.nchild as usize) {
                se.child[c] = read_slot(sp, &leaves[esp.child_leaf[c] as usize]);
            }
            sp.elem[a] = se;
        }
        Ok(())
    }
}
pub(crate) unsafe fn f1_source_open_impl<'a>(
    parent: McxtRef<'a>,
    snap: Option<&sift_abi::HostSnap>,
    input: &SiftAggInputC,
    quals: Option<&sift_pg_agg_exec::abi::agg::CSiftAggVexpr>,
    scan: Option<&SiftF1ScanC>,
) -> Result<PgBox<'a, SiftF1SrcC>, SiftError> {
    unsafe {
        let none: SiftF1ScanC = sift_pg_base::zero::FromZeros::new_zeroed();
        let scan = scan.unwrap_or(&none);
        let cx = allocset_create(parent.as_ptr(), c"sift f1 source")?;
        let sp_ptr = alloc_typed_in::<SiftF1SrcC>(cx, 1, true)?;
        let mut source =
            PgBox::from_raw(sp_ptr).ok_or_else(|| invariant_err("a Format 1 scan has an allocated source"))?;
        let sp = &mut *source;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<(), SiftError> {
            let unit_cx = allocset_create(cx, c"sift f1 source unit")?;
            let batch_cx = allocset_create(cx, c"sift f1 source batch")?;
            sp.cx = cx;
            sp.unit_cx = unit_cx;
            sp.batch_cx = batch_cx;
            sp.r#in = *input;
            sp.snap = snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr);
            sp.cube = scan.cube;
            sp.tid_range = scan.tid_range;
            sp.tid_lo = scan.tid_lo;
            sp.tid_hi = scan.tid_hi;
            let (indexoid, is_table) = (sp.r#in.indexoid, sp.r#in.is_table);
            let rels = f1_rel_open_try(indexoid, is_table)?;
            let rd = reader_for(is_table);
            let target_rel = if is_table { rels.heap } else { rels.rel };
            sp.rels = rels;
            sp.rd = ptr::from_ref(rd).cast();
            let lay = rd_layout_try(rd, target_rel)?;
            sp.lay = lay;
            sift_pg_base::pg::pg_try_call(|| {
                crate::store::eng_tbl::sift_f1_src_bridge_begin(
                    sp,
                    scan.bridge.cast::<sift_abi::handles::SiftTidBridge>().as_ref(),
                )
            })?;
            bind_columns(sp)?;
            bind_elems(sp, opt_slice(scan.elem, scan.nelem.max(0) as usize), scan.nelem)?;
            src_open_mid_try(sp, quals)?;
            sp.delta.snapshot = sp.snap;
            sp.delta.source = ptr::from_mut(sp).cast();
            crate::leaf::pg::delta_open(ptr::from_mut(sp).cast(), scan.range.cast())?;
            sp.view = if scan.range.is_null() { ptr::null() } else { (*scan.range).view };
            let src = sp.src.cast();
            if let Some(super_fn) = rd.super_fn.filter(|_| !scan.cube.is_null()) {
                super_fn(src, true);
            }
            src_open_post_try(sp, scan)?;
            if !scan.keep.is_null() {
                (rd.select)(src, scan.keep);
            }
            if !scan.elems.is_null() {
                if let Some(elems) = rd.elems {
                    elems(src, scan.elems);
                }
            }
            f1_src_prune_begin_impl(sp, scan)?;
            Ok(())
        })();
        drop(_old_mcxt);
        res?;
        f1_init_source_base(sp);
        Ok(source)
    }
}
pub unsafe extern "C" fn sift_rs_f1_source_open(
    parent: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
    in_ptr: *const sift_abi::handles::SiftAggInput,
    quals: *const sift_pg_agg_exec::abi::agg::CSiftAggVexpr,
    scan: *const SiftF1ScanC,
    out: *mut *mut sift_abi::handles::SiftAggSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let s = unsafe {
            f1_source_open_impl(
                McxtRef::from_raw(parent),
                snap.as_ref(),
                &*in_ptr.cast(),
                quals.as_ref(),
                scan.as_ref(),
            )?
        };
        unsafe { *out = s.into_raw().cast() };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_f1_open(
    estate: *const sift_abi::PgExecutorState,
    in_ptr: *const sift_abi::handles::SiftAggInput,
    quals: *const sift_pg_agg_exec::abi::agg::CSiftAggVexpr,
    sorted: bool,
    out: *mut *mut sift_abi::handles::SiftAggSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if sorted {
                let indexoid = (*(in_ptr as *const SiftAggInputC)).indexoid;
                return Err(invariant_err(format!(
                    "Format 1 sorts nothing: a sorted source of relation {indexoid} was asked for"
                )));
            }
            let cx = sift_pg_base::sys::pg_estate_query_cxt(estate.cast()).cast();
            let snap = sift_pg_base::sys::pg_estate_snapshot(estate.cast()).cast::<sift_abi::HostSnap>();
            let s = f1_source_open_impl(McxtRef::from_raw(cx), snap.as_ref(), &*in_ptr.cast(), quals.as_ref(), None)?;
            *out = s.into_raw().cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
