use core::sync::atomic::AtomicU32;
use sift_shm::morsel::{Morsel, MorselHead, MorselQueue};

/// Borrow a queue over `n_parts` parts that C or a shared segment holds.
///
/// # Safety
/// `head` is aligned and starts `MorselHead::size_for(n_parts)` initialized bytes that stay mapped
/// for `'a` and that everyone changes only through atomics.
#[inline]
pub unsafe fn morsel_queue_sized<'a>(head: *const MorselHead, n_parts: u32) -> MorselQueue<'a> {
    unsafe {
        let starts = head.add(1).cast::<AtomicU32>();
        let len = (n_parts as usize) + 1;
        MorselQueue::new(&*head, sift_pg_base::guard::opt_slice(starts, len))
    }
}

/// Borrow a queue that `MorselQueue::init` laid out before.
///
/// # Safety
/// As [`morsel_queue_sized`], for the part count stored in the queue.
#[inline]
pub unsafe fn morsel_queue<'a>(head: *const MorselHead) -> MorselQueue<'a> {
    unsafe { morsel_queue_sized(head, (*head).n_parts()) }
}

pub unsafe extern "C" fn sift_morsel_claim(head: *const MorselHead, participant: u32, m: *mut Morsel) -> bool {
    let claimed = unsafe { morsel_queue(head) }.claim(participant);
    if let Some(run) = claimed {
        unsafe { m.write(run) };
    }
    claimed.is_some()
}
