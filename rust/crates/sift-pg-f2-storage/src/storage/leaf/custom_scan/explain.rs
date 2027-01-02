pub use crate::host::derived_exec::*;

sift_pg_base::pg_try_status_fns! {
    pub sift_pg_f2exec_index_endscan(p_0: *mut sift_pg_sys::pg::RawVoid) => sift_pg_sys::pg::index_endscan(p_0.cast());
}
