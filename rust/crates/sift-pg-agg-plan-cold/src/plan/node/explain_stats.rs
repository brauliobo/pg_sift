use super::explain::{
    cstr_owned, emit_explain_ops, explain_col_name, explain_list, explain_meta, explain_text,
    explain_uint, spec_part_is_table, spec_part_oid,
};
use super::{DEFAULT_COLLATION_OID, pg_lappend, pg_strdup_cx, rs_void};
use crate::guard::opt_slice;
use crate::plan::node::ca::{self, Request};
use crate::plan::node::explain_parallel::build_explain_ops_from_c;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_agg_vexpr::explain::{
    ExplainFlags, VET_NWHY, build_heap_checks_ops, format_topn_key_label,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExplainStats, CSiftAggSpec};
use sift_pg_base::{require_ref, slice_i32};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_topn_groups(
    spec_ptr: *const CSiftAggSpec,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let spec = require_ref(spec_ptr, "spec")?;
            let (_, _, analyze, _) = explain_meta(es)?;
            let k = if spec.topk_count.is_null() || analyze {
                i64::from(spec.topk)
            } else {
                let mut topk_iter =
                    sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(spec.topk_count.cast());
                ca::PathTarget {
                    arg3: topk_iter.next().unwrap_or(ptr::null_mut()),
                    arg4: topk_iter.next().unwrap_or(ptr::null_mut()),
                    ..Default::default()
                }
                .run()?
                .number0
            };
            if k < 0 {
                explain_text(es, "Group Bound", "runtime")?;
            } else {
                explain_uint(es, "Group Bound", None, k as u64)?;
            }
            let ntopk = spec.ntopk.max(0) as usize;
            let Some(topk_items) = spec.topk_item.get(..ntopk) else {
                return Ok(());
            };
            if topk_items.is_empty() || topk_items.iter().any(|item| item.pos >= spec.nkeys) {
                return Ok(());
            }
            let keys = slice_i32(spec.key, spec.nkeys);
            let oid0 = spec_part_oid(spec, 0);
            let tbl0 = spec_part_is_table(spec, 0);
            let mut labels = ptr::null_mut();
            for item in topk_items {
                let Some(col) = keys.get(item.pos as usize) else {
                    return Ok(());
                };
                let Some(qname) = explain_col_name(oid0, tbl0, col, true)? else {
                    return Ok(());
                };
                let coll = if item.collid != 0
                    && item.collid != DEFAULT_COLLATION_OID
                    && item.collid != col.collid
                {
                    let ra = ca::Column {
                        oid0: 1,
                        oid3: item.collid,
                        ..Default::default()
                    }
                    .run()?;
                    Some(cstr_owned(ra.arg0.cast::<c_char>()))
                } else {
                    None
                };
                let oa = ca::Column {
                    oid0: 1,
                    oid2: item.sortop,
                    ..Default::default()
                }
                .run()?;
                let label =
                    format_topn_key_label(&qname, coll.as_deref(), oa.flag0, item.nulls_first);
                let p = pg_strdup_cx(ptr::null_mut(), &label)?;
                labels = pg_lappend(labels, p.cast())?.cast();
            }
            explain_list(es, "Sort Key", labels, false)
        });
    }
}
pub unsafe extern "C" fn sift_agg_explain_heap_checks(
    es: *mut sift_abi::PgExplainState,
    blocks: u64,
    dead: u64,
    why: *const u64,
) {
    rs_void(|| {
        let (is_text, _, _, _) = explain_meta(es)?;
        let mut w = [0u64; VET_NWHY];
        if !why.is_null() {
            w.copy_from_slice(unsafe { opt_slice(why, VET_NWHY) });
        }
        let ops = build_heap_checks_ops(is_text, blocks, dead, &w);
        emit_explain_ops(es, &ops)
    });
}
fn rel_name_opt(oid: u32) -> Result<Option<String>, SiftError> {
    if oid == 0 {
        return Ok(None);
    }
    let a = ca::Column {
        oid0: 1,
        oid1: oid,
        ..Default::default()
    }
    .run()?;
    if a.arg0.is_null() {
        Ok(None)
    } else {
        Ok(Some(cstr_owned(a.arg0.cast::<c_char>())))
    }
}
pub unsafe extern "C" fn sift_agg_explain(
    es: *mut sift_abi::PgExplainState,
    st_ptr: *const CSiftAggExplainStats,
    simd: *const c_char,
    workers_launched: c_int,
    workers_planned: c_int,
) {
    unsafe {
        rs_void(|| {
            let s = require_ref(st_ptr, "explain_stats")?;
            let (is_text, verbose, _, sift_wanted) = explain_meta(es)?;
            let need_names = (s.planned_preagg_oid != 0 || s.actual_preagg_oid != 0)
                && (sift_wanted || !is_text);
            let pname = if need_names {
                rel_name_opt(s.planned_preagg_oid)?
            } else {
                None
            };
            let aoid = if s.derived_preagg_used {
                if s.actual_preagg_oid != 0 {
                    s.actual_preagg_oid
                } else {
                    s.planned_preagg_oid
                }
            } else {
                0
            };
            let aname = if need_names {
                rel_name_opt(aoid)?
            } else {
                None
            };
            let flags = ExplainFlags {
                is_text,
                verbose,
                sift_wanted,
            };
            let ops = build_explain_ops_from_c(
                s,
                simd,
                pname.as_deref(),
                aname.as_deref(),
                workers_launched,
                workers_planned,
                flags,
            );
            emit_explain_ops(es, &ops)
        });
    }
}
