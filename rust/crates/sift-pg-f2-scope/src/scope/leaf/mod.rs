pub(crate) mod custom_scan;
pub(crate) mod entity_probe;
pub(crate) mod merge_host;
pub(crate) mod unnest_expr;
pub(crate) mod unnest_pairs;
pub(crate) mod unnest_plan;
pub(crate) mod unnest_scan;

pub(crate) use sift_pg_base::guard::host_out as call_host_init;

macro_rules! host_call {
    ($req:expr) => {{
        let mut a = $req;
        sift_pg_base::guard::call_host(|err| a.call(err)).map(|()| a)
    }};
}
macro_rules! host_run {
    ($req:expr) => {{
        let mut a = $req;
        sift_pg_base::guard::call_host(|err| a.call(err))
    }};
}
pub(crate) use {host_call, host_run};
