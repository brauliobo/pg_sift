//! Live Rust FFI implementation replacing `src/col/f2/scope/dims_p1.c`.
//!
//! Pure Rust candidate ranking, string dedup + UTF-8 check, canonical
//! dictionary build, rollup scoring/selection, and pack/unpack.

use core::ffi::{c_char, c_void};
use core::mem::{size_of, size_of_val};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{host_palloc, host_pfree};
use crate::ffi_guard;

use crate::f2::scope::common::SIFT_SCOPE_DIM_GROUPS;
use crate::f2::scope::common::SIFT_SCOPE_DIMS_CAP;
const SIFT_F2S_DIM_STR_MAX: u32 = 63;
const SIFT_F2S_DIM_CELL_BUDGET: u32 = 128;
const SIFT_F2S_ROLLUP_MAX_PROD: u64 = 128;
const SIFT_F2S_AUTO_ROLLUPS_CAP: usize = 3;
const SIFT_F2S_CUBE_CELL_BUDGET: u32 = 320;
const SIFT_F2S_DIM_DICT_MEM_MAX: u64 = 4_194_304;
const SIFT_F2S_DIM_DICT_MEM_MIN: u64 = 24_192;

use crate::f2::scope::common::SIFT_SDIM_ARR_FLAGS;
use crate::f2::scope::common::SIFT_SDIM_DICT;
use crate::f2::scope::common::SIFT_SDIM_INT;
use crate::f2::scope::common::SIFT_SDIM_KEY_EXISTS;

/// Exact C ABI layout of `SiftDimStrItem` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDimStrItem {
    pub s: *mut c_char,
    pub len: u32,
    pub pad: u32,
    pub freq: u64,
}

/// Exact C ABI layout of `SiftDimStrVec` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDimStrVec {
    pub items: *mut CSiftDimStrItem,
    pub n: u32,
    pub cap: u32,
    pub bytes: usize,
    pub max_bytes: usize,
    pub max_items: u32,
    pub pad: u32,
}

/// Exact C ABI layout of `SiftScopeDimDesc` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeDimDesc {
    pub leaf: i16,
    pub kind: u8,
    pub nflag_codes: u8,
    pub wide_dict: u32,
    pub flag_codes: [u32; 3],
    pub pad: u32,
}

/// Exact C ABI layout of `SiftDimCand` (248 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDimCand {
    pub desc: CSiftScopeDimDesc,
    pub card: u32,
    pub nflags: u8,
    pub flag_str: [[u8; 64]; 3],
    pub pad0: [u8; 3],
    pub flag_len: [u32; 3],
    pub ndict: u32,
    pub dict: *mut CSiftDimStrItem,
}

/// Exact C ABI layout of `SiftScopeDimPlan` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeDimPlan {
    pub ndict: u32,
    pub pad0: u32,
    pub dict_str: *mut *mut c_char,
    pub dict_len: *mut u32,
    pub lookup: *mut c_void,
}

const _: () = assert!(size_of::<CSiftDimStrItem>() == 24);
const _: () = assert!(size_of::<CSiftDimStrVec>() == 40);
const _: () = assert!(size_of::<CSiftScopeDimDesc>() == 24);
const _: () = assert!(size_of::<CSiftDimCand>() == 248);
const _: () = assert!(size_of::<CSiftScopeDimPlan>() == 32);

use super::dims_lin_rt::{
    sift_f2b_hook_cdict_find, sift_f2b_hook_cdict_intern, sift_f2b_hook_dim_plan_read_fs,
    sift_f2b_hook_dim_plan_write_fs, sift_f2b_hook_dim_repalloc, sift_f2b_hook_dims_cfg_explicit,
    sift_f2b_hook_dims_finalize_apply, sift_f2b_hook_dims_flag_invariant,
    sift_f2b_hook_dims_from_p1_run, sift_f2b_hook_dims_hold_run, sift_f2b_hook_dims_layout_run,
};

use super::build_rt::sift_f2s_build_mem;
use super::dims_rt::sift_f2s_plan_dict_find;

#[inline]
unsafe fn item_bytes<'a>(x: &CSiftDimStrItem) -> &'a [u8] {
    if x.len == 0 {
        &[]
    } else {
        // SAFETY: `x.s` points to `x.len` valid bytes.
        unsafe { slice::from_raw_parts(x.s as *const u8, x.len as usize) }
    }
}

#[inline]
fn rollup_pair_score(ka: u8, kb: u8) -> i32 {
    if (ka == SIFT_SDIM_INT && kb == SIFT_SDIM_ARR_FLAGS)
        || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_ARR_FLAGS)
    {
        return 400;
    }
    if (ka == SIFT_SDIM_INT && kb == SIFT_SDIM_DICT)
        || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_DICT)
    {
        return 300;
    }
    if (ka == SIFT_SDIM_INT && kb == SIFT_SDIM_KEY_EXISTS)
        || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_KEY_EXISTS)
    {
        return 200;
    }
    if (ka == SIFT_SDIM_DICT && kb == SIFT_SDIM_ARR_FLAGS)
        || (kb == SIFT_SDIM_DICT && ka == SIFT_SDIM_ARR_FLAGS)
    {
        150
    } else {
        100
    }
}

/// The flag candidate of an array element leaf: its three most frequent strings.
pub(super) fn dim_cand_arr_flags(leaf: i32, items: &mut [CSiftDimStrItem]) -> CSiftDimCand {
    items.sort_by(|a, b| {
        b.freq.cmp(&a.freq).then_with(|| {
            // SAFETY: item pointers are valid.
            unsafe { item_bytes(a).cmp(item_bytes(b)) }
        })
    });
    let nf = items.len().min(3) as u32;
    let mut dc = CSiftDimCand {
        desc: CSiftScopeDimDesc {
            leaf: leaf as i16,
            kind: SIFT_SDIM_ARR_FLAGS,
            nflag_codes: nf as u8,
            wide_dict: 0,
            flag_codes: [0; 3],
            pad: 0,
        },
        card: 1u32 << nf,
        nflags: nf as u8,
        flag_str: [[0; 64]; 3],
        pad0: [0; 3],
        flag_len: [0; 3],
        ndict: 0,
        dict: ptr::null_mut(),
    };
    for (b, it) in items.iter().take(nf as usize).enumerate() {
        let copy_len = (it.len as usize + 1).min(64);
        // SAFETY: `it.s` is NUL-terminated with `it.len + 1` bytes.
        unsafe {
            ptr::copy_nonoverlapping(it.s as *const u8, dc.flag_str[b].as_mut_ptr(), copy_len);
        }
        dc.flag_len[b] = it.len;
    }
    dc
}

/// The dictionary candidate of a string leaf, with its own copy of the items.
pub(super) fn dim_cand_dict(
    leaf: i32,
    items: &[CSiftDimStrItem],
) -> Result<CSiftDimCand, sift_host::SiftError> {
    let nitems = items.len() as u32;
    let dict = if items.is_empty() {
        ptr::null_mut()
    } else {
        let p = host_palloc(size_of_val(items), false)? as *mut CSiftDimStrItem;
        // SAFETY: `p` has room for all `items`.
        unsafe { ptr::copy_nonoverlapping(items.as_ptr(), p, items.len()) };
        p
    };
    Ok(CSiftDimCand {
        desc: CSiftScopeDimDesc {
            leaf: leaf as i16,
            kind: SIFT_SDIM_DICT,
            nflag_codes: 0,
            wide_dict: 0,
            flag_codes: [0; 3],
            pad: 0,
        },
        card: nitems + 1,
        nflags: 0,
        flag_str: [[0; 64]; 3],
        pad0: [0; 3],
        flag_len: [0; 3],
        ndict: nitems,
        dict,
    })
}

/// Replaces `sift_f2s_dim_dict_budget` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// `cfg` may be null or a valid `SiftF2ScopeCfg` pointer.
pub(crate) unsafe fn sift_f2s_dim_dict_budget(cfg: *const c_void) -> usize {
    if cfg.is_null() {
        return SIFT_F2S_DIM_DICT_MEM_MAX as usize;
    }
    // SAFETY: reads build memory budget.
    let bm = unsafe { sift_f2s_build_mem(cfg.cast()) };
    (bm / 16).clamp(SIFT_F2S_DIM_DICT_MEM_MIN, SIFT_F2S_DIM_DICT_MEM_MAX) as usize
}

/// Replaces `sift_f2s_dim_vec_init` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// `v` must be a valid `SiftDimStrVec` pointer.
pub(crate) unsafe fn sift_f2s_dim_vec_init(
    v: *mut CSiftDimStrVec,
    max_items: u32,
    max_bytes: usize,
) {
    // SAFETY: initializes `SiftDimStrVec`.
    unsafe {
        *v = CSiftDimStrVec {
            items: ptr::null_mut(),
            n: 0,
            cap: 0,
            bytes: 0,
            max_bytes,
            max_items,
            pad: 0,
        };
    }
}

pub(super) fn dim_vec_add_impl(
    seen: *mut c_void,
    v: &mut CSiftDimStrVec,
    s: *const c_char,
    len: u32,
    freq: u64,
    allow_overflow: bool,
) -> Result<bool, sift_host::SiftError> {
    if len > SIFT_F2S_DIM_STR_MAX {
        return Ok(allow_overflow);
    }
    let s_bytes = if len == 0 {
        &[]
    } else {
        // SAFETY: `s` has `len` readable bytes.
        unsafe { slice::from_raw_parts(s as *const u8, len as usize) }
    };
    let mut c = if !seen.is_null() {
        // SAFETY: queries `SiftCDict`.
        unsafe { sift_f2b_hook_cdict_find(seen, s, len) }
    } else {
        -1
    };
    if seen.is_null() && c < 0 {
        for i in 0..(v.n as usize) {
            // SAFETY: `i < v.n`.
            let it = unsafe { &*v.items.add(i) };
            // SAFETY: item bytes valid.
            if it.len == len && (len == 0 || unsafe { item_bytes(it) } == s_bytes) {
                c = i as i64;
                break;
            }
        }
    }
    if c >= 0 {
        // SAFETY: `c < v.n`.
        unsafe { (*v.items.add(c as usize)).freq += freq };
        return Ok(true);
    }
    if v.n >= v.max_items
        || (v.max_bytes > 0 && v.bytes + (len as usize) + 1 > v.max_bytes)
        || (len > 0 && core::str::from_utf8(s_bytes).is_err())
    {
        return Ok(allow_overflow);
    }
    if v.n == v.cap {
        let next = if v.cap == 0 {
            32u32.min(v.max_items)
        } else {
            (v.cap * 2).min(v.max_items)
        };
        let bytes = (next as usize) * size_of::<CSiftDimStrItem>();
        v.items = if v.items.is_null() {
            host_palloc(bytes, false)? as *mut CSiftDimStrItem
        } else {
            let mut np: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: calls PG `repalloc`.
                unsafe { sift_f2b_hook_dim_repalloc(v.items as *mut c_void, bytes, &mut np, eb) }
            })?;
            np as *mut CSiftDimStrItem
        };
        v.cap = next;
    }
    if !seen.is_null() {
        crate::guard::host_try(|eb| {
            // SAFETY: interns string in `SiftCDict`.
            unsafe { sift_f2b_hook_cdict_intern(seen, s, len, eb) }
        })?;
    }
    let buf = host_palloc(len as usize + 1, false)? as *mut u8;
    if len > 0 {
        // SAFETY: copies string bytes.
        unsafe { ptr::copy_nonoverlapping(s_bytes.as_ptr(), buf, len as usize) };
    }
    // SAFETY: NUL terminates and writes item.
    unsafe {
        *buf.add(len as usize) = 0;
        *v.items.add(v.n as usize) = CSiftDimStrItem {
            s: buf as *mut c_char,
            len,
            pad: 0,
            freq,
        };
    }
    v.bytes += len as usize + 1;
    v.n += 1;
    Ok(true)
}

/// Replaces `sift_f2s_dim_plan_pack` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_f2s_dim_plan_pack(
    plan: *const CSiftScopeDimPlan,
    lens_out: *mut u32,
    data_out: *mut u8,
) {
    // SAFETY: `plan` is valid.
    let pl = unsafe { &*plan };
    let mut off = 0usize;
    for k in 0..(pl.ndict as usize) {
        // SAFETY: `k < pl.ndict`.
        let len = unsafe { *pl.dict_len.add(k) };
        // SAFETY: `k < pl.ndict`.
        unsafe { *lens_out.add(k) = len };
        if len > 0 {
            // SAFETY: `dict_str[k]` has `len` bytes and `data_out` has space.
            unsafe {
                let src = *pl.dict_str.add(k) as *const u8;
                ptr::copy_nonoverlapping(src, data_out.add(off), len as usize);
            }
        }
        off += len as usize;
    }
}

/// Replaces `sift_f2s_dim_plan_unpack` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_dim_plan_unpack(
    n: u32,
    lens: *const u32,
    data: *mut c_char,
    plan: *mut CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n as usize;
        let dict_str = if nu > 0 {
            host_palloc(nu * size_of::<*mut c_char>(), false)? as *mut *mut c_char
        } else {
            ptr::null_mut()
        };
        let dict_len = if nu > 0 {
            host_palloc(nu * size_of::<u32>(), false)? as *mut u32
        } else {
            ptr::null_mut()
        };
        let mut off = 0usize;
        for k in 0..nu {
            // SAFETY: `k < nu`.
            let l = unsafe { *lens.add(k) };
            // SAFETY: writes unpacked pointers and lengths.
            unsafe {
                *dict_len.add(k) = l;
                *dict_str.add(k) = data.add(off);
            }
            off += l as usize;
        }
        // SAFETY: writes `plan`.
        unsafe {
            (*plan).ndict = n;
            (*plan).dict_str = dict_str;
            (*plan).dict_len = dict_len;
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_dim_plan_write_fs` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_dim_plan_write_fs(
    fs: *mut c_void,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: writes plan to `FileSet` via `BufFile`.
            unsafe { sift_f2b_hook_dim_plan_write_fs(fs, name, plan, eb) }
        })
    })
}

/// Replaces `sift_f2s_dim_plan_read_fs` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_dim_plan_read_fs(
    fs: *mut c_void,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads plan from `FileSet` via `BufFile`.
            unsafe { sift_f2b_hook_dim_plan_read_fs(fs, name, n, dbytes, plan, eb) }
        })
    })
}

/// Replaces `sift_f2s_dims_finalize` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_dims_finalize(
    raw: *mut CSiftDimCand,
    nraw: u32,
    cfg: *mut c_void,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks `cfg->explicit_dims`.
        let explicit = unsafe { sift_f2b_hook_dims_cfg_explicit(cfg) };
        if !explicit && nraw > 1 {
            // SAFETY: `raw` has `nraw` valid entries.
            let sl = unsafe { slice::from_raw_parts_mut(raw, nraw as usize) };
            sl.sort_by_key(|c| (c.card, c.desc.kind, c.desc.leaf));
        }
        let mut cands: Vec<CSiftDimCand> = Vec::with_capacity(SIFT_SCOPE_DIMS_CAP);
        let mut total_cells = 0u32;
        for i in 0..(nraw as usize) {
            if cands.len() >= SIFT_SCOPE_DIMS_CAP {
                break;
            }
            // SAFETY: `i < nraw`.
            let c = unsafe { *raw.add(i) };
            if c.desc.wide_dict != 0 || total_cells + c.card <= SIFT_F2S_DIM_CELL_BUDGET {
                if c.desc.wide_dict == 0 {
                    total_cells += c.card;
                }
                cands.push(c);
            }
        }
        // SAFETY: reads dict budget.
        let budget = unsafe { sift_f2s_dim_dict_budget(cfg) };
        let max_items = (SIFT_SCOPE_DIMS_CAP as u32) * SIFT_SCOPE_DIM_GROUPS;
        let mut uniq: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
        let mut all_strs: Vec<Vec<u8>> = Vec::new();
        let mut used_bytes = 0usize;
        for c in &cands {
            let mut add_str = |bs: &[u8]| -> bool {
                if uniq.contains(bs) {
                    return true;
                }
                if all_strs.len() as u32 >= max_items
                    || (budget > 0 && used_bytes + bs.len() + 1 > budget)
                    || (!bs.is_empty() && core::str::from_utf8(bs).is_err())
                {
                    return false;
                }
                used_bytes += bs.len() + 1;
                uniq.insert(bs.to_vec());
                all_strs.push(bs.to_vec());
                true
            };
            if c.desc.kind == SIFT_SDIM_DICT {
                for k in 0..(c.ndict as usize) {
                    // SAFETY: `k < c.ndict`.
                    let it = unsafe { &*c.dict.add(k) };
                    if it.len > SIFT_F2S_DIM_STR_MAX {
                        // SAFETY: writes output.
                        unsafe { *ok_out = false };
                        return Ok(());
                    }
                    // SAFETY: item bytes valid.
                    if !add_str(unsafe { item_bytes(it) }) {
                        // SAFETY: writes output.
                        unsafe { *ok_out = false };
                        return Ok(());
                    }
                }
            } else if c.desc.kind == SIFT_SDIM_ARR_FLAGS {
                for b in 0..(c.nflags as usize) {
                    let len = c.flag_len[b];
                    if len > SIFT_F2S_DIM_STR_MAX {
                        // SAFETY: writes output.
                        unsafe { *ok_out = false };
                        return Ok(());
                    }
                    if !add_str(&c.flag_str[b][..(len as usize)]) {
                        // SAFETY: writes output.
                        unsafe { *ok_out = false };
                        return Ok(());
                    }
                }
            }
        }
        all_strs.sort_unstable();
        if !all_strs.is_empty() {
            let dict_str =
                host_palloc(all_strs.len() * size_of::<*mut c_char>(), false)? as *mut *mut c_char;
            let dict_len = host_palloc(all_strs.len() * size_of::<u32>(), false)? as *mut u32;
            for (k, s) in all_strs.iter().enumerate() {
                let cp = host_palloc(s.len() + 1, false)? as *mut u8;
                if !s.is_empty() {
                    // SAFETY: copies string bytes.
                    unsafe { ptr::copy_nonoverlapping(s.as_ptr(), cp, s.len()) };
                }
                // SAFETY: NUL terminates and stores pointer/len.
                unsafe {
                    *cp.add(s.len()) = 0;
                    *dict_str.add(k) = cp as *mut c_char;
                    *dict_len.add(k) = s.len() as u32;
                }
            }
            // SAFETY: writes canonical dictionary onto `plan`.
            unsafe {
                (*plan).dict_str = dict_str;
                (*plan).dict_len = dict_len;
                (*plan).ndict = all_strs.len() as u32;
            }
        }
        for c in &mut cands {
            if c.desc.kind == SIFT_SDIM_ARR_FLAGS {
                for b in 0..(c.nflags as usize) {
                    // SAFETY: looks up flag string in canonical dictionary.
                    let code = unsafe {
                        sift_f2s_plan_dict_find(
                            plan,
                            c.flag_str[b].as_ptr() as *const c_char,
                            c.flag_len[b],
                        )
                    };
                    if code < 0 {
                        return crate::guard::host_try(|eb| {
                            // SAFETY: raises `SIFT_INVARIANT`.
                            unsafe { sift_f2b_hook_dims_flag_invariant(eb) }
                        });
                    }
                    c.desc.flag_codes[b] = code as u32;
                }
            }
        }
        let mut rcands: Vec<(i32, u32, u8, u8)> = Vec::new();
        for a in 0..cands.len() {
            for b in (a + 1)..cands.len() {
                let prod = u64::from(cands[a].card) * u64::from(cands[b].card);
                if cands[a].desc.wide_dict == 0
                    && cands[b].desc.wide_dict == 0
                    && prod <= SIFT_F2S_ROLLUP_MAX_PROD
                {
                    rcands.push((
                        rollup_pair_score(cands[a].desc.kind, cands[b].desc.kind),
                        prod as u32,
                        a as u8,
                        b as u8,
                    ));
                }
            }
        }
        rcands.sort_unstable_by(|x, y| {
            y.0.cmp(&x.0)
                .then_with(|| x.1.cmp(&y.1))
                .then_with(|| x.2.cmp(&y.2))
                .then_with(|| x.3.cmp(&y.3))
        });
        let mut rollups: Vec<[u8; 2]> = Vec::new();
        for &(_, prod, a, b) in &rcands {
            if rollups.len() >= SIFT_F2S_AUTO_ROLLUPS_CAP {
                break;
            }
            if total_cells + prod <= SIFT_F2S_CUBE_CELL_BUDGET {
                rollups.push([a, b]);
                total_cells += prod;
            }
        }
        // SAFETY: copies finalized dims and rollups onto `cfg` and `spec`.
        unsafe {
            sift_f2b_hook_dims_finalize_apply(
                cfg,
                spec,
                cands.as_ptr(),
                cands.len() as u32,
                rollups.as_ptr(),
                rollups.len() as u32,
            );
            *ok_out = true;
        }
        let _ = host_pfree;
        Ok(())
    })
}

/// Replaces `sift_f2s_dims_from_p1` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_dims_from_p1(
    store: *const c_void,
    codecs: *const c_void,
    cfg: *mut c_void,
    excl_leaf: i32,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: runs Phase-1 dim inference inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_dims_from_p1_run(
                    store, codecs, cfg, excl_leaf, spec, plan, ok_out, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_dims_hold` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_dims_hold(
    p: *mut c_void,
    cfg: *const c_void,
    spec: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks all dim leaves against `p`.
            unsafe { sift_f2b_hook_dims_hold_run(p, cfg, spec, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_dims_layout` (`src/col/f2/scope/dims_p1.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_dims_layout(
    store: *const c_void,
    meta: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: populates `SiftF2ScopeLayout` from `meta`.
            unsafe { sift_f2b_hook_dims_layout_run(store, meta, out, eb) }
        })
    })
}
