use sift_host::SiftError;

use super::{QKind, QNode, Words};
use crate::analyze::{field_byte, term_encode_field_lim};
use crate::{SIFT_MAX_TERM_BYTES, SIFT_PREFIX_SEP};

#[derive(Clone, Debug)]
pub(crate) struct Phrase {
    pub(crate) words: Vec<Vec<u8>>,
    /// Where each word stands after the first.
    pub(crate) offsets: Vec<u32>,
    pub(crate) field: u8,
}

/// An analyzed query, ready to be looked up in segments and in texts.
#[derive(Clone, Debug)]
pub(crate) enum Node {
    All,
    Nothing,
    Word {
        word: Vec<u8>,
        field: u8,
    },
    /// `term` is the term that stands for all of these words, when the index has one.
    Words {
        words: Words,
        term: Option<Vec<u8>>,
    },
    Phrase(Phrase),
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
}

/// The term of a word in a field. Field 0 is the whole text.
pub(crate) fn term_of(word: &[u8], field: u8, utf8: bool) -> Vec<u8> {
    if field == 0 { word.to_vec() } else { term_encode_field_lim(field, word, utf8, SIFT_MAX_TERM_BYTES) }
}

pub(crate) fn prefix_term(leaf: &QNode) -> Vec<u8> {
    let field = (leaf.field != 0).then(|| field_byte(leaf.field));
    field.into_iter().chain([SIFT_PREFIX_SEP]).chain(leaf.text.iter().copied()).collect()
}

impl Node {
    pub(crate) fn of(node: &QNode, utf8: bool) -> Result<Self, SiftError> {
        let children = || node.children.iter().map(|child| Self::of(child, utf8)).collect::<Result<Vec<_>, _>>();
        Ok(match node.kind {
            QKind::All => Self::All,
            QKind::Nothing => Self::Nothing,
            QKind::Term => Self::Word { word: node.text.clone(), field: node.field },
            QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy => {
                Self::Words { words: Words::of(node, utf8)?, term: node.gram.then(|| prefix_term(node)) }
            }
            QKind::Phrase => {
                let offsets = node.offs.clone().unwrap_or_else(|| (0..node.terms.len() as u32).collect());
                Self::Phrase(Phrase { words: node.terms.clone(), offsets, field: node.field })
            }
            QKind::Not => Self::Not(Box::new(children()?.pop().unwrap_or(Self::Nothing))),
            QKind::And => Self::And(children()?),
            QKind::Or => Self::Or(children()?),
        })
    }

    pub(crate) fn has_phrase(&self) -> bool {
        match self {
            Self::Phrase(_) => true,
            Self::Not(node) => node.has_phrase(),
            Self::And(nodes) | Self::Or(nodes) => nodes.iter().any(Self::has_phrase),
            _ => false,
        }
    }
}
