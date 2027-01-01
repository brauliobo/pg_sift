use core::fmt;
use core::ops::Deref;

use sift_host::SiftError;
use sift_page::{PageSource, StreamReader};

use super::meta::SegmentMeta;
use super::phrase::{Before, PhraseCheck};
use super::postings::{Postings, TermInfo};
use super::segment::Segment;
use super::wide::Wide;
use crate::dict::SIFT_TERM_POS;
use crate::query::{Node, Phrase, Words, term_of};
use crate::segment::masks::{PageMasks, PageUnion};

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
enum At {
    #[default]
    Start,
    Superblock(u32),
    End,
}

/// A term and its documents in the superblock it is at.
#[derive(Debug)]
pub(super) struct Term<B> {
    pub(super) postings: Postings<B>,
    pub(super) rows: PageMasks,
    pub(super) before: Before,
    at: At,
}

type Bytes<S> = StreamReader<S>;

/// The documents that all of these have, without those of `without`.
struct All<S: PageSource> {
    terms: Vec<Term<Bytes<S>>>,
    others: Vec<Cursor<S>>,
    without: Vec<Cursor<S>>,
    phrases: Vec<PhraseCheck>,
    /// The caller checks the phrases, after it has cleared other documents.
    deferred: bool,
}

enum Kind<S: PageSource> {
    /// Every document of the segment.
    Everything,
    All(All<S>),
    Any(Vec<Cursor<S>>, PageUnion),
    Wide(Wide),
}

/// The documents of a segment that a part of a query finds, superblock by superblock.
pub(super) struct Cursor<S: PageSource> {
    kind: Kind<S>,
    at: At,
    rows: PageMasks,
}

impl<S: PageSource> fmt::Debug for Cursor<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cursor").field("at", &self.at).finish_non_exhaustive()
    }
}

impl At {
    /// Where a seek to `sb` ends without moving: the superblock, or `None` at the end.
    fn answers(self, sb: u32) -> Option<Option<u32>> {
        match self {
            Self::End => Some(None),
            Self::Superblock(at) if at >= sb => Some(Some(at)),
            _ => None,
        }
    }

    fn set(&mut self, found: Option<u32>) -> Option<u32> {
        *self = found.map_or(Self::End, Self::Superblock);
        found
    }
}

impl<S: PageSource> Term<Bytes<S>> {
    pub(super) const fn new(postings: Postings<Bytes<S>>) -> Self {
        Self { postings, rows: PageMasks::new(), before: Before::new(), at: At::Start }
    }

    fn seek(&mut self, sb: u32) -> Result<Option<u32>, SiftError> {
        if let Some(known) = self.at.answers(sb) {
            return Ok(known);
        }
        self.before = Before::new();
        let found = self.postings.seek_masks(sb, &mut self.rows)?.map(|(found, _, _)| found);
        Ok(self.at.set(found))
    }
}

impl<S: PageSource + Clone> All<S> {
    const fn of(terms: Vec<Term<Bytes<S>>>) -> Self {
        Self { terms, others: Vec::new(), without: Vec::new(), phrases: Vec::new(), deferred: false }
    }

    fn single_term(&mut self) -> Option<&mut Postings<Bytes<S>>> {
        let [term] = self.terms.as_mut_slice() else { return None };
        (self.others.is_empty() && self.without.is_empty() && self.phrases.is_empty()).then_some(&mut term.postings)
    }

    fn check_phrases(&mut self, rows: &mut PageMasks) -> Result<(), SiftError> {
        self.phrases.iter_mut().try_for_each(|phrase| phrase.filter(&mut self.terms, rows))
    }

    /// The first superblock at or after `sb` that every part has.
    fn align<M: Deref<Target = SegmentMeta>>(
        &mut self,
        segment: &mut Segment<S, M>,
        mut sb: u32,
    ) -> Result<Option<u32>, SiftError> {
        'again: loop {
            for term in &mut self.terms {
                match term.seek(sb)? {
                    None => return Ok(None),
                    Some(at) if at > sb => {
                        sb = at;
                        continue 'again;
                    }
                    Some(_) => {}
                }
            }
            for other in &mut self.others {
                match other.seek(segment, sb)? {
                    None => return Ok(None),
                    Some(at) if at > sb => {
                        sb = at;
                        continue 'again;
                    }
                    Some(_) => {}
                }
            }
            return Ok(Some(sb));
        }
    }

    fn seek<M: Deref<Target = SegmentMeta>>(
        &mut self,
        segment: &mut Segment<S, M>,
        mut from: u32,
        rows: &mut PageMasks,
    ) -> Result<Option<u32>, SiftError> {
        if let Some(term) = self.single_term() {
            return Ok(term.seek_masks(from, rows)?.map(|(sb, _, _)| sb));
        }
        while let Some(sb) = self.align(segment, from)? {
            let mut parts = self.terms.iter().map(|term| &term.rows).chain(self.others.iter().map(|other| &other.rows));
            if let Some(first) = parts.next() {
                rows.clone_from(first);
            }
            parts.for_each(|part| rows.intersect(part));
            for without in &mut self.without {
                if !rows.is_empty() && without.seek(segment, sb)? == Some(sb) {
                    rows.subtract(&without.rows);
                }
            }
            if !self.deferred && !rows.is_empty() {
                self.check_phrases(rows)?;
            }
            if !rows.is_empty() {
                return Ok(Some(sb));
            }
            let Some(next) = sb.checked_add(1) else { break };
            from = next;
        }
        Ok(None)
    }
}

impl<S: PageSource + Clone> Cursor<S> {
    fn of(kind: Kind<S>) -> Self {
        Self { kind, at: At::Start, rows: PageMasks::new() }
    }

    fn of_term(postings: Postings<Bytes<S>>) -> Self {
        Self::of(Kind::All(All::of(vec![Term::new(postings)])))
    }

    pub(super) fn single_term(&mut self) -> Option<&mut Postings<Bytes<S>>> {
        let Kind::All(all) = &mut self.kind else { return None };
        all.single_term()
    }

    /// The documents where the cursor is.
    pub(super) const fn rows(&self) -> &PageMasks {
        &self.rows
    }

    /// Goes to the first superblock at or after `sb` with documents. Stays where it is when it is there already.
    pub(super) fn seek<M: Deref<Target = SegmentMeta>>(
        &mut self,
        segment: &mut Segment<S, M>,
        sb: u32,
    ) -> Result<Option<u32>, SiftError> {
        if let Some(known) = self.at.answers(sb) {
            return Ok(known);
        }
        let rows = &mut self.rows;
        let found = match &mut self.kind {
            Kind::Everything => segment.docs_from(sb)?.map(|docs| {
                rows.load(*docs.pages(), docs.rows().iter().copied());
                docs.sb
            }),
            Kind::All(all) => all.seek(segment, sb, rows)?,
            Kind::Any(cursors, union) => {
                let mut first = None;
                union.clear();
                for cursor in cursors {
                    if cursor.at.answers(sb).is_none() {
                        core::mem::swap(rows, &mut cursor.rows);
                    }
                    let Some(at) = cursor.seek(segment, sb)? else { continue };
                    if first.is_none_or(|old| at < old) {
                        first = Some(at);
                        union.clear();
                    }
                    if first == Some(at) {
                        union.add(&cursor.rows);
                    }
                    if at == sb {
                        core::mem::swap(rows, &mut cursor.rows);
                        cursor.at = At::Start;
                    }
                }
                union.copy_to(rows);
                first
            }
            Kind::Wide(wide) => wide.seek(segment, sb, rows)?,
        };
        Ok(self.at.set(found))
    }

    /// Lets go of pinned pages. The cursor stays where it is.
    pub(super) fn release(&mut self) {
        match &mut self.kind {
            Kind::Everything | Kind::Wide(_) => {}
            Kind::Any(cursors, _) => cursors.iter_mut().for_each(Self::release),
            Kind::All(all) => {
                all.terms.iter_mut().for_each(|term| term.postings.release());
                all.others.iter_mut().chain(&mut all.without).for_each(Self::release);
            }
        }
    }

    /// Leaves the phrases that every document must have to `check_phrases`.
    pub(super) const fn defer_phrases(&mut self) {
        if let Kind::All(all) = &mut self.kind {
            all.deferred = true;
        }
    }

    /// Clears the documents without the phrases that were left out. `rows` are of the superblock where the cursor is.
    pub(super) fn check_phrases(&mut self, rows: &mut PageMasks) -> Result<(), SiftError> {
        match &mut self.kind {
            Kind::All(all) if all.deferred => all.check_phrases(rows),
            _ => Ok(()),
        }
    }

    /// Ranked candidates arrive in page order within the current superblock.
    pub(super) fn matches_phrases(&mut self, page: usize, offset: usize) -> Result<bool, SiftError> {
        if let Kind::All(all) = &mut self.kind
            && all.deferred
        {
            for phrase in &mut all.phrases {
                if !phrase.holds(&mut all.terms, page, offset)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub(super) fn rewind(&mut self) {
        self.at = At::Start;
        self.rows.clear();
        match &mut self.kind {
            Kind::Everything => {}
            Kind::All(all) => {
                for term in &mut all.terms {
                    term.postings.rewind();
                    term.rows.clear();
                    term.at = At::Start;
                }
                all.others.iter_mut().for_each(Self::rewind);
                all.without.iter_mut().for_each(Self::rewind);
            }
            Kind::Any(cursors, union) => {
                cursors.iter_mut().for_each(Self::rewind);
                union.clear();
            }
            Kind::Wide(wide) => wide.rewind(),
        }
    }
}

/// Makes the cursors of a query for one segment.
pub(super) struct Opening<'s, S: PageSource, M> {
    pub(super) segment: &'s mut Segment<S, M>,
    pub(super) utf8: bool,
    /// Terms that words may still be expanded to.
    pub(super) expansions: usize,
    pub(super) most_expansions: usize,
    /// Bytes for the documents of words that stand for more terms.
    pub(super) budget: usize,
    /// The segment lacks positions for a phrase, so that some documents need their text.
    pub(super) undecided: bool,
    /// Documents of the terms opened so far.
    pub(super) postings: u64,
}

impl<S: PageSource + Clone, M: Deref<Target = SegmentMeta>> Opening<'_, S, M> {
    /// The cursor of `node`, `None` when it finds nothing. Where the segment cannot decide a phrase, the cursor finds the documents
    /// that may match when `may`, else those that match for sure.
    pub(super) fn open(&mut self, node: &Node, may: bool) -> Result<Option<Cursor<S>>, SiftError> {
        match node {
            Node::All => Ok(Some(Cursor::of(Kind::Everything))),
            Node::Nothing => Ok(None),
            Node::Word { word, field } => self.term(&term_of(word, *field, self.utf8)),
            Node::Words { term: Some(term), .. } => self.term(term),
            Node::Words { words, term: None } => self.words(words),
            Node::Phrase(phrase) => self.phrase(phrase, may),
            Node::Not(_) => self.all(core::slice::from_ref(node), may),
            Node::And(nodes) => self.all(nodes, may),
            Node::Or(nodes) => {
                let mut cursors = Vec::with_capacity(nodes.len());
                for node in nodes {
                    cursors.extend(self.open(node, may)?);
                }
                Ok(any(cursors, self.segment.meta().header.ndocs))
            }
        }
    }

    fn term(&mut self, term: &[u8]) -> Result<Option<Cursor<S>>, SiftError> {
        let found = self.segment.term(term)?;
        found.map(|term| self.postings_of(term).map(Cursor::of_term)).transpose()
    }

    fn postings_of(&mut self, term: TermInfo) -> Result<Postings<Bytes<S>>, SiftError> {
        self.postings += u64::from(term.meta.df);
        self.segment.postings(term)
    }

    fn words(&mut self, words: &Words) -> Result<Option<Cursor<S>>, SiftError> {
        let mut matcher = words.clone();
        let most = self.expansions.min(self.most_expansions);
        let mut found = Vec::new();
        let mut terms = self.segment.terms_from(words.range().0)?;
        while let Some(term) = terms.next_of(&mut matcher)? {
            if found.len() == most {
                return Ok(Some(Cursor::of(Kind::Wide(Wide::new(words, self.budget)))));
            }
            found.push(term);
        }
        self.expansions -= found.len();
        let open = |term| self.postings_of(term).map(Cursor::of_term);
        Ok(any(found.into_iter().map(open).collect::<Result<_, _>>()?, self.segment.meta().header.ndocs))
    }

    fn phrase(&mut self, phrase: &Phrase, may: bool) -> Result<Option<Cursor<S>>, SiftError> {
        let Some((found, parts, decides)) = lookup_phrase(self.segment, phrase, self.utf8)? else {
            return Ok(None);
        };
        self.undecided |= !decides;
        if !decides && !may {
            return Ok(None);
        }
        let open = |term| self.postings_of(term).map(Term::new);
        let mut all = All::of(found.into_iter().map(open).collect::<Result<_, _>>()?);
        all.phrases.extend(decides.then(|| PhraseCheck::new(parts)));
        Ok(Some(Cursor::of(Kind::All(all))))
    }

    fn all(&mut self, nodes: &[Node], may: bool) -> Result<Option<Cursor<S>>, SiftError> {
        let mut all = All::of(Vec::new());
        for node in nodes {
            if let Node::Not(node) = node {
                all.without.extend(self.open(node, !may)?);
                continue;
            }
            let Some(cursor) = self.open(node, may)? else {
                return Ok(None);
            };
            match cursor.kind {
                Kind::All(part) => all.take(part),
                _ => all.others.push(cursor),
            }
        }
        if all.terms.is_empty() && all.others.is_empty() {
            all.others.push(Cursor::of(Kind::Everything));
        }
        Ok(Some(Cursor::of(Kind::All(all))))
    }
}

impl<S: PageSource> All<S> {
    fn take(&mut self, mut part: Self) {
        let before = self.terms.len();
        part.phrases.iter_mut().flat_map(|phrase| &mut phrase.parts).for_each(|(term, _)| *term += before);
        self.terms.append(&mut part.terms);
        self.others.append(&mut part.others);
        self.without.append(&mut part.without);
        self.phrases.append(&mut part.phrases);
    }
}

pub(super) fn lookup_phrase<S: PageSource + Clone, M: Deref<Target = SegmentMeta>>(
    segment: &mut Segment<S, M>,
    phrase: &Phrase,
    utf8: bool,
) -> Result<Option<(Vec<TermInfo>, Vec<(usize, u32)>, bool)>, SiftError> {
    let mut found: Vec<(&[u8], TermInfo)> = Vec::new();
    for word in &phrase.words {
        if !found.iter().any(|(known, _)| known == word) {
            let Some(term) = segment.term(&term_of(word, phrase.field, utf8))? else {
                return Ok(None);
            };
            found.push((word, term));
        }
    }
    found.sort_by_key(|(_, term)| term.meta.df);
    let decides = found.iter().all(|(_, term)| term.meta.flags & SIFT_TERM_POS != 0);
    let numbered = |(word, &after)| found.iter().position(|(known, _)| known == word).map(|term| (term, after));
    let mut parts: Vec<_> = phrase.words.iter().zip(&phrase.offsets).filter_map(numbered).collect();
    parts.sort_unstable();
    let infos = found.into_iter().map(|(_, term)| term).collect();
    Ok(Some((infos, parts, decides)))
}

fn any<S: PageSource + Clone>(mut cursors: Vec<Cursor<S>>, ndocs: u64) -> Option<Cursor<S>> {
    if let Some(at) = cursors
        .iter_mut()
        .position(|cursor| cursor.single_term().is_some_and(|term| u64::from(term.term().df) == ndocs))
    {
        return Some(cursors.swap_remove(at));
    }
    if cursors.len() <= 1 { cursors.pop() } else { Some(Cursor::of(Kind::Any(cursors, PageUnion::default()))) }
}
