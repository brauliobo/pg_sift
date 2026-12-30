use super::Oid;
use core::ffi::{c_char, c_void};

pub type Datum = usize;

const _: () = assert!(size_of::<Datum>() == 8);

macro_rules! by_value {
    ($($to:ident, $from:ident: $ty:ty;)*) => { $(
        #[inline(always)]
        pub const fn $to(value: $ty) -> Datum { value as Datum }
        #[inline(always)]
        pub const fn $from(datum: Datum) -> $ty { datum as $ty }
    )* };
}

by_value! {
    CharGetDatum, DatumGetChar: c_char;
    Int16GetDatum, DatumGetInt16: i16;
    Int32GetDatum, DatumGetInt32: i32;
    ObjectIdGetDatum, DatumGetObjectId: Oid;
}

#[inline(always)]
pub fn PointerGetDatum<T>(value: *const T) -> Datum {
    value.expose_provenance()
}

#[inline(always)]
pub fn DatumGetPointer<T>(datum: Datum) -> *mut T {
    core::ptr::with_exposed_provenance_mut(datum)
}

/// # Safety
/// `value` must point to an attribute of this storage: a readable value of `length` bytes when `by_value` is true.
#[inline(always)]
pub unsafe fn fetch_att(value: *const c_void, by_value: bool, length: i32) -> Datum {
    if !by_value {
        return PointerGetDatum(value);
    }
    // SAFETY: the caller names an aligned by-value attribute of this length.
    unsafe {
        match length {
            1 => CharGetDatum(value.cast::<c_char>().read()),
            2 => Int16GetDatum(value.cast::<i16>().read()),
            4 => Int32GetDatum(value.cast::<i32>().read()),
            8 => value.cast::<Datum>().read(),
            _ => unsupported_length(length),
        }
    }
}

#[cold]
unsafe fn unsupported_length(length: i32) -> ! {
    // SAFETY: the format takes one int.
    unsafe { super::raise(|| _ = super::errmsg_internal(c"unsupported byval length: %d".as_ptr(), length)) }
}

/// Raises an ERROR whose text `report` sets with errmsg_internal.
///
/// # Safety
/// Raises an error: nothing with a destructor may be live.
#[cold]
pub(super) unsafe fn raise(report: impl FnOnce()) -> ! {
    // SAFETY: errstart(ERROR) always starts a report, which errfinish ends with a jump.
    unsafe {
        super::errstart(super::ERROR, core::ptr::null());
        report();
        super::errfinish(concat!(file!(), "\0").as_ptr().cast::<c_char>(), line!() as i32, c"elog_error".as_ptr());
        core::hint::unreachable_unchecked()
    }
}
