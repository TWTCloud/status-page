//! Regular expressions of the `match` and `search` functions, followed one byte at a time so that
//! each state of the automaton counts as a step.

use super::{Outcome, TooCostly};
use regex_automata::nfa::thompson::{Compiler, State, NFA};
use regex_automata::util::primitives::StateID;

/// In bytes, once compiled.
const SIZE_LIMIT: usize = 4 * 1024 * 1024;

pub(super) struct Pattern {
    automaton: NFA,
    /// For each state, the last turn that reached it.
    reached: Vec<usize>,
    turn: usize,
    pending: Vec<StateID>,
}

impl Pattern {
    pub(super) fn new(source: &str) -> Outcome<Option<Self>> {
        let config = NFA::config().nfa_size_limit(Some(SIZE_LIMIT));
        match Compiler::new().configure(config).build(source) {
            Ok(automaton) => Ok(Some(Self {
                reached: vec![0; automaton.states().len()],
                automaton,
                turn: 0,
                pending: Vec::new(),
            })),
            Err(error) if error.size_limit().is_some() => Err(TooCostly),
            Err(_) => Ok(None),
        }
    }

    pub(super) fn states(&self) -> usize {
        self.automaton.states().len()
    }

    pub(super) fn is_match(&mut self, text: &[u8], steps: &mut usize) -> Outcome<bool> {
        let start = self.automaton.start_anchored();
        let (mut current, mut next) = (Vec::new(), Vec::new());
        self.turn += 1;
        for at in 0..=text.len() {
            // A match can start anywhere. The turn is that of the states the last byte led to.
            if self.enter(start, text, at, &mut current, steps)? {
                return Ok(true);
            }
            self.turn += 1;
            let Some(byte) = text.get(at) else { break };
            for state in current.drain(..) {
                let target = match self.automaton.state(state) {
                    State::ByteRange { trans } => trans.matches_byte(*byte).then_some(trans.next),
                    State::Sparse(transitions) => transitions.matches_byte(*byte),
                    State::Dense(transitions) => transitions.matches_byte(*byte),
                    _ => None,
                };
                if let Some(target) = target {
                    if self.enter(target, text, at + 1, &mut next, steps)? {
                        return Ok(true);
                    }
                }
            }
            std::mem::swap(&mut current, &mut next);
        }
        Ok(false)
    }

    /// Add to `reading` the states that `state` leads to and that read a byte. `true` when one of
    /// them ends a match instead.
    fn enter(
        &mut self,
        state: StateID,
        text: &[u8],
        at: usize,
        reading: &mut Vec<StateID>,
        steps: &mut usize,
    ) -> Outcome<bool> {
        self.pending.clear();
        self.pending.push(state);
        while let Some(id) = self.pending.pop() {
            *steps = steps.checked_sub(1).ok_or(TooCostly)?;
            if std::mem::replace(&mut self.reached[id], self.turn) == self.turn {
                continue;
            }
            match self.automaton.state(id) {
                State::Match { .. } => return Ok(true),
                State::Fail => {}
                State::Capture { next, .. } => self.pending.push(*next),
                State::Look { look, next } => {
                    if self.automaton.look_matcher().matches(*look, text, at) {
                        self.pending.push(*next);
                    }
                }
                State::Union { alternates } => self.pending.extend(alternates.iter()),
                State::BinaryUnion { alt1, alt2 } => self.pending.extend([*alt1, *alt2]),
                State::ByteRange { .. } | State::Sparse(_) | State::Dense(_) => reading.push(id),
            }
        }
        Ok(false)
    }
}
