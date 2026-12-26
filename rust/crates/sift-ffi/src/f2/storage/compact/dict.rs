//! Live C-ABI cutover for `src/col/f2/compact/dict.c`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::collections::BinaryHeap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_CELL_INT, SIFT_CELL_STR, pg_alloc, pg_free,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftColRemap, CSiftPartSpec, CSiftRowBuf};
use crate::f2d_storage_ffi::{err_from_buf, oom_err};
use crate::ffi_guard;

const PART_DICT_SIZE: usize = 40;
use crate::f2::storage::abi::consts::COL_IN_SIZE;

/// Global switch matching `bool sift_compact_dict_remap = true;`.
#[unsafe(no_mangle)]
pub static sift_compact_dict_remap: AtomicBool = AtomicBool::new(true);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartDict {
    pub col: c_int,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub _rest: [u8; 16],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCodeMap {
    pub to: *const u32,
    pub n: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct CDictMerge {
    pub ncols: c_int,
    pub nparts: c_int,
    pub kinds: *mut i32,
    pub dict: *mut CPartDict,
    pub map: *mut CCodeMap,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDictEnc {
    pub n: u32,
    pub _pad0: u32,
    pub p: *mut *const c_char,
    pub len: *mut u32,
    pub _rest: [u8; 16],
}

const _: () = assert!(core::mem::size_of::<CPartDict>() == PART_DICT_SIZE);
const _: () = assert!(core::mem::size_of::<CCodeMap>() == 16);
const _: () = assert!(core::mem::size_of::<CDictMerge>() == 32);
const _: () = assert!(core::mem::size_of::<CDictEnc>() == 40);

use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::sift_f2d_part_dict_max;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_e::sift_f2d_compact_open_input_try;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::{
    sift_f2d_part_dict_load_str_try, sift_f2d_rowbuf_values,
};

struct OwnedDict {
    off: Vec<u32>,
    bytes: Vec<u8>,
}

impl OwnedDict {
    #[inline]
    fn n(&self) -> usize {
        self.off.len().saturating_sub(1)
    }

    #[inline]
    fn entry(&self, idx: usize) -> &[u8] {
        let lo = self.off[idx] as usize;
        let hi = self.off[idx + 1] as usize;
        &self.bytes[lo..hi]
    }
}

struct HeapItem<'a> {
    part: usize,
    idx: usize,
    bytes: &'a [u8],
}

impl Eq for HeapItem<'_> {}
impl PartialEq for HeapItem<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.part == other.part && self.bytes == other.bytes
    }
}
impl Ord for HeapItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap via Reverse order: smaller bytes first, tie-break smaller part index.
        other
            .bytes
            .cmp(self.bytes)
            .then_with(|| other.part.cmp(&self.part))
    }
}
impl PartialOrd for HeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

unsafe fn merge_column(
    m: &mut CDictMerge,
    c: usize,
    inputs: &[OwnedDict],
) -> Result<(), sift_host::SiftError> {
    let nparts = m.nparts as usize;
    let ncols = m.ncols as usize;
    let mut maps: Vec<*mut u32> = Vec::with_capacity(nparts);
    let mut heap: BinaryHeap<HeapItem<'_>> = BinaryHeap::with_capacity(nparts);
    for (k, d) in inputs.iter().enumerate() {
        let dn = d.n();
        // SAFETY: allocates per-part code remap array in CurrentMemoryContext.
        let to = unsafe { pg_alloc(ptr::null_mut(), dn.max(1) * 4, false) }.cast::<u32>();
        if to.is_null() {
            return Err(oom_err());
        }
        // SAFETY: writes `m.map[k * ncols + c]`.
        unsafe {
            *m.map.add(k * ncols + c) = CCodeMap {
                to,
                n: dn as u32,
                _pad: 0,
            };
        }
        maps.push(to);
        if dn > 0 {
            heap.push(HeapItem {
                part: k,
                idx: 0,
                bytes: d.entry(0),
            });
        }
    }
    let mut out_off: Vec<u32> = Vec::with_capacity(16);
    let mut out_bytes: Vec<u8> = Vec::new();
    out_off.push(0);
    let mut out_n: u32 = 0;
    while let Some(top) = heap.pop() {
        let mut ieb = SiftErrBuf::zeroed();
        // SAFETY: checks interrupts.
        let ist = unsafe { sift_host_check_interrupts(&mut ieb) };
        if ist != SiftStatus::Ok {
            return Err(err_from_buf(ist, &ieb));
        }
        let target = top.bytes;
        out_bytes.extend_from_slice(target);
        out_off.push(out_bytes.len() as u32);
        // Assign `out_n` to `top` and every equal entry at the heap root.
        // SAFETY: `top.idx < inputs[top.part].n()`.
        unsafe { *maps[top.part].add(top.idx) = out_n };
        if top.idx + 1 < inputs[top.part].n() {
            heap.push(HeapItem {
                part: top.part,
                idx: top.idx + 1,
                bytes: inputs[top.part].entry(top.idx + 1),
            });
        }
        while let Some(peek) = heap.peek() {
            if peek.bytes != target {
                break;
            }
            let Some(item) = heap.pop() else {
                break;
            };
            // SAFETY: `item.idx < inputs[item.part].n()`.
            unsafe { *maps[item.part].add(item.idx) = out_n };
            if item.idx + 1 < inputs[item.part].n() {
                heap.push(HeapItem {
                    part: item.part,
                    idx: item.idx + 1,
                    bytes: inputs[item.part].entry(item.idx + 1),
                });
            }
        }
        out_n += 1;
    }
    // SAFETY: allocates finalized `off` and `bytes` in CurrentMemoryContext.
    let p_off = unsafe { pg_alloc(ptr::null_mut(), out_off.len() * 4, false) }.cast::<u32>();
    // SAFETY: allocates string bytes buffer.
    let p_bytes =
        unsafe { pg_alloc(ptr::null_mut(), out_bytes.len().max(1), false) }.cast::<c_char>();
    if p_off.is_null() || p_bytes.is_null() {
        return Err(oom_err());
    }
    // SAFETY: copies merged dictionary arrays.
    unsafe {
        ptr::copy_nonoverlapping(out_off.as_ptr(), p_off, out_off.len());
        if !out_bytes.is_empty() {
            ptr::copy_nonoverlapping(
                out_bytes.as_ptr().cast::<c_char>(),
                p_bytes,
                out_bytes.len(),
            );
        }
        let od = &mut *m.dict.add(c);
        od.col = c as c_int;
        od.n = out_n;
        od.off = p_off;
        od.bytes = p_bytes;
    }
    Ok(())
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dict_merge_plan_from`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dict_merge_plan_from`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_merge_plan_from(
    p_0: *mut c_void,
    p_1: u32,
    p_2: *const *const c_void,
    p_3: *const *mut c_void,
    p_4: c_int,
    p_5: *const c_void,
    p_6: *const bool,
    p_7: *const *const c_void,
    p_8: usize,
) -> *mut CDictMerge {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_dict_merge_plan_from(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_dict_merge_plan_from(
    rel: *mut c_void,
    part_id: u32,
    at: *const *const c_void,
    opened: *const *mut c_void,
    nparts: c_int,
    spec: *const c_void,
    keep_strings: *const bool,
    remaps: *const *const c_void,
    max_bytes: usize,
    out_ptr: *mut *mut CDictMerge,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `spec` points to a valid `SiftPartSpec`.
        let sp = unsafe { &*spec.cast::<CSiftPartSpec>() };
        let ncols = sp.ncols as usize;
        let spec_kinds = sp.kinds;
        let nsort = sp.nsort.max(0) as usize;
        let sort_cols = sp.sort_cols;
        let np = nparts.max(0) as usize;

        // SAFETY: allocates `SiftDictMerge` and its member arrays in CurrentMemoryContext.
        let m = unsafe { pg_alloc(ptr::null_mut(), core::mem::size_of::<CDictMerge>(), true) }
            .cast::<CDictMerge>();
        // SAFETY: allocates `kinds`.
        let kinds = unsafe { pg_alloc(ptr::null_mut(), ncols.max(1) * 4, false) }.cast::<i32>();
        // SAFETY: allocates `dict`.
        let dict = unsafe { pg_alloc(ptr::null_mut(), ncols.max(1) * PART_DICT_SIZE, true) }
            .cast::<CPartDict>();
        // SAFETY: allocates `map`.
        let map = unsafe {
            pg_alloc(
                ptr::null_mut(),
                (np * ncols).max(1) * core::mem::size_of::<CCodeMap>(),
                true,
            )
        }
        .cast::<CCodeMap>();
        if m.is_null() || kinds.is_null() || dict.is_null() || map.is_null() {
            return Err(oom_err());
        }
        if ncols > 0 {
            // SAFETY: copies `spec->kinds`.
            unsafe { ptr::copy_nonoverlapping(spec_kinds, kinds, ncols) };
        }
        // SAFETY: initializes `m`.
        let mr = unsafe { &mut *m };
        mr.ncols = ncols as c_int;
        mr.nparts = nparts;
        mr.kinds = kinds;
        mr.dict = dict;
        mr.map = map;

        let remap_on = sift_compact_dict_remap.load(AtomicOrdering::Relaxed);
        let mut merged = vec![false; ncols];
        let mut any = false;
        for (c, slot) in merged.iter_mut().enumerate() {
            // SAFETY: C-ABI pointers and verified offsets.
            let is_sort = (0..nsort)
                .any(|k| !sort_cols.is_null() && usize::from(unsafe { *sort_cols.add(k) }) == c);
            // SAFETY: `keep_strings` holds `ncols` bools when non-null.
            let keep = !keep_strings.is_null() && unsafe { *keep_strings.add(c) };
            // SAFETY: `spec_kinds` holds `ncols` kinds.
            let is_str = unsafe { *spec_kinds.add(c) } == (SIFT_CELL_STR as i32);
            *slot = remap_on && !keep && !is_sort && is_str && np > 0;
            any |= *slot;
        }

        if any {
            let mut per_col: Vec<Vec<OwnedDict>> = (0..ncols).map(|_| Vec::new()).collect();
            let mut sizes = vec![0usize; ncols];
            for k in 0..np {
                let mut icx: *mut c_void = ptr::null_mut();
                let opened_k = if !opened.is_null() {
                    // SAFETY: `k < np`.
                    unsafe { *opened.add(k) }
                } else {
                    ptr::null_mut()
                };
                let part = if !opened_k.is_null() {
                    opened_k
                } else {
                    let mut p: *mut c_void = ptr::null_mut();
                    let mut eb = SiftErrBuf::zeroed();
                    // SAFETY: opens input part under SIFT_HOST_TRY.
                    let st = unsafe {
                        sift_f2d_compact_open_input_try(
                            rel,
                            *at.add(k),
                            part_id,
                            &mut icx,
                            &mut p,
                            &mut eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                    p
                };
                let mut held = 0usize;
                let mut load_err: Option<sift_host::SiftError> = None;
                for c in 0..ncols {
                    if !merged[c] {
                        continue;
                    }
                    let phys_col = if !remaps.is_null() {
                        // SAFETY: `remaps[k]` is null or `SiftColRemap` (`phys` @8).
                        let rk = unsafe { *remaps.add(k) };
                        if rk.is_null() {
                            c as c_int
                        } else {
                            // SAFETY: `rk` points to a valid `SiftColRemap`.
                            let phys = unsafe { (*rk.cast::<CSiftColRemap>()).phys };
                            // SAFETY: `c < ncols`.
                            c_int::from(unsafe { *phys.add(c) })
                        }
                    } else {
                        c as c_int
                    };
                    let mut dptr: *const CPartDict = ptr::null();
                    if phys_col >= 0 {
                        let mut eb = SiftErrBuf::zeroed();
                        // SAFETY: loads string dictionary under SIFT_HOST_TRY.
                        let st = unsafe {
                            sift_f2d_part_dict_load_str_try(rel, part, phys_col, &mut dptr, &mut eb)
                        };
                        if st != SiftStatus::Ok {
                            load_err = Some(err_from_buf(st, &eb));
                            break;
                        }
                    }
                    if dptr.is_null() {
                        merged[c] = false;
                        per_col[c].clear();
                        continue;
                    }
                    // SAFETY: `dptr` is readable.
                    let dr = unsafe { &*dptr };
                    let dn = dr.n as usize;
                    // SAFETY: `dr.off` holds `dn + 1` entries.
                    let total_bytes = unsafe { *dr.off.add(dn) } as usize;
                    let col_sz = total_bytes + 8 * dn;
                    if col_sz > PG_MAX_ALLOC_SIZE
                        || sizes[c] + col_sz > PG_MAX_ALLOC_SIZE
                        || held + sizes[c] + col_sz > max_bytes
                    {
                        merged[c] = false;
                        per_col[c].clear();
                        continue;
                    }
                    sizes[c] += col_sz;
                    held += sizes[c];
                    // SAFETY: copies `off[0..=dn]` and `bytes[0..total_bytes]`.
                    let off_vec = unsafe { slice::from_raw_parts(dr.off, dn + 1) }.to_vec();
                    let bytes_vec = if total_bytes == 0 {
                        Vec::new()
                    } else {
                        // SAFETY: `dr.bytes` holds `total_bytes` bytes.
                        unsafe { slice::from_raw_parts(dr.bytes.cast::<u8>(), total_bytes) }
                            .to_vec()
                    };
                    per_col[c].push(OwnedDict {
                        off: off_vec,
                        bytes: bytes_vec,
                    });
                }
                if !icx.is_null() {
                    // SAFETY: deletes temporary input memory context.
                    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_delete(icx) };
                }
                if let Some(e) = load_err {
                    return Err(e);
                }
            }
            for (c, &do_merge) in merged.iter().enumerate() {
                if !do_merge {
                    continue;
                }
                // SAFETY: merges dictionaries for column `c`.
                unsafe { merge_column(mr, c, &per_col[c])? };
                // SAFETY: marks merged column as `SIFT_CELL_INT` in `mr.kinds`.
                unsafe { *mr.kinds.add(c) = SIFT_CELL_INT as i32 };
                per_col[c].clear();
            }
        }
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = m };
        let _ = pg_free;
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_dict_merge_spec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_merge_spec(
    m: *const CDictMerge,
    spec: *const CSiftPartSpec,
) -> CSiftPartSpec {
    let mut out: CSiftPartSpec = unsafe { core::mem::zeroed() };
    unsafe {
        sift_rs_dict_merge_spec(m, spec.cast(), (&mut out as *mut CSiftPartSpec).cast());
    }
    out
}

pub unsafe extern "C" fn sift_rs_dict_merge_spec(
    m: *const CDictMerge,
    spec: *const u8,
    out: *mut u8,
) {
    // SAFETY: copies 176-byte `SiftPartSpec` and replaces `kinds` at offset 8.
    unsafe {
        ptr::copy_nonoverlapping(spec, out, 176);
        let kinds = (*m).kinds.cast_const();
        ptr::write_unaligned(out.add(8).cast::<*const i32>(), kinds);
    }
}

/// # Safety
/// `m`, `rb`, `cols`, and `res` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_merge_finish(
    m: *const CDictMerge,
    rb: *const c_void,
    cols: *mut u8,
    res: *mut u8,
) {
    // SAFETY: `m` is readable.
    let mr = unsafe { &*m };
    // SAFETY: `rb` points to a valid `SiftRowBuf`.
    let rbr = unsafe { &*rb.cast::<CSiftRowBuf>() };
    let rb_i = rbr.i.cast::<*const i64>();
    let rb_null = rbr.isnull.cast::<*const bool>();
    for c in 0..(mr.ncols.max(0) as usize) {
        // SAFETY: `c < mr.ncols`.
        let d = unsafe { &*mr.dict.add(c) };
        if d.n == 0 {
            continue;
        }
        let dn = d.n as usize;
        // SAFETY: counts values for column `c`.
        let nvals = unsafe { sift_f2d_rowbuf_values(rb, c as c_int) } as usize;
        // SAFETY: `rb_i[c]` and `rb_null[c]`.
        let code = unsafe { *rb_i.add(c) };
        // SAFETY: `rb_null[c]`.
        let isnull = unsafe { *rb_null.add(c) };
        let mut used = vec![false; dn];
        let mut nn: u32 = 0;
        for i in 0..nvals {
            // SAFETY: `i < nvals`.
            if !unsafe { *isnull.add(i) } {
                // SAFETY: `code[i] < dn`.
                used[unsafe { *code.add(i) } as usize] = true;
                nn += 1;
            }
        }
        let mut rank = vec![0u32; dn];
        let mut nd: u32 = 0;
        for u in 0..dn {
            if used[u] {
                rank[u] = nd;
                nd += 1;
            }
        }
        // SAFETY: `cols[c]` is 120-byte `SiftColIn`: `kind` @0, `i` @8, `s` @24, `slen` @32, `dcode` @88, `pdict` @96.
        let col = unsafe { cols.add(c * COL_IN_SIZE) };
        // SAFETY: sets `col->kind = SIFT_CELL_STR`, `col->i = NULL`.
        unsafe {
            ptr::write_unaligned(col.cast::<i32>(), SIFT_CELL_STR as i32);
            ptr::write_unaligned(col.add(8).cast::<*const i64>(), ptr::null());
        }
        // SAFETY: checks part dictionary threshold.
        if nd > 0 && nd <= unsafe { sift_f2d_part_dict_max(nn) } {
            // SAFETY: allocates `SiftDictEnc`, `p`, `len`, `dcode`.
            let pd = unsafe { pg_alloc(ptr::null_mut(), core::mem::size_of::<CDictEnc>(), true) }
                .cast::<CDictEnc>();
            // SAFETY: allocates `dcode`.
            let dcode = unsafe { pg_alloc(ptr::null_mut(), nvals.max(1) * 4, true) }.cast::<u32>();
            // SAFETY: allocates `pd->p`.
            let pp = unsafe {
                pg_alloc(
                    ptr::null_mut(),
                    (nd as usize) * core::mem::size_of::<*const c_char>(),
                    false,
                )
            }
            .cast::<*const c_char>();
            // SAFETY: allocates `pd->len`.
            let plen = unsafe { pg_alloc(ptr::null_mut(), (nd as usize) * 4, false) }.cast::<u32>();
            // SAFETY: initializes `pd`.
            let pdr = unsafe { &mut *pd };
            pdr.n = nd;
            pdr.p = pp;
            pdr.len = plen;
            let mut k = 0usize;
            for (u, &is_u) in used.iter().enumerate() {
                if is_u {
                    // SAFETY: `u < dn`.
                    let o0 = unsafe { *d.off.add(u) };
                    // SAFETY: `u + 1 <= dn`.
                    let o1 = unsafe { *d.off.add(u + 1) };
                    // SAFETY: `k < nd`.
                    unsafe {
                        *pp.add(k) = d.bytes.add(o0 as usize);
                        *plen.add(k) = o1 - o0;
                    }
                    k += 1;
                }
            }
            for i in 0..nvals {
                // SAFETY: `i < nvals`.
                if !unsafe { *isnull.add(i) } {
                    // SAFETY: `code[i] < dn`.
                    unsafe { *dcode.add(i) = rank[*code.add(i) as usize] };
                }
            }
            // SAFETY: writes `col->dcode` @88, `col->pdict` @96 and updates `res` counters (@88, @96).
            unsafe {
                ptr::write_unaligned(col.add(88).cast::<*const u32>(), dcode);
                ptr::write_unaligned(col.add(96).cast::<*const CDictEnc>(), pd);
                let dc = ptr::read_unaligned(res.add(88).cast::<u64>());
                ptr::write_unaligned(res.add(88).cast::<u64>(), dc + 1);
                let cc = ptr::read_unaligned(res.add(96).cast::<u64>());
                ptr::write_unaligned(res.add(96).cast::<u64>(), cc + u64::from(nn));
            }
        } else {
            // SAFETY: allocates `s` and `slen`.
            let sp = unsafe {
                pg_alloc(
                    ptr::null_mut(),
                    nvals.max(1) * core::mem::size_of::<*const c_char>(),
                    true,
                )
            }
            .cast::<*const c_char>();
            // SAFETY: allocates `slen`.
            let slen = unsafe { pg_alloc(ptr::null_mut(), nvals.max(1) * 4, true) }.cast::<u32>();
            for i in 0..nvals {
                // SAFETY: `i < nvals`.
                if !unsafe { *isnull.add(i) } {
                    // SAFETY: `code[i] < dn`.
                    let idx = unsafe { *code.add(i) } as usize;
                    // SAFETY: `idx + 1 <= dn`.
                    let o0 = unsafe { *d.off.add(idx) };
                    // SAFETY: `idx + 1 <= dn`.
                    let o1 = unsafe { *d.off.add(idx + 1) };
                    // SAFETY: `i < nvals`.
                    unsafe {
                        *sp.add(i) = d.bytes.add(o0 as usize);
                        *slen.add(i) = o1 - o0;
                    }
                }
            }
            // SAFETY: writes `col->s` @24, `col->slen` @32.
            unsafe {
                ptr::write_unaligned(col.add(24).cast::<*const *const c_char>(), sp);
                ptr::write_unaligned(col.add(32).cast::<*const u32>(), slen);
            }
        }
    }
}
