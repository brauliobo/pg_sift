use crate::leaf::pg::{
    CSiftPlanPartList, OFF_PLAN_NPARTITIONS, cd_patch_iter_empty, cd_patch_next, key_row_present,
    rd_off,
};
use crate::sink::slice::{
    OFF_E, OFF_ENT, OFF_GM, OFF_GV, OFF_LIST, OFF_N, OFF_PI, OFF_PLAN, OFF_POISON,
    SIFT_CDCOL_GROUP_REPLACE, pull_field, pull_spec,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_f2_agg::scan::{SIFT_COLTAG_ARRAY, SIFT_COLTAG_STRING, pull_holds_payload};
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, sift_col_delta_patches_all, sift_col_delta_patches_of,
};
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartitionEntry, CSiftRowBuf};
#[inline]
pub(crate) unsafe fn pull_poison_group_patches(p: *mut c_void) {
    unsafe {
        let gm = { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
        if gm.is_null() {
            return;
        }
        let n = pull_field::<u32>(p, OFF_N);
        let spec = pull_spec(p);
        let poison = pull_field::<*mut u64>(p, OFF_POISON);
        let mut it = cd_patch_iter_empty();
        sift_col_delta_patches_all(&mut it, gm);
        loop {
            let pt = cd_patch_next(&mut it);
            if pt.is_null() {
                break;
            }
            let de = &*pt;
            if u32::from(de.row_ordinal) >= n {
                continue;
            }
            let mut touches = false;
            for g in 0..spec.ngroups.max(0) as usize {
                if touches {
                    break;
                }
                let sg = &*spec.group.add(g);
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
                *poison.add(r >> 6) |= 1u64 << (r & 63);
            }
        }
    }
}
pub(crate) unsafe fn rowbuf_payload(
    rb: *const CSiftRowBuf,
    c: c_int,
    at: u32,
    len_out: *mut u32,
) -> *const c_char {
    unsafe {
        let r = &*rb;
        let (cu, au) = (c as usize, at as usize);
        if r.tag.is_null() || { (*r.tag.add(cu)).is_null() } || r.xpay.is_null() || {
            (*r.xpay.add(cu)).is_null()
        } {
            return ptr::null();
        }
        let tg = *(*r.tag.add(cu)).add(au);
        if !pull_holds_payload(tg, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
            return ptr::null();
        }
        *len_out = *(*r.xplen.add(cu)).add(au);
        *(*r.xpay.add(cu)).add(au)
    }
}
pub(crate) unsafe fn rowbuf_key_present(rb: *const CSiftRowBuf, c: c_int, at: u32) -> bool {
    unsafe {
        let r = &*rb;
        let (cu, au) = (c as usize, at as usize);
        let isnull = *(*r.isnull.add(cu)).add(au);
        let tag = if !r.tag.is_null() && !((*r.tag.add(cu)).is_null()) {
            *(*r.tag.add(cu)).add(au)
        } else {
            0
        };
        key_row_present(isnull, tag)
    }
}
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
pub(crate) unsafe fn advance_part_check(p: *const c_void) -> Option<u64> {
    unsafe {
        let e = { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
        if e.is_null() {
            return None;
        }
        let pi = pull_field::<c_int>(p, OFF_PI);
        let list = { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
        if pi < list.nparts {
            Some((*list.parts.add(pi as usize)).part_gen)
        } else {
            None
        }
    }
}
pub(crate) unsafe fn advance_entry_check(p: *const c_void) -> bool {
    unsafe {
        let ent = pull_field::<c_int>(p, OFF_ENT);
        let plan = { pull_field::<*const c_void>(p, OFF_PLAN) };
        let nparts = rd_off::<c_int>(plan, OFF_PLAN_NPARTITIONS);
        ent < nparts
    }
}
