//! Time windows and how `CASE` arms split them.

use super::Cmp;
use super::time::TimeType;

/// Bounds as written: `(value, excluded)`.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct Bounds {
    lo: Option<(i64, bool)>,
    hi: Option<(i64, bool)>,
}

/// A window whose finite ends, where present, belong to it.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Span {
    pub lo: Option<i64>,
    pub hi: Option<i64>,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Window {
    Empty,
    Span(Span),
}

impl Bounds {
    /// Keeps the times for which `time <cmp> value` holds.
    pub fn tighten(&mut self, cmp: Cmp, value: i64) {
        if matches!(cmp, Cmp::Greater | Cmp::GreaterEqual | Cmp::Equal) {
            self.lo = self.lo.max(Some((value, cmp == Cmp::Greater)));
        }
        if matches!(cmp, Cmp::Less | Cmp::LessEqual | Cmp::Equal) {
            let excluded = cmp == Cmp::Less;
            let tighter = self.hi.is_none_or(|(hi, open)| (value, !excluded) < (hi, !open));
            if tighter {
                self.hi = Some((value, excluded));
            }
        }
    }

    /// Every time in `self` is before every time in `other`.
    pub fn is_before(&self, other: &Self) -> bool {
        match (self.hi, other.lo) {
            (Some((hi, hi_open)), Some((lo, lo_open))) => hi < lo || (hi == lo && (hi_open || lo_open)),
            _ => false,
        }
    }

    /// `None` without a bound, with an infinite one, or when an excluded end is the last value of the type.
    pub fn window(self, ty: TimeType) -> Option<Window> {
        if self == Self::default() || [self.lo, self.hi].iter().flatten().any(|b| !ty.is_finite(b.0)) {
            return None;
        }
        let lo = match self.lo {
            Some((lo, true)) => Some(ty.next(lo)?),
            lo => lo.map(|b| b.0),
        };
        let hi = match self.hi {
            Some((hi, true)) => Some(ty.previous(hi)?),
            hi => hi.map(|b| b.0),
        };
        Some(Span { lo, hi }.window())
    }
}

impl Span {
    const fn window(self) -> Window {
        match (self.lo, self.hi) {
            (Some(lo), Some(hi)) if lo > hi => Window::Empty,
            _ => Window::Span(self),
        }
    }

    pub fn contains(&self, inner: &Self) -> bool {
        self.lo.is_none_or(|lo| inner.lo.is_some_and(|inner| inner >= lo))
            && self.hi.is_none_or(|hi| inner.hi.is_some_and(|inner| inner <= hi))
    }

    fn intersect(&self, other: &Self) -> Window {
        Self { lo: self.lo.max(other.lo), hi: self.hi.into_iter().chain(other.hi).min() }.window()
    }
}

/// Splits `span` by the arms of a `CASE`: the first arm that holds takes a time. Each part comes with the index of its
/// arm, or `None` for `ELSE`. `None` when a part has no representable end.
pub fn split_by_arms(span: Span, arms: &[Window], ty: TimeType) -> Option<Vec<(Span, Option<usize>)>> {
    let mut parts = Vec::new();
    let mut rest = vec![span];
    for (index, arm) in arms.iter().enumerate() {
        let Window::Span(arm) = arm else { continue };
        let mut next = Vec::new();
        for part in rest {
            let Window::Span(taken) = part.intersect(arm) else {
                next.push(part);
                continue;
            };
            parts.push((taken, Some(index)));
            if let Some(lo) = arm.lo {
                match ty.previous(lo) {
                    Some(hi) => push_nonempty(&mut next, Span { hi: Some(hi), ..part }),
                    None if part.lo.is_none() => return None,
                    None => {}
                }
            }
            if let Some(hi) = arm.hi {
                match ty.next(hi) {
                    Some(lo) => push_nonempty(&mut next, Span { lo: Some(lo), ..part }),
                    None if part.hi.is_none() => return None,
                    None => {}
                }
            }
        }
        rest = next;
    }
    parts.extend(rest.into_iter().map(|part| (part, None)));
    Some(parts)
}

fn push_nonempty(spans: &mut Vec<Span>, span: Span) {
    if let Window::Span(span) = span.window() {
        spans.push(span);
    }
}
