pub mod conn;
pub mod lock;
pub mod options;
pub mod preds;
pub mod preds_core;
pub mod rel;
pub mod relopts;
pub mod router;
#[unsafe(no_mangle)]
pub static sift_vtbl_table_col_am: sift_pg_base::FnTable<10> = sift_pg_base::FnTable([
    preds::sift_col_preds_keep as *const ::core::ffi::c_void,
    preds::sift_col_shape_op as *const ::core::ffi::c_void,
    preds::sift_rs_col_like_handed_pattern as *const ::core::ffi::c_void,
    preds::xtime_pair as *const ::core::ffi::c_void,
    rel::sift_col_plan_begin as *const ::core::ffi::c_void,
    rel::sift_cschema_same_leaves as *const ::core::ffi::c_void,
    router::sift_rs_col_default_class_inval as *const ::core::ffi::c_void,
    router::sift_rs_col_offers_order as *const ::core::ffi::c_void,
    router::sift_rs_col_translatecmptype as *const ::core::ffi::c_void,
    router::sift_rs_col_translatestrategy as *const ::core::ffi::c_void,
]);
