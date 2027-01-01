use crate::common::{allocset_create, pg_alloc_aligned as pg_alloc};
use crate::store_run::*;
use sift_abi::HostRel;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox};
pub(crate) unsafe fn sift_rs_f1_close(src: PgBox<'_, SiftF1SrcC<'_>>) -> Result<(), SiftError> {
    let base = src.into_raw();
    unsafe { delta_close_try(base.cast()) }?;
    unsafe { f1_close_pg_try(base.cast()) }
}
pub(crate) unsafe fn sift_rs_f1_open_reader(
    sp: &mut SiftF1SrcC<'_>,
    range: Option<&SiftF1RangeC>,
) -> Result<(), SiftError> {
    unsafe {
        let (rels, snap, cx) = (sp.rels, sp.snap(), sp.memory());
        let view = range.and_then(|r| sift_pg_base::pg::borrow::PgRef::from_raw(r.view.cast()));
        if sp.r#in.is_table {
            let heap = rels.heap.as_ref().ok_or_else(|| SiftError::invariant("a table reader open needs the heap"))?;
            let snap = snap.ok_or_else(|| SiftError::invariant("a table reader open needs a snapshot"))?;
            let source = rd_tbl_open_try(heap, &*snap.as_ptr(), cx, view)?;
            sp.set_source(Some(source));
            return Ok(());
        }
        let mut bounds: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut nbound: c_int = 0;
        if sp.quals().is_some() && range.is_none() {
            nbound = srcfold_bounds_try(&*sp.quals().as_ptr().cast(), &mut bounds)?;
        }
        let mut keys: SiftKeyRangeC = sift_pg_base::zero::FromZeros::new_zeroed();
        let index = &*rels.rel;
        let has_keys = nbound > 0 && {
            let bound = &bounds[..nbound as usize];
            let (range, bounded) = key_range(index, bound, sp)?;
            keys = SiftKeyRangeC {
                keys: crate::core::misc_state::SiftRangeC { lo: range.keys.lo.into(), hi: range.keys.hi.into() },
                shared: range.shared,
            };
            bounded
        };
        sp.set_source(PgRef::from_raw(
            ptr::from_mut(f1_idx_open_keys_impl(
                &*rels.heap,
                index,
                snap.map(|s| &*s.as_ptr()),
                cx,
                view.and_then(|p| sift_pg_base::pg::borrow::PgRef::from_raw(p.as_ptr().cast())),
                has_keys.then_some(&keys),
            )?)
            .cast(),
        ));
        Ok(())
    }
}
/// The key range that the bounds of the quals confine a scan of `index` to, and whether they bound it.
fn key_range(
    index: &HostRel,
    bounds: &[SiftSrcBoundC],
    source: &SiftF1SrcC<'_>,
) -> Result<(sift_abi::range::SiftKeyRange, bool), SiftError> {
    // SAFETY: the closure reads the index and the leaves of its layout.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let (cuts, _) = crate::store::host::col_rel_key_info(index);
            crate::core::misc_state::sift_rs_f1_key_range_build(cuts, |leaf| {
                let (mut lo, mut hi, mut found) = (i64::MIN, i64::MAX, false);
                for b in bounds {
                    let l = source.column_leaf(b.slot as usize);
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
pub(super) fn read_slot(sp: &mut SiftF1SrcC<'_>, l: &SiftSrcLeafC) -> c_int {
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

fn bitmap<'a>(cx: McxtRef<'a>) -> Result<&'a [core::cell::Cell<u64>; SIFT_VEC_WORDS], SiftError> {
    // SAFETY: the allocation has one aligned, zeroed bitmap in the source context.
    unsafe { Ok(&*pg_alloc(Some(cx), size_of::<[u64; SIFT_VEC_WORDS]>(), SIFT_VEC_ALIGN, true)?.into_raw().cast()) }
}
fn alloc_column<'a>(sp: &mut SiftF1SrcC<'a>, cx: McxtRef<'a>, i: usize, width: usize) -> Result<(), SiftError> {
    unsafe {
        let data = pg_alloc(Some(cx), (SIFT_VEC_LEN + SIFT_VEC_PAD) * width, SIFT_VEC_ALIGN, true)?;
        sp.bind_column(i, core::ptr::NonNull::from(data.leak()).cast(), bitmap(cx)?, bitmap(cx)?);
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
unsafe fn bind_columns(sp: &mut SiftF1SrcC<'_>) -> Result<(), SiftError> {
    unsafe {
        sp.score_col = -1;
        let (ncols, nmasks, indexoid, is_table, lay, rels, rd, cx) = (
            sp.r#in.ncols as usize,
            sp.r#in.nmasks as usize,
            sp.r#in.indexoid,
            sp.r#in.is_table,
            sp.layout(),
            sp.rels,
            sp.reader(),
            sp.memory(),
        );

        let leaves = lay.leaves();
        for i in 0..ncols {
            let col = sp.r#in.col[i];
            let (attno_i16, typid, col_type, scale, path, num_match) =
                (col.attno, col.typid, col.r#type, col.scale, col.path, col.numeric_match);
            let attno = c_int::from(attno_i16);
            if attno == SIFT_AGG_SCORE_ATTNO {
                if sp.bridge().is_none() || (col_type as u32) != SVEC_F64 {
                    return Err(invariant_err(format!(
                        "relation {indexoid} was asked for scores of a scan without a text bridge"
                    )));
                }
                sp.score_col = i as c_int;
                alloc_column(sp, cx, i, size_of::<f64>())?;
                continue;
            }
            if !path.is_null() && leaves[(attno - JSON_LEAF_ATTR_BASE) as usize].parent >= 0 {
                let w = member::open_member(sp, i, leaves, (attno - JSON_LEAF_ATTR_BASE) as usize, cx)?;
                alloc_column(sp, cx, i, w)?;
                sp.bind_raises(i, bitmap(cx)?);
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
                    alloc_column(sp, cx, i, size_of::<usize>())?;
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
                sp.set_jleaf(i, jl);
                if present {
                    let mut stats = core::mem::MaybeUninit::uninit();
                    let st_src = rd_stats_try(rd, &*rels.rel, &mut stats)?;
                    sp.jrootless[i] = st_src.rootless[jl.id as usize] > 0.0;
                }
                let w = if present { size_of::<i64>() } else { size_of::<SiftStrViewC>() };
                alloc_column(sp, cx, i, w)?;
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
            sp.set_col_leaf(i, lr);
            sp.col_read[i] = read_slot(sp, lr);
            alloc_column(sp, cx, i, width)?;
            if !num_match.is_null() {
                sp.jkind[i] = SIFT_F1_JSON_NUM_MATCH;
                sp.bind_unheld(i, bitmap(cx)?);
            } else if held {
                sp.jkind[i] = SIFT_F1_JSON_HELD;
            } else if att >= JSON_LEAF_ATTR_BASE {
                sp.jkind[i] = SIFT_F1_JSON_VALUE;
                sp.bind_unheld(i, bitmap(cx)?);
                sp.bind_raises(i, bitmap(cx)?);
            } else if is_table && (lr.typid == FLOAT4OID || lr.typid == FLOAT8OID) {
                sp.bind_unheld(i, bitmap(cx)?);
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
            let mb = bitmap(cx)?;
            let mv = bitmap(cx)?;
            sp.bind_mask(m, ml, mb, mv);
            sp.mask_read[m] = slot;
        }
        Ok(())
    }
}
unsafe fn bind_elems(sp: &mut SiftF1SrcC<'_>, spec: &[SiftF1ElemSpecC], n: c_int) -> Result<(), SiftError> {
    unsafe {
        sp.nelem = n;
        let (cx, lay) = (sp.memory(), sp.layout());
        let leaves = lay.leaves();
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
) -> Result<PgBox<'a, SiftF1SrcC<'a>>, SiftError> {
    unsafe {
        let none: SiftF1ScanC = sift_pg_base::zero::FromZeros::new_zeroed();
        let scan = scan.unwrap_or(&none);
        let cx = allocset_create(Some(&*parent), c"sift f1 source")?.into_raw();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let rels = ReaderRelations::open(input.indexoid, input.is_table)?;
        let rd = reader_for(input.is_table);
        let lay = rd_layout_try(rd, rels.relation())?;
        let mut source = SiftF1SrcC::allocate_source(McxtRef::from_raw(cx), rd, &*lay.as_ptr())?;
        let sp = &mut *source;
        let res = (|| -> Result<(), SiftError> {
            sp.r#in = *input;
            sp.set_snap(PgRef::from_raw(snap.map_or(ptr::null(), ptr::from_ref)));
            sp.set_cube(PgRef::from_raw(scan.cube.cast()));
            sp.tid_range = scan.tid_range;
            sp.tid_lo = scan.tid_lo;
            sp.tid_hi = scan.tid_hi;
            sp.rels = rels.into_raw();
            crate::store::eng_tbl::sift_f1_src_bridge_begin(
                sp,
                scan.bridge.cast::<sift_abi::handles::SiftTidBridge>().as_ref(),
            )?;
            bind_columns(sp)?;
            bind_elems(sp, opt_slice(scan.elem, scan.nelem.max(0) as usize), scan.nelem)?;
            src_open_mid_try(sp, quals)?;
            sp.delta.snapshot = sp.snap().as_ptr();
            sp.delta.source = ptr::from_mut(sp).cast();
            crate::leaf::pg::delta_open(ptr::from_mut(sp).cast(), scan.range.cast())?;
            sp.set_view(scan.range.as_ref().and_then(|r| PgRef::from_raw(r.view)));
            let src = sp.source().as_ptr().cast();
            if let Some(super_fn) = rd.ops().super_fn.filter(|_| !scan.cube.is_null()) {
                super_fn(src, true);
            }
            src_open_post_try(sp, scan)?;
            if !scan.keep.is_null() {
                (rd.ops().select)(src, scan.keep);
            }
            if !scan.elems.is_null() {
                if let Some(elems) = rd.ops().elems {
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
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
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
