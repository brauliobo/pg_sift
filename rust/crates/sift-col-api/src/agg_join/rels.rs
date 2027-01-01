//! Relation sets, path checks and batch planning.
use std::cell::Cell;
use std::collections::HashMap;

#[derive(Debug)]
pub struct PathChecks<P, T>(HashMap<P, (T, bool)>);
impl<P: Eq + std::hash::Hash, T: PartialEq> PathChecks<P, T> {
    pub fn get(&self, path: P, target: T) -> Option<bool> {
        self.0.get(&path).and_then(|(t, v)| (t == &target).then_some(*v))
    }
    pub fn record(&mut self, path: P, target: T, raises: bool) {
        self.0.insert(path, (target, raises));
    }
}
impl<P, T> Default for PathChecks<P, T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}
thread_local! {static TRY_FACT_CALLS:Cell<i64>=const {Cell::new(0)};}
pub fn note_try_fact_call() {
    TRY_FACT_CALLS.with(|n| n.set(n.get() + 1))
}
pub fn test_try_fact_calls(reset: bool) -> i64 {
    TRY_FACT_CALLS.with(|n| if reset { n.replace(0) } else { n.get() })
}
