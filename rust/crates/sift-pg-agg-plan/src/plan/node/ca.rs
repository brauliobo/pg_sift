use super::{SiftErrBuf, SiftStatus};
use core::ffi::c_void;
#[path = "ca_catalog.rs"]
mod ca_catalog;
use ca_catalog::*;
#[path = "ca_plans.rs"]
mod ca_plans;
use ca_plans::*;
#[path = "ca_execution.rs"]
mod ca_execution;
use ca_execution::*;

use crate::guard::host_try;
use sift_host::SiftError;
type Ptr = *mut c_void;
pub(crate) trait Request: Sized {
    fn execute(&mut self) -> Result<(), SiftError>;
    fn run(mut self) -> Result<Self, SiftError> {
        self.execute()?;
        Ok(self)
    }
}

macro_rules! request {
    ($name:ident { $($field:ident: $ty:ty),* } |$a:ident, $err:ident| $call:expr) => {
        #[derive(Default, Clone, Copy)]
        pub(crate) struct $name {
            $(pub(crate) $field: $ty,)*
        }

        impl $name {
            pub(crate) unsafe fn execute_raw(&mut self, $err: *mut SiftErrBuf) -> SiftStatus {
                let $a = self;
                unsafe { $call }
            }
        }

        impl Request for $name {
            fn execute(&mut self) -> Result<(), SiftError> {
                host_try(|err| unsafe { self.execute_raw(err) })
            }
        }
    };
}

mod catalog;
pub(crate) use catalog::*;
mod plans;
pub(crate) use plans::*;
mod paths;
pub(crate) use paths::*;
mod execution;
pub(crate) use execution::*;
#[derive(Default, Clone, Copy)]
pub(crate) struct MakeDatum {
    pub(crate) flag0: bool,
    pub(crate) number0: i64,
    pub(crate) arg0: Ptr,
    pub(crate) index0: i32,
    pub(crate) value0: u64,
    pub(crate) oid0: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct DatumStorage {
    pub(crate) flag0: bool,
    pub(crate) index0: i32,
    pub(crate) value0: u64,
    pub(crate) oid0: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct Allocate {
    pub(crate) flag0: bool,
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) value0: u64,
    pub(crate) value1: u64,
    pub(crate) oid0: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct CollationCall {
    pub(crate) arg0: Ptr,
    pub(crate) value0: u64,
    pub(crate) value1: u64,
    pub(crate) oid0: u32,
    pub(crate) oid1: u32,
    pub(crate) oid2: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct UserFunction {
    pub(crate) flag0: bool,
    pub(crate) arg0: Ptr,
    pub(crate) index0: i32,
    pub(crate) oid1: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct ExplainProperty {
    pub(crate) flag0: bool,
    pub(crate) flag1: bool,
    pub(crate) cost0: f64,
    pub(crate) number0: i64,
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) index0: i32,
    pub(crate) value0: u64,
    pub(crate) oid0: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct ExplainMarker {
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) oid1: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct TupleStore {
    pub(crate) flag0: bool,
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) arg3: Ptr,
    pub(crate) index0: i32,
    pub(crate) oid0: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct PathRuntime {
    pub(crate) flag0: bool,
    pub(crate) cost0: f64,
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) arg3: Ptr,
    pub(crate) index0: i32,
    pub(crate) value0: u64,
    pub(crate) oid0: u32,
    pub(crate) oid1: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct GroupUpdate {
    pub(crate) flag0: bool,
    pub(crate) flag1: bool,
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) arg3: Ptr,
    pub(crate) arg4: Ptr,
    pub(crate) arg5: Ptr,
    pub(crate) index0: i32,
    pub(crate) value0: u64,
    pub(crate) oid0: u32,
    pub(crate) oid1: u32,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct Parallel {
    pub(crate) flag0: bool,
    pub(crate) flag2: bool,
    pub(crate) number0: i64,
    pub(crate) arg0: Ptr,
    pub(crate) arg1: Ptr,
    pub(crate) arg2: Ptr,
    pub(crate) arg3: Ptr,
    pub(crate) arg4: Ptr,
    pub(crate) index0: i32,
    pub(crate) index1: i32,
    pub(crate) value0: u64,
    pub(crate) oid0: u32,
    pub(crate) oid1: u32,
    pub(crate) oid2: u32,
}
