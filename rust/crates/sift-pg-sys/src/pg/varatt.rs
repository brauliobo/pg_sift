use super::{
    varatt_expanded, varatt_external, varatt_indirect, varattrib_1b, varattrib_1b_e, varattrib_4b__bindgen_ty_1,
    vartag_external,
};
use core::ffi::{c_char, c_void};
use core::mem::offset_of;

pub const VARHDRSZ_EXTERNAL: usize = offset_of!(varattrib_1b_e, va_data);
pub const VARATT_SHORT_MAX: usize = 0x7F;
const DATA_4B: usize = offset_of!(varattrib_4b__bindgen_ty_1, va_data);
const DATA_1B: usize = offset_of!(varattrib_1b, va_data);

#[cfg(target_endian = "big")]
compile_error!("the varlena headers are read as little-endian");

/// # Safety
/// Every function here takes a live varlena datum with an initialized header.
#[inline(always)]
unsafe fn first_byte(datum: *const c_void) -> u8 {
    // SAFETY: every varlena starts with one readable header byte.
    unsafe { datum.cast::<u8>().read() }
}

macro_rules! header_test {
    ($($name:ident: $byte:ident => $test:expr;)*) => { $(
        /// # Safety
        /// `datum` must address a live varlena.
        #[inline(always)]
        pub unsafe fn $name(datum: *const c_void) -> bool {
            // SAFETY: the caller passes a live varlena.
            let $byte = unsafe { first_byte(datum) };
            $test
        }
    )* };
}

header_test! {
    VARATT_IS_SHORT: byte => byte & 0x01 == 0x01;
    VARATT_IS_EXTERNAL: byte => byte == 0x01;
    VARATT_IS_COMPRESSED: byte => byte & 0x03 == 0x02;
}

/// # Safety
/// `datum` must address a live varlena.
#[inline(always)]
pub unsafe fn VARATT_IS_EXTERNAL_EXPANDED(datum: *const c_void) -> bool {
    // SAFETY: the caller passes a live varlena.
    unsafe {
        VARATT_IS_EXTERNAL(datum)
            && matches!(
                VARTAG_EXTERNAL(datum),
                vartag_external::VARTAG_EXPANDED_RO | vartag_external::VARTAG_EXPANDED_RW
            )
    }
}

/// # Safety
/// `datum` must address a live external varlena.
#[inline(always)]
pub unsafe fn VARTAG_EXTERNAL(datum: *const c_void) -> vartag_external {
    // SAFETY: an external varlena has a tag byte after its header byte.
    vartag_external(unsafe { (*datum.cast::<varattrib_1b_e>()).va_tag }.into())
}

#[inline(always)]
fn VARTAG_SIZE(tag: vartag_external) -> usize {
    match tag {
        vartag_external::VARTAG_INDIRECT => size_of::<varatt_indirect>(),
        vartag_external::VARTAG_EXPANDED_RO | vartag_external::VARTAG_EXPANDED_RW => size_of::<varatt_expanded>(),
        vartag_external::VARTAG_ONDISK => size_of::<varatt_external>(),
        _ => 0,
    }
}

/// # Safety
/// `datum` must address a live varlena.
#[inline(always)]
pub unsafe fn VARSIZE_ANY(datum: *const c_void) -> usize {
    // SAFETY: the first byte tells the header form, which is initialized in full.
    unsafe {
        match first_byte(datum) {
            0x01 => VARHDRSZ_EXTERNAL + VARTAG_SIZE(VARTAG_EXTERNAL(datum)),
            byte if byte & 0x01 != 0 => usize::from(byte >> 1),
            _ => VARSIZE(datum),
        }
    }
}

/// # Safety
/// `datum` must address a live varlena with a four-byte header.
#[inline(always)]
pub unsafe fn VARSIZE(datum: *const c_void) -> usize {
    // SAFETY: the caller passes an aligned varlena with a four-byte header.
    (unsafe { datum.cast::<u32>().read() } >> 2) as usize
}

/// # Safety
/// `datum` must address an aligned allocation of `size` bytes, at least the four-byte header.
#[inline(always)]
pub unsafe fn SET_VARSIZE(datum: *mut c_void, size: usize) {
    // SAFETY: the caller owns the header.
    unsafe { datum.cast::<u32>().write((size as u32) << 2) }
}

/// # Safety
/// `datum` must address an allocation of `size` bytes (< 128), at least the one-byte header.
#[inline(always)]
pub unsafe fn SET_VARSIZE_SHORT(datum: *mut c_void, size: usize) {
    // SAFETY: the caller owns the header.
    unsafe { datum.cast::<u8>().write(((size as u8) << 1) | 0x01) }
}

/// # Safety
/// `datum` must address a live varlena with a four-byte header.
#[inline(always)]
pub unsafe fn VARDATA(datum: *mut c_void) -> *mut u8 {
    // SAFETY: the payload starts after the four-byte header.
    unsafe { datum.byte_add(DATA_4B).cast() }
}

/// # Safety
/// `datum` must address a live varlena with a one-byte short header.
#[inline(always)]
pub unsafe fn VARDATA_SHORT(datum: *mut c_void) -> *mut u8 {
    // SAFETY: the payload starts after the one-byte header.
    unsafe { datum.byte_add(DATA_1B).cast() }
}

/// # Safety
/// `datum` must address a live varlena.
#[inline(always)]
pub unsafe fn VARSIZE_ANY_EXHDR(datum: *const c_void) -> usize {
    // SAFETY: the first byte tells the header form, which is initialized in full.
    unsafe {
        match first_byte(datum) {
            0x01 => VARTAG_SIZE(VARTAG_EXTERNAL(datum)),
            byte if byte & 0x01 != 0 => usize::from(byte >> 1) - DATA_1B,
            _ => VARSIZE(datum) - DATA_4B,
        }
    }
}

/// # Safety
/// `datum` must address a live varlena that is not external.
#[inline(always)]
pub unsafe fn VARDATA_ANY(datum: *const c_void) -> *const c_char {
    // SAFETY: the data follows the header of the live varlena.
    unsafe { datum.byte_add(if first_byte(datum) & 0x01 != 0 { DATA_1B } else { DATA_4B }).cast() }
}

/// # Safety
/// `datum` must address a live varlena.
#[inline(always)]
pub unsafe fn varatt_indirect_target(datum: *const super::varlena) -> Option<*const super::varlena> {
    // SAFETY: caller passes a live varlena; an external indirect header holds `varatt_indirect`.
    unsafe {
        let raw = datum.cast::<c_void>();
        if VARATT_IS_EXTERNAL(raw) && VARTAG_EXTERNAL(raw) == vartag_external::VARTAG_INDIRECT {
            let ind = raw.byte_add(VARHDRSZ_EXTERNAL).cast::<varatt_indirect>().read_unaligned();
            Some(ind.pointer)
        } else {
            None
        }
    }
}

/// # Safety
/// `datum` must address a live varlena.
#[inline(always)]
pub unsafe fn varatt_ext_or_comp(datum: *const super::varlena) -> bool {
    // SAFETY: caller passes a live varlena.
    unsafe {
        let raw = datum.cast::<c_void>();
        VARATT_IS_EXTERNAL(raw) || VARATT_IS_COMPRESSED(raw)
    }
}
