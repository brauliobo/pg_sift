//! Pure-Rust port of `src/host_pg/f2_preagg_pg.c` and `src/host_pg/f2_preagg_pg_bridge.c`:
//! granularity, `SiftJournalVerdict`, lookup request fanout, preagg options hash,
//! conditional-predicate AST walker, delta-rows visibility, CD/DV/KLL/synopsis bridge leaves.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use super::derived_am::{derived_refresh_mode_rs, derived_request_delayed_rs};
use super::derived_bind::{derived_base_oid_rs, derived_bound_rs, derived_kind_rs};
use super::lookup_ddl::list_lookup_option_ptr;
use super::*;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftConnStamp;
use crate::f2c_preagg_derived_ffi::f2c_phase_visit;
use crate::f2c_preagg_derived_ffi::lookup_deps::{SiftDerivedListHdr, SiftDerivedListPart};
use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_derived_list_mvcc_ok, sift_derived_list_unlock,
};
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{
    CColSchema, CDerivedBase, CDv, CPart, CPreaggIndexSpec,
};
use crate::f2c_preagg_derived_ffi::preagg_cond::{
    SiftPreaggCondPred as SiftPreaggCondPredC, SiftPreaggCondTerm as SiftPreaggCondTermC,
    sift_preagg_cond_canonicalize,
};
use crate::f2c_preagg_derived_ffi::preagg_overlay_ffi::{
    SiftCondLiteral as SiftCondLiteralC, sift_preagg_cond_op, sift_preagg_cond_value,
};

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;

pub(super) const SIFT_PREAGG_COND_MAX_TERMS: usize = 4;
pub(super) const SIFT_PCOND_EQ: u8 = 1;
pub(super) const SIFT_PCOND_ISNULL: u8 = 7;
pub(super) const SIFT_PCOND_NOTNULL: u8 = 8;
pub(super) const SIFT_PCOND_VAL_NONE: u8 = 0;
pub(super) const SIFT_PCOND_VAL_I64: u8 = 1;
pub(super) const PDL_GRANULE_ROWS: u32 = sift_abi::format::SIFT_GRANULE_ROWS as u32;

pub(super) const STAMPS_PREFIX_LEN: usize = offset_of!(CPdlDerivedListHdr, fk_leaf);

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct JournalKey {
    snapshot: *mut c_void,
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

#[repr(C)]
pub struct SiftJournalVerdict {
    entries: *mut c_void,
    lookup_certified: bool,
    _pad0: [u8; 7],
    certified_lookup: [SiftConnStamp; 2],
    certified_checked: bool,
    certified_current: bool,
    _pad1: [u8; 6],
    certified_snap: *mut c_void,
    certified_completions: u64,
    certified_cid: u32,
    _pad2: u32,
}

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
    let db = qa(1, ptr::null(), ptr::null(), 8) as u32;
    depend_scan_each(rel_oid(journal), |edge| {
        if edge.deptype != PDL_DEPENDENCY_NORMAL || edge.subid != 0 || edge.rel_subid != 0 {
            return Ok(());
        }
        let am_a = call_a(4, &[], &[u64::from(edge.rel)], &[2])?;
        if derived_kind_rs(am_a.u[0] as u32) != PDL_AM_PREAGG {
            return Ok(());
        }
        let index = rel_open_op(9, edge.rel, PDL_ACCESS_SHARE_LOCK, false)?;
        if index.is_null() {
            return Ok(());
        }
        let r = (|| -> Result<(), SiftError> {
            if rel_indrelid(index) != my_heap
                && (rel_indflags(index) & 3) == 3
                && !list_lookup_option_ptr(index).is_null()
                && derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC
            {
                unsafe {
                    crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_trigger(
                        db,
                        edge.rel,
                        PDL_DTRIG_LOOKUP_JOURNAL,
                    );
                }
                derived_request_delayed_rs(index)?;
            }
            Ok(())
        })();
        let _ = rel_close_op(5, index, PDL_ACCESS_SHARE_LOCK);
        r
    })
}

/* ---- Conditional predicate AST walker (formerly f2_preagg_pg.c) ---- */

pub(super) struct CondParseCtx {
    is_raw: bool,
    heap: *mut c_void,
    att_leaf: *const i16,
    schema: *const CColSchema,
    first: *const c_int,
    phys_map: *const i16,
}

pub(super) fn raw_col_name(node: *const c_void) -> *const c_char {
    raw_col_name_node(node)
}

pub(super) fn strip_relabel_const(node: *const c_void) -> Result<*const c_void, SiftError> {
    let a = call_b(1, &[node.cast_mut()], &[], &[3, 13])?;
    Ok(a.u[0] as *const c_void)
}

pub(super) fn resolve_cond_leaf(
    node: *const c_void,
    ctx: &CondParseCtx,
    schema_leaf_out: &mut i32,
) -> Result<i32, SiftError> {
    let ncols = unsafe { (*ctx.schema).ncols };
    if ctx.is_raw {
        let name = raw_col_name(node);
        if name.is_null() {
            return Ok(-1);
        }
        let an = call_b(
            1,
            &[name.cast_mut().cast()],
            &[u64::from(rel_oid(ctx.heap))],
            &[5, 8],
        )?;
        let att = an.u[0] as i16;
        let leaf = if att > 0 {
            i32::from(unsafe { *ctx.att_leaf.add(att as usize) })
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
    if n.is_null() || qb(0, n, ptr::null(), 0) != 1 {
        return Ok(-1);
    }
    let mut vo = [0u64; 4];
    qb(0, n, vo.as_mut_ptr().cast(), 1);
    let att = vo[2] as i32;
    if att <= 0 {
        return Ok(-1);
    }
    let fleaf = unsafe { *ctx.first.add(att as usize) };
    if fleaf < 0 || fleaf >= ncols {
        return Ok(-1);
    }
    *schema_leaf_out = fleaf;
    if !ctx.phys_map.is_null() {
        let pm = i32::from(unsafe { *ctx.phys_map.add(fleaf as usize) });
        return Ok(if pm >= 0 { pm } else { -1 });
    }
    Ok(fleaf)
}

pub(super) fn parse_cond_binop(
    node: *const c_void,
    ctx: &CondParseCtx,
    out: &mut SiftPreaggCondPredC,
) -> Result<bool, SiftError> {
    let (opname, lhs, rhs): (*const c_char, *const c_void, *const c_void) = if ctx.is_raw {
        let mut ao = [0u64; 4];
        qb(0, node, ao.as_mut_ptr().cast(), 14);
        let nl = ao[1] as *const c_void;
        let opn = if ao[0] != 0 && list_len(nl) == 1 {
            let n0 = list_nth_ptr(nl, 0);
            if qb(0, n0, ptr::null(), 0) == 19 {
                qb(0, n0, ptr::null(), 16) as *const c_char
            } else {
                ptr::null()
            }
        } else {
            ptr::null()
        };
        (opn, ao[2] as *const c_void, ao[3] as *const c_void)
    } else {
        let mut oo = [0u64; 4];
        qb(0, node, oo.as_mut_ptr().cast(), 9);
        let args = oo[3] as *const c_void;
        if list_len(args) != 2 {
            return Ok(false);
        }
        let on = call_b(1, &[], &[oo[0]], &[5, 15])?;
        (
            on.u[0] as *const c_char,
            list_nth_ptr(args, 0),
            list_nth_ptr(args, 1),
        )
    };
    if unsafe { sift_preagg_cond_op(opname, false) } == 0 || lhs.is_null() || rhs.is_null() {
        return Ok(false);
    }
    let mut sleaf = -1i32;
    let mut flipped = false;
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
            flipped = true;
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
    if cnode.is_null() || qb(0, cnode, ptr::null(), 0) != expected_tag {
        return Ok(false);
    }
    let mut lit = unsafe { core::mem::zeroed::<SiftCondLiteralC>() };
    if ctx.is_raw {
        qb(0, cnode, (&raw mut lit).cast(), 13);
    } else {
        let pl = call_b(3, &[cnode.cast_mut(), (&raw mut lit).cast()], &[], &[2])?;
    }
    let col = unsafe { &*(*ctx.schema).cols.cast::<CPdlColDef>().add(sleaf as usize) };
    let mut t = unsafe { core::mem::zeroed::<SiftPreaggCondTermC>() };
    t.leaf = leaf as u16;
    t.op = unsafe { sift_preagg_cond_op(opname, flipped) };
    if !unsafe { sift_preagg_cond_value(&mut t, col.store, col.col_type, &lit) } {
        return Ok(false);
    }
    let idx = out.nterms as usize;
    out.terms[idx] = t;
    out.nterms += 1;
    Ok(true)
}

pub(super) fn parse_cond_node(
    node: *const c_void,
    ctx: &CondParseCtx,
    out: &mut SiftPreaggCondPredC,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let tag = qb(0, node, ptr::null(), 0);
    if tag == 8 {
        let mut bo = [0u64; 2];
        qb(0, node, bo.as_mut_ptr().cast(), 6);
        if bo[0] == 0 {
            return Ok(false);
        }
        let args = bo[1] as *const c_void;
        for i in 0..list_len(args) {
            if !parse_cond_node(list_nth_ptr(args, i), ctx, out)? {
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
        if unsafe { (*(*ctx.schema).cols.cast::<CPdlColDef>().add(sleaf as usize)).col_type } != 1 {
            return Ok(false);
        }
        let idx = out.nterms as usize;
        let mut tm = unsafe { core::mem::zeroed::<SiftPreaggCondTermC>() };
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
        qb(0, node, no.as_mut_ptr().cast(), 4);
        let l = resolve_cond_leaf(no[0] as *const c_void, ctx, &mut sleaf)?;
        if no[1] != 0 || l < 0 {
            return Ok(false);
        }
        let idx = out.nterms as usize;
        let mut tm = unsafe { core::mem::zeroed::<SiftPreaggCondTermC>() };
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
        qb(0, node, bo.as_mut_ptr().cast(), 5);
        if bo[1] != 1 && bo[1] != 2 {
            return Ok(false);
        }
        let l = resolve_cond_leaf(bo[0] as *const c_void, ctx, &mut sleaf)?;
        if l < 0
            || unsafe { (*(*ctx.schema).cols.cast::<CPdlColDef>().add(sleaf as usize)).col_type }
                != 1
        {
            return Ok(false);
        }
        let idx = out.nterms as usize;
        let mut tm = unsafe { core::mem::zeroed::<SiftPreaggCondTermC>() };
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

pub(crate) fn preagg_cond_parse_raw_rs(
    raw_expr: *const c_void,
    heap: *mut c_void,
    att_leaf: *const i16,
    schema: *const CColSchema,
    out: &mut SiftPreaggCondPredC,
) -> Result<bool, SiftError> {
    *out = unsafe { core::mem::zeroed::<SiftPreaggCondPredC>() };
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
    unsafe { sift_preagg_cond_canonicalize(out) };
    Ok(true)
}

/* ---- C-ABI Exports & Rust-internal Bridge Helpers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_preagg_hash(index: *mut c_void, out: *mut c_void) {
    pg_call(|| {
        let mut s = format!(" {}", preagg_index_granularity_rs(index));
        let opts = rel_options(index).cast::<CPdlPreaggIndexOptions>();
        if !opts.is_null() {
            let o = unsafe { &*opts };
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
                    unsafe { cstr_to_str(opt_str_at(opts.cast(), off)) }
                } else {
                    ""
                };
                use core::fmt::Write;
                let _ = write!(s, " {}:{val}", val.len());
            }
        }
        let cs = CString::new(s).unwrap_or_default();
        let mut a = SiftPdlArgs::default();
        a.i[0] = 20;
        a.p[0] = out;
        a.p[1] = cs.as_ptr().cast_mut().cast();
        leaf_a(5, &mut a)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_preagg_col_delta_bloom(spec: *const c_void) -> u64 {
    unsafe { (*spec.cast::<CPreaggIndexSpec>()).att_bloom }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_index_granularity(index: *mut c_void) -> c_int {
    preagg_index_granularity_rs(index)
}

pub(crate) unsafe fn sift_host_preagg_verdict_cert_get(
    verdict: *const SiftJournalVerdict,
    snap: *mut c_void,
    current_out: *mut bool,
) -> bool {
    if verdict.is_null() {
        return false;
    }
    let v = unsafe { &*verdict };
    let mut so = [0u64; 4];
    qb(1, snap, so.as_mut_ptr().cast(), 0);
    if !v.certified_checked
        || v.certified_snap != snap
        || v.certified_completions != so[1]
        || v.certified_cid != (so[2] as u32)
    {
        return false;
    }
    unsafe { *current_out = v.certified_current };
    true
}

pub(crate) unsafe fn sift_host_preagg_verdict_cert_set(
    verdict: *mut SiftJournalVerdict,
    snap: *mut c_void,
    current: bool,
) {
    if verdict.is_null() {
        return;
    }
    let mut so = [0u64; 4];
    qb(1, snap, so.as_mut_ptr().cast(), 0);
    let v = unsafe { &mut *verdict };
    v.certified_checked = true;
    v.certified_current = current;
    v.certified_snap = snap;
    v.certified_completions = so[1];
    v.certified_cid = so[2] as u32;
}

pub(crate) unsafe fn sift_host_preagg_verdict_cert_info(
    verdict: *const SiftJournalVerdict,
    stamps_out: *mut SiftConnStamp,
) -> bool {
    if verdict.is_null() || !unsafe { (*verdict).lookup_certified } {
        return false;
    }
    unsafe {
        ptr::copy_nonoverlapping((*verdict).certified_lookup.as_ptr(), stamps_out, 2);
    }
    true
}

pub(crate) unsafe fn sift_preagg_verdict(index: *mut c_void) -> *mut SiftJournalVerdict {
    pg_call_val(|| {
        f2c_phase_visit(167);
        let opt = rel_options(index).cast::<CPdlPreaggIndexOptions>();
        if opt.is_null() || unsafe { (*opt).list_lookup == 0 } {
            return Ok(ptr::null_mut());
        }
        let cache = palloc_pg(size_of::<SiftJournalVerdict>(), true)?.cast::<SiftJournalVerdict>();
        let hc = call_b(
            2,
            &[
                c"sift lookup verdicts".as_ptr().cast_mut().cast(),
                qa(1, ptr::null(), ptr::null(), 12) as *mut c_void,
            ],
            &[
                size_of::<JournalKey>() as u64,
                size_of::<JournalEntry>() as u64,
            ],
            &[5, 0, 8],
        )?;
        unsafe { (*cache).entries = hc.p[2] };
        Ok(cache)
    })
}

pub(crate) unsafe fn sift_preagg_verdict_certify(
    verdict: *mut SiftJournalVerdict,
    certified: bool,
    stamps: *const SiftConnStamp,
) {
    if verdict.is_null() {
        return;
    }
    let v = unsafe { &mut *verdict };
    v.lookup_certified = certified;
    v.certified_checked = false;
    v.certified_current = false;
    if certified {
        unsafe { ptr::copy_nonoverlapping(stamps, v.certified_lookup.as_mut_ptr(), 2) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_stamps_current(
    verdict: *mut SiftJournalVerdict,
    lookup: *const SiftDerivedListPart,
    snap: *mut c_void,
) -> bool {
    pg_call_val(|| {
        let mut so = [0u64; 4];
        qb(1, snap, so.as_mut_ptr().cast(), 0);
        let mut key = unsafe { core::mem::zeroed::<JournalKey>() };
        key.snapshot = snap;
        key.completions = so[1];
        key.cid = so[2] as u32;
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const (*lookup).hdr).cast::<u8>(),
                key.stamps.as_mut_ptr(),
                STAMPS_PREFIX_LEN,
            );
        }
        let mut hs = SiftPdlArgs::default();
        hs.i[0] = 5;
        hs.i[1] = 1;
        hs.p[0] = unsafe { (*verdict).entries };
        hs.p[1] = (&raw mut key).cast();
        hs.i[2] = 1; // HASH_ENTER
        leaf_b(2, &mut hs)?;
        let entry = hs.p[2].cast::<JournalEntry>();
        if hs.u[0] == 0 {
            if qa(1, ptr::null(), ptr::null(), 10) == 0 {
                unsafe { crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush() };
            }
            let cur = unsafe { sift_derived_list_mvcc_ok(lookup, snap) };
            unsafe { (*entry).current = cur };
            if cur {
                unsafe { sift_derived_list_unlock(lookup) };
            }
        }
        Ok(unsafe { (*entry).current })
    })
}

pub(crate) unsafe fn sift_preagg_request_lookup(journal: *mut c_void) {
    pg_call(|| preagg_request_lookup_rs(journal));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_parse_raw(
    raw_expr: *const c_void,
    heap: *mut c_void,
    att_leaf: *const i16,
    schema: *const CColSchema,
    out: *mut SiftPreaggCondPredC,
) -> bool {
    pg_call_val(|| preagg_cond_parse_raw_rs(raw_expr, heap, att_leaf, schema, unsafe { &mut *out }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_parse_expr(
    quals: *const c_void,
    schema: *const CColSchema,
    first: *const c_int,
    phys_map: *const i16,
    out: *mut SiftPreaggCondPredC,
) -> bool {
    pg_call_val(|| {
        let ov = unsafe { &mut *out };
        *ov = unsafe { core::mem::zeroed::<SiftPreaggCondPredC>() };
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
        for i in 0..list_len(quals) {
            if !parse_cond_node(list_nth_ptr(quals, i), &ctx, ov)? {
                return Ok(false);
            }
        }
        if ov.nterms == 0 {
            return Ok(false);
        }
        unsafe { sift_preagg_cond_canonicalize(ov) };
        Ok(true)
    })
}

/* ---- Bridge helpers (formerly f2_preagg_pg_bridge.c) ---- */
