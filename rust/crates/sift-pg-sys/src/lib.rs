#![no_std]
#![cfg(feature = "host-pg")]

use core::ffi::c_void;

macro_rules! getter {
    ($name:ident, $field:ident, $owner:ident, $result:ty) => {
        /// # Safety
        #[doc = concat!("The pointer must address a live ", stringify!($owner), " with this field initialized and readable.")]
        #[inline]
        pub unsafe fn $name(ptr: *const $owner) -> $result {
            // SAFETY: The host supplies the offset for this field of the caller's live object.
            unsafe { ptr.byte_add(pg_layout().$field).cast::<$result>().read() }
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/layout.rs"));

unsafe extern "C" {
    static sift_pg_layout: SiftPgLayout;
}

#[inline]
pub fn pg_layout() -> &'static SiftPgLayout {
    // SAFETY: The host defines immutable storage from the same layout.def.
    unsafe { &sift_pg_layout }
}

/// # Safety
/// The list must be NIL or a live PostgreSQL list.
#[inline]
pub unsafe fn pg_list_len(list: *const List) -> usize {
    if list.is_null() {
        return 0;
    }
    // SAFETY: A non-NIL list has a valid length.
    unsafe { pg_list_length(list) as usize }
}

/// # Safety
/// The list must be NIL or a live pointer list.
#[inline]
pub unsafe fn pg_list_nth_ptr(list: *const List, index: usize) -> Option<*mut c_void> {
    // SAFETY: the list contains pointer cells.
    unsafe { pg_list_nth_cell(list, index).map(|cell| pg_cell_ptr(cell)) }
}

/// # Safety
/// The list must be NIL or a live PostgreSQL list.
#[inline]
pub unsafe fn pg_list_nth_cell(list: *const List, index: usize) -> Option<*mut ListCell> {
    // SAFETY: the indexed cell exists when index is below the live list length.
    unsafe {
        (index < pg_list_len(list))
            .then(|| pg_list_elements(list).byte_add(index * pg_layout().size_listcell))
    }
}

/// # Safety
/// The descriptor and its inline attributes must be live and initialized.
#[inline]
pub unsafe fn pg_tupdesc_attr(
    desc: *const TupleDescData,
    index: usize,
) -> Option<*const SiftAttribute> {
    // SAFETY: The caller supplies a live descriptor.
    if index >= unsafe { pg_tupdesc_natts(desc) } as usize {
        return None;
    }
    let layout = pg_layout();
    // SAFETY: PG 17 stores full attributes here, PG 18+ stores compact attributes.
    unsafe {
        Some(
            desc.byte_add(layout.attrs_offset + index * layout.size_siftattribute)
                .cast(),
        )
    }
}

/// # Safety
/// The caller must have exclusive write access to both costs of a live path.
#[inline]
pub unsafe fn pg_path_set_costs(path: *mut Path, startup: f64, total: f64) {
    let layout = pg_layout();
    // SAFETY: The host supplies both Cost offsets for this writable path.
    unsafe {
        path.byte_add(layout.path_startup)
            .cast::<f64>()
            .write(startup);
        path.byte_add(layout.path_total).cast::<f64>().write(total);
    }
}

/// # Safety
/// The descriptor must be live and index must name one of its attributes.
#[inline]
pub unsafe fn pg_tupdesc_full_attr(
    desc: *const TupleDescData,
    index: usize,
) -> *const FormData_pg_attribute {
    let layout = pg_layout();
    // SAFETY: The full attributes follow any compact array in the live descriptor.
    unsafe {
        let compact = pg_tupdesc_natts(desc) as usize * layout.compact_attr_stride;
        desc.byte_add(layout.attrs_offset + compact + index * layout.size_formdata_pg_attribute)
            .cast()
    }
}
