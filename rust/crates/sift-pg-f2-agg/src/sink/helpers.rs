//! Split from `sink_ext_patch.rs` (poison_group_patches, rowbuf/dict/advance helpers).

//! Rust-migrated patch, prefetch, granule-offer, part/entry/unit lifecycle helpers
//! for `sink_ext_*`, eliminating `src/col/f2/agg/f2as_sink_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_f2_agg::scan::{SIFT_COLTAG_ARRAY, SIFT_COLTAG_STRING, pull_holds_payload};

use crate::leaf::pg::CSiftPlanPartList;
use crate::leaf::pg::OFF_PLAN_NPARTITIONS;
use crate::leaf::pg::cd_patch_iter_empty;
use crate::leaf::pg::cd_patch_next;
use crate::leaf::pg::key_row_present;
use crate::leaf::pg::rd_off;
use crate::sink::slice::{
    OFF_E, OFF_ENT, OFF_GM, OFF_GV, OFF_LIST, OFF_N, OFF_PI, OFF_PLAN, OFF_POISON,
    SIFT_CDCOL_GROUP_REPLACE, pull_field, pull_spec,
};
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, sift_col_delta_patches_all, sift_col_delta_patches_of,
};
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartitionEntry, CSiftRowBuf};

#[inline]
/// Pure-Rust `poison_group_patches`.
pub(crate) unsafe fn pull_poison_group_patches(p: *mut c_void) {
    let gm = unsafe { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if gm.is_null() {
        return;
    }
    let n = unsafe { pull_field::<u32>(p, OFF_N) };
    let spec = unsafe { pull_spec(p) };
    let poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
    let mut it = cd_patch_iter_empty();
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    loop {
        let pt = unsafe { cd_patch_next(&mut it) };
        if pt.is_null() {
            break;
        }
        let de = unsafe { &*pt };
        if u32::from(de.row_ordinal) >= n {
            continue;
        }
        let mut touches = false;
        for g in 0..spec.ngroups.max(0) as usize {
            if touches {
                break;
            }
            let sg = unsafe { &*spec.group.add(g) };
            if sg.image != 0 {
                continue;
            }
            let gl = sg.leaf as i16;
            if (de.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || (gl >= 0 && de.attnum == gl + 1) {
                touches = true;
                break;
            }
            for c in 0..sg.nchild.max(0) as usize {
                let cl = sg.child[c].leaf as i16;
                if cl >= 0 && de.attnum == cl + 1 {
                    touches = true;
                    break;
                }
            }
        }
        if touches {
            let r = usize::from(de.row_ordinal);
            unsafe { *poison.add(r >> 6) |= 1u64 << (r & 63) };
        }
    }
}

/// Pure-Rust `rowbuf_payload`.
pub(crate) unsafe fn rowbuf_payload(
    rb: *const CSiftRowBuf,
    c: c_int,
    at: u32,
    len_out: *mut u32,
) -> *const c_char {
    let r = unsafe { &*rb };
    let cu = c as usize;
    let au = at as usize;
    if r.tag.is_null()
        || unsafe { (*r.tag.add(cu)).is_null() }
        || r.xpay.is_null()
        || unsafe { (*r.xpay.add(cu)).is_null() }
    {
        return ptr::null();
    }
    let tg = unsafe { *(*r.tag.add(cu)).add(au) };
    if !pull_holds_payload(tg, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
        return ptr::null();
    }
    unsafe {
        *len_out = *(*r.xplen.add(cu)).add(au);
        *(*r.xpay.add(cu)).add(au)
    }
}

/// Pure-Rust `rowbuf_key_present`.
pub(crate) unsafe fn rowbuf_key_present(rb: *const CSiftRowBuf, c: c_int, at: u32) -> bool {
    let r = unsafe { &*rb };
    let cu = c as usize;
    let au = at as usize;
    let isnull = unsafe { *(*r.isnull.add(cu)).add(au) };
    let tag = if !r.tag.is_null() && !unsafe { (*r.tag.add(cu)).is_null() } {
        unsafe { *(*r.tag.add(cu)).add(au) }
    } else {
        0
    };
    key_row_present(isnull, tag)
}

/// Pure-Rust check for `sift_r3_pg_sink_child_can_dict`.
pub(crate) unsafe fn child_can_dict(p: *const c_void, leaf: c_int) -> bool {
    if leaf < 0 {
        return false;
    }
    let gv = unsafe { p.byte_add(OFF_GV) };
    let hdr = unsafe { rd_off::<*const c_void>(gv, crate::leaf::pg::OFF_GV_HDR) };
    if hdr.is_null() {
        return false;
    }
    let nchunks = unsafe { rd_off::<u16>(hdr, crate::leaf::pg::OFF_GHDR_NCHUNKS) };
    if (leaf + 1) as u16 >= nchunks {
        return false;
    }
    let flags_off = crate::leaf::pg::OFF_GHDR_CHUNKS
        + ((leaf + 1) as usize) * crate::leaf::pg::CHUNK_REF_SIZE
        + crate::leaf::pg::OFF_CREF_FLAGS;
    let flags = unsafe { rd_off::<u16>(hdr, flags_off) };
    if (flags & crate::leaf::pg::SIFT_CHUNK_HAS_OVERFLOW) != 0 {
        return false;
    }
    let gm = unsafe { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if !gm.is_null() {
        let mut it = cd_patch_iter_empty();
        unsafe { sift_col_delta_patches_of(&mut it, gm, (leaf + 1) as i16) };
        if !unsafe { cd_patch_next(&mut it) }.is_null() {
            return false;
        }
    }
    true
}

/// Pure-Rust `sift_f2_pull_advance_part_check`.
pub(crate) unsafe fn advance_part_check(p: *const c_void) -> Option<u64> {
    let e = unsafe { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
    if e.is_null() {
        return None;
    }
    let pi = unsafe { pull_field::<c_int>(p, OFF_PI) };
    let list = unsafe { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
    if pi < list.nparts {
        Some(unsafe { (*list.parts.add(pi as usize)).part_gen })
    } else {
        None
    }
}

/// Pure-Rust `sift_f2_pull_advance_entry_check`.
pub(crate) unsafe fn advance_entry_check(p: *const c_void) -> bool {
    let ent = unsafe { pull_field::<c_int>(p, OFF_ENT) };
    let plan = unsafe { pull_field::<*const c_void>(p, OFF_PLAN) };
    let nparts = unsafe { rd_off::<c_int>(plan, OFF_PLAN_NPARTITIONS) };
    ent < nparts
}
