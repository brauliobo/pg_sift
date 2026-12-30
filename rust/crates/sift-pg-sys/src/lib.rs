#![no_std]
#![cfg(feature = "host-pg")]

use core::slice;

macro_rules! getter {
    ($name:ident, $field:ident, $owner:ident, $result:ty) => {
        /// # Safety
        #[doc = concat!("The pointer must address a live ", stringify!($owner), " with this field initialized and readable.")]
        #[inline(always)]
        pub unsafe fn $name(ptr: *const $owner) -> $result {
            // SAFETY: The host supplies the offset for this field of the caller's live object.
            unsafe { ptr.byte_add(pg_layout().$field).cast::<$result>().read() }
        }
    };
}

macro_rules! setter {
    ($name:ident, $field:ident, $owner:ident, $val:ty) => {
        /// # Safety
        #[doc = concat!("The pointer must address a live, exclusively writable ", stringify!($owner), " with this field writable.")]
        #[inline(always)]
        pub unsafe fn $name(ptr: *mut $owner, val: $val) {
            // SAFETY: The host supplies the offset for this field of the caller's live object.
            unsafe { ptr.byte_add(pg_layout().$field).cast::<$val>().write(val) }
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/layout.rs"));

unsafe extern "C" {
    static sift_pg_layout: SiftPgLayout;
}

#[inline(always)]
pub fn pg_layout() -> &'static SiftPgLayout {
    // SAFETY: The host defines immutable storage from the same pg_sys_layout.inc.
    unsafe { &sift_pg_layout }
}

/// # Safety
/// The list must be NIL or a live PostgreSQL list.
#[inline(always)]
pub unsafe fn pg_list_len(list: *const List) -> usize {
    if list.is_null() {
        return 0;
    }
    // SAFETY: A non-NIL list has a valid length.
    unsafe { pg_list_length(list) as usize }
}

/// # Safety
/// The list must be NIL or a live pointer list.
#[inline(always)]
pub unsafe fn pg_list_nth_ptr<T>(list: *const List, index: usize) -> Option<*mut T> {
    // SAFETY: the list contains pointer cells.
    unsafe {
        pg_list_nth_cell(list, index)
            .map(|cell| cell.byte_add(pg_layout().cell_ptr).cast::<*mut T>().read())
    }
}

/// # Safety
/// The list must be NIL or a live PostgreSQL list.
#[inline(always)]
pub unsafe fn pg_list_nth_cell(list: *const List, index: usize) -> Option<*mut ListCell> {
    // SAFETY: the indexed cell exists when index is below the live list length.
    unsafe {
        (index < pg_list_len(list))
            .then(|| pg_list_elements(list).byte_add(index * pg_layout().size_listcell))
    }
}

/// # Safety
/// The caller must have exclusive write access to both costs of a live path.
#[inline(always)]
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
#[inline(always)]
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

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ApField {
    offset: u32,
    size: u8,
    signed: u8,
}

#[repr(C)]
struct ApLayout {
    fields: *const ApField,
    nfields: usize,
    tags: *const [u8; 3],
    ntags: usize,
    invalid: u8,
}

unsafe extern "C" {
    static sift_ap_layout: ApLayout;
    static sift_pg_tag_codes: [u8; 1024];
    static sift_pg_rewrite_codes: [u8; 1024];
}

#[inline(always)]
pub fn pg_tag_code(tag: usize) -> u64 {
    // SAFETY: the host exports an immutable array with this extent.
    unsafe { tag_code(&sift_pg_tag_codes, tag) }
}

#[inline(always)]
pub fn pg_rewrite_codes() -> &'static [u8; 1024] {
    // SAFETY: the host exports an immutable array with this extent.
    unsafe { &sift_pg_rewrite_codes }
}

#[inline(always)]
pub fn pg_rewrite_tag_code(tag: usize) -> u64 {
    // SAFETY: the host exports an immutable array with this extent.
    unsafe { tag_code(&sift_pg_rewrite_codes, tag) }
}

#[inline(always)]
fn tag_code(codes: &[u8; 1024], tag: usize) -> u64 {
    let code = if tag < 1024 {
        // SAFETY: `tag < 1024 == codes.len()`.
        unsafe { *codes.as_ptr().add(tag) }
    } else {
        0
    };
    if code == 0 { 99 } else { u64::from(code) }
}

#[inline(always)]
pub fn pg_ap_tables() -> (&'static [ApField], &'static [[u8; 3]], u8) {
    // SAFETY: the immutable host layout arrays remain valid for the process lifetime.
    unsafe {
        let layout = &sift_ap_layout;
        let fields = if layout.fields.is_null() || layout.nfields == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(layout.fields, layout.nfields)
        };
        let tags = if layout.tags.is_null() || layout.ntags == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(layout.tags, layout.ntags)
        };
        (fields, tags, layout.invalid)
    }
}

#[inline(always)]
pub fn pg_ap_field(id: u16) -> ApField {
    // SAFETY: the immutable host table and length come from the same C array.
    let layout = unsafe { &sift_ap_layout };
    let idx = usize::from(id);
    if !layout.fields.is_null() && idx < layout.nfields {
        // SAFETY: `idx < layout.nfields` and `layout.fields` is static immutable storage.
        unsafe { *layout.fields.add(idx) }
    } else {
        ApField::element(0, false)
    }
}

#[inline(always)]
pub fn pg_ap_tags(tag: i32) -> [u8; 3] {
    // SAFETY: the host supplies one three-byte entry per tag up to ntags.
    let layout = unsafe { &sift_ap_layout };
    let idx = tag as usize;
    let [ast, plan, path] = if !layout.tags.is_null() && idx < layout.ntags {
        // SAFETY: `idx < layout.ntags` and `layout.tags` is static immutable storage.
        unsafe { *layout.tags.add(idx) }
    } else {
        [0, 0, 0]
    };
    [if ast == 0 { layout.invalid } else { ast }, plan, path]
}

impl ApField {
    #[inline(always)]
    pub fn element(size: u8, signed: bool) -> Self {
        Self {
            offset: 0,
            size,
            signed: u8::from(signed),
        }
    }

    #[inline(always)]
    pub fn addr(self, base: *mut u8) -> *mut u8 {
        if base.is_null() {
            base
        } else {
            base.wrapping_byte_add(self.offset as usize)
        }
    }

    /// # Safety
    /// A non-null base must have an initialized pointer-sized field at this offset.
    #[inline(always)]
    pub unsafe fn read_ptr(self, base: *const u8) -> u64 {
        if base.is_null() || (self.size == 0 && self.offset == 0) {
            return 0;
        }
        // SAFETY: caller guarantees this field is an initialized 8-byte pointer/u64.
        unsafe {
            base.wrapping_byte_add(self.offset as usize)
                .cast::<u64>()
                .read_unaligned()
        }
    }

    /// # Safety
    /// The field at a non-null base must contain an initialized pointer.
    #[inline(always)]
    pub unsafe fn read_pointer<T>(self, base: *const T) -> *mut T {
        if base.is_null() || (self.size == 0 && self.offset == 0) {
            return core::ptr::null_mut();
        }
        assert_eq!(usize::from(self.size), size_of::<*mut T>());
        let address = base.wrapping_byte_add(self.offset as usize);
        unsafe { address.cast::<*mut T>().read_unaligned() }
    }

    /// # Safety
    /// The field at a non-null base must be a writable pointer slot.
    #[inline(always)]
    pub unsafe fn write_pointer<T, U>(self, base: *mut T, value: *mut U) {
        if base.is_null() || (self.size == 0 && self.offset == 0) {
            return;
        }
        assert_eq!(usize::from(self.size), size_of::<*mut U>());
        let address = base.wrapping_byte_add(self.offset as usize);
        unsafe { address.cast::<*mut U>().write_unaligned(value) }
    }

    /// # Safety
    /// A non-null base must have initialized storage for this field.
    #[inline(always)]
    pub unsafe fn read(self, base: *const u8) -> u64 {
        if base.is_null() {
            return 0;
        }
        let p = base.wrapping_byte_add(self.offset as usize);
        // SAFETY: descriptor widths and offsets come from the host struct definition.
        unsafe {
            if self.size == 8 {
                return p.cast::<u64>().read_unaligned();
            }
            if self.size == 4 {
                return if self.signed != 0 {
                    p.cast::<i32>().read_unaligned() as u64
                } else {
                    p.cast::<u32>().read_unaligned() as u64
                };
            }
            match self.size {
                1 => p.cast::<u8>().read() as u64,
                2 if self.signed != 0 => p.cast::<i16>().read_unaligned() as u64,
                2 => p.cast::<u16>().read_unaligned() as u64,
                _ => 0,
            }
        }
    }

    /// # Safety
    /// A non-null base must allow exclusive writes to this field.
    #[inline(always)]
    pub unsafe fn write(self, base: *mut u8, value: u64) {
        if base.is_null() {
            return;
        }
        let p = base.wrapping_byte_add(self.offset as usize);
        // SAFETY: the caller owns the field and supplies its host representation.
        unsafe {
            match self.size {
                1 => p.cast::<u8>().write(value as u8),
                2 => p.cast::<u16>().write_unaligned(value as u16),
                4 => p.cast::<u32>().write_unaligned(value as u32),
                8 => p.cast::<u64>().write_unaligned(value),
                _ => {}
            }
        }
    }
}

/// # Safety
/// The set must be NULL or live and immutable for the returned lifetime.
#[inline(always)]
pub unsafe fn pg_bitmap_words<'a>(set: *const Bitmapset) -> &'a [usize] {
    if set.is_null() {
        return &[];
    }
    // SAFETY: PostgreSQL stores nwords machine words inline in each live set.
    unsafe {
        let nwords = pg_bitmap_nwords(set);
        if nwords <= 0 {
            return &[];
        }
        slice::from_raw_parts(
            set.byte_add(pg_layout().bitmap_words).cast(),
            nwords as usize,
        )
    }
}
