use super::{
    Datum, FormData_pg_attribute, HEAP_HASNULL, HEAP_NATTS_MASK, HeapTuple, HeapTupleData, HeapTupleHeaderData,
    OffsetNumber, TupleDesc,
};
use core::ffi::{c_int, c_void};

/// # Safety
/// `index` must name an attribute of the live descriptor.
#[inline(always)]
pub unsafe fn TupleDescAttr(descriptor: TupleDesc, index: usize) -> *mut FormData_pg_attribute {
    // SAFETY: the attributes follow the descriptor, and since 18 the compact attributes lie between them.
    unsafe {
        #[cfg(feature = "pg17")]
        let attributes = (&raw mut (*descriptor).attrs).cast::<FormData_pg_attribute>();
        #[cfg(not(feature = "pg17"))]
        let attributes = TupleDescCompactAttr(descriptor, (*descriptor).natts as usize).cast::<FormData_pg_attribute>();
        attributes.add(index)
    }
}

#[cfg(not(feature = "pg17"))]
/// # Safety
/// `index` must name an attribute of the live descriptor.
#[inline(always)]
pub unsafe fn TupleDescCompactAttr(descriptor: TupleDesc, index: usize) -> *mut super::CompactAttribute {
    // SAFETY: the compact attributes follow the descriptor.
    unsafe { (&raw mut (*descriptor).compact_attrs).cast::<super::CompactAttribute>().add(index) }
}

/// # Safety
/// `bits` must cover attribute `index`.
#[inline(always)]
pub unsafe fn att_isnull(index: usize, bits: *const u8) -> bool {
    // SAFETY: the caller passes a null bitmap that covers the attribute.
    unsafe { *bits.add(index >> 3) & (1 << (index & 7)) == 0 }
}

#[inline(always)]
pub const fn HeapTupleHeaderGetNatts(tuple: &HeapTupleHeaderData) -> c_int {
    tuple.t_infomask2 as c_int & HEAP_NATTS_MASK
}

#[inline(always)]
const fn has_infomask(tuple: &HeapTupleHeaderData, mask: i32) -> bool {
    tuple.t_infomask as i32 & mask != 0
}

/// # Safety
/// `tuple` must be a live tuple whose catalog struct is `T`.
#[inline(always)]
pub unsafe fn GETSTRUCT<T>(tuple: *const HeapTupleData) -> *mut T {
    // SAFETY: the data starts t_hoff bytes after the header.
    unsafe { (*tuple).t_data.byte_add(usize::from((*(*tuple).t_data).t_hoff)).cast() }
}

/// The position of a versioned datum, which came with a minor release: postgres/shim.c compares it where the headers have it.
pub const VersionedDatumOffsetNumber: OffsetNumber = 0xfffc;

unsafe extern "C-unwind" {
    fn sift_shim_datum_check(tuple: *mut HeapTupleHeaderData, descriptor: TupleDesc);
}

/// # Safety
/// `tuple` must be a live tuple of `descriptor`. Can raise an error.
#[inline(always)]
pub unsafe fn heap_getattr(tuple: HeapTuple, attribute: c_int, descriptor: TupleDesc, is_null: &mut bool) -> Datum {
    // SAFETY: the caller passes a tuple and its descriptor.
    unsafe {
        let header = &*(*tuple).t_data;
        if header.t_ctid.ip_posid == VersionedDatumOffsetNumber {
            sift_shim_datum_check((*tuple).t_data, descriptor);
        }
        if attribute <= 0 {
            super::heap_getsysattr(tuple, attribute, descriptor, is_null)
        } else if attribute > HeapTupleHeaderGetNatts(header) {
            super::getmissingattr(descriptor, attribute, is_null)
        } else {
            fastgetattr(tuple, attribute, descriptor, is_null)
        }
    }
}

/// # Safety
/// `attribute` must be a positive attribute number the live tuple stores. Can raise an error.
#[inline(always)]
unsafe fn fastgetattr(tuple: HeapTuple, attribute: c_int, descriptor: TupleDesc, is_null: &mut bool) -> Datum {
    let index = (attribute - 1) as usize;
    // SAFETY: the caller names an attribute stored in this tuple.
    unsafe {
        let header = (*tuple).t_data;
        if has_infomask(&*header, HEAP_HASNULL) {
            *is_null = att_isnull(index, (&raw const (*header).t_bits).cast());
            return if *is_null { 0 } else { super::nocachegetattr(tuple, attribute, descriptor) };
        }
        *is_null = false;
        #[cfg(feature = "pg17")]
        let layout = &*TupleDescAttr(descriptor, index);
        #[cfg(not(feature = "pg17"))]
        let layout = &*TupleDescCompactAttr(descriptor, index);
        if layout.attcacheoff < 0 {
            return super::nocachegetattr(tuple, attribute, descriptor);
        }
        let value = header.byte_add(usize::from((*header).t_hoff) + layout.attcacheoff as usize).cast::<c_void>();
        super::fetch_att(value, layout.attbyval, layout.attlen.into())
    }
}
