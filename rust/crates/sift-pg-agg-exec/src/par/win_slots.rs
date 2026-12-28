use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_agg_exec::par::win_slots::{ParWinSlotRing, ParWinWantedArgs, par_win_wanted};
use sift_host::SiftError;
/// C-ABI mirror of `SiftParWinItem` (`src/agg/par/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParWinItem {
    pub n: u32,
    pub nparts: u32,
    pub pstart: *const u32,
    pub tag: *const u64,
    pub ord: *const *const i64,
    pub ord_null: *const *const u8,
    pub arg: *const *const i64,
    pub arg_null: *const *const u8,
    pub perm: *mut u32,
    pub tmp: *mut u32,
    pub peer: *mut u8,
    pub otag: *mut u64,
    pub res: *mut c_void,
    pub res_nulls: *mut bool,
}
#[derive(Debug)]
pub struct SiftRsParWinWantedArgs<'a0, 'a1, 'a2, 'a3> {
    pub has_winx: bool,
    pub partsort: bool,
    pub mode: u32,
    pub topk_active: bool,
    pub needs_frame_buf: bool,
    pub pool_threads: c_int,
    pub part_types: &'a0 [u32],
    pub ord_types: &'a1 [u32],
    pub func_ok: &'a2 [bool],
    pub func_range_frame: &'a3 [bool],
}
pub fn sift_rs_par_win_wanted(
    SiftRsParWinWantedArgs {
        has_winx,
        partsort,
        mode,
        topk_active,
        needs_frame_buf,
        pool_threads,
        part_types,
        ord_types,
        func_ok,
        func_range_frame,
    }: SiftRsParWinWantedArgs<'_, '_, '_, '_>,
) -> bool {
    par_win_wanted(ParWinWantedArgs {
        has_winx,
        partsort,
        mode,
        topk_active,
        needs_frame_buf,
        pool_threads,
        part_types,
        ord_types,
        func_ok,
        func_range_frame,
    })
}
#[derive(Debug)]
struct RsParWinRing {
    ring: ParWinSlotRing,
    ord_ptrs: Vec<Vec<*const i64>>,
    ord_null_ptrs: Vec<Vec<*const u8>>,
    arg_ptrs: Vec<Vec<*const i64>>,
    arg_null_ptrs: Vec<Vec<*const u8>>,
}
pub unsafe fn sift_rs_par_win_ring_new(
    nslots: u32,
    n_part: c_int,
    n_ord: c_int,
    nfuncs: c_int,
    has_arg: *const bool,
) -> *mut c_void {
    let ns = nslots as usize;
    let np = n_part.max(0) as usize;
    let no = n_ord.max(0) as usize;
    let nf = nfuncs.max(0) as usize;
    let ha = if nf == 0 || has_arg.is_null() {
        Vec::new()
    } else {
        unsafe { slice::from_raw_parts(has_arg, nf).to_vec() }
    };
    let ring = ParWinSlotRing::new(ns, np, no, ha);
    let state = Box::new(RsParWinRing {
        ring,
        ord_ptrs: (0..ns).map(|_| vec![ptr::null(); no]).collect(),
        ord_null_ptrs: (0..ns).map(|_| vec![ptr::null(); no]).collect(),
        arg_ptrs: (0..ns).map(|_| vec![ptr::null(); nf]).collect(),
        arg_null_ptrs: (0..ns).map(|_| vec![ptr::null(); nf]).collect(),
    });
    Box::into_raw(state).cast()
}
pub unsafe extern "C" fn sift_rs_par_win_ring_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RsParWinRing>()) });
    }
}
pub unsafe fn sift_rs_par_win_slot_clear(p: *mut c_void, slot_idx: u32) {
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    st.ring.slots[slot_idx as usize].clear_for_fill();
}
pub unsafe fn sift_rs_par_win_slot_shrink(p: *mut c_void, slot_idx: u32, target: u32) {
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    st.ring.slots[slot_idx as usize].shrink_if_oversized(target as usize);
}
pub unsafe fn sift_rs_par_win_starts_part(
    p: *const c_void,
    part_vals: *const i64,
    part_nulls: *const u8,
) -> bool {
    let (st, pv, pn) = unsafe {
        let st = &*p.cast::<RsParWinRing>();
        (
            st,
            slice::from_raw_parts(part_vals, st.ring.n_part),
            slice::from_raw_parts(part_nulls, st.ring.n_part),
        )
    };
    st.ring.starts_partition(pv, pn)
}
pub unsafe fn sift_rs_par_win_start_part(
    p: *mut c_void,
    slot_idx: u32,
    part_vals: *const i64,
    part_nulls: *const u8,
) {
    let (st, pv, pn) = unsafe {
        let st = &mut *p.cast::<RsParWinRing>();
        let np = st.ring.n_part;
        (
            st,
            slice::from_raw_parts(part_vals, np),
            slice::from_raw_parts(part_nulls, np),
        )
    };
    st.ring.slots[slot_idx as usize].start_partition();
    st.ring.set_partition_key(pv, pn);
}
#[derive(Debug)]
pub struct SiftRsParWinPushRowArgs {
    pub p: *mut c_void,
    pub slot_idx: u32,
    pub tag: u64,
    pub ord_vals: *const i64,
    pub ord_nulls: *const u8,
    pub arg_vals: *const i64,
    pub arg_nulls: *const u8,
    pub row_bytes_step: u64,
    pub max_part_bytes: u64,
}
pub unsafe fn sift_rs_par_win_push_row(
    SiftRsParWinPushRowArgs {
        p,
        slot_idx,
        tag,
        ord_vals,
        ord_nulls,
        arg_vals,
        arg_nulls,
        row_bytes_step,
        max_part_bytes,
    }: SiftRsParWinPushRowArgs,
) -> bool {
    let (st, ov, on, av, an) = unsafe {
        let st = &mut *p.cast::<RsParWinRing>();
        let (no, nf) = (st.ring.n_ord, st.ring.nfuncs);
        (
            st,
            if no == 0 {
                &[]
            } else {
                slice::from_raw_parts(ord_vals, no)
            },
            if no == 0 {
                &[]
            } else {
                slice::from_raw_parts(ord_nulls, no)
            },
            if nf == 0 {
                &[]
            } else {
                slice::from_raw_parts(arg_vals, nf)
            },
            if nf == 0 {
                &[]
            } else {
                slice::from_raw_parts(arg_nulls, nf)
            },
        )
    };
    st.ring.slots[slot_idx as usize].push_row(tag, ov, on, av, an, &st.ring.has_arg);
    st.ring.rows_in += 1;
    st.ring.part_bytes += row_bytes_step;
    st.ring.part_bytes > max_part_bytes
}
pub(super) unsafe fn spill_trailing(
    p: *mut c_void,
    slot_idx: u32,
    mut put: impl FnMut(u64, *const i64, *const u8, *const i64, *const u8) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    let (no, nf) = (st.ring.n_ord, st.ring.nfuncs);
    let slot = &mut st.ring.slots[slot_idx as usize];
    let from = slot.pstart[slot.nparts - 1] as usize;
    let end = slot.n;
    let mut ov = [0i64; 64];
    let mut on = [0u8; 64];
    let mut av = [0i64; 64];
    let mut an = [0u8; 64];
    for j in from..end {
        for k in 0..no {
            ov[k] = slot.ord[k][j];
            on[k] = slot.ord_null[k][j];
        }
        for f in 0..nf {
            if st.ring.has_arg[f] {
                av[f] = slot.arg[f][j];
                an[f] = slot.arg_null[f][j];
            }
        }
        put(
            slot.tag[j],
            ov.as_ptr(),
            on.as_ptr(),
            av.as_ptr(),
            an.as_ptr(),
        )?;
    }
    slot.truncate_trailing_partition();
    Ok(())
}
pub unsafe fn sift_rs_par_win_seal_slot(
    p: *mut c_void,
    slot_idx: u32,
    item_out: *mut CParWinItem,
) -> u32 {
    unsafe {
        let st = &mut *p.cast::<RsParWinRing>();
        let (idx, nf, no) = (slot_idx as usize, st.ring.nfuncs, st.ring.n_ord);
        let slot = &mut st.ring.slots[idx];
        slot.seal(nf);
        for k in 0..no {
            st.ord_ptrs[idx][k] = slot.ord[k].as_ptr();
            st.ord_null_ptrs[idx][k] = slot.ord_null[k].as_ptr();
        }
        for f in 0..nf {
            if st.ring.has_arg[f] {
                st.arg_ptrs[idx][f] = slot.arg[f].as_ptr();
                st.arg_null_ptrs[idx][f] = slot.arg_null[f].as_ptr();
            } else {
                st.arg_ptrs[idx][f] = ptr::null();
                st.arg_null_ptrs[idx][f] = ptr::null();
            }
        }
        *item_out = CParWinItem {
            n: slot.n as u32,
            nparts: slot.nparts as u32,
            pstart: slot.pstart.as_ptr(),
            tag: slot.tag.as_ptr(),
            ord: st.ord_ptrs[idx].as_ptr(),
            ord_null: st.ord_null_ptrs[idx].as_ptr(),
            arg: st.arg_ptrs[idx].as_ptr(),
            arg_null: st.arg_null_ptrs[idx].as_ptr(),
            perm: slot.perm.as_mut_ptr(),
            tmp: slot.tmp.as_mut_ptr(),
            peer: slot.peer.as_mut_ptr(),
            otag: slot.otag.as_mut_ptr(),
            res: slot.res_raw.as_mut_ptr().cast(),
            res_nulls: slot.res_nulls.as_mut_ptr(),
        };
        slot.n as u32
    }
}
pub unsafe fn sift_rs_par_win_slot_n(p: *const c_void, slot_idx: u32) -> u32 {
    let state = unsafe { &*p.cast::<RsParWinRing>() };
    state.ring.slots[slot_idx as usize].n as u32
}
