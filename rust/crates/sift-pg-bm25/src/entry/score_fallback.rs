use crate::SiftQNode;
use crate::guard::opt_slice;
use crate::query::u32_to_qkind;
use crate::query_match::{
    RsDoc, sift_doc_field_dl, sift_doc_ntokens, sift_rs_doc_leaf_tf, sift_rs_doc_match,
    sift_rs_doc_term_tf,
};
use core::ffi::{c_char, c_int};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::query::QKind;
use sift_bm25::score_fallback::{FbClauseState, FbDocHost};
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsFbClause {
    state: FbClauseState,
    nodes: Vec<*const SiftQNode>,
}
const MAX_COLLECT_DEPTH: usize = 512;
fn collect_qnode(
    cl: &mut RsFbClause,
    node_ptr: *const SiftQNode,
    utf8: bool,
    max_term_bytes: usize,
    depth: usize,
) -> Result<(), SiftError> {
    unsafe {
        if node_ptr.is_null() {
            return Ok(());
        }
        if depth >= MAX_COLLECT_DEPTH {
            return Err(SiftError::Limit {
                msg: "sift query exceeds maximum nesting depth".to_owned(),
                detail: String::new(),
                hint: String::new(),
            });
        }
        let node = &*node_ptr;
        match u32_to_qkind(node.kind) {
            QKind::And | QKind::Or => {
                let n = node.nchild.max(0) as usize;
                let children = opt_slice(node.child, n);
                for &ch in children {
                    collect_qnode(cl, ch.cast_const(), utf8, max_term_bytes, depth + 1)?;
                }
            }
            QKind::Not | QKind::Nothing | QKind::All => {}
            QKind::Phrase => {
                let n = node.nterms.max(0) as usize;
                let (tptrs, tlens) = (opt_slice(node.terms, n), opt_slice(node.termlens, n));
                let mut terms: Vec<&[u8]> = Vec::with_capacity(n);
                for i in 0..n {
                    let s = opt_slice(tptrs[i].cast::<u8>(), tlens[i].max(0) as usize);
                    terms.push(s);
                }
                let gate_id = cl.nodes.len();
                cl.nodes.push(node_ptr);
                cl.state.add_phrase_terms(
                    gate_id,
                    &terms,
                    node.field,
                    node.boost,
                    utf8,
                    max_term_bytes,
                );
            }
            _ => {
                let node_id = cl.nodes.len();
                cl.nodes.push(node_ptr);
                cl.state.add_node_leaf(node_id, node.field, node.boost);
            }
        }
        Ok(())
    }
}
struct DocAdapter<'a> {
    doc: *mut RsDoc,
    nodes: &'a [*const SiftQNode],
    max_term_bytes: c_int,
}
fn call_doc_out<T: Default>(
    f: impl FnOnce(*mut T, *mut SiftErrBuf) -> SiftStatus,
) -> Result<T, SiftError> {
    let mut out = T::default();
    let mut eb = SiftErrBuf::default();
    let st = f(&mut out, &mut eb);
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(out)
}
impl FbDocHost for DocAdapter<'_> {
    fn ntokens(&self) -> usize {
        (unsafe { sift_doc_ntokens(self.doc.cast_const()) }).max(0) as usize
    }
    fn field_dl(&mut self, field: u8) -> usize {
        (unsafe { sift_doc_field_dl(self.doc, c_int::from(field)) }).max(0) as usize
    }
    fn term_tf(&mut self, term: &[u8]) -> i32 {
        unsafe {
            sift_rs_doc_term_tf(
                self.doc,
                term.as_ptr().cast::<c_char>(),
                term.len() as c_int,
                self.max_term_bytes,
            )
        }
    }
    fn leaf_tf(&mut self, node_id: usize) -> Result<i32, SiftError> {
        call_doc_out(|out, eb| unsafe {
            sift_rs_doc_leaf_tf(self.doc, self.nodes[node_id], self.max_term_bytes, out, eb)
        })
    }
    fn node_match(&mut self, gate_id: usize) -> Result<bool, SiftError> {
        call_doc_out(|out, eb| unsafe {
            sift_rs_doc_match(self.doc, self.nodes[gate_id], self.max_term_bytes, out, eb)
        })
    }
}
pub(crate) unsafe fn fb_clause_new_rs(
    root: *const SiftQNode,
    k1: f32,
    b: f32,
    utf8: bool,
    max_term_bytes: c_int,
) -> Result<Box<RsFbClause>, SiftError> {
    let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
    let mut cl = Box::new(RsFbClause {
        state: FbClauseState::new(k1, b),
        nodes: Vec::new(),
    });
    collect_qnode(&mut cl, root, utf8, lim, 0)?;
    Ok(cl)
}
pub(crate) unsafe fn fb_clause_count_rs(
    cl: &mut RsFbClause,
    doc: *mut RsDoc,
    max_term_bytes: c_int,
) -> Result<(), SiftError> {
    if doc.is_null() {
        return Ok(());
    }
    cl.state.count_doc(&mut DocAdapter {
        doc,
        nodes: &cl.nodes,
        max_term_bytes,
    })
}
pub(crate) fn fb_clause_weigh_rs(cl: &mut RsFbClause) {
    cl.state.weigh();
}
pub(crate) unsafe fn fb_clause_score_rs(
    cl: &RsFbClause,
    doc: *mut RsDoc,
    max_term_bytes: c_int,
) -> Result<f32, SiftError> {
    if doc.is_null() {
        return Ok(0.0);
    }
    cl.state.score_doc(&mut DocAdapter {
        doc,
        nodes: &cl.nodes,
        max_term_bytes,
    })
}
