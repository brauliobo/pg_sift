use core::sync::atomic::AtomicU32;
use sift_shm::morsel::{Morsel, MorselHead, MorselQueue};

/// # Safety
/// The mapping contains an aligned header and one atomic start per part plus a sentinel.
/// It stays mapped for `'a`. Pass the layout count before init and None after publication.
pub unsafe fn morsel_queue_from_raw<'a>(head: *const MorselHead, parts: Option<u32>) -> MorselQueue<'a> {
    unsafe {
        let starts = head.add(1).cast::<AtomicU32>();
        let header = &*head;
        let len = parts.unwrap_or_else(|| header.n_parts()) as usize + 1;
        MorselQueue::new(header, sift_pg_base::guard::opt_slice(starts, len))
    }
}

pub unsafe extern "C" fn sift_morsel_claim(head: *const MorselHead, participant: u32, m: *mut Morsel) -> bool {
    let claimed = unsafe { morsel_queue_from_raw(head, None) }.claim(participant);
    if let Some(run) = claimed {
        unsafe { m.write(run) };
    }
    claimed.is_some()
}
