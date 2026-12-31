//! `sift.facets`: how many of the rows that match a query have each value of a keyword index.

mod buffered;
mod column;
mod counts;
mod dictionary;
mod readable;
mod relations;
mod search;
pub(crate) mod stats;

use crate::index_access::host::system::{
    Bm25aFuncArgs, bm25a_datum_detoast_text_try, bm25a_fcinfo_inspect, bm25a_text_slice,
};
use crate::index_access::sqlstate::{INVALID_PARAMETER_VALUE, PROGRAM_LIMIT_EXCEEDED};
use crate::index_access::{child_context, status_from_err};
use counts::Output;
use relations::Relations;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError};

/// One call of `sift.facets`.
struct Request<'a> {
    relations: &'a Relations,
    query: &'a [u8],
    limit: Option<i64>,
    counts_missing: bool,
    output: Output<'a>,
    work_mem_kb: i32,
}

fn check_memory(bytes: usize, work_mem_kb: usize) -> Result<(), PgError> {
    if bytes <= work_mem_kb * 1024 {
        return Ok(());
    }
    let kb = bytes.div_ceil(1024);
    let message = format!("sift.facets needs {kb} kB, more than work_mem ({work_mem_kb} kB)");
    Err(PgError::new(PROGRAM_LIMIT_EXCEEDED, message)
        .hint("Raise work_mem, or facet a keyword index with fewer matching rows, or raise work_mem."))
}

/// # Safety
/// `call` must be a call of `sift.facets`.
unsafe fn facets(call: *mut HostCallInfo) -> Result<(), SiftError> {
    // SAFETY: the caller's.
    let output = unsafe { Output::begin(call) }?;
    let mut arguments = Bm25aFuncArgs::default();
    // SAFETY: as above.
    unsafe { bm25a_fcinfo_inspect(call, &raw mut arguments) };
    let [index, values, query, limit, counts_missing, _] =
        core::array::from_fn(|i| (!arguments.isnull[i]).then_some(arguments.vals[i]));
    let (Some(index), Some(values), Some(query)) = (index, values, query) else {
        return Ok(());
    };
    let limit = limit.map(|limit| i64::from(limit as i32));
    if limit.is_some_and(|limit| limit < 0) {
        return Err(PgError::new(INVALID_PARAMETER_VALUE, "the limit must not be negative").into());
    }
    // SAFETY: the argument is a text, and its copy lives until the function returns.
    let query = unsafe {
        let (text, mut start, mut length) = (bm25a_datum_detoast_text_try(query)?, core::ptr::null(), 0);
        bm25a_text_slice(text.cast(), &mut start, &mut length);
        crate::guard::opt_slice(start, length.max(0) as usize)
    };
    // SAFETY: the context of the call lives until the function returns.
    let cx = child_context(unsafe { McxtRef::from_raw(core::ptr::null_mut()) }, c"sift facets")?;
    let relations = Relations::open(index as u32, values as u32)?;
    if limit != Some(0) {
        let request = Request {
            relations: &relations,
            query,
            limit,
            counts_missing: counts_missing.is_some_and(|counts| counts != 0),
            output,
            work_mem_kb: crate::index_access::host::system::bm25a_work_mem_kb(),
        };
        if !cx.mcxt().switch(|| column::count(&request, cx.mcxt()))? {
            cx.mcxt().switch(|| dictionary::count(&request, cx.mcxt()))?;
        }
    }
    relations.close();
    Ok(())
}

pub unsafe extern "C" fn sift_rs_bm25a_facet_counts(call: *mut HostCallInfo, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: only the SQL function calls this.
    status_from_err(err, || unsafe { facets(call) })
}
