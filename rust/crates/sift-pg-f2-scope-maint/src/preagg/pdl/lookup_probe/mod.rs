use crate::f2::preagg::lookup::cache::{sift_rs_lookup_cache_key_insert, sift_rs_lookup_find_entry};
use crate::f2::preagg::lookup::orch::CDerivedListCache;
use crate::preagg::pdl::lookup::derived_str_intern_datum_rs;
use crate::preagg::pdl::lookup_ddl::{list_lookup_open_index_rs, prepared};
use crate::preagg::pdl::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
mod btree;
pub use crate::preagg::pdl::lookup_probe::btree::*;
pub(super) const DERIVED_LOOKUP_MAX_KEYS: usize = 8;
pub(super) use crate::f2::preagg::common::{DERIVED_DICT_BYTES, DERIVED_LOOKUP_HEAP_PAGES};
pub(super) use crate::f2::preagg::pdl::lookup::ExecFields;
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct LookupProbeKey {
    att: i16,
    dynamic: i8,
    _pad0: u8,
    subtype: u32,
    collation: u32,
    proc: u32,
}
const _: () = assert!(size_of::<LookupProbeKey>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct LookupProbeHdr {
    index: u32,
    mask: u32,
    nkeys: c_int,
    keys: [LookupProbeKey; DERIVED_LOOKUP_MAX_KEYS],
}
const _: () = assert!(size_of::<LookupProbeHdr>() == 140);
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct BtreeCand {
    idx: *mut sift_abi::HostRel,
    mask: u32,
    nprobe: c_int,
    score: c_int,
    dyn_k: [i8; DERIVED_LOOKUP_MAX_KEYS],
    sk: [[u64; 9]; DERIVED_LOOKUP_MAX_KEYS],
    const_len: [i16; DERIVED_LOOKUP_MAX_KEYS],
    const_byval: [bool; DERIVED_LOOKUP_MAX_KEYS],
}
impl Default for BtreeCand {
    fn default() -> Self {
        Self {
            idx: ptr::null_mut(),
            mask: 0,
            nprobe: 0,
            score: 0,
            dyn_k: [0; DERIVED_LOOKUP_MAX_KEYS],
            sk: [[0u64; 9]; DERIVED_LOOKUP_MAX_KEYS],
            const_len: [0; DERIVED_LOOKUP_MAX_KEYS],
            const_byval: [false; DERIVED_LOOKUP_MAX_KEYS],
        }
    }
}
#[repr(C)]
pub(super) struct BtreeFields {
    btree: *mut c_void,
    btree_mask: u32,
    nprobe: c_int,
}
pub(super) use crate::f2::preagg::pdl::lookup::cache_ptrs;
pub(super) fn func_is_builtin_internal(fid: u32) -> bool {
    sift_pdl_pg_builtin_internal(u64::from(fid)).map(|a| a != 0).unwrap_or(false)
}
pub(crate) fn walk_qual_needs_sec(node: Option<&sift_abi::PgNode>) -> bool {
    let Some(node) = node else { return false };
    let tag = sift_pdl_node_tag(node.as_ptr().cast());
    let ok = if matches!(tag, 1 | 2 | 5 | 6 | 7 | 8 | 9 | 10) {
        true
    } else if let Some((fid, _)) = extract_fid_args(node, tag) {
        func_is_builtin_internal(fid)
    } else {
        false
    };
    if !ok {
        return true;
    }
    sift_pdl_pg_expression_tree_walker(3, node.as_ptr().cast(), core::ptr::null_mut()).map(|a| a != 0).unwrap_or(true)
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) derived_qual_direct_rs(qual: Option<&sift_abi::PgList>) -> bool => { qual.is_none() || !walk_qual_needs_sec({ qual.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast::<sift_abi::PgNode>().as_ref() }) };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) lookup_qual_fits(c: &CDerivedListCache, slot: &sift_abi::HostSlot) -> Result<bool, SiftError> => { let r = { &*(&raw const c.r).cast::<CPdlListLookupResolved>() }; for att in { sift_pg_base::pg::ast::bms_iter(r.where_value_atts.cast()) } { let ga = sift_pdl_pg_slot_getattr(i64::from(att), slot.as_ptr().cast())?; if ga.1 == 0 { let sz = sift_pdl_pg_toast_raw_datum_size(ga.0)?; if (sz as usize) > DERIVED_DICT_BYTES { return Ok(false); } } } Ok(true) };
}
pub(super) fn lookup_qual_exec(ef: &ExecFields) -> Result<bool, SiftError> {
    if ef.qual.is_null() {
        return Ok(true);
    }
    let eq = sift_pdl_pg_get_per_tuple_expr_context(ef.estate.cast(), ef.slot.cast(), ef.qual.cast())?;
    Ok(eq != 0)
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) slot_col_matches(slot: &sift_abi::HostSlot, att: i16, expected: &[u8]) -> Result<bool, SiftError> => { let ga = sift_pdl_pg_slot_getattr(i64::from(att), slot.as_ptr().cast())?; if ga.1 != 0 { return Ok(false); } let sz = sift_pdl_pg_toast_raw_datum_size(ga.0)?; if (sz as usize).saturating_sub(4) != expected.len() { return Ok(false); } let dt = sift_pdl_pg_datum_get_text_pp(ga.0)?; let eq = expected.is_empty() || { sift_pg_base::guard::opt_slice(dt.1.cast::<u8>(), expected.len()) == expected }; if dt.3 != 0 { pfree_pg(dt.0)?; } Ok(eq) };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) lookup_add(c: &mut CDerivedListCache, slot: &sift_abi::HostSlot, e: &mut CPdlLookupEntry,) -> Result<(), SiftError> => { if e.found { e.invalid = true; return Ok(()); } e.found = true; { let r = &*(&raw const c.r).cast::<CPdlListLookupResolved>(); let n_out = (*(&raw const c.h).cast::<CPdlDerivedListHdr>()).n_out as usize; let scratch_cx = c.scratch_cx; for i in 0..n_out { let ga = sift_pdl_pg_slot_getattr(i64::from(r.out[i]), slot.as_ptr().cast())?; if ga.1 != 0 { continue; } e.out[i] = derived_str_intern_datum_rs(ptr::from_mut(c).cast(), ga.0, scratch_cx.as_ref(), 0)?; if e.out[i].is_null() { e.invalid = true; return Ok(()); } } } Ok(()) };
}
#[repr(C)]
pub(crate) struct ScanLookupArg {
    kind: i32,
    ok: bool,
    c: *mut CDerivedListCache,
    scan: *mut c_void,
}
pub(crate) fn owner_scan_lookup_cb(arg: &mut ScanLookupArg) {
    pg_call(|| unsafe {
        let c = arg.c;
        let ptrs = cache_ptrs(c.cast());
        let ef = &*ptrs[9].cast::<ExecFields>();
        let (r, slot) =
            (&*(&raw const (*c).r).cast::<CPdlListLookupResolved>(), &*ef.slot.cast::<sift_abi::HostSlot>());
        let atts = [r.lk_attr, r.key[0], r.key[1]];
        let nk = if r.key[1] != 0 { 3 } else { 2 };
        let mut skip = false;
        while !skip {
            let nx = sift_pdl_pg_table_scan_getnextslot(arg.scan, slot.as_ptr().cast())?;
            if nx == 0 {
                break;
            }
            mcxt_reset((*c).scratch_cx)?;
            let mut key = CPdlLookupKey::default();
            let mut nulls = [false; 3];
            let mut vals = [0u64; 3];
            for i in 0..nk {
                let ga = sift_pdl_pg_slot_getattr(i64::from(atts[i]), slot.as_ptr().cast())?;
                vals[i] = ga.0;
                nulls[i] = ga.1 != 0;
            }
            if nulls[0] || nulls[1] || nulls[2] {
                continue;
            }
            let mut need = (size_of::<CPdlLookupEntry>() + 7) & !7;
            for i in 0..nk {
                let sz = sift_pdl_pg_toast_raw_datum_size(vals[i])?;
                key.len[i] = (sz as u32).saturating_sub(4);
                need += (key.len[i] as usize) + 1;
            }
            if need > DERIVED_DICT_BYTES || !lookup_qual_fits(&*c, slot)? {
                skip = true;
                break;
            }
            if !lookup_qual_exec(ef)? {
                continue;
            }
            if sift_pdl_cache_room((*c).lookup_cx.cast(), need) == 0 {
                skip = true;
                break;
            }
            let mut texts = [ptr::null_mut(); 3];
            let mut copied = [false; 3];
            for i in 0..nk {
                let dt = sift_pdl_pg_datum_get_text_pp(vals[i])?;
                texts[i] = dt.0;
                key.p[i] = dt.1.cast();
                copied[i] = dt.3 != 0;
            }
            let e = sift_rs_lookup_find_entry(&*c, &*(&raw const key).cast());
            if !e.is_null() {
                (*e).invalid = true;
            } else {
                let mut value = CPdlLookupEntry::default();
                lookup_add(&mut *c, slot, &mut value)?;
                skip = value.invalid
                    || sift_rs_lookup_cache_key_insert(&*c, &*(&raw const key).cast(), &*(&raw const value).cast())
                        .is_null();
            }
            for i in 0..nk {
                if copied[i] {
                    pfree_pg(texts[i])?;
                }
            }
        }
        arg.ok = !skip;
        Ok(())
    });
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) run_in_owner_ctx(c: &mut CDerivedListCache, arg: *mut c_void) -> Result<(), SiftError> => { { let ptrs = cache_ptrs(ptr::from_mut(c).cast()); let ef = &*ptrs[9].cast::<ExecFields>(); if ef.qual_direct || ef.qual.is_null() { sift_rs_pdl_owner_cb(arg); return Ok(()); } let owner = core::ptr::read_unaligned(ptrs[10].cast::<u32>()); sift_pdl_pg_eval_qual(c.snap.cast(), arg, u64::from(owner)) } };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) derived_scan_lookup_rs(c: &mut CDerivedListCache) -> Result<bool, SiftError> => { { let c_ptr = ptr::from_mut(c); let r = &*(&raw const c.r).cast::<CPdlListLookupResolved>(); let ptrs = cache_ptrs(c_ptr.cast()); let ef = &*ptrs[9].cast::<ExecFields>(); let bs = sift_pdl_pg_table_beginscan(r.heap[1].cast(), c.snap.cast())?; let scan = bs; let scratch_cx = c.scratch_cx; let mut arg = ScanLookupArg { kind: 0, ok: false, c: c_ptr, scan }; let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch_cx); let res = run_in_owner_ctx(c, (&raw mut arg).cast()); let _ = sift_pdl_pg_exec_clear_tuple(ef.slot.cast()); let _ = sift_pdl_pg_table_endscan(scan); drop(_mcxt); sift_pg_base::kept::keep_err(mcxt_reset(scratch_cx)); res?; Ok(arg.ok) } };
}
pub(super) fn index_col_matches(
    arg: Option<&sift_abi::PgNode>,
    att: i16,
    expr: Option<&sift_abi::PgNode>,
) -> Result<bool, SiftError> {
    let a = strip_relabel_const(arg).cast_mut();
    if att > 0 {
        if a.is_null() || sift_pdl_node_tag(a.cast()) != 1 {
            return Ok(false);
        }
        let mut vo = [0u64; 4];
        sift_pdl_var(a.cast(), vo.as_mut_ptr().cast());
        return Ok(vo[0] == 1 && vo[1] == 0 && (vo[2] as i16) == att);
    }
    if expr.is_none() {
        return Ok(false);
    }
    let eq1 = sift_pdl_pg_equal(
        arg.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
        expr.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
    )?;
    if eq1 != 0 {
        return Ok(true);
    }
    let se = strip_relabel_const(expr).cast_mut();
    let eq2 = sift_pdl_pg_equal(a.cast(), se.cast())?;
    Ok(eq2 != 0)
}
pub(super) fn match_const_scankey(
    idx: &sift_abi::HostRel,
    col: usize,
    att: i16,
    expr: Option<&sift_abi::PgNode>,
    qual: Option<&sift_abi::PgList>,
    sk: *mut u8,
    clen: &mut i16,
    cbyval: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let (opfamily, opcintype, coll) = {
            (
                *(sift_pdl_opfamily(idx.as_ptr().cast())).add(col),
                *(sift_pdl_opcintype(idx.as_ptr().cast())).add(col),
                *(sift_pdl_indcollation(idx.as_ptr().cast())).add(col),
            )
        };
        for clause in {
            sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(
                qual.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            )
        } {
            let tag = sift_pdl_node_tag(clause.cast());
            if tag == 12 {
                let mut oo = [0u64; 4];
                sift_pdl_operator(clause.cast(), oo.as_mut_ptr());
                let args = oo[3] as *mut u8;
                if list_len(args.cast()) != 2 {
                    continue;
                }
                let lhs = list_nth_ptr(args.cast(), 0);
                let rhs = list_nth_ptr(args.cast(), 1);
                let mut con = ptr::null_mut();
                let mut use_op = 0u32;
                if index_col_matches({ lhs.cast::<sift_abi::PgNode>().as_ref() }, att, expr)?
                    && sift_pdl_node_tag(rhs.cast()) == 2
                {
                    con = rhs;
                    use_op = oo[0] as u32;
                } else if index_col_matches({ rhs.cast::<sift_abi::PgNode>().as_ref() }, att, expr)?
                    && sift_pdl_node_tag(lhs.cast()) == 2
                {
                    con = lhs;
                    use_op = sift_pg_base::pg::guarded::get_commutator(oo[0] as u32)?;
                }
                if con.is_null() || use_op == 0 {
                    continue;
                }
                let mut co = [0u64; 5];
                sift_pdl_constant(con.cast(), co.as_mut_ptr());
                if co[1] != 0 {
                    continue;
                }
                let st = sift_pdl_pg_get_op_opfamily_strategy(u64::from(use_op), u64::from(opfamily))?;
                if (st as i64) != PDL_BTEQUAL_STRAT {
                    continue;
                }
                if coll != 0 {
                    let det = sift_pdl_pg_get_collation_isdeterministic(u64::from(coll))?;
                    if oo[2] as u32 != coll || det == 0 {
                        continue;
                    }
                }
                let it = sift_pdl_pg_op_input_types(u64::from(use_op))?;
                let (ltype, rtype) = (it.0 as u32, it.1 as u32);
                if ltype != opcintype {
                    continue;
                }
                let opf = sift_pdl_pg_get_opfamily_proc(
                    PDL_BTORDER_PROC,
                    u64::from(opfamily),
                    u64::from(opcintype),
                    u64::from(rtype),
                )?;
                if opf == 0 {
                    continue;
                }
                let pc = sift_pg_base::pg::guarded::get_opcode(use_op)?;
                if pc == 0 {
                    continue;
                }
                sift_pdl_pg_scan_key_entry_initialize(
                    0,
                    (col + 1) as i64,
                    sk.cast(),
                    u64::from(rtype),
                    u64::from(coll),
                    u64::from(pc),
                    co[2],
                )?;
                *clen = co[3] as i16;
                *cbyval = co[4] != 0;
                return Ok(true);
            } else if opcintype == PDL_BOOLOID {
                let nc = sift_pdl_pg_is_notclause(clause.cast());
                let neg = nc != 0;
                if tag == 1 || neg {
                    let inner = if neg {
                        let na = sift_pdl_pg_get_notclausearg(clause.cast());
                        na as *mut u8
                    } else {
                        clause.cast()
                    };
                    if !index_col_matches({ inner.cast::<sift_abi::PgNode>().as_ref() }, att, expr)? {
                        continue;
                    }
                    let om = sift_pdl_pg_get_opfamily_member(
                        PDL_BTEQUAL_STRAT,
                        u64::from(opfamily),
                        u64::from(PDL_BOOLOID),
                        u64::from(PDL_BOOLOID),
                    )?;
                    if om == 0 {
                        continue;
                    }
                    let pc = sift_pg_base::pg::guarded::get_opcode(om as u32)?;
                    if pc == 0 {
                        continue;
                    }
                    sift_pdl_pg_scan_key_entry_initialize(
                        0,
                        (col + 1) as i64,
                        sk.cast(),
                        u64::from(PDL_BOOLOID),
                        0,
                        u64::from(pc),
                        u64::from(!neg),
                    )?;
                    *clen = 1;
                    *cbyval = true;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
