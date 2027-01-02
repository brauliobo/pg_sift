use sift_abi::{SiftErrBuf, SiftStatus};
mod cat_run;
mod plan_run;
mod scan_exec;
mod scan_plan;
mod scan_state;
use crate::plan::node::ca::cat_run::*;
use crate::plan::node::ca::plan_run::*;
use crate::plan::node::ca::scan_exec::*;
use crate::plan::node::ca::scan_plan::*;
use crate::plan::node::ca::scan_state::*;
use sift_host::SiftError;
type Ptr = *mut sift_abi::PgNode;
const NULL: Ptr = core::ptr::null_mut();
pub trait Request: Sized {
    fn execute(&mut self) -> Result<(), SiftError>;
    fn run(mut self) -> Result<Self, SiftError> {
        self.execute()?;
        Ok(self)
    }
}
macro_rules! request {
    ($name:ident { $($field:ident: $ty:ty),* } |$a:ident, $err:ident| $call:expr) => {
        #[derive(Default, Clone, Copy, Debug)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        impl Request for $name {
            fn execute(&mut self) -> Result<(), SiftError> {
                let $a = self;
                crate::guard::call_host(|$err| unsafe { $call })
            }
        }
    };
}
macro_rules! rust_request {
    ($name:ident { $($field:ident: $ty:ty),* } |$a:ident| $call:expr) => {
        #[derive(Default, Clone, Copy, Debug)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        impl Request for $name {
            fn execute(&mut self) -> Result<(), SiftError> {
                let $a = self;
                $call
            }
        }
    };
}
mod catalog;
pub use catalog::*;
mod plans;
pub use plans::*;
mod paths;
pub use paths::*;
mod execution;
pub use execution::*;
