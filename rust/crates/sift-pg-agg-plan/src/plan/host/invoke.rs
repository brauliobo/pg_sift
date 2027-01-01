#![allow(dead_code)]
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
type Ptr = *mut sift_abi::PgNode;
macro_rules! invoke {
    (@arg $arg:ident, u64) => { $arg };
    (@arg $arg:ident, Ptr) => { $arg };
    (@arg $arg:ident, bool) => { $arg != 0 };
    (@arg $arg:ident, f64) => { f64::from_bits($arg) };
    (@arg $arg:ident, $ty:ident) => { $arg as $ty };
    ($name:ident, $ffi:ident, ($($arg:ident:$ty:ident),*), $ret:ident) => {
        unsafe extern "C" {
            fn $ffi($($arg:$ty,)* result:*mut $ret,err:*mut SiftErrBuf)->SiftStatus;
        }
        #[inline(never)]
        pub(crate) fn $name($($arg:invoke!(@input $ty)),*)->Result<$ret,SiftError>{
            let mut value: $ret = invoke!(@zero $ret);
            unsafe { sift_pg_base::host_result!($ffi($(invoke!(@arg $arg,$ty),)* &raw mut value)) }?;
            Ok(value)
        }
    };
    (@input Ptr) => { Ptr };
    (@input $ty:ident) => { u64 };
    (@zero Ptr) => { core::ptr::null_mut() };
    (@zero $ty:ident) => { Default::default() };
}
invoke!(bool_ptr,sift_ap_invoke_bool_ptr,(fn_ptr:Ptr,value0:Ptr),u64);
invoke!(bool_ptr_ptr,sift_ap_invoke_bool_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr),u64);
invoke!(bool_ptr_ptr_ptr,sift_ap_invoke_bool_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr),u64);
invoke!(bool_u32,sift_ap_invoke_bool_u32,(fn_ptr:Ptr,value0:u32),u64);
invoke!(ptr_ptr,sift_ap_invoke_ptr_ptr,(fn_ptr:Ptr,value0:Ptr),Ptr);
invoke!(ptr_ptr_ptr,sift_ap_invoke_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr),Ptr);
invoke!(ptr_ptr_ptr_ptr,sift_ap_invoke_ptr_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr),Ptr);
invoke!(ptr_u32_bool,sift_ap_invoke_ptr_u32_bool,(fn_ptr:Ptr,value0:u32,value1:bool),Ptr);
invoke!(ptr_ptr_ptr_ptr_ptr,sift_ap_invoke_ptr_ptr_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr),Ptr);
invoke!(void_ptr,sift_ap_invoke_void_ptr,(fn_ptr:Ptr,value0:Ptr),u64);
invoke!(void_ptr_ptr,sift_ap_invoke_void_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr),u64);
invoke!(void_ptr_ptr_ptr,sift_ap_invoke_void_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr),u64);
invoke!(f64_ptr,sift_ap_invoke_f64_ptr,(fn_ptr:Ptr,value0:Ptr),u64);
invoke!(u64_ptr,sift_ap_invoke_u64_ptr,(fn_ptr:Ptr,value0:Ptr),u64);
invoke!(int_u32_bool,sift_ap_invoke_int_u32_bool,(fn_ptr:Ptr,value0:u32,value1:bool),u64);
invoke!(source_open,sift_ap_invoke_source_open,(value0:u32,value1:bool),u64);
invoke!(source_close,sift_ap_invoke_source_close,(value0:Ptr,value1:bool),u64);
invoke!(column_resolver, sift_ap_invoke_column_resolver, (), u64);
invoke!(hybrid_stats_flags,sift_ap_invoke_hybrid_stats_flags,(value0:Ptr),u64);
invoke!(worker_count,sift_ap_invoke_worker_count,(value0:Ptr),u64);
invoke!(u32_ptr,sift_ap_invoke_u32_ptr,(fn_ptr:Ptr,value0:Ptr),u64);
invoke!(ptr_ptr_ptr_u32,sift_ap_invoke_ptr_ptr_ptr_u32,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:u32),Ptr);
invoke!(ptr_ptr_ptr_int_int_ptr,sift_ap_invoke_ptr_ptr_ptr_int_int_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:i32,value3:i32,value4:Ptr),Ptr);
invoke!(ptr_ptr_ptr_int_int,sift_ap_invoke_ptr_ptr_ptr_int_int,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:i32,value3:i32),Ptr);
invoke!(index_attributes,sift_ap_invoke_index_attributes,(value0:Ptr),u64);
invoke!(hybrid_stats,sift_ap_invoke_hybrid_stats,(value0:Ptr),u64);
invoke!(bool_u32_bool_ptr,sift_ap_invoke_bool_u32_bool_ptr,(fn_ptr:Ptr,value0:u32,value1:bool,value2:Ptr),u64);
invoke!(int_u32_int_ptr,sift_ap_invoke_int_u32_int_ptr,(fn_ptr:Ptr,value0:u32,value1:i32,value2:Ptr),u64);
invoke!(int_u32_bool_int_ptr,sift_ap_invoke_int_u32_bool_int_ptr,(fn_ptr:Ptr,value0:u32,value1:bool,value2:i32,value3:Ptr),u64);
invoke!(void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr,sift_ap_invoke_void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:f64,value3:f64,value4:f64,value5:Ptr,value6:Ptr,value7:Ptr),u64);
invoke!(ptr_ptr_u64,sift_ap_invoke_ptr_ptr_u64,(fn_ptr:Ptr,value0:Ptr,value1:u64),Ptr);
invoke!(i16_ptr_ptr_u32_i16,sift_ap_invoke_i16_ptr_ptr_u32_i16,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:u32,value3:i16),u64);
invoke!(bool_u32_bool_int_int,sift_ap_invoke_bool_u32_bool_int_int,(fn_ptr:Ptr,value0:u32,value1:bool,value2:i32,value3:i32),u64);
invoke!(bool_u32_bool_int_ptr,sift_ap_invoke_bool_u32_bool_int_ptr,(fn_ptr:Ptr,value0:u32,value1:bool,value2:i32,value3:Ptr),u64);
invoke!(bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr,sift_ap_invoke_bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr,value4:i16,value5:i16,value6:Ptr,value7:Ptr,value8:Ptr),u64);
invoke!(void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr,value4:Ptr,value5:Ptr,value6:i32,value7:Ptr,value8:Ptr,value9:Ptr,value10:Ptr),u64);
invoke!(void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr,sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr,value4:Ptr,value5:i32,value6:Ptr,value7:Ptr,value8:i32,value9:Ptr,value10:Ptr,value11:Ptr,value12:Ptr,value13:Ptr),u64);
invoke!(ptr_ptr_i64_ptr_ptr,sift_ap_invoke_ptr_ptr_i64_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:i64,value2:Ptr,value3:Ptr),Ptr);
invoke!(ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr,value4:Ptr,value5:Ptr,value6:Ptr,value7:Ptr),Ptr);
invoke!(void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr,sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr,value4:Ptr,value5:Ptr,value6:i32,value7:Ptr,value8:Ptr),u64);
invoke!(void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,(fn_ptr:Ptr,value0:Ptr,value1:Ptr,value2:Ptr,value3:Ptr,value4:Ptr,value5:Ptr,value6:Ptr,value7:Ptr,value8:Ptr),u64);
