use sift_host::{SiftError, SiftErrorKind};

use super::builtin::{literal_start, whole_word};
use super::{
    QKind, QNode, code_points, first_char_len, fuzzy_dead_prefix, lev_within_u32, prefix_of_hashed_bytes, wild_match,
};
use crate::SIFT_MAX_TERM_BYTES;
use crate::analyze::term_encode_field_lim;
use crate::dict::driver::TermMatcherState;
use crate::regex::{Regex, RegexError};

/// Bytes a word may be longer or shorter for each character it differs by.
const CHAR_BYTES: usize = 4;

#[derive(Clone, Debug)]
enum Pattern {
    Prefix,
    Wildcard,
    /// The first character is fixed. `rest` are the others.
    Fuzzy {
        first: usize,
        rest: Vec<u32>,
        distance: usize,
    },
    Regex(Regex),
}

/// The words that a prefix, a pattern, a fuzzy word or a regular expression stands for.
#[derive(Clone, Debug)]
pub struct Words {
    text: Vec<u8>,
    pub(crate) field: u8,
    utf8: bool,
    pattern: Pattern,
    terms: TermMatcherState,
}

fn failed(why: RegexError) -> SiftError {
    SiftError::new(SiftErrorKind::Regex { msg: format!("regular expression failed: {}", why.message()) })
}

impl Words {
    pub(crate) fn prefix(prefix: &[u8], field: u8) -> Result<Self, SiftError> {
        let terms = TermMatcherState::new(QKind::Prefix as i32, prefix, field, &[])?;
        Ok(Self { text: prefix.to_vec(), field, utf8: true, pattern: Pattern::Prefix, terms })
    }

    pub fn of(leaf: &QNode, utf8: bool) -> Result<Self, SiftError> {
        let text = &leaf.text;
        let (pattern, start) = match leaf.kind {
            QKind::Prefix => (Pattern::Prefix, Vec::new()),
            QKind::Wildcard => (Pattern::Wildcard, Vec::new()),
            QKind::Fuzzy => {
                let first = first_char_len(text, utf8);
                let rest = code_points(&text[first..], utf8);
                (Pattern::Fuzzy { first, rest, distance: leaf.fuzzy.into() }, text[..first].to_vec())
            }
            QKind::Regex => {
                let regex = whole_word(text, utf8, leaf.loc)?;
                let start = literal_start(&regex).into_bytes();
                (Pattern::Regex(regex), start)
            }
            kind => return Err(SiftError::invariant(format!("sift: query node kind {kind:?} has no term matcher"))),
        };
        let terms = TermMatcherState::new(leaf.kind as i32, text, leaf.field, &start)?;
        Ok(Self { text: text.clone(), field: leaf.field, utf8, pattern, terms })
    }

    pub(crate) fn matches(&mut self, word: &[u8]) -> Result<bool, SiftError> {
        let text = &self.text[..];
        Ok(match &mut self.pattern {
            Pattern::Prefix => word.starts_with(text) || prefix_of_hashed_bytes(text, word),
            Pattern::Wildcard => wild_match(text, word),
            Pattern::Fuzzy { first, rest, distance } => {
                text.len().abs_diff(word.len()) <= CHAR_BYTES * *distance
                    && word.starts_with(&text[..*first])
                    && lev_within_u32(rest, &code_points(&word[*first..], self.utf8), *distance)
            }
            Pattern::Regex(regex) => match regex.exec(&code_points(word, self.utf8), 0, &mut []) {
                Ok(()) => true,
                Err(RegexError::NoMatch) => false,
                Err(why) => return Err(failed(why)),
            },
        })
    }

    /// `matches` for a word of a text. With a field a long word is stored shortened.
    pub fn matches_word(&mut self, word: &[u8]) -> Result<bool, SiftError> {
        if self.field == 0 || word.len() < SIFT_MAX_TERM_BYTES {
            return self.matches(word);
        }
        self.matches(&term_encode_field_lim(self.field, word, self.utf8, SIFT_MAX_TERM_BYTES)[1..])
    }

    /// `matches` for a term of the dictionary.
    pub(crate) fn matches_term(&mut self, term: &[u8]) -> Result<bool, SiftError> {
        let word = self.terms.strip_for_match(term).map(<[u8]>::len);
        word.map_or(Ok(false), |len| self.matches(&term[term.len() - len..]))
    }

    /// The first term that can match, and the first after all that can.
    pub(crate) fn range(&self) -> (&[u8], Option<&[u8]>) {
        (&self.terms.lo, self.terms.hi.as_deref())
    }

    /// The next term that can match when `term` shows that those after it cannot. Empty: none can.
    pub(crate) fn skip(&self, term: &[u8]) -> Option<Vec<u8>> {
        let Pattern::Fuzzy { first, rest, distance } = &self.pattern else {
            return None;
        };
        let word = self.terms.strip_for_match(term)?;
        let dead = fuzzy_dead_prefix(&self.text[..*first], rest, *distance, word, self.utf8);
        (dead > 0).then(|| self.terms.skip_bound(term, dead).unwrap_or_default())
    }
}
