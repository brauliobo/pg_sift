use std::collections::HashMap;

use sift_host::SiftError;

use super::{Node, Phrase, Words};
use crate::analyze::Analyzer;
use crate::{SIFT_FIELD_SEP, SIFT_MAX_DL, SIFT_MAX_TF};

#[derive(Copy, Clone, Debug)]
struct Place {
    at: u32,
    field: u8,
}

/// The words of a text and where they stand, for what an index without positions cannot decide.
#[derive(Debug)]
pub(crate) struct Document {
    words: HashMap<Vec<u8>, Vec<Place>>,
    ntokens: u32,
    field_dl: Vec<u32>,
}

fn within(places: &[Place], field: u8) -> bool {
    field == 0 || places.iter().any(|place| place.field == field)
}

fn count_places(places: &[Place], field: u8) -> u8 {
    let count = if field == 0 { places.len() } else { places.iter().filter(|p| p.field == field).count() };
    count.min(usize::from(SIFT_MAX_TF)) as u8
}

impl Document {
    pub(crate) fn read(text: &[u8], analyzer: &Analyzer) -> Result<Self, SiftError> {
        analyzer.check_length(text)?;
        let mut words: HashMap<_, Vec<_>> = HashMap::new();
        let (mut field, mut seen, mut ntokens) = (1_u8, 0, 0_u32);
        let mut field_dl: Vec<u32> = Vec::new();
        for token in analyzer.analyze_tokens(text) {
            if analyzer.has_fields() {
                let ended = text[seen..token.start].iter().filter(|&&b| b == SIFT_FIELD_SEP).count();
                field = field.saturating_add(u8::try_from(ended).unwrap_or(u8::MAX));
                seen = token.start;
                let idx = usize::from(field.saturating_sub(1));
                if field_dl.len() <= idx {
                    field_dl.resize(idx + 1, 0);
                }
                field_dl[idx] = field_dl[idx].saturating_add(1);
            }
            ntokens = ntokens.saturating_add(1);
            words.entry(token.term).or_default().push(Place { at: token.pos, field });
        }
        Ok(Self { words, ntokens, field_dl })
    }

    pub(crate) fn len(&self) -> u16 {
        self.ntokens.min(u32::from(SIFT_MAX_DL)) as u16
    }

    pub(crate) fn field_len(&self, field: u8) -> u16 {
        if field == 0 {
            return self.len();
        }
        self.field_dl.get(usize::from(field - 1)).copied().unwrap_or(0).min(u32::from(SIFT_MAX_DL)) as u16
    }

    pub(crate) fn tf(&self, word: &[u8], field: u8) -> u8 {
        self.words.get(word).map_or(0, |places| count_places(places, field))
    }

    pub(crate) fn words_max_tf(&self, matcher: &mut Words) -> Result<u8, SiftError> {
        let field = matcher.field;
        let mut best = 0_u8;
        for (word, places) in &self.words {
            if within(places, field) && matcher.matches_word(word)? {
                best = best.max(count_places(places, field));
            }
        }
        Ok(best)
    }

    pub(crate) fn matches(&self, node: &mut Node) -> Result<bool, SiftError> {
        Ok(match node {
            Node::All => true,
            Node::Nothing => false,
            Node::Word { word, field } => self.words.get(word).is_some_and(|places| within(places, *field)),
            Node::Words { words, .. } => {
                let field = words.field;
                for (word, _) in self.words.iter().filter(|(_, places)| within(places, field)) {
                    if words.matches_word(word)? {
                        return Ok(true);
                    }
                }
                false
            }
            Node::Phrase(phrase) => self.has(phrase),
            Node::Not(node) => !self.matches(node)?,
            Node::And(nodes) => self.any(nodes, false)?.is_none(),
            Node::Or(nodes) => self.any(nodes, true)?.is_some(),
        })
    }

    /// The first of the nodes whose answer is `answer`.
    fn any(&self, nodes: &mut [Node], answer: bool) -> Result<Option<usize>, SiftError> {
        for (i, node) in nodes.iter_mut().enumerate() {
            if self.matches(node)? == answer {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// `matches` for a document that is known to match when phrases are read as words in any order.
    pub(crate) fn confirms(&self, node: &mut Node) -> Result<bool, SiftError> {
        let Node::And(nodes) = node else {
            return self.matches(node);
        };
        for node in nodes.iter_mut().filter(|node| node.has_phrase()) {
            if !self.confirms(node)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn has(&self, phrase: &Phrase) -> bool {
        let lists: Option<Vec<_>> = phrase.words.iter().map(|word| self.words.get(word)).collect();
        let Some(lists) = lists else {
            return false;
        };
        let Some((rarest, offset)) = lists.iter().zip(&phrase.offsets).min_by_key(|(places, _)| places.len()) else {
            return false;
        };
        let stands = |places: &[Place], at: u32| {
            let found = places.binary_search_by_key(&at, |place| place.at);
            found.is_ok_and(|i| phrase.field == 0 || places[i].field == phrase.field)
        };
        let mut starts = rarest.iter().filter_map(|place| place.at.checked_sub(*offset));
        starts.any(|start| {
            lists.iter().zip(&phrase.offsets).all(|(places, offset)| stands(places, start.saturating_add(*offset)))
        })
    }
}
