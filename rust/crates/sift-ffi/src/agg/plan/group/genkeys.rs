//! `SiftAggGenKeys` generic key interning cutover (`src/agg/datum.h`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::agg_root::{genkeys_presize_target, genkeys_raw_probe_step};
use sift_agg_vexpr::datum_ops::{agg_type_is_generic, next_dict_epoch};
use sift_host::SiftError;
use sift_ht::hash::hash_bytes;
use sift_plan_ir::rawkey::RawKeysCore;

use crate::agg::plan::group::generic_keys::{
    sift_genkey_bytes, sift_genkey_code_hash, sift_genkey_datum, sift_genkey_presize,
};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
use crate::agg1_exec_ffi::CSiftHugeBytes;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::{sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch};

use crate::agg::plan::node::datum::{
    CSiftBatchIter, datum_numeric_nan_res, native_datum_res, toast_raw_size, vec_cell_size,
    vec_nan_at,
};
use crate::agg::plan::node::{
    CoreAArgs, INT8OID, OwnedSlot, SAGG_C_TEXT, SIFT_AGG_MAX_KEYS, SIFT_AGG_SCALE_DATUM,
    SIFT_VEC_ALIGN, SIFT_VEC_LEN, SIFT_VEC_PAD, SIFT_VEC_WORDS, SVD_EXTRACT, SVEC_DATUM,
    SVEC_DICT32, SVEC_I64, SVEC_NUM256, SVEC_STRVIEW, agg_class, base_type, ca_op, own_in_cx,
    owned_drop, pg_free, pg_mcxt_create, rs_out, rs_void, text_bytes_equal,
};
use crate::agg::plan::spill::ht_pg::{
    genkey_equal_res, genkey_find_res, genkey_free_res, genkey_intern_res, genkey_new_res,
    genkey_reset_res, genkey_value_hash_res,
};

/* ---- SiftAggGenKeys (opaque to C) ---- */

const N_VEC_TYPES: usize = (SVEC_NUM256 as usize) + 1;

pub struct RsAggGenKeys {
    spec: CSiftAggSpec,
    key_cols: [CSiftAggCol; SIFT_AGG_MAX_KEYS],
    scratch: *mut c_void,
    owned: *mut OwnedSlot,
    nkeys: usize,
    agen: [*mut c_void; SIFT_AGG_MAX_KEYS],
    raw: [[Option<RawKeysCore>; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_scale: [[i32; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_probes: [[u16; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_misses: [[u16; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_bypass: [[bool; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_presize: u32,
    nan_code: [u32; SIFT_AGG_MAX_KEYS],
    dict_cap: u32,
    epoch: u32,
    dict_seen: Vec<u32>,
    dict_code: Vec<u32>,
    typid: [u32; SIFT_AGG_MAX_KEYS],
    scale: [i32; SIFT_AGG_MAX_KEYS],
    typlen: [i16; SIFT_AGG_MAX_KEYS],
    typbyval: [bool; SIFT_AGG_MAX_KEYS],
    codes: [*mut i64; SIFT_AGG_MAX_KEYS],
    valid: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_MAX_KEYS],
    vec: [CSiftVec; SIFT_AGG_MAX_KEYS],
    out: [*const CSiftVec; SIFT_AGG_MAX_KEYS],
}

impl core::fmt::Debug for RsAggGenKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsAggGenKeys")
            .field("nkeys", &self.nkeys)
            .finish()
    }
}

unsafe extern "C" fn drop_rs_genkeys(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `Box::into_raw` in `genkeys_new_res`.
        drop(unsafe { Box::from_raw(p.cast::<RsAggGenKeys>()) });
    }
}

#[inline]
unsafe fn key_datum_image(
    g: &RsAggGenKeys,
    k: usize,
    d_ptr: *const usize,
) -> Option<(*const u8, u32)> {
    if g.typbyval[k] {
        return Some((d_ptr.cast::<u8>(), size_of::<usize>() as u32));
    }
    // SAFETY: caller guarantees `d_ptr` points to a readable Datum.
    let p = (unsafe { *d_ptr }) as *const u8;
    if g.typlen[k] > 0 {
        return Some((p, g.typlen[k] as u32));
    }
    if g.typlen[k] == -2 {
        // SAFETY: `typlen == -2` denotes a C string.
        let len = unsafe { CStr::from_ptr(p.cast::<c_char>()) }
            .to_bytes()
            .len();
        return Some((p, len as u32));
    }
    // Little-endian PG varlena header check (matches VARATT_IS_EXTENDED / VARATT_IS_SHORT).
    // SAFETY: `p` points to a PG varlena header byte.
    let b0 = unsafe { *p };
    let is_1b = (b0 & 0x01) != 0;
    let is_1b_e = b0 == 0x01;
    let is_4b_c = (b0 & 0x03) == 0x02;
    if is_1b_e || is_4b_c {
        return None;
    }
    if is_1b {
        let sz = usize::from(b0 >> 1);
        // SAFETY: short varlena payload starts at `p + 1`.
        return Some((unsafe { p.add(1) }, (sz - 1) as u32));
    }
    // 4-byte uncompressed varlena.
    // SAFETY: 4-byte varlena header is a `u32` at `p`.
    let hdr = unsafe { ptr::read_unaligned(p.cast::<u32>()) };
    let sz = (hdr >> 2) as usize;
    // SAFETY: 4-byte varlena payload starts at `p + 4`.
    Some((unsafe { p.add(4) }, (sz - 4) as u32))
}

#[inline]
unsafe fn key_raw_bytes(
    g: &RsAggGenKeys,
    k: usize,
    v: &CSiftVec,
    r: u16,
) -> Option<(*const u8, u32)> {
    let idx = usize::from(r);
    if v.r#type == SVEC_DATUM {
        // SAFETY: `v.data` holds `usize` Datums.
        return unsafe { key_datum_image(g, k, v.data.cast::<usize>().add(idx)) };
    }
    if v.r#type == SVEC_STRVIEW {
        // SAFETY: `v.data` holds `CSiftStrView`.
        let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(idx) };
        let bs = unsafe { sv.as_bytes() };
        return Some((bs.as_ptr(), bs.len() as u32));
    }
    if v.r#type == SVEC_DICT32 {
        // SAFETY: `v.dict` is a valid `CSiftGranuleDict`.
        let d = unsafe { &*v.dict.cast::<CSiftGranuleDict>() };
        let c = unsafe { *v.data.cast::<u32>().add(idx) } as usize;
        let o0 = unsafe { *d.off.add(c) };
        let o1 = unsafe { *d.off.add(c + 1) };
        return Some((unsafe { d.bytes.cast::<u8>().add(o0 as usize) }, o1 - o0));
    }
    let sz = vec_cell_size(v.r#type);
    // SAFETY: `v.data` holds elements of size `sz`.
    Some((unsafe { v.data.cast::<u8>().add(idx * (sz as usize)) }, sz))
}

fn key_native_code(
    g: &mut RsAggGenKeys,
    k: usize,
    v: &CSiftVec,
    r: u16,
    insert: bool,
) -> Result<u32, SiftError> {
    let scale = if g.scale[k] == i32::from(SIFT_AGG_SCALE_DATUM) {
        i32::from(v.scale)
    } else {
        g.scale[k]
    };
    let vt = v.r#type as usize;
    // SAFETY: `v` covers row `r`.
    let Some((raw_p, raw_len)) = (unsafe { key_raw_bytes(g, k, v, r) }) else {
        // SAFETY: `v.data` holds `usize` Datums when `key_raw_bytes` returns `None`.
        let d = unsafe { *v.data.cast::<usize>().add(usize::from(r)) };
        return if insert {
            genkey_intern_res(g.agen[k], d)
        } else {
            genkey_find_res(g.agen[k], d)
        };
    };
    if !insert {
        let d = native_datum_res(v, r, g.typid[k], scale)?;
        return genkey_find_res(g.agen[k], d);
    }
    if g.raw_bypass[k][vt] && g.raw_scale[k][vt] == scale {
        let d = native_datum_res(v, r, g.typid[k], scale)?;
        return genkey_intern_res(g.agen[k], d);
    }
    if g.raw[k][vt].is_none() {
        let mut core = RawKeysCore::new();
        if g.raw_presize > 0 {
            core.presize(g.raw_presize);
        }
        g.raw[k][vt] = Some(core);
        g.raw_probes[k][vt] = 0;
        g.raw_misses[k][vt] = 0;
    } else if g.raw_scale[k][vt] != scale {
        if let Some(rk) = g.raw[k][vt].as_mut() {
            rk.reset();
        }
        g.raw_probes[k][vt] = 0;
        g.raw_misses[k][vt] = 0;
    }
    g.raw_bypass[k][vt] = false;
    g.raw_scale[k][vt] = scale;
    // SAFETY: `raw_p` is valid for `raw_len` bytes.
    let bytes = if raw_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(raw_p, raw_len as usize) }
    };
    let slot_code = {
        let rk = g.raw[k][vt].as_mut().unwrap();
        let entry = rk.code_mut(bytes, hash_bytes).map_err(|_| {
            SiftError::limit(
                "an aggregate key column has more distinct raw values than one interner holds",
                "",
            )
        })?;
        *entry
    };
    let was_miss = slot_code == 0;
    let code = if was_miss {
        let d = native_datum_res(v, r, g.typid[k], scale)?;
        let c = genkey_intern_res(g.agen[k], d)?;
        let rk = g.raw[k][vt].as_mut().unwrap();
        if let Ok(entry) = rk.code_mut(bytes, hash_bytes) {
            *entry = c;
        }
        c
    } else {
        slot_code
    };
    if genkeys_raw_probe_step(&mut g.raw_probes[k][vt], &mut g.raw_misses[k][vt], was_miss) {
        g.raw[k][vt] = None;
        g.raw_bypass[k][vt] = true;
    }
    Ok(code)
}

fn key_row_code(
    g: &mut RsAggGenKeys,
    k: usize,
    v: &CSiftVec,
    r: u16,
    insert: bool,
) -> Result<u32, SiftError> {
    // SAFETY: `v` covers row `r`.
    if unsafe { vec_nan_at(v, usize::from(r)) } {
        if insert && g.nan_code[k] == 0 {
            let nan = datum_numeric_nan_res()?;
            g.nan_code[k] = genkey_intern_res(g.agen[k], nan)?;
        }
        return Ok(g.nan_code[k]);
    }
    if v.r#type == SVEC_DICT32 {
        // SAFETY: `v.data` holds `u32` codes.
        let c = unsafe { *v.data.cast::<u32>().add(usize::from(r)) } as usize;
        if g.dict_seen[c] != g.epoch {
            g.dict_code[c] = key_native_code(g, k, v, r, insert)?;
            g.dict_seen[c] = g.epoch;
        }
        return Ok(g.dict_code[c]);
    }
    key_native_code(g, k, v, r, insert)
}

pub(crate) fn genkeys_new_res(
    cx: *mut c_void,
    spec_ptr: *const CSiftAggSpec,
    code_text: bool,
) -> Result<*mut RsAggGenKeys, SiftError> {
    // SAFETY: caller guarantees `spec_ptr` is valid.
    let spec = unsafe { &*spec_ptr };
    let nkeys = spec.nkeys.max(0) as usize;
    let mut g: Option<Box<RsAggGenKeys>> = None;
    for i in 0..nkeys {
        // SAFETY: `spec.key` covers `nkeys` entries.
        let col = unsafe { &*spec.key.add(i) };
        let b = base_type(col.typid)?;
        let text_by_coll = agg_class(b) == (SAGG_C_TEXT as i32)
            && col.collid != 0
            && !text_bytes_equal(col.collid)?;
        let is_gen = (agg_type_is_generic(b, agg_class(b)) || text_by_coll)
            && !(col.derive > 0 && spec.derive[(col.derive - 1) as usize].kind == SVD_EXTRACT);
        if !is_gen && !(code_text && agg_class(col.typid) == (SAGG_C_TEXT as i32)) {
            continue;
        }
        if g.is_none() {
            let scratch = pg_mcxt_create(0, cx, c"sift agg generic key values")?;
            let mut key_cols: [CSiftAggCol; SIFT_AGG_MAX_KEYS] = unsafe { core::mem::zeroed() };
            for j in 0..nkeys {
                // SAFETY: `spec.key` covers `nkeys`.
                key_cols[j] = unsafe { *spec.key.add(j) };
            }
            let empty_vec = CSiftVec {
                data: ptr::null_mut(),
                valid: ptr::null_mut(),
                sel: ptr::null_mut(),
                len: 0,
                all_valid: false,
                dense: false,
                r#type: SVEC_I64,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
            g = Some(Box::new(RsAggGenKeys {
                spec: *spec,
                key_cols,
                scratch,
                owned: ptr::null_mut(),
                nkeys,
                agen: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
                raw: core::array::from_fn(|_| core::array::from_fn(|_| None)),
                raw_scale: [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                raw_probes: [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                raw_misses: [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                raw_bypass: [[false; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                raw_presize: 0,
                nan_code: [0; SIFT_AGG_MAX_KEYS],
                dict_cap: 0,
                epoch: 0,
                dict_seen: Vec::new(),
                dict_code: Vec::new(),
                typid: [0; SIFT_AGG_MAX_KEYS],
                scale: [0; SIFT_AGG_MAX_KEYS],
                typlen: [0; SIFT_AGG_MAX_KEYS],
                typbyval: [false; SIFT_AGG_MAX_KEYS],
                codes: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
                valid: [[0; SIFT_VEC_WORDS]; SIFT_AGG_MAX_KEYS],
                vec: [empty_vec; SIFT_AGG_MAX_KEYS],
                out: [ptr::null(); SIFT_AGG_MAX_KEYS],
            }));
        }
        let gk = g.as_mut().unwrap();
        gk.typid[i] = b;
        gk.scale[i] = i32::from(col.scale);
        gk.agen[i] = genkey_new_res(cx, b, col.collid)?;
        let tc = crate::agg::plan::node::ca_call(7, b, 0, ptr::null_mut(), ptr::null_mut())?;
        gk.typlen[i] = tc.s[0] as i16;
        gk.typbyval[i] = tc.b[2];
        let mut ma = CoreAArgs::default();
        ma.w[0] = 1;
        ma.p[0] = cx;
        ma.u[0] = (SIFT_VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD) as u64;
        ma.u[1] = SIFT_VEC_ALIGN as u64;
        ca_op(6, &mut ma)?;
        gk.codes[i] = ma.p[1].cast::<i64>();
        gk.key_cols[i].typid = INT8OID;
        gk.key_cols[i].scale = 0;
        gk.key_cols[i].collid = 0;
    }
    let Some(gk) = g else {
        return Ok(ptr::null_mut());
    };
    let raw = Box::into_raw(gk);
    // SAFETY: `raw` is live and pinned on the heap; fix up `spec.key` to point at `key_cols`.
    unsafe { (*raw).spec.key = (*raw).key_cols.as_mut_ptr() };
    let owned = own_in_cx(cx, raw.cast(), drop_rs_genkeys)?;
    // SAFETY: `raw` is still live.
    unsafe { (*raw).owned = owned };
    Ok(raw)
}

/// Allocates `SiftAggGenKeys` when any group key is generic (`sift_agg_genkeys_new`).
///
/// # Safety
/// `cx` and `spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_new(
    cx: *mut c_void,
    spec: *const CSiftAggSpec,
    code_text: bool,
) -> *mut RsAggGenKeys {
    rs_out(|| genkeys_new_res(cx, spec, code_text))
}

/// Returns the rewritten `SiftAggSpec` (`sift_agg_genkeys_spec`).
///
/// # Safety
/// `g` must be a valid `SiftAggGenKeys` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_spec(g: *const RsAggGenKeys) -> *const CSiftAggSpec {
    // SAFETY: caller guarantees `g` is valid.
    unsafe { &raw const (*g).spec }
}

pub(crate) fn genkeys_presize_res(g_ptr: *mut RsAggGenKeys, est: u64, budget: u64) {
    if g_ptr.is_null() {
        return;
    }
    // SAFETY: caller guarantees `g_ptr` is valid.
    let g = unsafe { &mut *g_ptr };
    let mut ng = 0i32;
    for i in 0..g.nkeys {
        if !g.agen[i].is_null() {
            ng += 1;
        }
    }
    let target = genkeys_presize_target(est, budget, ng);
    if target == 0 {
        return;
    }
    g.raw_presize = target;
    for i in 0..g.nkeys {
        if !g.agen[i].is_null() {
            // SAFETY: `g.agen[i]` is a valid `SiftGenKey`.
            unsafe { sift_genkey_presize(g.agen[i], target) };
        }
    }
}

/// Presizes generic key interners (`sift_agg_genkeys_presize`).
///
/// # Safety
/// `g` must be null or a valid `SiftAggGenKeys` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_presize(g: *mut RsAggGenKeys, est: u64, budget: u64) {
    genkeys_presize_res(g, est, budget);
}

pub(crate) fn genkeys_apply_res(
    g_ptr: *mut RsAggGenKeys,
    bs_ptr: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    insert: bool,
) -> Result<*const *const CSiftVec, SiftError> {
    // SAFETY: caller guarantees valid `g_ptr`, `bs_ptr`, and `keyvec`.
    let (g, bs) = unsafe { (&mut *g_ptr, &*bs_ptr) };
    let nwords = usize::from(bs.n_raw).div_ceil(64);
    for i in 0..g.nkeys {
        // SAFETY: `keyvec` has `g.nkeys` entries.
        let kv_ptr = unsafe { *keyvec.add(i) };
        g.out[i] = kv_ptr;
        if g.agen[i].is_null() {
            continue;
        }
        // SAFETY: `kv_ptr` is a valid `CSiftVec`.
        let v = unsafe { &*kv_ptr };
        // SAFETY: switches into scratch context and restores before returning.
        let old = unsafe { sift_r3_mcxt_switch(g.scratch.cast::<HostMemCtx>()) };
        let res: Result<(), SiftError> = (|| {
            if v.r#type == SVEC_DICT32 {
                // SAFETY: `v.dict` is a valid `CSiftGranuleDict`.
                let dn = unsafe { (*v.dict.cast::<CSiftGranuleDict>()).n };
                if dn > g.dict_cap {
                    g.dict_cap = dn.max(g.dict_cap.saturating_mul(2));
                    g.dict_seen.resize(g.dict_cap as usize, 0);
                    g.dict_seen.fill(0);
                    g.dict_code.resize(g.dict_cap as usize, 0);
                    g.epoch = 0;
                }
                let (next_ep, zero) = next_dict_epoch(g.epoch);
                g.epoch = next_ep;
                if zero && g.dict_cap > 0 {
                    g.dict_seen.fill(0);
                }
            }
            g.valid[i].fill(0);
            for w in 0..nwords {
                let mut bits = bs.mask[w];
                while bits != 0 {
                    let r = (w * 64 + bits.trailing_zeros() as usize) as u16;
                    bits &= bits - 1;
                    // SAFETY: `v` covers row `r`.
                    if !unsafe { vec_nan_at(v, usize::from(r)) }
                        && !unsafe { v.valid_at(usize::from(r)) }
                    {
                        continue;
                    }
                    let code = key_row_code(g, i, v, r, insert)?;
                    // SAFETY: `g.codes[i]` covers `SIFT_VEC_LEN` entries.
                    unsafe { *g.codes[i].add(usize::from(r)) = i64::from(code) };
                    g.valid[i][usize::from(r) >> 6] |= 1u64 << (r & 63);
                }
            }
            Ok(())
        })();
        // SAFETY: restore caller context.
        unsafe { sift_r3_mcxt_switch(old) };
        res?;
        g.vec[i] = CSiftVec {
            data: g.codes[i].cast(),
            valid: g.valid[i].as_mut_ptr(),
            sel: ptr::null_mut(),
            len: bs.n_raw,
            all_valid: false,
            dense: true,
            r#type: SVEC_I64,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
        g.out[i] = &raw const g.vec[i];
    }
    // SAFETY: resets scratch context after batch.
    unsafe { sift_r3_mcxt_reset(g.scratch.cast::<HostMemCtx>()) };
    Ok(g.out.as_ptr())
}

/// Replaces generic key vectors with dense `int8` code vectors (`sift_agg_genkeys_apply`).
///
/// # Safety
/// `g`, `bs`, and `keyvec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_apply(
    g: *mut RsAggGenKeys,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    insert: bool,
) -> *const *const CSiftVec {
    rs_out(|| genkeys_apply_res(g, bs, keyvec, insert))
}

/// Computes value hash of row `r` of raw key vector `v` (`sift_agg_genkeys_vec_hash`).
///
/// # Safety
/// `g` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_vec_hash(
    g_ptr: *mut RsAggGenKeys,
    k: c_int,
    v_ptr: *const CSiftVec,
    r: u16,
) -> u32 {
    rs_out(|| {
        // SAFETY: caller guarantees `g_ptr` and `v_ptr` are valid.
        let (g, v) = unsafe { (&mut *g_ptr, &*v_ptr) };
        let ki = k as usize;
        let idx = usize::from(r);
        if unsafe { vec_nan_at(v, idx) } {
            if g.nan_code[ki] != 0 {
                // SAFETY: `g.agen[ki]` is valid.
                return Ok(unsafe { sift_genkey_code_hash(g.agen[ki], g.nan_code[ki]) });
            }
            // SAFETY: switches to scratch context, restores and resets after hash.
            let old = unsafe { sift_r3_mcxt_switch(g.scratch.cast::<HostMemCtx>()) };
            let res = datum_numeric_nan_res().and_then(|d| genkey_value_hash_res(g.agen[ki], d));
            unsafe {
                sift_r3_mcxt_switch(old);
                sift_r3_mcxt_reset(g.scratch.cast::<HostMemCtx>());
            }
            return res;
        }
        // SAFETY: `g.codes[ki]` covers row `idx`.
        let code = unsafe { *g.codes[ki].add(idx) };
        if code != 0 {
            // SAFETY: `g.agen[ki]` is valid.
            return Ok(unsafe { sift_genkey_code_hash(g.agen[ki], code as u32) });
        }
        let scale = if g.scale[ki] == i32::from(SIFT_AGG_SCALE_DATUM) {
            i32::from(v.scale)
        } else {
            g.scale[ki]
        };
        // SAFETY: switches to scratch context, restores and resets after hash.
        let old = unsafe { sift_r3_mcxt_switch(g.scratch.cast::<HostMemCtx>()) };
        let res = native_datum_res(v, r, g.typid[ki], scale)
            .and_then(|d| genkey_value_hash_res(g.agen[ki], d));
        unsafe {
            sift_r3_mcxt_switch(old);
            sift_r3_mcxt_reset(g.scratch.cast::<HostMemCtx>());
        }
        res
    })
}

/// Resolves interned code to Datum (`sift_agg_genkeys_datum`).
///
/// # Safety
/// `g` must be valid and `k` a generic key index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_datum(
    g: *const RsAggGenKeys,
    k: c_int,
    code: i64,
) -> usize {
    // SAFETY: caller guarantees `g` and `g.agen[k]` are valid.
    unsafe { sift_genkey_datum((*g).agen[k as usize], code as u32) }
}

/// Interns Datum `d` for generic key `k` (`sift_agg_genkeys_intern`).
///
/// # Safety
/// `g` must be valid and `k` a generic key index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_intern(g: *mut RsAggGenKeys, k: c_int, d: usize) -> i64 {
    rs_out(|| {
        // SAFETY: caller guarantees `g` and `g.agen[k]` are valid.
        let agen = unsafe { (*g).agen[k as usize] };
        Ok(i64::from(genkey_intern_res(agen, d)?))
    })
}

/// Replaces interned codes in `values` with their PG Datums (`sift_agg_genkeys_resolve`).
///
/// # Safety
/// `g`, `values`, and `isnull` must be valid for `g.nkeys` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_resolve(
    g_ptr: *const RsAggGenKeys,
    values: *mut usize,
    isnull: *const bool,
    want: u32,
) {
    // SAFETY: caller guarantees valid pointers for `nkeys` elements.
    let g = unsafe { &*g_ptr };
    for i in 0..g.nkeys {
        if !g.agen[i].is_null() && ((want >> i) & 1) != 0 && !unsafe { *isnull.add(i) } {
            let code = unsafe { *values.add(i) } as i64;
            unsafe { *values.add(i) = sift_genkey_datum(g.agen[i], code as u32) };
        }
    }
}

fn batch_iter_next(it: &mut CSiftBatchIter) -> Option<u32> {
    // SAFETY: `it.bs` is a valid `CSiftBatchSel`.
    let bs = unsafe { &*it.bs };
    if bs.has_sel {
        if it.i >= u32::from(bs.n_active) {
            return None;
        }
        let r = u32::from(bs.sel[it.i as usize]);
        it.i += 1;
        return Some(r);
    }
    if bs.all_active {
        if it.i >= u32::from(bs.n_raw) {
            return None;
        }
        let r = it.i;
        it.i += 1;
        return Some(r);
    }
    let nw = u32::from(bs.n_raw).div_ceil(64);
    while it.bits == 0 {
        it.word += 1;
        if it.word >= nw {
            return None;
        }
        it.bits = bs.mask[it.word as usize];
    }
    let r = it.word * 64 + it.bits.trailing_zeros();
    it.bits &= it.bits - 1;
    Some(r)
}

pub(crate) fn genkeys_slice_res(
    g_ptr: *const RsAggGenKeys,
    bs_ptr: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    cap: u64,
    it_ptr: *mut CSiftBatchIter,
    out_ptr: *mut CSiftBatchSel,
) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees valid pointers.
    let (g, bs, it, out) = unsafe { (&*g_ptr, &*bs_ptr, &mut *it_ptr, &mut *out_ptr) };
    out.mask.fill(0);
    out.n_raw = bs.n_raw;
    out.n_active = 0;
    out.all_active = false;
    out.has_sel = false;
    let mut bytes = 0u64;
    while out.n_active == 0 || bytes < cap {
        let saved = *it;
        let Some(r) = batch_iter_next(it) else {
            break;
        };
        let mut row_bytes = 0u64;
        for k in 0..g.nkeys {
            if g.agen[k].is_null() {
                continue;
            }
            // SAFETY: `keyvec[k]` is a valid `CSiftVec`.
            let v = unsafe { &**keyvec.add(k) };
            if !unsafe { v.valid_at(r as usize) } {
                continue;
            }
            let len = match unsafe { key_raw_bytes(g, k, v, r as u16) } {
                Some((_, l)) => u64::from(l),
                None => {
                    // SAFETY: `v.data` holds `usize` Datums.
                    let d = unsafe { *v.data.cast::<usize>().add(r as usize) };
                    toast_raw_size(d)? as u64
                }
            };
            row_bytes += 2 * len;
        }
        bytes += row_bytes;
        if out.n_active > 0 && bytes > cap {
            *it = saved;
            break;
        }
        out.mask[(r >> 6) as usize] |= 1u64 << (r & 63);
        out.n_active += 1;
    }
    Ok(out.n_active > 0)
}

/// Slices a batch into chunks whose generic keys fit in `cap` bytes (`sift_agg_genkeys_slice`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_slice(
    g: *const RsAggGenKeys,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    cap: u64,
    it: *mut CSiftBatchIter,
    out: *mut CSiftBatchSel,
) -> bool {
    rs_out(|| genkeys_slice_res(g, bs, keyvec, cap, it, out))
}

/// Returns resident bytes held by `SiftAggGenKeys` (`sift_agg_genkeys_bytes`).
///
/// # Safety
/// `g` must be a valid `SiftAggGenKeys` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_bytes(g_ptr: *const RsAggGenKeys) -> u64 {
    // SAFETY: caller guarantees `g_ptr` is valid.
    let g = unsafe { &*g_ptr };
    let mut bytes = 0u64;
    for i in 0..g.nkeys {
        if !g.agen[i].is_null() {
            // SAFETY: `g.agen[i]` is valid.
            bytes +=
                unsafe { sift_genkey_bytes(g.agen[i]) } + (SIFT_VEC_LEN * size_of::<i64>()) as u64;
        }
        for t in 0..N_VEC_TYPES {
            if let Some(rk) = g.raw[i][t].as_ref() {
                bytes += rk.memory_bytes();
            }
        }
    }
    bytes + u64::from(g.dict_cap) * 2 * (size_of::<u32>() as u64)
}

/// Returns whether key `k` is generic (`sift_agg_genkeys_is`).
///
/// # Safety
/// `g` must be valid and `k < g.nkeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_is(g: *const RsAggGenKeys, k: c_int) -> bool {
    // SAFETY: caller guarantees `g` is valid.
    unsafe { !(*g).agen[k as usize].is_null() }
}

/// Returns base type OID of generic key `k` (`sift_agg_genkeys_typid`).
///
/// # Safety
/// `g` must be valid and `k < g.nkeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_typid(g: *const RsAggGenKeys, k: c_int) -> u32 {
    // SAFETY: caller guarantees `g` is valid.
    unsafe { (*g).typid[k as usize] }
}

/// Returns value hash of interned code `code` for key `k` (`sift_agg_genkeys_hash`).
///
/// # Safety
/// `g` must be valid and `k` a generic key.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_hash(g: *const RsAggGenKeys, k: c_int, code: i64) -> u32 {
    // SAFETY: caller guarantees `g` and `g.agen[k]` are valid.
    unsafe { sift_genkey_code_hash((*g).agen[k as usize], code as u32) }
}

/// Serializes generic key `k` code into `out` (`sift_agg_genkeys_put`).
///
/// # Safety
/// `g` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_put(
    g_ptr: *const RsAggGenKeys,
    k: c_int,
    code: i64,
    out: *mut CSiftHugeBytes,
) {
    rs_void(|| {
        // SAFETY: caller guarantees valid `g_ptr` and `out`.
        let g = unsafe { &*g_ptr };
        let ki = k as usize;
        let d = unsafe { sift_genkey_datum(g.agen[ki], code as u32) };
        let mut a = CoreAArgs::default();
        a.w[0] = 0;
        a.p[0] = out.cast();
        a.u[0] = d as u64;
        a.b[0] = g.typbyval[ki];
        a.s[0] = i32::from(g.typlen[ki]);
        ca_op(5, &mut a)
    });
}

/// Deserializes and interns generic key `k` from `*p` (`sift_agg_genkeys_get`).
///
/// # Safety
/// `g` and `p` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_get(
    g_ptr: *mut RsAggGenKeys,
    k: c_int,
    p: *mut *const c_char,
) -> i64 {
    rs_out(|| {
        // SAFETY: caller guarantees valid `g_ptr` and `p`.
        let g = unsafe { &mut *g_ptr };
        let old = unsafe { sift_r3_mcxt_switch(g.scratch.cast::<HostMemCtx>()) };
        let res = (|| {
            let a = crate::agg::plan::node::ca_call(
                5,
                1,
                0,
                unsafe { *p }.cast_mut().cast(),
                ptr::null_mut(),
            )?;
            let code = genkey_intern_res(g.agen[k as usize], a.u[0] as usize)?;
            unsafe { *p = a.p[0].cast::<c_char>() };
            Ok(i64::from(code))
        })();
        unsafe {
            sift_r3_mcxt_switch(old);
            sift_r3_mcxt_reset(g.scratch.cast::<HostMemCtx>());
        }
        res
    })
}

/// Compares two serialized generic key values (`sift_agg_genkeys_equal`).
///
/// # Safety
/// `g`, `a_ptr`, and `b_ptr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_equal(
    g_ptr: *mut RsAggGenKeys,
    k: c_int,
    a_ptr: *mut *const c_char,
    b_ptr: *mut *const c_char,
) -> bool {
    rs_out(|| {
        // SAFETY: caller guarantees valid pointers.
        let g = unsafe { &mut *g_ptr };
        let old = unsafe { sift_r3_mcxt_switch(g.scratch.cast::<HostMemCtx>()) };
        let res = (|| {
            let read_key = |pp: *mut *const c_char| -> Result<usize, SiftError> {
                let r = crate::agg::plan::node::ca_call(
                    5,
                    1,
                    0,
                    unsafe { *pp }.cast_mut().cast(),
                    ptr::null_mut(),
                )?;
                unsafe { *pp = r.p[0].cast::<c_char>() };
                Ok(r.u[0] as usize)
            };
            let da = read_key(a_ptr)?;
            let db = read_key(b_ptr)?;
            genkey_equal_res(g.agen[k as usize], da, db)
        })();
        unsafe {
            sift_r3_mcxt_switch(old);
            sift_r3_mcxt_reset(g.scratch.cast::<HostMemCtx>());
        }
        res
    })
}

/// Empties all generic key interners (`sift_agg_genkeys_reset`).
///
/// # Safety
/// `g` must be a valid `SiftAggGenKeys` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_reset(g_ptr: *mut RsAggGenKeys) {
    // SAFETY: caller guarantees `g_ptr` is valid.
    let g = unsafe { &mut *g_ptr };
    g.raw_presize = 0;
    g.raw_probes = [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS];
    g.raw_misses = [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS];
    g.raw_bypass = [[false; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS];
    for i in 0..g.nkeys {
        if !g.agen[i].is_null() {
            genkey_reset_res(g.agen[i]);
            for t in 0..N_VEC_TYPES {
                if let Some(rk) = g.raw[i][t].as_mut() {
                    rk.reset();
                }
            }
            g.nan_code[i] = 0;
        }
    }
}

pub(crate) fn genkeys_free_res(g_ptr: *mut RsAggGenKeys) {
    if g_ptr.is_null() {
        return;
    }
    // SAFETY: caller guarantees `g_ptr` is live and not double-freed.
    let (scratch, owned, nkeys, gens, codes) = unsafe {
        let g = &*g_ptr;
        (g.scratch, g.owned, g.nkeys, g.agen, g.codes)
    };
    for i in 0..nkeys {
        if !gens[i].is_null() {
            genkey_free_res(gens[i]);
            pg_free(codes[i].cast());
        }
    }
    // SAFETY: `scratch` was allocated via `pg_mcxt_create`.
    unsafe { sift_r3_mcxt_delete(scratch.cast::<HostMemCtx>()) };
    // SAFETY: disarms callback and drops `Box<RsAggGenKeys>`.
    unsafe { owned_drop(owned) };
}

/// Frees `SiftAggGenKeys` and all owned interners (`sift_agg_genkeys_free`).
///
/// # Safety
/// `g` must be a valid `SiftAggGenKeys` pointer not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_genkeys_free(g: *mut RsAggGenKeys) {
    genkeys_free_res(g);
}
