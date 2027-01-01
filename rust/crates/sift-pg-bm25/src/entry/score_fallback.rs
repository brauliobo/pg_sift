use crate::SiftQNode;
use crate::query::u32_to_qkind;
use crate::query_match::{
    RsDoc, sift_doc_field_dl, sift_doc_ntokens, sift_rs_doc_leaf_tf, sift_rs_doc_match, sift_rs_doc_term_tf,
};
use core::ffi::c_int;
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::query::QKind;
use sift_bm25::score_fallback::{FbClauseState, FbDocHost};
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsFbClause<'a> {
    state: FbClauseState,
    nodes: Vec<&'a SiftQNode>,
}
const MAX_COLLECT_DEPTH: usize = 512;
fn collect_qnode<'a>(
    cl: &mut RsFbClause<'a>,
    node: &'a SiftQNode,
    utf8: bool,
    max_term_bytes: usize,
    depth: usize,
) -> Result<(), SiftError> {
    unsafe {
        if depth >= MAX_COLLECT_DEPTH {
            return Err(SiftError::limit("sift query exceeds maximum nesting depth", "Nest fewer groups."));
        }
        match u32_to_qkind(node.kind) {
            QKind::And | QKind::Or => {
                for ch in node.children() {
                    collect_qnode(cl, ch, utf8, max_term_bytes, depth + 1)?;
                }
            }
            QKind::Not | QKind::Nothing | QKind::All => {}
            QKind::Phrase => {
                let terms: Vec<_> = node.phrase_terms().collect();
                let gate_id = cl.nodes.len();
                cl.nodes.push(node);
                cl.state.add_phrase_terms(gate_id, &terms, node.field, node.boost, utf8, max_term_bytes);
            }
            _ => {
                let node_id = cl.nodes.len();
                cl.nodes.push(node);
                cl.state.add_node_leaf(node_id, node.field, node.boost);
            }
        }
        Ok(())
    }
}
struct DocAdapter<'a> {
    doc: &'a mut RsDoc,
    nodes: &'a [&'a SiftQNode],
    max_term_bytes: c_int,
}
impl FbDocHost for DocAdapter<'_> {
    fn ntokens(&self) -> usize {
        sift_doc_ntokens(Some(self.doc)).max(0) as usize
    }
    fn field_dl(&mut self, field: u8) -> usize {
        sift_doc_field_dl(Some(self.doc), c_int::from(field)).max(0) as usize
    }
    fn term_tf(&mut self, term: &[u8]) -> i32 {
        sift_rs_doc_term_tf(self.doc, term, self.max_term_bytes)
    }
    fn leaf_tf(&mut self, node_id: usize) -> Result<i32, SiftError> {
        unsafe { sift_rs_doc_leaf_tf(self.doc, self.nodes[node_id], self.max_term_bytes) }
    }
    fn node_match(&mut self, gate_id: usize) -> Result<bool, SiftError> {
        unsafe { sift_rs_doc_match(self.doc, self.nodes[gate_id], self.max_term_bytes) }
    }
}
pub(crate) fn fb_clause_new_rs(
    root: Option<&SiftQNode>,
    k1: f32,
    b: f32,
    utf8: bool,
    max_term_bytes: c_int,
) -> Result<RsFbClause<'_>, SiftError> {
    let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
    let mut cl = RsFbClause { state: FbClauseState::new(k1, b), nodes: Vec::new() };
    if let Some(root) = root {
        collect_qnode(&mut cl, root, utf8, lim, 0)?;
    }
    Ok(cl)
}
pub(crate) fn fb_clause_count_rs(
    cl: &mut RsFbClause<'_>,
    doc: &mut RsDoc,
    max_term_bytes: c_int,
) -> Result<(), SiftError> {
    cl.state.count_doc(&mut DocAdapter { doc, nodes: &cl.nodes, max_term_bytes })
}
pub(crate) fn fb_clause_weigh_rs(cl: &mut RsFbClause<'_>) {
    cl.state.weigh();
}
pub(crate) fn fb_clause_score_rs(
    cl: &RsFbClause<'_>,
    doc: &mut RsDoc,
    max_term_bytes: c_int,
) -> Result<f32, SiftError> {
    cl.state.score_doc(&mut DocAdapter { doc, nodes: &cl.nodes, max_term_bytes })
}
