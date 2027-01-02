pub mod api;
pub mod codes;
pub mod core;
pub mod dec;
pub mod enc;
pub mod enc_str;
pub mod filter;
pub mod frame;
pub mod fsst;
pub mod part;
pub mod promo;
pub mod put;
pub mod str_simd;
pub mod vec;

/// An owned chunk of `scope_alloc`: in the arena of the scope, or in the current memory context.
#[derive(Debug)]
pub struct ScopeSlice<T> {
    at: ::core::ptr::NonNull<T>,
    len: usize,
}
impl<T: sift_pg_base::zero::FromZeros> ScopeSlice<T> {
    pub(crate) fn zeroed(len: usize) -> Result<Self, sift_host::SiftError> {
        let data = crate::storage::common::scope_alloc_t::<T>(len, true)?;
        let data = ::core::mem::ManuallyDrop::new(data);
        Ok(Self { at: data.at.cast(), len })
    }
}
impl<T: Copy> ScopeSlice<T> {
    pub(crate) fn filled(len: usize, value: T) -> Result<Self, sift_host::SiftError> {
        let mut data = crate::storage::common::scope_alloc_t::<T>(len, false)?;
        data.fill(::core::mem::MaybeUninit::new(value));
        let data = ::core::mem::ManuallyDrop::new(data);
        Ok(Self { at: data.at.cast(), len })
    }
}
impl<T> ScopeSlice<T> {
    /// # Safety
    /// `at` is a chunk of `scope_alloc` that holds `len` initialized values and that nothing else owns.
    pub(crate) fn adopt(at: Option<&mut [T]>) -> Result<Self, sift_host::SiftError> {
        let data = at.ok_or_else(|| sift_host::SiftError::invariant("missing allocation"))?;
        let len = data.len();
        let at = ::core::ptr::NonNull::from(data).cast();
        Ok(Self { at, len })
    }
    pub fn leak<'a>(self) -> &'a mut [T] {
        let data = ::core::mem::ManuallyDrop::new(self);
        unsafe { &mut *::core::ptr::slice_from_raw_parts_mut(data.at.as_ptr(), data.len) }
    }
}
impl<T> ::core::ops::Deref for ScopeSlice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: the chunk holds `len` values and this is its only owner.
        unsafe { sift_pg_base::guard::opt_slice(self.at.as_ptr(), self.len) }
    }
}
impl<T> ::core::ops::DerefMut for ScopeSlice<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: the chunk holds `len` values and this is its only owner.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.at.as_ptr(), self.len) }
    }
}
impl<T> Drop for ScopeSlice<T> {
    fn drop(&mut self) {
        // SAFETY: nothing else holds the chunk.
        unsafe { crate::f2::storage::common::scope_free(self.at.as_ptr().cast()) }
    }
}

#[derive(Debug)]
pub struct StringSlots<'a> {
    pub pointers: &'a mut [::core::mem::MaybeUninit<*const ::core::ffi::c_char>],
    pub lengths: &'a mut [::core::mem::MaybeUninit<u32>],
}
impl StringSlots<'_> {
    fn put(&mut self, i: usize, bytes: &[u8]) {
        self.pointers[i].write(bytes.as_ptr().cast());
        self.lengths[i].write(bytes.len() as u32);
    }
}
pub(crate) fn slots<T: Copy>(items: &mut [T]) -> &mut [::core::mem::MaybeUninit<T>] {
    unsafe { &mut *(::core::ptr::from_mut(items) as *mut [::core::mem::MaybeUninit<T>]) }
}
macro_rules! opt_slice_accessor {
    ($($name:ident($arg:ident: &$src:ty $(, $n:ident: usize)?) -> &[$elem:ty] => ($ptr:expr, $len:expr);)*) => {
        $(
            #[inline]
            pub(crate) fn $name($arg: &$src $(, $n: usize)?) -> &[$elem] {
                unsafe { sift_pg_base::guard::opt_slice($ptr, $len) }
            }
        )*
    };
}
opt_slice_accessor! {
    sb_bytes(s: &crate::f2::storage::abi::granule::CStringInfoData) -> &[u8] => (s.data.cast(), s.len.max(0) as usize);
    col_isnull(col: &crate::f2::storage::abi::base::CColIn, n: usize) -> &[bool] => (col.isnull, n);
    col_tags(col: &crate::f2::storage::abi::base::CColIn, n: usize) -> &[u8] => (col.tag, n);
    col_ints(col: &crate::f2::storage::abi::base::CColIn, n: usize) -> &[i64] => (col.i, n);
    col_f8(col: &crate::f2::storage::abi::base::CColIn, n: usize) -> &[f64] => (col.f, n);
    col_slens(col: &crate::f2::storage::abi::base::CColIn, n: usize) -> &[u32] => (col.slen, n);
    col_eoff(col: &crate::f2::storage::abi::base::CColIn, n: usize) -> &[u32] => (col.eoff, n);
    chunk_body_bytes(c: &crate::f2::storage::abi::granule::CChunk) -> &[u8] => (c.body.cast(), c.body_len as usize);
    granule_tids(in_: &crate::f2::storage::abi::granule::CGranuleIn) -> &[u64] => (in_.tid, in_.nrows.max(0) as usize);
    granule_cols(in_: &crate::f2::storage::abi::granule::CGranuleIn) -> &[crate::f2::storage::abi::base::CColIn] => (in_.cols, in_.ncols.max(0) as usize);
    granule_dicts(in_: &crate::f2::storage::abi::granule::CGranuleIn) -> &[*const sift_pg_col::host::types::CDictEnc] => (in_.dicts, in_.ncols.max(0) as usize);
    granule_part_fsst(in_: &crate::f2::storage::abi::granule::CGranuleIn) -> &[*const ::core::ffi::c_void] => (in_.part_fsst, in_.ncols.max(0) as usize);
    granule_part_cdict(in_: &crate::f2::storage::abi::granule::CGranuleIn) -> &[*const sift_abi::handles::ZstdCDict] => (in_.part_cdict, in_.ncols.max(0) as usize);
    rows_cols(rows: &crate::storage::l0::rowbuf::CRows) -> &[crate::f2::storage::abi::base::CColIn] => (rows.cols, rows.ncols.max(0) as usize);
    layout_offsets(lay: &crate::f2::storage::abi::granule_gp::CArrayLayout) -> &[u32] => (lay.offsets, lay.n_parents as usize + 1);
    vec_codes(vr: &crate::f2::storage::abi::granule_gp::CSiftVec, n: usize) -> &[u32] => (vr.data.cast(), n);
    vec_valid(vr: &crate::f2::storage::abi::granule_gp::CSiftVec, n: usize) -> &[u64] => (vr.valid, n.div_ceil(64));
    lazy_loaded(lg: &crate::f2::storage::granule::part::CLazyGranule) -> &[bool] => (lg.loaded, lg.nchunks as usize);
    part_dicts_entries(pd: &crate::f2::storage::granule::part::CPartDicts) -> &[crate::f2::storage::granule::part::CDictsEntry] => (pd.dir, pd.n as usize);
    part_dicts_slots(pd: &crate::f2::storage::granule::part::CPartDicts) -> &[crate::f2::storage::granule::part::CPartDict] => (pd.d, pd.n as usize);
}
#[inline]
pub(crate) fn pbuf_free(b: &mut crate::f2::storage::abi::base::CPartBuf) {
    if !b.data.is_null() {
        unsafe { crate::f2::storage::common::scope_free(b.data.cast()) };
        b.data = ::core::ptr::null_mut();
    }
}

#[derive(Debug)]
pub struct DecodedStrings {
    pub offsets: ScopeSlice<u32>,
    pub bytes: ScopeSlice<u8>,
}
impl DecodedStrings {
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(crate) fn decode(
        blob: &[u8],
        count: u32,
        dict: Option<&sift_abi::handles::ZstdDDict>,
    ) -> Result<Self, sift_host::SiftError> {
        unsafe {
            let (off, bytes) =
                crate::storage::abi::granule_gp::sift_r3_cc_decode_strs_dict_try(blob, i64::from(count), dict)?;
            let offsets = ScopeSlice::adopt(::core::ptr::slice_from_raw_parts_mut(off, count as usize + 1).as_mut())?;
            let len = offsets[count as usize] as usize;
            let bytes = ScopeSlice::adopt(::core::ptr::slice_from_raw_parts_mut(bytes.cast(), len).as_mut())?;
            Ok(Self { offsets, bytes })
        }
    }
}
