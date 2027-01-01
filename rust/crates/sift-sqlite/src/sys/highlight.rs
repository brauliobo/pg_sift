//! Temporary: how `sqlite/auxfn.c` builds a highlighter and renders `sift_highlight` / `sift_snippet`.

use core::ffi::c_int;

use sift_host::SiftError;

use super::search::QueryText;
use super::{Connection, Failure, api, result_text, slice_at};
use crate::highlight::Highlighter;

/// `SqHighlightInit` of `sqlite/vtab.h`.
#[repr(C)]
#[derive(Debug)]
pub struct HighlightInit<'c> {
    queries: *const QueryText,
    query_count: usize,
    opts: &'c super::Options,
}

/// `SqHighlightRender` of `sqlite/vtab.h`.
#[repr(C)]
#[derive(Debug)]
pub struct HighlightRender<'c> {
    routines: &'c api::sqlite3_api_routines,
    db: &'c api::sqlite3,
    context: &'c api::sqlite3_context,
    parts: [QueryText; 4],
    col: c_int,
    ntokens: c_int,
    snippet: bool,
}

/// Builds (`init` is `Some`), renders (`render` is `Some`), or frees (`init` and `render` are `None`) a highlighter.
#[unsafe(no_mangle)]
pub extern "C" fn sq_highlight(
    slot: &mut Option<Box<Highlighter>>,
    init: Option<&HighlightInit<'_>>,
    render: Option<&HighlightRender<'_>>,
    failure: Option<&mut Failure>,
) {
    // SAFETY: `init` or `render` carries valid C pointers and lengths for the duration of this call.
    let res: Result<(), SiftError> = unsafe {
        if let Some(i) = init {
            let qs: Vec<_> = slice_at(i.queries, i.query_count)
                .iter()
                .map(|q| slice_at(q.text, usize::try_from(q.len).unwrap_or(0)))
                .collect();
            let cfg = i.opts.analyzer();
            cfg.and_then(|c| Highlighter::new(c, &qs)).map(|h| *slot = Some(Box::new(h)))
        } else if let Some(r) = render {
            Connection::require(r.routines, r.db).and_then(|conn| {
                let Some(h) = slot.as_deref_mut() else { return Ok(()) };
                let part = |q: &QueryText| slice_at(q.text, usize::try_from(q.len).unwrap_or(0));
                let (text, open, close, ell) =
                    (part(&r.parts[0]), part(&r.parts[1]), part(&r.parts[2]), part(&r.parts[3]));
                let col = usize::try_from(r.col).ok();
                let out = h.render(text, col, open, close, r.snippet.then_some((ell, r.ntokens)))?;
                result_text(conn.functions, r.context, &out);
                Ok(())
            })
        } else {
            *slot = None;
            Ok(())
        }
    };
    if let Some(failure) = failure {
        failure.of(res);
    }
}
