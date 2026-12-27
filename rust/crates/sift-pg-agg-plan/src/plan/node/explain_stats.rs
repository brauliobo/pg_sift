//! Top-N, heap checks, and Format 2.0 EXPLAIN emission (`src/agg/ffi.h`).

use crate::plan::node::ca::{self, Request};
use core::ffi::{c_char, c_int};
use core::ptr;

use sift_agg_vexpr::explain::{
    ExplainFlags, VET_NWHY, build_heap_checks_ops, format_topn_key_label,
};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::plan::node::explain_parallel::build_explain_ops_from_c;
use sift_pg_agg_abi::agg::{CSiftAggExplainStats, CSiftAggSpec};

use super::explain::{
    cstr_owned, emit_explain_ops, explain_col_name, explain_list, explain_meta, explain_text,
    explain_uint, spec_part_is_table, spec_part_oid,
};
use super::{DEFAULT_COLLATION_OID, pg_lappend, pg_list_nth, pg_strdup_cx, rs_void};

/// Emits Top-N Group Bound and Sort Key (`sift_agg_explain_topn_groups`).
///
/// # Safety
/// `spec` and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_topn_groups(
    spec_ptr: *const CSiftAggSpec,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let (_, _, analyze, _) = explain_meta(es)?;
        let k = if spec.topk_count.is_null() || analyze {
            i64::from(spec.topk)
        } else {
            let mut ba = ca::PathTarget::default();
            ba.arg3 = pg_list_nth(spec.topk_count.cast(), 0)?;
            ba.arg4 = pg_list_nth(spec.topk_count.cast(), 1)?;
            ba.execute()?;
            ba.number0
        };
        if k < 0 {
            explain_text(es, "Group Bound", "runtime")?;
        } else {
            explain_uint(es, "Group Bound", None, k as u64)?;
        }
        let ntopk = spec.ntopk.max(0) as usize;
        for i in 0..ntopk {
            if spec.topk_item[i].pos >= spec.nkeys {
                return Ok(());
            }
        }
        if ntopk == 0 {
            return Ok(());
        }
        let oid0 = unsafe { spec_part_oid(spec, 0) };
        let tbl0 = unsafe { spec_part_is_table(spec, 0) };
        let mut labels = ptr::null_mut();
        for i in 0..ntopk {
            let item = &spec.topk_item[i];
            // SAFETY: `item.pos < spec.nkeys`.
            let col = unsafe { &*spec.key.add(item.pos as usize) };
            let Some(qname) = explain_col_name(oid0, tbl0, col, true)? else {
                return Ok(());
            };
            let coll = if item.collid != 0
                && item.collid != DEFAULT_COLLATION_OID
                && item.collid != col.collid
            {
                let mut ra = ca::Column::default();
                ra.oid0 = 1;
                ra.oid3 = item.collid;
                ra.execute()?;
                Some(cstr_owned(ra.arg0.cast::<c_char>()))
            } else {
                None
            };
            let mut oa = ca::Column::default();
            oa.oid0 = 1;
            oa.oid2 = item.sortop;
            oa.execute()?;
            let label = format_topn_key_label(&qname, coll.as_deref(), oa.flag0, item.nulls_first);
            let p = pg_strdup_cx(ptr::null_mut(), &label)?;
            labels = pg_lappend(labels, p.cast())?.cast();
        }
        explain_list(es, "Sort Key", labels, false)
    });
}

/// Emits Heap Checks EXPLAIN lines (`sift_agg_explain_heap_checks`).
///
/// # Safety
/// `es` and `why` must be valid pointers.
#[unsafe(no_mangle)]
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
            // SAFETY: `why` has `VET_NWHY` elements.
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
    let mut a = ca::Column::default();
    a.oid0 = 1;
    a.oid1 = oid;
    a.execute()?;
    if a.arg0.is_null() {
        Ok(None)
    } else {
        Ok(Some(cstr_owned(a.arg0.cast::<c_char>())))
    }
}

/// Emits full Format 2.0 EXPLAIN summary (`sift_agg_explain`).
///
/// # Safety
/// `es`, `st`, and `simd` must satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain(
    es: *mut sift_abi::PgExplainState,
    st_ptr: *const CSiftAggExplainStats,
    simd: *const c_char,
    workers_launched: c_int,
    workers_planned: c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        rs_void(|| {
            let s = &*st_ptr;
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
