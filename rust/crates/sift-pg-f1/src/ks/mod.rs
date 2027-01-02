pub mod pg_store;
pub mod rel;
pub mod run;
pub mod run_write;
pub mod view;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_ks: sift_pg_base::FnTable<1> =
    sift_pg_base::FnTable([run::sift_rs_ks_is_store_rel as *const ()]);
