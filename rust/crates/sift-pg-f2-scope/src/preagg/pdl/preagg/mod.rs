use crate::f2::preagg::api::abi::{CColSchema, CDerivedBase, CDv, CPart, CPreaggIndexSpec};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::cond::{
    SiftPreaggCondPred as SiftPreaggCondPredC, SiftPreaggCondTerm as SiftPreaggCondTermC,
    sift_preagg_cond_canonicalize,
};
use crate::f2::preagg::derived::abi::SiftConnStamp;
use crate::f2::preagg::lookup::deps::{SiftDerivedListHdr, SiftDerivedListPart};
use crate::f2::preagg::lookup::orch::{sift_derived_list_mvcc_ok, sift_derived_list_unlock};
use crate::f2::preagg::overlay::{
    SiftCondLiteral as SiftCondLiteralC, sift_preagg_cond_op, sift_preagg_cond_value,
};
use crate::preagg::pdl::derived_am::{derived_refresh_mode_rs, derived_request_delayed_rs};
use crate::preagg::pdl::derived_bind::{derived_base_oid_rs, derived_bound_rs, derived_kind_rs};
use crate::preagg::pdl::lookup_ddl::list_lookup_option_ptr;
use crate::preagg::pdl::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_host::SiftError;
use std::ffi::CString;
mod limits;
pub use crate::preagg::pdl::preagg::limits::*;
pub(super) const SIFT_PREAGG_COND_MAX_TERMS: usize = 4;
pub(super) use crate::f2::preagg::common::{SIFT_PCOND_EQ, SIFT_PCOND_ISNULL, SIFT_PCOND_NOTNULL};
pub(super) const SIFT_PCOND_VAL_NONE: u8 = 0;
pub(super) use crate::f2::preagg::common::SIFT_PCOND_VAL_I64;
pub(super) const PDL_GRANULE_ROWS: u32 = sift_abi::format::SIFT_GRANULE_ROWS as u32;
pub(super) const STAMPS_PREFIX_LEN: usize = offset_of!(CPdlDerivedListHdr, fk_leaf);
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct JournalKey {
    snapshot: *mut sift_abi::HostSnap,
    completions: u64,
    cid: u32,
    stamps: [u8; STAMPS_PREFIX_LEN],
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct JournalEntry {
    key: JournalKey,
    current: bool,
}
pub use sift_pg_f2_storage::host::SiftJournalVerdict;
#[inline]
pub(super) fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51afd7ed558ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ceb9fe1a85ec53);
    k ^ (k >> 33)
}
#[inline]
pub(super) fn fold64(h: u64, v: u64) -> u64 {
    fmix64(h ^ v.wrapping_mul(0x9e3779b97f4a7c15))
}
pub(crate) fn preagg_index_granularity_rs(index: *const c_void) -> c_int {
    let opt = rel_options(index).cast::<CPdlPreaggIndexOptions>();
    if opt.is_null() {
        PDL_PREAGG_PART
    } else {
        unsafe { (*opt).granularity }
    }
}
pub(crate) fn preagg_request_lookup_rs(journal: *mut c_void) -> Result<(), SiftError> {
    f2c_phase_visit(168);
    let my_heap = rel_indrelid(journal);
    let db = sift_pdl_my_database();
    depend_scan_each(rel_oid(journal), |edge| {
        if edge.deptype != PDL_DEPENDENCY_NORMAL || edge.subid != 0 || edge.rel_subid != 0 {
            return Ok(());
        }
        let am_a = sift_pdl_pg_relid_relam(u64::from(edge.rel))?;
        if derived_kind_rs(am_a as u32) != PDL_AM_PREAGG {
            return Ok(());
        }
        let index = sift_pdl_pg_try_index_open_nowait(u64::from(edge.rel), PDL_ACCESS_SHARE_LOCK)?;
        if index.is_null() {
            return Ok(());
        }
        let r = (|| -> Result<(), SiftError> {
            if rel_indrelid(index) != my_heap
                && (rel_indflags(index) & 3) == 3
                && !list_lookup_option_ptr(index).is_null()
                && derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC
            {
                {
                    crate::host::sift_maint_rel_obs_note_trigger(
                        db,
                        edge.rel,
                        PDL_DTRIG_LOOKUP_JOURNAL,
                    );
                }
                derived_request_delayed_rs(index.cast())?;
            }
            Ok(())
        })();
        let _ = sift_pdl_pg_relation_close(index, PDL_ACCESS_SHARE_LOCK);
        r
    })
}
/* ---- Conditional predicate AST walker (formerly f2_preagg_pg.c) ---- */
pub(super) struct CondParseCtx {
    is_raw: bool,
    heap: *mut sift_abi::HostRel,
    att_leaf: *const i16,
    schema: *const CColSchema,
    first: *const c_int,
    phys_map: *const i16,
}
pub(super) fn raw_col_name(node: *const c_void) -> *const c_char {
    raw_col_name_node(node)
}
pub(super) fn strip_relabel_const(node: *const c_void) -> Result<*const c_void, SiftError> {
    let a = sift_pdl_pg_strip_relabel_const(node.cast_mut());
    Ok(a as *const c_void)
}
pub(super) fn resolve_cond_leaf(
    node: *const c_void,
    ctx: &CondParseCtx,
    schema_leaf_out: &mut i32,
) -> Result<i32, SiftError> {
    unsafe {
        let ncols = (*ctx.schema).ncols;
        if ctx.is_raw {
            let name = raw_col_name(node);
            if name.is_null() {
                return Ok(-1);
            }
            let an = sift_pdl_pg_get_attnum(
                name.cast_mut().cast(),
                u64::from(rel_oid(ctx.heap.cast())),
            )?;
            let att = an as i16;
            let leaf = if att > 0 {
                i32::from(*ctx.att_leaf.add(att as usize))
            } else {
                -1
            };
            if leaf < 0 || leaf >= ncols {
                return Ok(-1);
            }
            *schema_leaf_out = leaf;
            return Ok(leaf);
        }
        let n = strip_relabel_const(node)?;
        if n.is_null() || sift_pdl_node_tag(n) != 1 {
            return Ok(-1);
        }
        let mut vo = [0u64; 4];
        sift_pdl_var(n, vo.as_mut_ptr().cast());
        let att = vo[2] as i32;
        if att <= 0 {
            return Ok(-1);
        }
        let fleaf = *ctx.first.add(att as usize);
        if fleaf < 0 || fleaf >= ncols {
            return Ok(-1);
        }
        *schema_leaf_out = fleaf;
        if !ctx.phys_map.is_null() {
            let pm = i32::from(*ctx.phys_map.add(fleaf as usize));
            return Ok(if pm >= 0 { pm } else { -1 });
        }
        Ok(fleaf)
    }
}
pub(super) fn parse_cond_binop(
    node: *const c_void,
    ctx: &CondParseCtx,
    out: &mut SiftPreaggCondPredC,
) -> Result<bool, SiftError> {
    unsafe {
        let (opname, lhs, rhs): (*const c_char, *const c_void, *const c_void) = if ctx.is_raw {
            let mut ao = [0u64; 4];
            sift_pdl_raw_expr(node, ao.as_mut_ptr().cast());
            let nl = ao[1] as *const c_void;
            let opn = if ao[0] != 0 && list_len(nl.cast()) == 1 {
                let n0 = list_nth_ptr(nl.cast(), 0);
                if sift_pdl_node_tag(n0) == 19 {
                    sift_pdl_string(n0)
                } else {
                    ptr::null()
                }
            } else {
                ptr::null()
            };
            (opn, ao[2] as *const c_void, ao[3] as *const c_void)
        } else {
            let mut oo = [0u64; 4];
            sift_pdl_operator(node, oo.as_mut_ptr().cast());
            let args = oo[3] as *const c_void;
            if list_len(args.cast()) != 2 {
                return Ok(false);
            }
            let on = sift_pdl_pg_get_opname(oo[0])?;
            (
                on,
                list_nth_ptr(args.cast(), 0),
                list_nth_ptr(args.cast(), 1),
            )
        };
        if sift_preagg_cond_op(opname, false) == 0 || lhs.is_null() || rhs.is_null() {
            return Ok(false);
        }
        let (mut sleaf, mut swapped) = (-1i32, false);
        let mut leaf = resolve_cond_leaf(lhs, ctx, &mut sleaf)?;
        let cnode = if leaf >= 0 {
            if ctx.is_raw {
                rhs
            } else {
                strip_relabel_const(rhs)?
            }
        } else {
            leaf = resolve_cond_leaf(rhs, ctx, &mut sleaf)?;
            if leaf >= 0 {
                swapped = true;
                if ctx.is_raw {
                    lhs
                } else {
                    strip_relabel_const(lhs)?
                }
            } else {
                return Ok(false);
            }
        };
        let expected_tag = if ctx.is_raw { 16 } else { 2 };
        if cnode.is_null() || sift_pdl_node_tag(cnode) != expected_tag {
            return Ok(false);
        }
        let mut lit = core::mem::zeroed::<SiftCondLiteralC>();
        if ctx.is_raw {
            sift_pdl_literal(cnode, (&raw mut lit).cast());
        } else {
            sift_pdl_pg_const_literal(cnode.cast_mut(), (&raw mut lit).cast())?;
        }
        let col = &*(*ctx.schema).cols.cast::<CPdlColDef>().add(sleaf as usize);
        let mut t = core::mem::zeroed::<SiftPreaggCondTermC>();
        t.leaf = leaf as u16;
        t.op = sift_preagg_cond_op(opname, swapped);
        if !sift_preagg_cond_value(&mut t, col.store, col.col_type, &lit) {
            return Ok(false);
        }
        let idx = out.nterms as usize;
        out.terms[idx] = t;
        out.nterms += 1;
        Ok(true)
    }
}
pub(super) fn parse_cond_node(
    node: *const c_void,
    ctx: &CondParseCtx,
    out: &mut SiftPreaggCondPredC,
) -> Result<bool, SiftError> {
    unsafe {
        if node.is_null() {
            return Ok(false);
        }
        let tag = sift_pdl_node_tag(node);
        if tag == 8 {
            let mut bo = [0u64; 2];
            sift_pdl_bool_expr(node, bo.as_mut_ptr().cast());
            if bo[0] == 0 {
                return Ok(false);
            }
            let args = bo[1] as *const c_void;
            for i in 0..list_len(args.cast()) {
                if !parse_cond_node(list_nth_ptr(args.cast(), i), ctx, out)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if (out.nterms as usize) >= SIFT_PREAGG_COND_MAX_TERMS {
            return Ok(false);
        }
        let mut sleaf = -1i32;
        let leaf = resolve_cond_leaf(node, ctx, &mut sleaf)?;
        if leaf >= 0 {
            if (*(*ctx.schema).cols.cast::<CPdlColDef>().add(sleaf as usize)).col_type != 1 {
                return Ok(false);
            }
            let idx = out.nterms as usize;
            let mut tm = core::mem::zeroed::<SiftPreaggCondTermC>();
            tm.leaf = leaf as u16;
            tm.op = SIFT_PCOND_EQ;
            tm.val_kind = SIFT_PCOND_VAL_I64;
            tm.val_i64 = 1;
            out.terms[idx] = tm;
            out.nterms += 1;
            return Ok(true);
        }
        if tag == 6 {
            let mut no = [0u64; 3];
            sift_pdl_null_test(node, no.as_mut_ptr().cast());
            let l = resolve_cond_leaf(no[0] as *const c_void, ctx, &mut sleaf)?;
            if no[1] != 0 || l < 0 {
                return Ok(false);
            }
            let idx = out.nterms as usize;
            let mut tm = core::mem::zeroed::<SiftPreaggCondTermC>();
            tm.leaf = l as u16;
            tm.op = if no[2] == 0 {
                SIFT_PCOND_ISNULL
            } else {
                SIFT_PCOND_NOTNULL
            };
            tm.val_kind = SIFT_PCOND_VAL_NONE;
            out.terms[idx] = tm;
            out.nterms += 1;
            return Ok(true);
        }
        if tag == 7 {
            let mut bo = [0u64; 2];
            sift_pdl_bool_test(node, bo.as_mut_ptr().cast());
            if bo[1] != 1 && bo[1] != 2 {
                return Ok(false);
            }
            let l = resolve_cond_leaf(bo[0] as *const c_void, ctx, &mut sleaf)?;
            if l < 0 || { (*(*ctx.schema).cols.cast::<CPdlColDef>().add(sleaf as usize)).col_type }
                != 1
            {
                return Ok(false);
            }
            let idx = out.nterms as usize;
            let mut tm = core::mem::zeroed::<SiftPreaggCondTermC>();
            tm.leaf = l as u16;
            tm.op = SIFT_PCOND_EQ;
            tm.val_kind = SIFT_PCOND_VAL_I64;
            tm.val_i64 = i64::from(bo[1] == 1);
            out.terms[idx] = tm;
            out.nterms += 1;
            return Ok(true);
        }
        if (ctx.is_raw && tag == 17) || (!ctx.is_raw && tag == 12) {
            return parse_cond_binop(node, ctx, out);
        }
        Ok(false)
    }
}
pub(crate) fn preagg_cond_parse_raw_rs(
    raw_expr: *const c_void,
    heap: *mut sift_abi::HostRel,
    att_leaf: *const i16,
    schema: *const CColSchema,
    out: &mut SiftPreaggCondPredC,
) -> Result<bool, SiftError> {
    unsafe {
        *out = core::mem::zeroed::<SiftPreaggCondPredC>();
        let ctx = CondParseCtx {
            is_raw: true,
            heap,
            att_leaf,
            schema,
            first: ptr::null(),
            phys_map: ptr::null(),
        };
        if !parse_cond_node(raw_expr, &ctx, out)? || out.nterms == 0 {
            return Ok(false);
        }
        sift_preagg_cond_canonicalize(out);
        Ok(true)
    }
}
/* ---- C-ABI Exports & Rust-internal Bridge Helpers ---- */
pub unsafe extern "C" fn sift_rs_pdl_preagg_hash(index: *mut sift_abi::HostRel, out: *mut c_void) {
    unsafe {
        pg_call(|| {
            let mut s = format!(" {}", preagg_index_granularity_rs(index.cast()));
            let opts = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>();
            if !opts.is_null() {
                let o = &*opts;
                let fields = [
                    (o.measures, false),
                    (o.sketches, false),
                    (o.unnest, false),
                    (o.dims, false),
                    (o.list_lookup, false),
                    (o.element_enum, true),
                    (o.grouping_sets, true),
                ];
                for (off, only_if_set) in fields {
                    if only_if_set && off <= 0 {
                        continue;
                    }
                    let val = if off > 0 {
                        cstr_to_str(opt_str_at(opts.cast(), off))
                    } else {
                        ""
                    };
                    use core::fmt::Write;
                    let _ = write!(s, " {}:{val}", val.len());
                }
            }
            let cs = CString::new(s).unwrap_or_default();
            sift_pdl_pg_append_string_info_string(out, cs.as_ptr().cast_mut().cast())
        });
    }
}
pub unsafe extern "C" fn sift_rs_pdl_preagg_col_delta_bloom(spec: *const c_void) -> u64 {
    unsafe { (*spec.cast::<CPreaggIndexSpec>()).att_bloom }
}
pub unsafe extern "C" fn sift_preagg_index_granularity(index: *mut sift_abi::HostRel) -> c_int {
    preagg_index_granularity_rs(index.cast())
}
pub(crate) unsafe fn sift_host_preagg_verdict_cert_get(
    verdict: *const SiftJournalVerdict,
    snap: *mut sift_abi::HostSnap,
    current_out: *mut bool,
) -> bool {
    unsafe {
        if verdict.is_null() {
            return false;
        }
        let v = &*verdict;
        let mut so = [0u64; 4];
        sift_pdl_snapshot(snap, so.as_mut_ptr().cast());
        if !v.certified_checked
            || v.certified_snap != snap.cast()
            || v.certified_completions != so[1]
            || v.certified_cid != (so[2] as u32)
        {
            return false;
        }
        *current_out = v.certified_current;
        true
    }
}
pub(crate) unsafe fn sift_host_preagg_verdict_cert_set(
    verdict: *mut SiftJournalVerdict,
    snap: *mut sift_abi::HostSnap,
    current: bool,
) {
    if verdict.is_null() {
        return;
    }
    let mut so = [0u64; 4];
    sift_pdl_snapshot(snap, so.as_mut_ptr().cast());
    let v = unsafe { &mut *verdict };
    v.certified_checked = true;
    v.certified_current = current;
    v.certified_snap = snap.cast();
    v.certified_completions = so[1];
    v.certified_cid = so[2] as u32;
}
pub(crate) unsafe fn sift_host_preagg_verdict_cert_info(
    verdict: *const SiftJournalVerdict,
    stamps_out: *mut SiftConnStamp,
) -> bool {
    unsafe {
        if verdict.is_null() || !((*verdict).lookup_certified) {
            return false;
        }
        ptr::copy_nonoverlapping((*verdict).certified_lookup.as_ptr(), stamps_out, 2);
        true
    }
}
pub(crate) unsafe fn sift_preagg_verdict(index: *mut sift_abi::HostRel) -> *mut SiftJournalVerdict {
    unsafe {
        pg_call_val(|| {
            f2c_phase_visit(167);
            let opt = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>();
            if opt.is_null() || { (*opt).list_lookup == 0 } {
                return Ok(ptr::null_mut());
            }
            let cache =
                palloc_pg(size_of::<SiftJournalVerdict>(), true)?.cast::<SiftJournalVerdict>();
            let hc = sift_pdl_pg_hash_create(
                8,
                c"sift lookup verdicts".as_ptr().cast_mut().cast(),
                sift_pdl_current_context(),
                size_of::<JournalKey>() as u64,
                size_of::<JournalEntry>() as u64,
            )?;
            (*cache).entries = hc;
            Ok(cache)
        })
    }
}
pub(crate) unsafe fn sift_preagg_verdict_certify(
    verdict: *mut SiftJournalVerdict,
    certified: bool,
    stamps: *const SiftConnStamp,
) {
    unsafe {
        if verdict.is_null() {
            return;
        }
        let v = &mut *verdict;
        v.lookup_certified = certified;
        v.certified_checked = false;
        v.certified_current = false;
        if certified {
            ptr::copy_nonoverlapping(stamps, v.certified_lookup.as_mut_ptr(), 2);
        }
    }
}
pub unsafe fn sift_derived_list_stamps_current(
    verdict: *mut SiftJournalVerdict,
    lookup: *const SiftDerivedListPart,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        pg_call_val(|| {
            let mut so = [0u64; 4];
            sift_pdl_snapshot(snap, so.as_mut_ptr().cast());
            let mut key = core::mem::zeroed::<JournalKey>();
            key.snapshot = snap;
            key.completions = so[1];
            key.cid = so[2] as u32;
            ptr::copy_nonoverlapping(
                (&raw const (*lookup).hdr).cast::<u8>(),
                key.stamps.as_mut_ptr(),
                STAMPS_PREFIX_LEN,
            );
            let hs = sift_pdl_pg_hash_search(1, (*verdict).entries, (&raw mut key).cast())?;
            let entry = hs.0.cast::<JournalEntry>();
            if hs.1 == 0 {
                if sift_pdl_parallel_worker() == 0 {
                    crate::host::sift_f2_journal_flush();
                }
                let cur = sift_derived_list_mvcc_ok(lookup, snap);
                (*entry).current = cur;
                if cur {
                    sift_derived_list_unlock(lookup);
                }
            }
            Ok((*entry).current)
        })
    }
}
pub unsafe extern "C" fn sift_preagg_cond_parse_expr(
    quals: *const c_void,
    schema: *const CColSchema,
    first: *const c_int,
    phys_map: *const i16,
    out: *mut SiftPreaggCondPredC,
) -> bool {
    unsafe {
        pg_call_val(|| {
            let ov = &mut *out;
            *ov = core::mem::zeroed::<SiftPreaggCondPredC>();
            if quals.is_null() {
                return Ok(false);
            }
            let ctx = CondParseCtx {
                is_raw: false,
                heap: ptr::null_mut(),
                att_leaf: ptr::null(),
                schema,
                first,
                phys_map,
            };
            for i in 0..list_len(quals.cast()) {
                if !parse_cond_node(list_nth_ptr(quals.cast(), i), &ctx, ov)? {
                    return Ok(false);
                }
            }
            if ov.nterms == 0 {
                return Ok(false);
            }
            sift_preagg_cond_canonicalize(ov);
            Ok(true)
        })
    }
}
/* ---- Bridge helpers (formerly f2_preagg_pg_bridge.c) ---- */
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_preagg_core_mod: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([
        sift_preagg_cond_parse_expr as *const ::core::ffi::c_void,
        sift_preagg_index_granularity as *const ::core::ffi::c_void,
    ]);
