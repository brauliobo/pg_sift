//! Pure-Rust port of `src/host_pg/f2_lookup_pg_probe.c`:
//! btree/heap lookup scan, ScanKey matching, ExecQual, and SecurityContext probing.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use super::lookup_core::derived_str_intern_datum_rs;
use super::lookup_ddl::{list_lookup_open_index_rs, list_lookup_prepare_error_rs};
use super::*;
use crate::f2c_preagg_derived_ffi::lookup_cache_rs::{
    sift_rs_lookup_cache_key_insert, sift_rs_lookup_find_entry,
};
use crate::f2c_preagg_derived_ffi::lookup_host_rs::CDerivedListCache;

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;

pub(super) const DERIVED_LOOKUP_MAX_KEYS: usize = 8;
pub(super) const DERIVED_LOOKUP_HEAP_PAGES: u32 = 1024;
pub(super) const DERIVED_DICT_BYTES: usize = 32 << 20;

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
pub(super) const _: () = assert!(size_of::<LookupProbeKey>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct LookupProbeHdr {
    index: u32,
    mask: u32,
    nkeys: c_int,
    keys: [LookupProbeKey; DERIVED_LOOKUP_MAX_KEYS],
}
pub(super) const _: () = assert!(size_of::<LookupProbeHdr>() == 140);

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct BtreeCand {
    idx: *mut c_void,
    mask: u32,
    nprobe: c_int,
    score: c_int,
    dyn_k: [i8; DERIVED_LOOKUP_MAX_KEYS],
    sk: [[u8; 72]; DERIVED_LOOKUP_MAX_KEYS],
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
            sk: [[0u8; 72]; DERIVED_LOOKUP_MAX_KEYS],
            const_len: [0; DERIVED_LOOKUP_MAX_KEYS],
            const_byval: [false; DERIVED_LOOKUP_MAX_KEYS],
        }
    }
}

#[repr(C)]
pub(super) struct ExecFields {
    estate: *mut c_void,
    qual: *mut c_void,
    slot: *mut c_void,
    qual_direct: bool,
}

#[repr(C)]
pub(super) struct BtreeFields {
    btree: *mut c_void,
    btree_mask: u32,
    nprobe: c_int,
}

pub(super) fn cache_ptrs(c: *const c_void) -> [*mut c_void; 11] {
    let mut out: [*mut c_void; 11] = [ptr::null_mut(); 11];
    qb(1, c, out.as_mut_ptr().cast(), 11);
    out
}

pub(super) fn func_is_builtin_internal(fid: u32) -> bool {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 5;
    a.i[1] = 18;
    a.u[0] = u64::from(fid);
    leaf_b(1, &mut a).map(|()| a.u[0] != 0).unwrap_or(false)
}

pub(crate) fn walk_qual_needs_sec(node: *mut c_void, _arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    let tag = qb(0, node, ptr::null(), 0);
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
    call_b(1, &[node], &[], &[2, 3])
        .map(|a| a.u[0] != 0)
        .unwrap_or(true)
}

pub(crate) fn derived_qual_direct_rs(qual: *mut c_void) -> bool {
    qual.is_null() || !walk_qual_needs_sec(qual, ptr::null_mut())
}

pub(super) fn lookup_qual_fits(
    c: *const CDerivedListCache,
    slot: *mut c_void,
) -> Result<bool, SiftError> {
    let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
    let mut att = -1;
    loop {
        att = bms_next(r.where_value_atts, att);
        if att < 0 {
            break;
        }
        let ga = call_b(2, &[slot], &[], &[3, 6, i64::from(att)])?;
        if ga.u[1] == 0 {
            let sz = call_b(2, &[], &[ga.u[0]], &[3, 7])?;
            if (sz.u[0] as usize) > DERIVED_DICT_BYTES {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn lookup_qual_exec(ef: &ExecFields) -> Result<bool, SiftError> {
    if ef.qual.is_null() {
        return Ok(true);
    }
    let eq = call_b(2, &[ef.estate, ef.slot, ef.qual], &[], &[6, 2])?;
    Ok(eq.u[0] != 0)
}

pub(super) fn slot_col_matches(
    slot: *mut c_void,
    att: i16,
    p: *const c_char,
    len: u32,
) -> Result<bool, SiftError> {
    let ga = call_b(2, &[slot], &[], &[3, 6, i64::from(att)])?;
    if ga.u[1] != 0 {
        return Ok(false);
    }
    let sz = call_b(2, &[], &[ga.u[0]], &[3, 7])?;
    if (sz.u[0] as u32).saturating_sub(4) != len {
        return Ok(false);
    }
    let dt = call_b(2, &[], &[ga.u[0]], &[3, 8])?;
    let eq = len == 0
        || unsafe {
            core::slice::from_raw_parts(dt.p[1].cast::<u8>(), len as usize)
                == core::slice::from_raw_parts(p.cast::<u8>(), len as usize)
        };
    if dt.u[2] != 0 {
        pfree_pg(dt.p[0])?;
    }
    Ok(eq)
}

pub(super) fn lookup_add(
    c: *mut CDerivedListCache,
    slot: *mut c_void,
    e: &mut CPdlLookupEntry,
) -> Result<(), SiftError> {
    if e.found {
        e.invalid = true;
        return Ok(());
    }
    e.found = true;
    let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
    let n_out = unsafe { (*(&raw const (*c).h).cast::<CPdlDerivedListHdr>()).n_out } as usize;
    for i in 0..n_out {
        let ga = call_b(2, &[slot], &[], &[3, 6, i64::from(r.out[i])])?;
        if ga.u[1] != 0 {
            continue;
        }
        e.out[i] = derived_str_intern_datum_rs(c.cast(), ga.u[0], unsafe { (*c).scratch_cx }, 0)?;
        if e.out[i].is_null() {
            e.invalid = true;
            return Ok(());
        }
    }
    Ok(())
}

#[repr(C)]
pub(super) struct ScanLookupArg {
    kind: i32,
    ok: bool,
    c: *mut CDerivedListCache,
    scan: *mut c_void,
}

pub(crate) fn owner_scan_lookup_cb(raw: *mut c_void) {
    pg_call(|| {
        let arg = unsafe { &mut *raw.cast::<ScanLookupArg>() };
        let c = arg.c;
        let ptrs = cache_ptrs(c.cast());
        let ef = unsafe { &*ptrs[9].cast::<ExecFields>() };
        let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
        let atts = [r.lk_attr, r.key[0], r.key[1]];
        let nk = if r.key[1] != 0 { 3 } else { 2 };
        let mut skip = false;
        while !skip {
            let nx = call_b(2, &[arg.scan, ef.slot], &[], &[3, 1])?;
            if nx.u[0] == 0 {
                break;
            }
            mcxt_reset(unsafe { (*c).scratch_cx })?;
            let mut key = CPdlLookupKey::default();
            let mut nulls = [false; 3];
            let mut vals = [0u64; 3];
            for i in 0..nk {
                let ga = call_b(2, &[ef.slot], &[], &[3, 6, i64::from(atts[i])])?;
                vals[i] = ga.u[0];
                nulls[i] = ga.u[1] != 0;
            }
            if nulls[0] || nulls[1] || nulls[2] {
                continue;
            }
            let mut need = (size_of::<CPdlLookupEntry>() + 7) & !7;
            for i in 0..nk {
                let sz = call_b(2, &[], &[vals[i]], &[3, 7])?;
                key.len[i] = (sz.u[0] as u32).saturating_sub(4);
                need += (key.len[i] as usize) + 1;
            }
            if need > DERIVED_DICT_BYTES || !lookup_qual_fits(c, ef.slot)? {
                skip = true;
                break;
            }
            if !lookup_qual_exec(ef)? {
                continue;
            }
            if qb(1, unsafe { (*c).lookup_cx }, need as *const c_void, 6) == 0 {
                skip = true;
                break;
            }
            let mut texts = [ptr::null_mut(); 3];
            let mut copied = [false; 3];
            for i in 0..nk {
                let dt = call_b(2, &[], &[vals[i]], &[3, 8])?;
                texts[i] = dt.p[0];
                key.p[i] = dt.p[1].cast();
                copied[i] = dt.u[2] != 0;
            }
            let e = unsafe { sift_rs_lookup_find_entry(c.cast(), (&raw const key).cast()) };
            if !e.is_null() {
                unsafe { (*e).invalid = true };
            } else {
                let mut value = CPdlLookupEntry::default();
                lookup_add(c, ef.slot, &mut value)?;
                skip = value.invalid
                    || unsafe {
                        sift_rs_lookup_cache_key_insert(
                            c.cast(),
                            (&raw const key).cast(),
                            (&raw const value).cast(),
                        )
                    }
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

pub(super) fn run_in_owner_ctx(
    c: *mut CDerivedListCache,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let ptrs = cache_ptrs(c.cast());
    let ef = unsafe { &*ptrs[9].cast::<ExecFields>() };
    if ef.qual_direct || ef.qual.is_null() {
        unsafe { sift_rs_pdl_owner_cb(arg) };
        return Ok(());
    }
    let owner = unsafe { *ptrs[10].cast::<u32>() };
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 5;
    a.u[0] = u64::from(owner);
    a.p[0] = unsafe { (*c).snap };
    a.p[1] = arg;
    leaf_b(2, &mut a)
}

pub(crate) fn derived_scan_lookup_rs(c: *mut CDerivedListCache) -> Result<bool, SiftError> {
    let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
    let ptrs = cache_ptrs(c.cast());
    let ef = unsafe { &*ptrs[9].cast::<ExecFields>() };
    let bs = call_b(2, &[r.heap[1], unsafe { (*c).snap }], &[], &[3, 0])?;
    let scan = bs.u[0] as *mut c_void;
    let mut arg = ScanLookupArg {
        kind: 0,
        ok: false,
        c,
        scan,
    };
    let old = mcxt_switch(unsafe { (*c).scratch_cx })?;
    let res = run_in_owner_ctx(c, (&raw mut arg).cast());
    let _ = call_b(2, &[ef.slot], &[], &[3, 5]);
    let _ = call_b(2, &[scan], &[], &[3, 2]);
    let _ = mcxt_switch(old);
    let _ = mcxt_reset(unsafe { (*c).scratch_cx });
    res?;
    Ok(arg.ok)
}

pub(super) fn strip_relabel(n: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = call_b(1, &[n], &[], &[3, 12])?;
    Ok(a.u[0] as *mut c_void)
}

pub(super) fn index_col_matches(
    arg: *mut c_void,
    att: i16,
    expr: *mut c_void,
) -> Result<bool, SiftError> {
    let a = strip_relabel(arg)?;
    if att > 0 {
        if a.is_null() || qb(0, a, ptr::null(), 0) != 1 {
            return Ok(false);
        }
        let mut vo = [0u64; 4];
        qb(0, a, vo.as_mut_ptr().cast(), 1);
        return Ok(vo[0] == 1 && vo[1] == 0 && (vo[2] as i16) == att);
    }
    if expr.is_null() {
        return Ok(false);
    }
    let eq1 = call_b(1, &[arg, expr], &[], &[3, 11])?;
    if eq1.u[0] != 0 {
        return Ok(true);
    }
    let se = strip_relabel(expr)?;
    let eq2 = call_b(1, &[a, se], &[], &[3, 11])?;
    Ok(eq2.u[0] != 0)
}

pub(super) fn match_const_scankey(
    idx: *mut c_void,
    col: usize,
    att: i16,
    expr: *mut c_void,
    qual: *mut c_void,
    sk: *mut u8,
    clen: &mut i16,
    cbyval: &mut bool,
) -> Result<bool, SiftError> {
    let opfamily = unsafe { *(qa(0, idx, ptr::null(), 19) as *const u32).add(col) };
    let opcintype = unsafe { *(qa(0, idx, ptr::null(), 20) as *const u32).add(col) };
    let coll = unsafe { *(qa(0, idx, ptr::null(), 18) as *const u32).add(col) };
    for ci in 0..list_len(qual) {
        let clause = list_nth_ptr(qual, ci);
        let tag = qb(0, clause, ptr::null(), 0);
        if tag == 12 {
            let mut oo = [0u64; 4];
            qb(0, clause, oo.as_mut_ptr().cast(), 9);
            let args = oo[3] as *mut c_void;
            if list_len(args) != 2 {
                continue;
            }
            let lhs = list_nth_ptr(args, 0);
            let rhs = list_nth_ptr(args, 1);
            let mut con = ptr::null_mut();
            let mut use_op = 0u32;
            if index_col_matches(lhs, att, expr)? && qb(0, rhs, ptr::null(), 0) == 2 {
                con = rhs;
                use_op = oo[0] as u32;
            } else if index_col_matches(rhs, att, expr)? && qb(0, lhs, ptr::null(), 0) == 2 {
                con = lhs;
                let cm = call_b(1, &[], &[oo[0]], &[5, 11])?;
                use_op = cm.u[0] as u32;
            }
            if con.is_null() || use_op == 0 {
                continue;
            }
            let mut co = [0u64; 5];
            qb(0, con, co.as_mut_ptr().cast(), 2);
            if co[1] != 0 {
                continue;
            }
            let st = call_b(1, &[], &[u64::from(use_op), u64::from(opfamily)], &[5, 12])?;
            if (st.u[0] as i64) != PDL_BTEQUAL_STRAT {
                continue;
            }
            if coll != 0 {
                let det = call_b(1, &[], &[u64::from(coll)], &[5, 6])?;
                if oo[2] as u32 != coll || det.u[0] == 0 {
                    continue;
                }
            }
            let it = call_b(1, &[], &[u64::from(use_op)], &[5, 13])?;
            let (ltype, rtype) = (it.u[1] as u32, it.u[2] as u32);
            if ltype != opcintype {
                continue;
            }
            let opf = call_b(
                1,
                &[],
                &[u64::from(opfamily), u64::from(opcintype), u64::from(rtype)],
                &[5, 14, PDL_BTORDER_PROC],
            )?;
            if opf.u[0] == 0 {
                continue;
            }
            let pc = call_b(1, &[], &[u64::from(use_op)], &[5, 10])?;
            if pc.u[0] == 0 {
                continue;
            }
            let ski = call_b(
                2,
                &[sk.cast()],
                &[u64::from(rtype), u64::from(coll), pc.u[0], co[2]],
                &[4, 7, 0, (col + 1) as i64],
            )?;
            *clen = co[3] as i16;
            *cbyval = co[4] != 0;
            return Ok(true);
        } else if opcintype == PDL_BOOLOID {
            let nc = call_b(1, &[clause], &[], &[3, 14])?;
            let neg = nc.u[0] != 0;
            if tag == 1 || neg {
                let inner = if neg {
                    let na = call_b(1, &[clause], &[], &[3, 15])?;
                    na.u[0] as *mut c_void
                } else {
                    clause
                };
                if !index_col_matches(inner, att, expr)? {
                    continue;
                }
                let om = call_b(
                    1,
                    &[],
                    &[
                        u64::from(opfamily),
                        u64::from(PDL_BOOLOID),
                        u64::from(PDL_BOOLOID),
                    ],
                    &[5, 9, PDL_BTEQUAL_STRAT],
                )?;
                if om.u[0] == 0 {
                    continue;
                }
                let pc = call_b(1, &[], &[om.u[0]], &[5, 10])?;
                if pc.u[0] == 0 {
                    continue;
                }
                let ski = call_b(
                    2,
                    &[sk.cast()],
                    &[u64::from(PDL_BOOLOID), 0, pc.u[0], u64::from(!neg)],
                    &[4, 7, 0, (col + 1) as i64],
                )?;
                *clen = 1;
                *cbyval = true;
                return Ok(true);
            }
        }
    }
    Ok(false)
}
