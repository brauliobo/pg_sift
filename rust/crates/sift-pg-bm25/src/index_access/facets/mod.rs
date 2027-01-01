//! `sift.facets`: how many of the rows that match a query have each value of a keyword index.

mod buffered;
mod column;
mod counts;
mod dictionary;
mod readable;
mod relations;
mod search;
pub(crate) mod stats;

use crate::index_access::sqlstate::{INVALID_PARAMETER_VALUE, PROGRAM_LIMIT_EXCEEDED};
use crate::index_access::{child_context, status_from_err, with_current};
use relations::Relations;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::{McxtOps, PgError};

/// One call of `sift.facets`.
struct Request<'a> {
    relations: &'a Relations,
    query: &'a [u8],
    limit: Option<i64>,
    counts_missing: bool,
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

fn facets(call: &HostCallInfo) -> Result<(), SiftError> {
    let args = call.args();
    let mut output = args.rows()?;
    let (Some(index), Some(values), Some(query)) = (args.arg::<u32>(0), args.arg::<u32>(1), args.text(2)?) else {
        return Ok(());
    };
    let limit = args.arg::<i32>(3).map(i64::from);
    if limit.is_some_and(|limit| limit < 0) {
        return Err(PgError::new(INVALID_PARAMETER_VALUE, "the limit must not be negative").into());
    }
    let relations = Relations::open(index, values)?;
    if limit != Some(0) {
        with_current(|parent| {
            let cx = child_context(parent, c"sift facets")?;
            let request = Request {
                relations: &relations,
                query: &query,
                limit,
                counts_missing: args.value(4),
                work_mem_kb: crate::index_access::host::system::bm25a_work_mem_kb(),
            };
            if !cx.mcxt().switch(|| column::count(&request, cx.mcxt(), &mut output))? {
                cx.mcxt().switch(|| dictionary::count(&request, cx.mcxt(), &mut output))?;
            }
            Ok::<_, SiftError>(())
        })?;
    }
    relations.close();
    Ok(())
}

pub unsafe extern "C" fn sift_rs_bm25a_facet_counts(call: *mut HostCallInfo, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: only the SQL function calls this with a live `HostCallInfo`.
    status_from_err(err, || facets(unsafe { &*call }))
}
