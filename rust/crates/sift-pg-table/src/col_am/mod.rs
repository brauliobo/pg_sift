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
    preds::sift_col_preds_keep as *const (),
    preds::sift_col_shape_op as *const (),
    preds::sift_rs_col_like_handed_pattern as *const (),
    preds::xtime_pair as *const (),
    rel::sift_col_plan_begin as *const (),
    rel::sift_cschema_same_leaves as *const (),
    router::sift_rs_col_default_class_inval as *const (),
    router::sift_rs_col_offers_order as *const (),
    router::sift_rs_col_translatecmptype as *const (),
    router::sift_rs_col_translatestrategy as *const (),
]);
