use core::ffi::c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct HostCallback {
    pub function: *const c_void,
    pub argument: *mut c_void,
}

pub mod api;
pub mod cache;
pub mod check;
pub mod dml;
pub mod entry;
pub mod host;
pub mod journal;
pub mod leaf;
pub mod maint;
pub mod ops;
pub mod pg_prims;
pub mod plan;
pub mod rel;
pub mod scan;
pub mod scope_api;
pub mod stor;
pub mod tail;
pub mod trampolines;
pub mod view;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root: sift_pg_base::FnTable<14> = sift_pg_base::FnTable([
    entry::sift_f2_key_trusted_gen as *const (),
    entry::sift_f2_pending_index_head as *const (),
    entry::sift_f2_spec_key_sig as *const (),
    scope_api::sift_chunk_put_tids as *const (),
    scope_api::sift_chunk_tids_head as *const (),
    scope_api::sift_prefix_get_head as *const (),
    scope_api::sift_prefix_put_head as *const (),
    scope_api::sift_skip_join as *const (),
    trampolines::sift_f2_pin_exc as *const (),
    trampolines::sift_f2_pin_range_zone as *const (),
    trampolines::sift_f2_scan_pin as *const (),
    trampolines::sift_part_prefer_extents as *const (),
    trampolines::sift_part_release_preferred as *const (),
    view::sift_f2_view_numeric_exception as *const (),
]);

pub(crate) fn root_call(rel: &sift_abi::HostRel, f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    unsafe { sift_pg_base::pg::frame::pg_result(rel.as_ptr(), f) };
}

pub(crate) fn root_call_out<T>(
    rel: &sift_abi::HostRel,
    default: T,
    f: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}

pub(crate) fn root_global_call(f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    unsafe { sift_pg_base::pg::frame::global::result(f) };
}

pub(crate) fn root_global_call_out<T>(default: T, f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}

const _: () = {
    use sift_pg_table::types::CSiftF2Store;
    assert!(core::mem::size_of::<CSiftF2Store>() == 592);
    assert!(core::mem::offset_of!(CSiftF2Store, relid) == 0);
    assert!(core::mem::offset_of!(CSiftF2Store, locator) == 4);
    assert!(core::mem::offset_of!(CSiftF2Store, host) == 16);
    assert!(core::mem::offset_of!(CSiftF2Store, cx) == 24);
    assert!(core::mem::offset_of!(CSiftF2Store, row_cx) == 32);
    assert!(core::mem::offset_of!(CSiftF2Store, opts) == 40);
    assert!(core::mem::offset_of!(CSiftF2Store, schema) == 136);
    assert!(core::mem::offset_of!(CSiftF2Store, schema_hash) == 176);
    assert!(core::mem::offset_of!(CSiftF2Store, ncols) == 180);
    assert!(core::mem::offset_of!(CSiftF2Store, natts) == 184);
    assert!(core::mem::offset_of!(CSiftF2Store, att_first) == 192);
    assert!(core::mem::offset_of!(CSiftF2Store, kinds) == 208);
    assert!(core::mem::offset_of!(CSiftF2Store, has_keys) == 272);
    assert!(core::mem::offset_of!(CSiftF2Store, key_cols) == 276);
    assert!(core::mem::offset_of!(CSiftF2Store, nkey) == 292);
    assert!(core::mem::offset_of!(CSiftF2Store, time_unit) == 296);
    assert!(core::mem::offset_of!(CSiftF2Store, nscopes) == 320);
    assert!(core::mem::offset_of!(CSiftF2Store, scopes) == 328);
    assert!(core::mem::offset_of!(CSiftF2Store, nconns) == 336);
    assert!(core::mem::offset_of!(CSiftF2Store, conns) == 344);
    assert!(core::mem::offset_of!(CSiftF2Store, npackers) == 360);
    assert!(core::mem::offset_of!(CSiftF2Store, spec) == 408);
    assert!(core::mem::offset_of!(CSiftF2Store, host_data) == 584);
};

/// Checked safe slice and borrowed-context accessors for `CSiftF2Store`.
pub trait F2StoreExt {
    fn ncols_usize(&self) -> usize;
    fn natts_usize(&self) -> usize;
    fn nkey_usize(&self) -> usize;
    fn nscopes_usize(&self) -> usize;
    fn nconns_usize(&self) -> usize;
    fn npackers_usize(&self) -> usize;
    fn key_cols_slice(&self) -> &[u16];
    fn spec_ref(&self) -> &sift_pg_base::abi::sift_types::CSiftPartSpec;
    fn cx_ref(&self) -> Option<&sift_abi::HostMemCtx>;
    fn row_cx_ref(&self) -> Option<&sift_abi::HostMemCtx>;
    fn schema_ref(&self) -> Option<&sift_pg_table::types::CSiftColSchema>;
    fn kinds_slice(&self) -> &[i32];
    fn hints_slice(&self) -> &[u8];
    fn scales_slice(&self) -> &[u8];
    fn parent_slice(&self) -> &[i16];
    fn leaf_attno_slice(&self) -> &[i16];
    fn key_leaf_slice(&self) -> &[bool];
    fn key_len_slice(&self) -> &[u16];
    fn key_attno_slice(&self) -> &[i16];
    fn opfamily_slice(&self) -> &[u32];
    fn eq_opno_slice(&self) -> &[u32];
}

macro_rules! f2_store_slices {
    ($( $method:ident -> $field:ident : $ty:ty ),* $(,)?) => {
        $(
            #[inline]
            fn $method(&self) -> &[$ty] {
                unsafe { sift_pg_base::guard::opt_slice(self.$field, self.ncols_usize()) }
            }
        )*
    };
}

impl F2StoreExt for sift_pg_table::types::CSiftF2Store {
    #[inline]
    fn ncols_usize(&self) -> usize {
        if self.ncols <= 0 { 0 } else { self.ncols as usize }
    }
    #[inline]
    fn natts_usize(&self) -> usize {
        if self.natts <= 0 { 0 } else { self.natts as usize }
    }
    #[inline]
    fn nkey_usize(&self) -> usize {
        if self.nkey <= 0 { 0 } else { self.nkey as usize }
    }
    #[inline]
    fn nscopes_usize(&self) -> usize {
        if self.nscopes <= 0 { 0 } else { self.nscopes as usize }
    }
    #[inline]
    fn nconns_usize(&self) -> usize {
        if self.nconns <= 0 { 0 } else { self.nconns as usize }
    }
    #[inline]
    fn npackers_usize(&self) -> usize {
        if self.npackers <= 0 { 0 } else { self.npackers as usize }
    }
    #[inline]
    fn key_cols_slice(&self) -> &[u16] {
        let n = self.nkey_usize().min(self.key_cols.len());
        &self.key_cols[..n]
    }
    #[inline]
    fn spec_ref(&self) -> &sift_pg_base::abi::sift_types::CSiftPartSpec {
        &self.spec
    }
    #[inline]
    fn cx_ref(&self) -> Option<&sift_abi::HostMemCtx> {
        unsafe { self.cx.as_ref() }
    }
    #[inline]
    fn row_cx_ref(&self) -> Option<&sift_abi::HostMemCtx> {
        unsafe { self.row_cx.as_ref() }
    }
    #[inline]
    fn schema_ref(&self) -> Option<&sift_pg_table::types::CSiftColSchema> {
        unsafe { self.schema.as_ref() }
    }
    f2_store_slices! {
        kinds_slice -> kinds: i32,
        hints_slice -> hints: u8,
        scales_slice -> scales: u8,
        parent_slice -> parent: i16,
        leaf_attno_slice -> leaf_attno: i16,
        key_leaf_slice -> key_leaf: bool,
        key_len_slice -> key_len: u16,
        key_attno_slice -> key_attno: i16,
        opfamily_slice -> opfamily: u32,
        eq_opno_slice -> eq_opno: u32,
    }
}

pub(super) fn required_cstr<'a>(
    value: Option<sift_pg_base::pg::borrow::PgRef<'a, core::ffi::c_char>>,
) -> Result<&'a core::ffi::CStr, sift_host::SiftError> {
    let value = value.ok_or_else(|| sift_host::SiftError::invariant("missing storage text"))?;
    Ok(unsafe { core::ffi::CStr::from_ptr(value.as_ptr()) })
}
