use crate::common::err_failed;
use crate::map::dim::init::{sift_pg_map_list_free, sift_pg_map_list_nth};
use crate::map::emit::part::sift_pg_map_list_len;
use core::ffi::c_int;
use sift_abi::SiftErrBuf;
use sift_f2_agg::preagg::source_rank::{
    SingleKeyMapAgg, SingleKeyMapRef, classify_single_key_map_query,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::filter_eval::CSiftClause;
use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_base::abi::consts::{SPO_IS_NULL, SPO_NOT_NULL};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;

pub(crate) struct SingleKeyMapSpec {
    pub(crate) group_leaf: c_int,
    pub(crate) key_leaf: c_int,
    pub(crate) value_leaf: c_int,
    pub(crate) jmember: c_int,
}

unsafe fn jmember_single_key(spec: *const CSiftAggSpec, jmember: c_int) -> Option<Vec<u8>> {
    if jmember <= 0 {
        return None;
    }
    unsafe {
        let mp = sift_pg_f2_storage::storage::leaf::preaggregate::AggMemberPath::new(
            jmember,
            spec.cast_mut().cast(),
        )
        .query();
        let path = mp.arg0;
        if path.is_null() {
            return None;
        }
        let plen = sift_pg_map_list_len(path.cast());
        let out = if plen == 1 {
            let elem = sift_pg_map_list_nth(path.cast(), 0);
            let sv =
                sift_pg_f2_storage::storage::leaf::primitives::StrVal::new(elem.cast()).query();
            if sv.arg0.is_null() {
                None
            } else {
                let bytes = core::ffi::CStr::from_ptr(sv.arg0.cast()).to_bytes();
                (!bytes.is_empty()).then(|| bytes.to_vec())
            }
        } else {
            None
        };
        sift_pg_map_list_free(path.cast());
        out
    }
}

unsafe fn find_map_key_leaf(schema: &CSiftColSchema, parent: c_int) -> c_int {
    let ncols = schema.ncols.max(0) as usize;
    let cols = unsafe {
        {
            let ptr: *const SiftColDef = schema.cols.cast();
            sift_pg_base::guard::opt_slice(ptr, ncols)
        }
    };
    for (c, d) in cols.iter().enumerate() {
        if i32::from(d.parent) == parent && !d.path.is_null() {
            let bytes = unsafe { core::ffi::CStr::from_ptr(d.path).to_bytes() };
            if bytes.len() > 4 && bytes.ends_with(b"#key") {
                return c as c_int;
            }
        }
    }
    -1
}

pub(super) unsafe fn clause_implies_val_notnull(
    spec: *const CSiftAggSpec,
    fidx: c_int,
    val_jleaf: c_int,
    target_jmember: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let sr = &*spec;
        if fidx < 0 || fidx >= sr.nfilters {
            return false;
        }
        let mut cl: CSiftClause = FromZeros::new_zeroed();
        crate::leaf::ops::sift_pg_map_bind_filter_clause(spec.cast(), fidx, &mut cl, err);
        if err_failed(err) {
            return false;
        }
        let np = cl.npred.max(0) as usize;
        let nfcols = sr.nfcols.max(0) as usize;
        let mut p = 0usize;
        while p < np {
            let grp = cl.pred[p].group;
            let mut group_implies = true;
            loop {
                let v = cl.pred[p].vec as usize;
                let pred_ok = if v < nfcols {
                    let fc = &sr.fcol[v];
                    let is_val = fc.src == SAGG_SRC_ATTR
                        && fc.derive == 0
                        && !fc.jtype
                        && fc.jleaf == val_jleaf
                        && fc.jmember == target_jmember;
                    is_val && cl.pred[p].op != SPO_IS_NULL && cl.pred[p].op <= SPO_NOT_NULL
                } else {
                    false
                };
                group_implies &= pred_ok;
                p += 1;
                if grp == 0 || p >= np || cl.pred[p].group != grp {
                    break;
                }
            }
            if group_implies {
                return true;
            }
        }
        false
    }
}

/// Detects whether a non-unnest `CSiftAggSpec` extracts a single JSONB map key (e.g.
/// `ratings ->> 'overall'`) soundly eligible for a matching `unnest = 'ratings.*'` preagg.
pub(crate) unsafe fn detect_single_key_map_spec(
    spec: *const CSiftAggSpec,
    schema: *const CSiftColSchema,
    err: *mut SiftErrBuf,
) -> Option<SingleKeyMapSpec> {
    if spec.is_null() || schema.is_null() {
        return None;
    }
    unsafe {
        let sr = &*spec;
        if sr.jmembers.is_null() || sr.naggs <= 0 || (!sr.ext.is_null() && (*sr.ext).unnest) {
            return None;
        }
        let sch = &*schema;
        let ncols = sch.ncols.max(0) as usize;
        let cols = {
            let ptr: *const SiftColDef = sch.cols.cast();
            sift_pg_base::guard::opt_slice(ptr, ncols)
        };
        let mut raw_refs: Vec<(i32, i32, i32, Vec<u8>)> = Vec::new();
        let mut collect_col = |c: &CSiftAggCol| -> bool {
            if c.jleaf <= 0 && c.jmember <= 0 {
                return true;
            }
            if c.src != SAGG_SRC_ATTR || c.derive != 0 || c.jtype || c.jleaf <= 0 || c.jmember <= 0
            {
                return false;
            }
            let vl = c.jleaf - 1;
            if vl < 0 || (vl as usize) >= ncols {
                return false;
            }
            let parent = i32::from(cols[vl as usize].parent);
            if parent < 0 {
                return false;
            }
            let Some(kbytes) = jmember_single_key(spec, c.jmember) else {
                return false;
            };
            raw_refs.push((parent, vl, c.jmember, kbytes));
            true
        };
        for a in sift_pg_base::guard::opt_slice(sr.agg, sr.naggs as usize) {
            if !collect_col(&a.arg) {
                return None;
            }
        }
        for fc in &sr.fcol[..(sr.nfcols.max(0) as usize).min(sr.fcol.len())] {
            if !collect_col(fc) {
                return None;
            }
        }
        for k in sift_pg_base::guard::opt_slice(sr.key, sr.nkeys.max(0) as usize) {
            if !collect_col(k) {
                return None;
            }
        }
        let &(parent, val_leaf, target_jmember, _) = raw_refs.first()?;
        let key_leaf = find_map_key_leaf(sch, parent);
        if key_leaf < 0 {
            return None;
        }
        let refs: Vec<SingleKeyMapRef<'_>> = raw_refs
            .iter()
            .map(|(p, vl, _, kb)| SingleKeyMapRef {
                parent_group_leaf: *p,
                value_leaf: *vl,
                member_key: kb.as_slice(),
            })
            .collect();
        let mut aggs = Vec::with_capacity(sr.naggs as usize);
        for a in sift_pg_base::guard::opt_slice(sr.agg, sr.naggs as usize) {
            let uses_extracted_val = a.arg.src == SAGG_SRC_ATTR
                && a.arg.derive == 0
                && !a.arg.jtype
                && a.arg.jleaf == val_leaf + 1
                && a.arg.jmember == target_jmember;
            let filter_implies_val_notnull = if a.fclause > 0 {
                let ok = clause_implies_val_notnull(
                    spec,
                    a.fclause - 1,
                    val_leaf + 1,
                    target_jmember,
                    err,
                );
                if err_failed(err) {
                    return None;
                }
                ok
            } else {
                false
            };
            aggs.push(SingleKeyMapAgg {
                kind: a.kind,
                uses_extracted_val,
                filter_implies_val_notnull,
            });
        }
        let matched = classify_single_key_map_query(&refs, &aggs, false)?;
        Some(SingleKeyMapSpec {
            group_leaf: matched.group_leaf,
            key_leaf,
            value_leaf: matched.value_leaf,
            jmember: target_jmember,
        })
    }
}
