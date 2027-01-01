use core::ops::Deref;

use sift_host::SiftError;
use sift_page::PageSource;

use super::super::cursor::{Cursor, Opening};
use super::super::meta::SegmentMeta;
use super::super::segment::Segment;
use super::score::SegLeaf;
use crate::query::Node;
use crate::segment::masks::{PageMasks, PageUnion};

pub(super) fn leaf_rows_at<S: PageSource + Clone>(
    leaf: &mut SegLeaf<S>,
    sb: u32,
    rows: &mut PageMasks,
    union: &mut PageUnion,
) -> Result<bool, SiftError> {
    let SegLeaf::Terms(terms) = leaf else {
        rows.clear();
        return Ok(false);
    };
    if terms.len() == 1 {
        if terms[0].seek_sb(sb)? {
            rows.clone_from(&terms[0].rows);
            return Ok(!rows.is_empty());
        }
        rows.clear();
        return Ok(false);
    }
    union.clear();
    let mut any = false;
    for term in terms.iter_mut() {
        if term.seek_sb(sb)? {
            union.add(&term.rows);
            any = true;
        }
    }
    if any {
        union.copy_to(rows);
    } else {
        rows.clear();
    }
    Ok(!rows.is_empty())
}

/// Boolean matcher evaluated directly over the already-opened scoring leaves (no duplicate postings for positive terms).
pub(super) enum EvalTree<S: PageSource> {
    All,
    Nothing,
    Leaf(usize),
    Not { cursor: Option<Cursor<S>>, cursor_sb: u32 },
    And(Vec<EvalTree<S>>),
    Or(Vec<EvalTree<S>>),
}

impl<S: PageSource + Clone> EvalTree<S> {
    pub(super) fn rewind(&mut self) {
        match self {
            Self::All | Self::Nothing | Self::Leaf(_) => {}
            Self::Not { cursor, cursor_sb } => {
                if let Some(c) = cursor {
                    c.rewind();
                }
                *cursor_sb = 0;
            }
            Self::And(kids) | Self::Or(kids) => kids.iter_mut().for_each(Self::rewind),
        }
    }

    pub(super) fn release(&mut self) {
        match self {
            Self::All | Self::Nothing | Self::Leaf(_) => {}
            Self::Not { cursor, .. } => {
                if let Some(c) = cursor {
                    c.release();
                }
            }
            Self::And(kids) | Self::Or(kids) => kids.iter_mut().for_each(Self::release),
        }
    }

    pub(super) fn eval<M: Deref<Target = SegmentMeta>>(
        &mut self,
        sb: u32,
        segment: &mut Segment<S, M>,
        leaves: &mut [SegLeaf<S>],
        rows: &mut PageMasks,
        union: &mut PageUnion,
    ) -> Result<bool, SiftError> {
        match self {
            Self::Nothing => {
                rows.clear();
                Ok(false)
            }
            Self::All => {
                if let Some(docs) = segment.docs_from(sb)?.filter(|d| d.sb == sb) {
                    rows.load(*docs.pages(), docs.rows().iter().copied());
                    Ok(!rows.is_empty())
                } else {
                    rows.clear();
                    Ok(false)
                }
            }
            Self::Leaf(li) => leaf_rows_at(&mut leaves[*li], sb, rows, union),
            Self::Not { cursor, cursor_sb } => {
                let Some(docs) = segment.docs_from(sb)?.filter(|d| d.sb == sb) else {
                    rows.clear();
                    return Ok(false);
                };
                rows.load(*docs.pages(), docs.rows().iter().copied());
                if let Some(c) = cursor {
                    if *cursor_sb > sb {
                        c.rewind();
                    }
                    let at = c.seek(segment, sb)?;
                    *cursor_sb = at.unwrap_or(u32::MAX);
                    if at == Some(sb) {
                        rows.subtract(c.rows());
                    }
                }
                Ok(!rows.is_empty())
            }
            Self::And(kids) => {
                let mut first = true;
                let mut tmp = PageMasks::new();
                for kid in kids.iter_mut() {
                    if let Self::Not { cursor, cursor_sb } = kid
                        && !first
                    {
                        if let Some(c) = cursor {
                            if *cursor_sb > sb {
                                c.rewind();
                            }
                            let at = c.seek(segment, sb)?;
                            *cursor_sb = at.unwrap_or(u32::MAX);
                            if at == Some(sb) {
                                rows.subtract(c.rows());
                                if rows.is_empty() {
                                    return Ok(false);
                                }
                            }
                        }
                        continue;
                    }
                    if first {
                        if !kid.eval(sb, segment, leaves, rows, union)? {
                            return Ok(false);
                        }
                        first = false;
                    } else {
                        if !kid.eval(sb, segment, leaves, &mut tmp, union)? {
                            rows.clear();
                            return Ok(false);
                        }
                        rows.intersect(&tmp);
                        if rows.is_empty() {
                            return Ok(false);
                        }
                    }
                }
                Ok(!first && !rows.is_empty())
            }
            Self::Or(kids) => {
                let mut acc = PageUnion::default();
                let mut tmp = PageMasks::new();
                let mut any = false;
                for kid in kids.iter_mut() {
                    if kid.eval(sb, segment, leaves, &mut tmp, union)? {
                        acc.add(&tmp);
                        any = true;
                    }
                }
                if any {
                    acc.copy_to(rows);
                } else {
                    rows.clear();
                }
                Ok(any)
            }
        }
    }
}

pub(super) fn build_eval_tree<S: PageSource + Clone, M: Deref<Target = SegmentMeta>>(
    node: &Node,
    opening: &mut Opening<'_, S, M>,
    leaves: &[SegLeaf<S>],
    next_leaf: &mut usize,
) -> Result<EvalTree<S>, SiftError> {
    let est_df = |tree: &EvalTree<S>| match tree {
        EvalTree::Leaf(li) => leaves[*li].postings(),
        EvalTree::Nothing => 0,
        _ => u64::MAX,
    };
    match node {
        Node::All => Ok(EvalTree::All),
        Node::Nothing => Ok(EvalTree::Nothing),
        Node::Word { .. } | Node::Words { .. } => {
            let li = *next_leaf;
            *next_leaf += 1;
            Ok(EvalTree::Leaf(li))
        }
        Node::Phrase(phrase) => {
            let mut seen: Vec<&[u8]> = Vec::with_capacity(phrase.words.len());
            let mut kids = Vec::new();
            for word in &phrase.words {
                if seen.iter().any(|&w| w == word.as_slice()) {
                    continue;
                }
                seen.push(word.as_slice());
                let li = *next_leaf;
                *next_leaf += 1;
                kids.push(EvalTree::Leaf(li));
            }
            kids.sort_by_key(&est_df);
            Ok(if kids.len() == 1 { kids.pop().unwrap_or(EvalTree::Nothing) } else { EvalTree::And(kids) })
        }
        Node::Not(inner) => {
            let cursor = opening.open(inner, false)?;
            Ok(EvalTree::Not { cursor, cursor_sb: 0 })
        }
        Node::And(kids) => {
            let mut pos_kids = Vec::with_capacity(kids.len());
            let mut neg_kids = Vec::new();
            for k in kids {
                let t = build_eval_tree(k, opening, leaves, next_leaf)?;
                if matches!(t, EvalTree::Not { .. }) {
                    neg_kids.push(t);
                } else {
                    pos_kids.push(t);
                }
            }
            pos_kids.sort_by_key(&est_df);
            pos_kids.extend(neg_kids);
            Ok(EvalTree::And(pos_kids))
        }
        Node::Or(kids) => {
            let built =
                kids.iter().map(|k| build_eval_tree(k, opening, leaves, next_leaf)).collect::<Result<Vec<_>, _>>()?;
            Ok(EvalTree::Or(built))
        }
    }
}
