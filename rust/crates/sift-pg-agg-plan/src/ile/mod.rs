pub mod bounds;
pub mod bounds_exists;
pub mod call_raises;
pub mod call_raises_ops;
pub mod common;
pub mod dim_keys;
pub mod exists_plan;
pub mod exists_rel;
pub mod exists_split;
pub mod host_spec;
pub mod inset;
pub mod jsonb;
pub mod jsonb_exact;
pub mod keys_src;
pub mod lat_keys;
pub mod lat_memo;
pub mod lat_plan;
pub mod lat_run;
mod leaf;
mod native;
pub mod periodic_text;
pub mod pg;
pub mod root_pg_cb;
pub mod safety;
pub mod safety_host;
pub mod safety_pred;
pub mod sip;
pub mod sip_plan;
pub mod unique_key;
pub mod util;

pub(crate) fn pg_entry<T: Copy>(
    default: T,
    call: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(core::ptr::null_mut(), default, |out| {
            *out = call()?;
            Ok(())
        })
    }
}

#[macro_export]
macro_rules! ile_pg_entry {
    ($default:expr, $body:block) => {
        $crate::ile::pg_entry($default, || $body)
    };
}
