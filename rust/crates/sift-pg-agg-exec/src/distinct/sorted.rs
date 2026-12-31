use crate::distinct::group_keys::GroupKeys;
use crate::host::{
    sift_bsort_bytes_cmp, sift_bsort_end, sift_bsort_spilled_bytes, sift_rs_bsort_begin_raw, sift_rs_bsort_finish,
    sift_rs_bsort_next_raw, sift_rs_bsort_put_bytes, sift_rs_bsort_put_raw,
};
use crate::shared::plan::order_bsort::CSiftBlockSort;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr;
use sift_agg_exec::distinct_pack::{DIST_PACK_MAX, dist_group_bytes, dist_unpack};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;

/// Sorts packed records of a slot, a group and a value: groups by their hash, and each value of a hash together.
#[derive(Debug)]
pub struct GroupedOrder {
    pub keys: GroupKeys,
    pub has_group: bool,
}

/// Records that a sort takes in, orders and gives back. Dropping it removes its files.
#[derive(Debug)]
pub struct SortedRecords<'a> {
    sort: *mut CSiftBlockSort,
    by_bytes: bool,
    borrowed: PhantomData<(McxtRef<'a>, &'a GroupedOrder)>,
}

impl<'a> SortedRecords<'a> {
    /// Sorts in `cx` within `budget` bytes, by `order` or else by the bytes of the records.
    pub fn begin(cx: McxtRef<'a>, budget: u64, order: Option<&'a GroupedOrder>) -> Result<Self, SiftError> {
        let (compare, arg) = match order {
            Some(order) => (compare_grouped as _, ptr::from_ref(order).cast_mut().cast()),
            None => (sift_bsort_bytes_cmp as _, ptr::null_mut()),
        };
        let mut sort = ptr::null_mut();
        let cx = ptr::from_ref(cx).cast_mut().cast();
        // SAFETY: the context and the order outlive the sort.
        unsafe { host_result!(sift_rs_bsort_begin_raw(cx, budget, -1, false, true, Some(compare), arg, &mut sort)) }?;
        Ok(Self { sort, by_bytes: order.is_none(), borrowed: PhantomData })
    }

    pub fn put(&mut self, record: &[u8]) -> Result<(), SiftError> {
        let (data, len) = (record.as_ptr(), record.len() as u32);
        // SAFETY: the sort is open and copies the record.
        unsafe {
            if self.by_bytes {
                host_result!(sift_rs_bsort_put_bytes(self.sort, data, len))
            } else {
                host_result!(sift_rs_bsort_put_raw(self.sort, 0, data, len))
            }
        }
    }

    /// Ends the input. The records come back from the smallest on.
    pub fn finish(&mut self) -> Result<(), SiftError> {
        // SAFETY: the sort is open.
        unsafe { host_result!(sift_rs_bsort_finish(self.sort)) }
    }

    pub fn next_record(&mut self) -> Result<Option<&[u8]>, SiftError> {
        let (mut data, mut len, mut has_row) = (ptr::null(), 0, false);
        // SAFETY: the sort is open, and a record stays in place until the next call.
        unsafe {
            host_result!(sift_rs_bsort_next_raw(self.sort, &mut data, &mut len, &mut has_row))?;
            Ok(has_row.then(|| opt_slice(data, len as usize)))
        }
    }

    pub fn spilled_bytes(&self) -> u64 {
        // SAFETY: the sort is open.
        unsafe { sift_bsort_spilled_bytes(self.sort) }
    }
}

impl Drop for SortedRecords<'_> {
    fn drop(&mut self) {
        // SAFETY: this type owns the sort.
        unsafe { sift_bsort_end(self.sort) };
    }
}

unsafe extern "C" fn compare_grouped(
    a: *const u8,
    alen: u32,
    _ak0: u64,
    b: *const u8,
    blen: u32,
    _bk0: u64,
    order: *mut c_void,
) -> c_int {
    sift_pg_base::ffi_catch_keep!(0, {
        // SAFETY: the sort passes two of its records and the order that it was opened with.
        let (order, a, b) =
            unsafe { (&*order.cast::<GroupedOrder>(), opt_slice(a, alen as usize), opt_slice(b, blen as usize)) };
        order.compare(a, b) as c_int
    })
}

impl GroupedOrder {
    fn compare(&self, a: &[u8], b: &[u8]) -> Ordering {
        let (mut a_room, mut b_room) = ([0; DIST_PACK_MAX], [0; DIST_PACK_MAX]);
        let (a, b) = (dist_unpack(a, &mut a_room), dist_unpack(b, &mut b_room));
        if self.keys.are_bytes() {
            return a.cmp(b);
        }
        let ((a_slot, a_key), (b_slot, b_key)) = (a.split_at(4), b.split_at(4));
        let group_len = |key: &[u8]| if self.has_group { dist_group_bytes(key) } else { 0 };
        let ((a_group, a_value), (b_group, b_value)) =
            (a_key.split_at(group_len(a_key)), b_key.split_at(group_len(b_key)));
        a_slot
            .cmp(b_slot)
            .then_with(|| self.keys.hash(a_group).cmp(&self.keys.hash(b_group)))
            .then_with(|| a_value.cmp(b_value))
            .then_with(|| a_group.cmp(b_group))
    }
}
