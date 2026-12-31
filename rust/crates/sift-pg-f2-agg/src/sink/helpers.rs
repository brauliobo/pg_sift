use crate::leaf::pg::{CSiftPlanPartList, cd_patch_iter_empty, cd_patch_next, key_row_present};
use crate::sink::slice::{
    OFF_E, OFF_ENT, OFF_GM, OFF_GV, OFF_LIST, OFF_N, OFF_PI, OFF_PLAN, OFF_POISON, SIFT_CDCOL_GROUP_REPLACE, pf, pspec,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_f2_agg::scan::{SIFT_COLTAG_ARRAY, SIFT_COLTAG_STRING, pull_holds_payload};
use sift_pg_agg_exec::f2_bridge_stream::CSiftF2Pull;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, sift_col_delta_patches_all, sift_col_delta_patches_of,
};
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartitionEntry, CSiftRowBuf};
use sift_pg_table::types::CSiftPlanSnapshot;
pub(crate) unsafe fn pull_poison_group_patches(p: *mut CSiftF2Pull) {
    unsafe {
        let gm = pf::<*const CSiftColDeltaGranMap>(p, OFF_GM);
        if gm.is_null() {
            return;
        }
        let n = pf::<u32>(p, OFF_N);
        let spec = pspec(p);
        let groups = opt_slice(spec.group, spec.ngroups.max(0) as usize);
        let poison_sl = opt_slice_mut(pf::<*mut u64>(p, OFF_POISON), (n as usize).div_ceil(64) + 1);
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
            for sg in groups {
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
                if touches {
                    break;
                }
            }
            if touches {
                let r = usize::from(de.row_ordinal);
                if let Some(w) = poison_sl.get_mut(r >> 6) {
                    *w |= 1u64 << (r & 63);
                }
            }
        }
    }
}
pub(crate) unsafe fn rowbuf_payload(rb: *const CSiftRowBuf, c: c_int, at: u32, len_out: *mut u32) -> *const c_char {
    unsafe {
        let r = &*rb;
        let (cu, au) = (c as usize, at as usize);
        let tag_col = opt_slice(r.tag, cu + 1).get(cu).copied().unwrap_or(ptr::null_mut());
        let xpay_col = opt_slice(r.xpay, cu + 1).get(cu).copied().unwrap_or(ptr::null_mut());
        if tag_col.is_null() || xpay_col.is_null() {
            return ptr::null();
        }
        let tg = opt_slice(tag_col, au + 1)[au];
        if !pull_holds_payload(tg, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
            return ptr::null();
        }
        let xplen_col = opt_slice(r.xplen, cu + 1)[cu];
        *len_out = opt_slice(xplen_col, au + 1)[au];
        opt_slice(xpay_col, au + 1)[au]
    }
}
pub(crate) unsafe fn rowbuf_key_present(rb: *const CSiftRowBuf, c: c_int, at: u32) -> bool {
    unsafe {
        let r = &*rb;
        let (cu, au) = (c as usize, at as usize);
        let isnull = opt_slice(opt_slice(r.isnull, cu + 1)[cu], au + 1)[au];
        let tag =
            opt_slice(r.tag, cu + 1).get(cu).and_then(|&col| opt_slice(col, au + 1).get(au).copied()).unwrap_or(0);
        key_row_present(isnull, tag)
    }
}
pub(crate) unsafe fn child_can_dict(p: *const CSiftF2Pull, leaf: c_int) -> bool {
    if leaf < 0 {
        return false;
    }
    let gv = unsafe { &*p.byte_add(OFF_GV).cast::<sift_pg_col::host::types::CGranuleView>() };
    if gv.hdr.is_null() {
        return false;
    }
    let hdr = unsafe { &*gv.hdr };
    if (leaf + 1) as u16 >= hdr.nchunks {
        return false;
    }
    let chunks_ptr: *const sift_pg_base::abi::sift_types::SiftChunkRef = unsafe { gv.hdr.add(1).cast() };
    let flags = unsafe { opt_slice(chunks_ptr, usize::from(hdr.nchunks))[(leaf + 1) as usize].flags };
    if (flags & crate::leaf::pg::SIFT_CHUNK_HAS_OVERFLOW) != 0 {
        return false;
    }
    let gm = unsafe { pf::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if !gm.is_null() {
        let mut it = cd_patch_iter_empty();
        unsafe { sift_col_delta_patches_of(&mut it, gm, (leaf + 1) as i16) };
        if !unsafe { cd_patch_next(&mut it) }.is_null() {
            return false;
        }
    }
    true
}
pub(crate) unsafe fn advance_part_check(p: *const CSiftF2Pull) -> Option<u64> {
    unsafe {
        if pf::<*const CSiftPartitionEntry>(p, OFF_E).is_null() {
            return None;
        }
        let pi = pf::<c_int>(p, OFF_PI);
        let list = pf::<*const CSiftPlanPartList>(p, OFF_LIST).as_ref()?;
        let parts = opt_slice(list.parts, list.nparts.max(0) as usize);
        usize::try_from(pi).ok().and_then(|i| parts.get(i)).map(|pt| pt.part_gen)
    }
}
pub fn plan_next_entry(plan: Option<&CSiftPlanSnapshot>, ent: c_int) -> Option<(&CSiftPlanSnapshot, usize)> {
    plan.filter(|p| ent >= 0 && ent < p.npartitions).map(|p| (p, ent as usize))
}
pub unsafe fn advance_entry_check<'a>(p: *const CSiftF2Pull) -> Option<(&'a CSiftPlanSnapshot, usize)> {
    unsafe { plan_next_entry(pf::<*const CSiftPlanSnapshot>(p, OFF_PLAN).as_ref(), pf::<c_int>(p, OFF_ENT)) }
}
