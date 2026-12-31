use core::ffi::c_int;
use core::mem::{offset_of, size_of};
pub use sift_pg_base::abi::CSiftPartDesc;
use sift_pg_base::guard::opt_slice_mut;
use sift_table_am::vac_order::{VacPartMeta, order_vac_chunks};
const _: () = assert!(size_of::<CSiftPartDesc>() == 312);
const _: () = assert!(offset_of!(CSiftPartDesc, part_gen) == 0);
const _: () = assert!(offset_of!(CSiftPartDesc, min_xid) == 32);
const _: () = assert!(offset_of!(CSiftPartDesc, nbytes) == 72);
const _: () = assert!(offset_of!(CSiftPartDesc, key_lo) == 80);
const _: () = assert!(offset_of!(CSiftPartDesc, key_hi) == 120);

fn vac_order_chunks_inner(chosen: &mut [&CSiftPartDesc], attached: &mut [bool]) {
    let aged: Vec<&CSiftPartDesc> = chosen.to_vec();
    let mut metas = Vec::with_capacity(aged.len());
    for (age, desc) in aged.iter().enumerate() {
        metas.push(VacPartMeta { age, nbytes: desc.nbytes, key_lo: desc.key_lo, key_hi: desc.key_hi });
    }
    let out = order_vac_chunks(&metas);
    for (idx, (dst_chosen, dst_attached)) in chosen.iter_mut().zip(attached.iter_mut()).enumerate() {
        if let Some(&src_idx) = out.order.get(idx)
            && let Some(&desc) = aged.get(src_idx)
        {
            *dst_chosen = desc;
            *dst_attached = out.attached[idx];
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_order_chunks(chosen: *mut *const CSiftPartDesc, n: c_int, attached: *mut bool) {
    if n <= 0 || chosen.is_null() || attached.is_null() {
        return;
    }
    let len = n as usize;
    // SAFETY: caller provides `len` initialized `CSiftPartDesc` pointers and `len` writable `bool`s.
    let (chosen_slice, attached_slice) =
        unsafe { (opt_slice_mut(chosen.cast::<&CSiftPartDesc>(), len), opt_slice_mut(attached, len)) };
    vac_order_chunks_inner(chosen_slice, attached_slice);
}

pub use sift_abi::ffi::CItemPointerData;
const _: () = assert!(size_of::<CItemPointerData>() == 6);
