pub(crate) use sift_pg_col::am;
pub(crate) use sift_pg_col::common;
pub(crate) use sift_pg_col::compress;
pub(crate) use sift_pg_col::fold_driver;
pub(crate) use sift_pg_col::ks;
pub(crate) use sift_pg_col::pg_prim;
pub(crate) use sift_pg_col::scope;
pub(crate) use sift_pg_col::shred;
pub(crate) use sift_pg_col::track;
macro_rules! maintenance_request {
    ($name:ident { $($field:ident: $ty:ty),* } |$request:ident, $err:ident| $body:expr) => {
        #[derive(Default)]
        pub(crate) struct $name {
            $(pub(crate) $field: $ty,)*
        }
        impl $name {
            pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
                let $request = self;
                crate::guard::call_host(|$err| $body)
            }
        }
    };
}
pub(crate) use maintenance_request;

macro_rules! build_request {
    ($name:ident { $($field:ident: $ty:ty),* } |$request:ident| $body:block) => {
        #[derive(Default)]
        pub(crate) struct $name {
            $(pub(crate) $field: $ty,)*
        }

        impl $name {
            pub(crate) unsafe fn execute(&mut self) -> Result<(), sift_host::SiftError> {
                let $request = self;
                $body
                Ok(())
            }
        }
    };
}
pub(crate) use build_request;
