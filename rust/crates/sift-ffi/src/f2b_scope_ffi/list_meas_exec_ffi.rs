//! Thin C-ABI FFI adapter for list-measure discovery, binding, bucket checks,
//! inference, want-masking, and slot lookup (`src/col/f2/scope/list_meas.c`).

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::list_meas::{
    EnumCandSet, InferredListMeasure, LIST_ENUM_MAX, LIST_MAX, LIST_VAL_BYTES, ListColMeta,
    ListInferHost, ListMeasureMeta, P1ListColSummary, find_list_slot_owner, infer_lists_from_p1,
    infer_lists_from_parts, list_entry_slot_mask, list_reads, list_value_leaf, lists_buckets_match,
    lists_possible, plan_decode_enum_leaves, validate_bind_lists,
};
use sift_host::SiftError;

use super::scope_state_ffi::CSiftScopeListMeasure;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// C ABI summary of one column schema entry for list-measure decisions.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ListColMetaFfi {
    pub parent: i32,
    pub flags: u32,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub is_map_key: bool,
    pub kept: bool,
    pub selected: bool,
    pub has_cut: bool,
    pub pad0: u8,
    pub bin_cut: [f64; 2],
}

/// C ABI summary of one P1 column dictionary for `sift_rs_f2b_lists_from_p1`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ListP1ColFfi {
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub pad0: [u8; 2],
    pub dict_n: u32,
    pub dict_freq: *const u64,
    pub dict_str: *const *const core::ffi::c_char,
    pub dict_len: *const u32,
}

/// C ABI mirror of `SiftScopeListMeasures`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeListMeasures {
    pub n: u16,
    pub pad: [u8; 6],
    pub entry: [CSiftScopeListMeasure; LIST_MAX],
}

pub type ListScanPartCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    part_idx: u32,
    parent_leaf: u16,
    val_leaf: u16,
    cand_leaves: *const u16,
    ncands: u32,
    cand_bad: *mut bool,
    cand_exact: *mut bool,
    add_ctx: *mut c_void,
    add_fn: unsafe extern "C" fn(*mut c_void, u32, *const core::ffi::c_char, u32),
    err: *mut SiftErrBuf,
) -> SiftStatus;

fn to_col_metas(raw: &[ListColMetaFfi]) -> Vec<ListColMeta> {
    raw.iter()
        .map(|c| ListColMeta {
            parent: c.parent,
            kind: c.kind,
            store: c.store,
            col_type: c.col_type,
            flags: c.flags,
            is_map_key: c.is_map_key,
            kept: c.kept,
            selected: c.selected,
            has_cut: c.has_cut,
            bin_cut: c.bin_cut,
        })
        .collect()
}

fn to_measure_metas(raw: &CSiftScopeListMeasures) -> Vec<ListMeasureMeta> {
    let n = usize::from(raw.n).min(LIST_MAX);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let m = &raw.entry[i];
        let ne = usize::from(m.nenums).min(LIST_ENUM_MAX);
        out.push(ListMeasureMeta {
            parent_leaf: m.parent_leaf,
            val_leaf: m.val_leaf,
            avg_slot: m.avg_slot,
            cnt_slot: m.cnt_slot,
            has_bins: m.has_bins != 0,
            bin_cut: m.bin_cut,
            enum_leaves: m.enums[..ne].iter().map(|e| e.leaf).collect(),
            enum_slots: m.enums[..ne].iter().map(|e| e.slot).collect(),
        });
    }
    out
}

fn write_inferred_lists(dst: &mut CSiftScopeListMeasures, items: &[InferredListMeasure]) {
    dst.n = items.len().min(LIST_MAX) as u16;
    for (i, item) in items.iter().take(LIST_MAX).enumerate() {
        let m = &mut dst.entry[i];
        *m = CSiftScopeListMeasure {
            parent_leaf: item.parent_leaf,
            val_leaf: item.val_leaf,
            avg_slot: item.avg_slot,
            cnt_slot: item.cnt_slot,
            has_bins: u8::from(item.has_bins),
            nenums: item.enums.len().min(LIST_ENUM_MAX) as u8,
            pad: [0; 2],
            enum_complete_mask: item.enum_complete_mask,
            bin_cut: [
                f64::from_bits(item.bin_cut[0]),
                f64::from_bits(item.bin_cut[1]),
            ],
            enums: [super::scope_state_ffi::CSiftScopeListEnum {
                leaf: 0,
                slot: 0,
                val: [0; LIST_VAL_BYTES],
            }; LIST_ENUM_MAX],
        };
        for (j, pe) in item.enums.iter().take(LIST_ENUM_MAX).enumerate() {
            m.enums[j].leaf = pe.leaf;
            m.enums[j].slot = pe.slot;
            let klen = pe.val.len().min(LIST_VAL_BYTES - 1);
            for k in 0..klen {
                m.enums[j].val[k] = pe.val[k];
            }
            m.enums[j].val[klen] = 0;
        }
    }
}

/// Checks `sift_f2s_list_value_leaf` in safe Rust.
///
/// # Safety
/// `cols` covers `ncols` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_list_value_leaf(
    cols: *const ListColMetaFfi,
    ncols: u32,
    leaf: i32,
) -> bool {
    if leaf < 0 {
        return false;
    }
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
    list_value_leaf(&cs, leaf as usize)
}

/// Checks `sift_f2s_lists_possible` in safe Rust.
///
/// # Safety
/// `cols` covers `ncols` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_lists_possible(
    has_parent: bool,
    cur_nmeas: u16,
    cols: *const ListColMetaFfi,
    ncols: u32,
) -> bool {
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
    lists_possible(has_parent, usize::from(cur_nmeas), &cs)
}

/// Checks `sift_f2s_list_reads` in safe Rust.
///
/// # Safety
/// `cols` covers `ncols` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_list_reads(
    has_parent: bool,
    cols: *const ListColMetaFfi,
    ncols: u32,
    leaf: i32,
) -> bool {
    if leaf < 0 {
        return false;
    }
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
    list_reads(has_parent, &cs, leaf as usize)
}

/// Checks `sift_f2s_bind_lists` validation in safe Rust.
///
/// # Safety
/// `cols` covers `ncols` entries; `lists` is valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_lists_validate_bind(
    cols: *const ListColMetaFfi,
    ncols: u32,
    base_nmeas: u16,
    lists: *const CSiftScopeListMeasures,
) -> bool {
    if lists.is_null() {
        return true;
    }
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let l = unsafe { &*lists };
    if l.n == 0 {
        return true;
    }
    if usize::from(l.n) > LIST_MAX {
        return false;
    }
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
    let ms = to_measure_metas(l);
    validate_bind_lists(&cs, base_nmeas, &ms)
}

/// Checks `sift_f2s_lists_buckets_match` in safe Rust.
///
/// # Safety
/// `cols` covers `ncols` entries; `lists` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_lists_buckets_match(
    has_parent: bool,
    cols: *const ListColMetaFfi,
    ncols: u32,
    base_nmeas: u16,
    map_n: u16,
    lists: *const CSiftScopeListMeasures,
) -> bool {
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
    let ms = if lists.is_null() {
        Vec::new()
    } else {
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        to_measure_metas(unsafe { &*lists })
    };
    lists_buckets_match(
        has_parent,
        &cs,
        usize::from(base_nmeas),
        usize::from(map_n),
        &ms,
    )
}

/// Executes `sift_f2s_lists_from_p1` in safe Rust.
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lists_from_p1(
    has_parent: bool,
    base_nmeas: u16,
    cols: *const ListColMetaFfi,
    ncols: u32,
    p1_cols: *const ListP1ColFfi,
    np1: u32,
    lists_out: *mut CSiftScopeListMeasures,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let raw_p1 = unsafe { opt_slice(p1_cols, np1 as usize) };
        let mut p1 = Vec::with_capacity(raw_p1.len());
        for c in raw_p1 {
            let dn = c.dict_n as usize;
            // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
            let freqs = unsafe { opt_slice(c.dict_freq, dn) };
            // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
            let strs = unsafe { opt_slice(c.dict_str, dn) };
            // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
            let lens = unsafe { opt_slice(c.dict_len, dn) };
            let mut active = Vec::new();
            if !c.dict_overflow && dn > 0 && dn <= 4 {
                for i in 0..dn {
                    if freqs[i] > 0 {
                        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
                        let bytes = unsafe { opt_slice(strs[i].cast::<u8>(), lens[i] as usize) };
                        active.push(bytes.to_vec());
                    }
                }
            }
            p1.push(P1ListColSummary {
                dict_overflow: c.dict_overflow,
                has_exc: c.has_exc,
                active_vals: active,
            });
        }
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let dst = unsafe { &mut *lists_out };
        dst.n = 0;
        match infer_lists_from_p1(has_parent, usize::from(base_nmeas), &cs, &p1) {
            Some(items) => {
                write_inferred_lists(dst, &items);
                // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
                unsafe { *ok_out = true };
            }
            None => {
                // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
                unsafe { *ok_out = false };
            }
        }
        Ok(())
    })
}

unsafe extern "C" fn add_enum_val_trampoline(
    ctx: *mut c_void,
    cand_idx: u32,
    s: *const core::ffi::c_char,
    len: u32,
) {
    // SAFETY: `ctx` points to a valid `&mut [EnumCandSet]` passed by `PgListInferHost`.
    let cands = unsafe { &mut *ctx.cast::<&mut [EnumCandSet]>() };
    if let Some(ec) = cands.get_mut(cand_idx as usize) {
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let bytes = unsafe { opt_slice(s.cast::<u8>(), len as usize) };
        ec.add(bytes);
    }
}

struct PgListInferHost {
    ctx: *mut c_void,
    scan_cb: ListScanPartCb,
}

impl ListInferHost for PgListInferHost {
    type Error = SiftError;

    fn scan_part_enums(
        &mut self,
        part_idx: u32,
        parent_leaf: u16,
        val_leaf: u16,
        cands: &mut [EnumCandSet],
    ) -> Result<(), SiftError> {
        let leaves: Vec<u16> = cands.iter().map(|c| c.leaf).collect();
        let mut bad: Vec<bool> = cands.iter().map(|c| c.bad).collect();
        let mut exact: Vec<bool> = cands.iter().map(|c| c.exact).collect();
        let mut slice_ref: &mut [EnumCandSet] = cands;
        crate::guard::host_try(|eb| {
            // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
            unsafe {
                (self.scan_cb)(
                    self.ctx,
                    part_idx,
                    parent_leaf,
                    val_leaf,
                    leaves.as_ptr(),
                    leaves.len() as u32,
                    bad.as_mut_ptr(),
                    exact.as_mut_ptr(),
                    (&mut slice_ref as *mut &mut [EnumCandSet]).cast(),
                    add_enum_val_trampoline,
                    eb,
                )
            }
        })?;
        for (i, ec) in cands.iter_mut().enumerate() {
            ec.bad |= bad[i];
            ec.exact &= exact[i];
        }
        Ok(())
    }
}

/// Executes `sift_f2s_lists_infer` in safe Rust using a per-part C callback.
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lists_infer(
    has_parent: bool,
    base_nmeas: u16,
    nparts: u32,
    cols: *const ListColMetaFfi,
    ncols: u32,
    scan_ctx: *mut c_void,
    scan_cb: ListScanPartCb,
    lists_out: *mut CSiftScopeListMeasures,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let cs = to_col_metas(unsafe { opt_slice(cols, ncols as usize) });
        let mut host = PgListInferHost {
            ctx: scan_ctx,
            scan_cb,
        };
        let items =
            infer_lists_from_parts(&mut host, has_parent, usize::from(base_nmeas), nparts, &cs)?;
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let dst = unsafe { &mut *lists_out };
        dst.n = 0;
        write_inferred_lists(dst, &items);
        Ok(())
    })
}

/// Computes `list_entry_mask` and deduped enum leaves for `decode_one_list`.
///
/// # Safety
/// `m`, `unique_out`, `el_of_enum_out`, and `nel_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_list_plan_decode_enums(
    m: *const CSiftScopeListMeasure,
    list_mask: SiftMeasMaskC,
    unique_out: *mut u16,
    el_of_enum_out: *mut i32,
    nel_out: *mut i32,
) {
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let lm = unsafe { &*m };
    let ne = usize::from(lm.nenums).min(LIST_ENUM_MAX);
    let leaves: Vec<u16> = lm.enums[..ne].iter().map(|e| e.leaf).collect();
    let slots: Vec<u16> = lm.enums[..ne].iter().map(|e| e.slot).collect();
    let mask = SiftMeasMask::new(list_mask.w[0], list_mask.w[1]);
    let (uniq, map) = plan_decode_enum_leaves(&leaves, &slots, mask);
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let u_dst = unsafe { opt_slice_mut(unique_out, LIST_ENUM_MAX) };
    u_dst[..uniq.len()].copy_from_slice(&uniq);
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let m_dst = unsafe { opt_slice_mut(el_of_enum_out, LIST_ENUM_MAX) };
    m_dst[..map.len()].copy_from_slice(&map);
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    unsafe { *nel_out = uniq.len() as i32 };
}

/// Locates the list-measure entry and kind (`0=avg, 1=cnt, 2=enum`) for measure slot `slot`.
///
/// # Safety
/// `lists`, `entry_idx_out`, `kind_out`, `enum_idx_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_list_find_slot(
    lists: *const CSiftScopeListMeasures,
    slot: u16,
    entry_idx_out: *mut i32,
    kind_out: *mut u8,
    enum_idx_out: *mut i32,
) -> bool {
    if lists.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let ms = to_measure_metas(unsafe { &*lists });
    let Some((ei, kind, en)) = find_list_slot_owner(&ms, slot) else {
        return false;
    };
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    unsafe {
        *entry_idx_out = ei as i32;
        *kind_out = kind;
        *enum_idx_out = en;
    }
    true
}

/// Returns the slot mask of one `SiftScopeListMeasure`.
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_list_entry_mask(
    m: *const CSiftScopeListMeasure,
) -> SiftMeasMaskC {
    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
    let lm = unsafe { &*m };
    let ne = usize::from(lm.nenums).min(LIST_ENUM_MAX);
    let slots: Vec<u16> = lm.enums[..ne].iter().map(|e| e.slot).collect();
    SiftMeasMaskC::from_wire(list_entry_slot_mask(lm.avg_slot, lm.cnt_slot, &slots))
}
