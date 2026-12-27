//! `#[repr(C)]` data shared by aggregate execution and `sift-ffi`.

#[cfg(feature = "host-pg")]
pub mod col_f2_gpu_chunk;
#[cfg(feature = "host-pg")]
pub mod col_f2_gpu_plan;
#[cfg(feature = "host-pg")]
pub mod exec;
pub mod exec_abi_vec;
pub mod exec_consts;
pub mod exec_vexpr_expr_str;
pub mod externs;
#[cfg(feature = "host-pg")]
pub mod f1_abi_src;
#[cfg(feature = "host-pg")]
pub mod f1_abi_ws;
pub mod f2;
#[cfg(feature = "host-pg")]
pub mod fields;
#[cfg(feature = "host-pg")]
pub mod ile_keys_src;
#[cfg(feature = "host-pg")]
pub mod pg;
pub mod plan;
pub mod sys;
pub mod table_col_ktab;
