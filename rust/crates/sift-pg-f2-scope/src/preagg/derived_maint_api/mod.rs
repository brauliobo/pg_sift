pub mod check;
pub mod inspect;
pub mod maint_step;
pub mod reclaim;
pub mod refresh;
pub mod step;
pub mod tail;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_derived_maint_api: sift_pg_base::FnTable<6> =
    sift_pg_base::FnTable([
        inspect::sift_derived_inspect_parts as *const ::core::ffi::c_void,
        inspect::sift_derived_note_unusable as *const ::core::ffi::c_void,
        inspect::sift_derived_status as *const ::core::ffi::c_void,
        maint_step::sift_derived_maintain as *const ::core::ffi::c_void,
        maint_step::sift_derived_step as *const ::core::ffi::c_void,
        maint_step::sift_derived_wants_restart as *const ::core::ffi::c_void,
    ]);
