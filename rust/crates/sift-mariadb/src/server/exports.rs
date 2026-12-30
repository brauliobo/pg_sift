//! The symbols of `sql/functions.sql`: the server finds `<name>`, `<name>_init`, `<name>_deinit` and, for an aggregate,
//! `<name>_clear` and `<name>_add` by their names. The server is their only caller, with the pointers of the call.
use core::ffi::{c_char, c_ulong};
use core::ptr::null_mut;

use super::abi::{UdfArgs, UdfInit};
use super::function::{Aggregate, Call, Function, clear, deinit, init};
use crate::functions as sql;

macro_rules! set_up {
    ($state:ty, $signature:expr, $init:ident, $deinit:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $init(state: *mut UdfInit, args: *mut UdfArgs, message: *mut c_char) -> c_char {
            // SAFETY: the pointers of an init call of the server.
            unsafe { init::<$state>(state, args, message, &$signature) }
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $deinit(state: *mut UdfInit) {
            // SAFETY: the server ends what the init function above began, once.
            unsafe { deinit::<$state>(state) }
        }
    };
}

macro_rules! text {
    ($name:ident, $init:ident, $deinit:ident, $function:ty) => {
        set_up!((), <$function>::SIGNATURE, $init, $deinit);
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(
            init: *mut UdfInit,
            args: *mut UdfArgs,
            _result: *mut c_char,
            length: *mut c_ulong,
            is_null: *mut c_char,
            error: *mut c_char,
        ) -> *const c_char {
            // SAFETY: the pointers of a call of the server, after the init function above.
            unsafe { Call { init, args, length, is_null, error }.scalar::<$function>() }
        }
    };
}

macro_rules! integer {
    ($name:ident, $init:ident, $deinit:ident, $function:ty) => {
        set_up!((), <$function>::SIGNATURE, $init, $deinit);
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(
            init: *mut UdfInit,
            args: *mut UdfArgs,
            is_null: *mut c_char,
            error: *mut c_char,
        ) -> i64 {
            // SAFETY: the pointers of a call of the server, after the init function above.
            unsafe { Call { init, args, length: null_mut(), is_null, error }.scalar::<$function>() }
        }
    };
}

macro_rules! rows {
    ($aggregate:ty, $init:ident, $deinit:ident, $clear:ident, $add:ident) => {
        set_up!($aggregate, <$aggregate>::SIGNATURE, $init, $deinit);
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $clear(state: *mut UdfInit, _is_null: *mut c_char, _error: *mut c_char) {
            // SAFETY: the state of the init function above, between two groups.
            unsafe { clear::<$aggregate>(state) }
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $add(init: *mut UdfInit, args: *mut UdfArgs, is_null: *mut c_char, error: *mut c_char) {
            // SAFETY: the pointers of a call of the server, after the init function above.
            unsafe { Call { init, args, length: null_mut(), is_null, error }.add::<$aggregate>() }
        }
    };
}

macro_rules! text_aggregate {
    ($name:ident, $init:ident, $deinit:ident, $clear:ident, $add:ident, $aggregate:ty) => {
        rows!($aggregate, $init, $deinit, $clear, $add);
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(
            init: *mut UdfInit,
            args: *mut UdfArgs,
            _result: *mut c_char,
            length: *mut c_ulong,
            is_null: *mut c_char,
            error: *mut c_char,
        ) -> *const c_char {
            // SAFETY: the pointers of a call of the server, after the init function above.
            unsafe { Call { init, args, length, is_null, error }.finish::<$aggregate>() }
        }
    };
}

macro_rules! integer_aggregate {
    ($name:ident, $init:ident, $deinit:ident, $clear:ident, $add:ident, $aggregate:ty) => {
        rows!($aggregate, $init, $deinit, $clear, $add);
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(
            init: *mut UdfInit,
            args: *mut UdfArgs,
            is_null: *mut c_char,
            error: *mut c_char,
        ) -> i64 {
            // SAFETY: the pointers of a call of the server, after the init function above.
            unsafe { Call { init, args, length: null_mut(), is_null, error }.finish::<$aggregate>() }
        }
    };
}

text!(sift_create, sift_create_init, sift_create_deinit, sql::Create);
text!(sift_drop, sift_drop_init, sift_drop_deinit, sql::Drop);
text!(sift_version, sift_version_init, sift_version_deinit, sql::Version);
text!(sift_topk, sift_topk_init, sift_topk_deinit, sql::TopK);
text!(sift_matches, sift_matches_init, sift_matches_deinit, sql::Matches);
text!(sift_merge, sift_merge_init, sift_merge_deinit, sql::Merge);
text!(sift_stats, sift_stats_init, sift_stats_deinit, sql::Stats);
text!(sift_tokens, sift_tokens_init, sift_tokens_deinit, sql::Tokens);
text!(sift_ping, sift_ping_init, sift_ping_deinit, sql::Ping);
integer!(sift_exists, sift_exists_init, sift_exists_deinit, sql::Exists);
integer!(sift_count, sift_count_init, sift_count_deinit, sql::Count);
integer!(sift_watermark, sift_watermark_init, sift_watermark_deinit, sql::Watermark);
text_aggregate!(sift_idset, sift_idset_init, sift_idset_deinit, sift_idset_clear, sift_idset_add, sql::IdSet);
integer_aggregate!(sift_drain, sift_drain_init, sift_drain_deinit, sift_drain_clear, sift_drain_add, sql::Drain);
integer_aggregate!(sift_load, sift_load_init, sift_load_deinit, sift_load_clear, sift_load_add, sql::Load);

extern "C" fn unload() {
    crate::registry::stop();
}

/// The server may unload the library when its last function is dropped: the merge thread must have ended by then.
#[used]
#[unsafe(link_section = ".fini_array")]
static UNLOAD: extern "C" fn() = unload;
