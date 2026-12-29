use core::cell::RefCell;
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
pub use sift_pg_base::abi::CSiftPartDesc;
use sift_pg_base::guard::opt_slice_mut;
use sift_table_am::vac_order::{VacPartMeta, order_vac_chunks};
use sift_table_am::vm_plan::{SIFT_VM_WORDS_PER_PAGE, vm_words_mark};
const _: () = assert!(size_of::<CSiftPartDesc>() == 312);
const _: () = assert!(offset_of!(CSiftPartDesc, part_gen) == 0);
const _: () = assert!(offset_of!(CSiftPartDesc, min_xid) == 32);
const _: () = assert!(offset_of!(CSiftPartDesc, nbytes) == 72);
const _: () = assert!(offset_of!(CSiftPartDesc, key_lo) == 80);
const _: () = assert!(offset_of!(CSiftPartDesc, key_hi) == 120);
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_order_chunks(
    chosen: *mut *const CSiftPartDesc,
    n: c_int,
    attached: *mut bool,
) {
    unsafe {
        if n <= 0 || chosen.is_null() || attached.is_null() {
            return;
        }
        let len = n as usize;
        let (chosen_slice, attached_slice) =
            (opt_slice_mut(chosen, len), opt_slice_mut(attached, len));
        let aged: Vec<*const CSiftPartDesc> = chosen_slice.to_vec();
        let metas: Vec<VacPartMeta> = aged
            .iter()
            .enumerate()
            .map(|(age, &p)| {
                let desc = &*p;
                VacPartMeta {
                    age,
                    nbytes: desc.nbytes,
                    key_lo: desc.key_lo,
                    key_hi: desc.key_hi,
                }
            })
            .collect();
        let out = order_vac_chunks(&metas);
        for ((dst_chosen, dst_attached), (&src_idx, &is_att)) in chosen_slice
            .iter_mut()
            .zip(attached_slice.iter_mut())
            .zip(out.order.iter().zip(out.attached.iter()))
        {
            if let Some(&ptr) = aged.get(src_idx) {
                *dst_chosen = ptr;
                *dst_attached = is_att;
            }
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftVmClearRange {
    pub lo: u32,
    pub hi: u32,
}
const _: () = assert!(size_of::<CSiftVmClearRange>() == 8);
pub use sift_abi::ffi::CItemPointerData;
const _: () = assert!(size_of::<CItemPointerData>() == 6);
thread_local! {
    static VM_TID_SPANS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}
pub unsafe fn sift_rs_vm_words_mark(words: *mut u64, base: u64, lo: u64, hi: u64) {
    let w = unsafe { opt_slice_mut(words, SIFT_VM_WORDS_PER_PAGE) };
    vm_words_mark(w, base, lo, hi);
}
