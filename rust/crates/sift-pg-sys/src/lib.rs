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
    // SAFETY: The host defines immutable storage from the same pg_sys_layout.inc.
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
    static sift_pg_tag_codes: *const u8;
    static sift_pg_tag_count: usize;
}

#[inline]
pub fn pg_tag_code(tag: usize) -> u64 {
    // SAFETY: Both symbols describe the same immutable, tag-indexed host array.
    unsafe {
        if tag < sift_pg_tag_count {
            let code = *sift_pg_tag_codes.add(tag);
            if code != 0 {
                return u64::from(code);
            }
        }
    }
    99
}

#[inline]
pub fn pg_ap_field(id: u16) -> ApField {
    let index = usize::from(id);
    // SAFETY: the immutable host table and length come from the same C array.
    unsafe {
        if index < sift_ap_layout.nfields {
            *sift_ap_layout.fields.add(index)
        } else {
            ApField::element(0, false)
        }
    }
}

#[inline]
pub fn pg_ap_tags(tag: i32) -> [u8; 3] {
    let index = tag as usize;
    // SAFETY: the host supplies one three-byte entry per tag up to ntags.
    unsafe {
        let [ast, plan, path] = if index < sift_ap_layout.ntags {
            *sift_ap_layout.tags.add(index)
        } else {
            [0; 3]
        };
        [
            if ast == 0 {
                sift_ap_layout.invalid
            } else {
                ast
            },
            plan,
            path,
        ]
    }
}

impl ApField {
    #[inline]
    pub fn element(size: u8, signed: bool) -> Self {
        Self {
            offset: 0,
            size,
            signed: u8::from(signed),
        }
    }

    #[inline]
    pub fn addr(self, base: *mut c_void) -> *mut c_void {
        if base.is_null() {
            base
        } else {
            base.wrapping_byte_add(self.offset as usize)
        }
    }

    /// # Safety
    /// A non-null base must have initialized storage for this field.
    #[inline]
    pub unsafe fn read(self, base: *const c_void) -> u64 {
        if base.is_null() {
            return 0;
        }
        let p = base.wrapping_byte_add(self.offset as usize);
        // SAFETY: descriptor widths and offsets come from the host struct definition.
        unsafe {
            match self.size {
                1 => p.cast::<u8>().read() as u64,
                2 if self.signed != 0 => p.cast::<i16>().read_unaligned() as u64,
                2 => p.cast::<u16>().read_unaligned() as u64,
                4 if self.signed != 0 => p.cast::<i32>().read_unaligned() as u64,
                4 => p.cast::<u32>().read_unaligned() as u64,
                8 => p.cast::<u64>().read_unaligned(),
                _ => 0,
            }
        }
    }

    /// # Safety
    /// A non-null base must allow exclusive writes to this field.
    #[inline]
    pub unsafe fn write(self, base: *mut c_void, value: u64) {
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
