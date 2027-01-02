#![forbid(unsafe_code)]

use std::env;
use std::process::ExitCode;

#[derive(Clone, Copy)]
struct StepState {
    fixed_left: u64,
    linear_left: u64,
    disjoint_left: u64,
    locate_retry: u64,
}

impl StepState {
    fn step_fixed(&mut self) {
        assert!(self.fixed_left > 0, "fixed walk exceeded bound");
        self.fixed_left -= 1;
    }

    fn step_linear(&mut self) {
        assert!(self.linear_left > 0, "linear walk exceeded bound");
        self.linear_left -= 1;
    }

    fn step_disjoint(&mut self) {
        assert!(self.disjoint_left > 0, "disjoint walk exceeded bound");
        self.disjoint_left -= 1;
    }

    fn step_locate(&mut self) {
        self.locate_retry += 1;
    }

    fn assert_locate_le(&self, bound: u64) {
        assert!(self.locate_retry <= bound, "LOCATE_RETRY {} > {}", self.locate_retry, bound);
    }
}

fn run_contract(arg: Option<&str>) {
    let mut state = StepState { fixed_left: 1, linear_left: 1, disjoint_left: 2, locate_retry: 0 };
    state.step_fixed();
    state.step_linear();
    for _ in 0..2 {
        state.step_disjoint();
    }
    state.step_locate();
    state.assert_locate_le(1);
    if let Some(mode) = arg {
        match mode.as_bytes().first().copied() {
            Some(b'f') => state.step_fixed(),
            Some(b'l') => state.step_linear(),
            Some(b'd') => state.step_disjoint(),
            Some(b's') => state.assert_locate_le(0),
            _ => {}
        }
    }
}

fn main() -> ExitCode {
    let arg = env::args().nth(1);
    if cfg!(debug_assertions) {
        run_contract(arg.as_deref());
    }
    ExitCode::SUCCESS
}
