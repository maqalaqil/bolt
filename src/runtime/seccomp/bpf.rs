//! Compile rules to a classic BPF program. System calls are grouped into
//! ranges with one outcome and found by binary search. The kernel compiles the
//! program again for every container, so branches share their return
//! instructions to keep it short.
use super::{table::CALLS, Compare, Rule, Test, KILL_PROCESS, MISSING, TRACE};
use anyhow::{ensure, Result};

/// AUDIT_ARCH value and column in the table of system calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Arch {
    pub(super) audit: u32,
    pub(super) column: usize,
}
pub(super) const X86_64: Arch = Arch {
    audit: 0xc000_003e,
    column: 0,
};
pub(super) const I386: Arch = Arch {
    audit: 0x4000_0003,
    column: 1,
};
pub(super) const ARM64: Arch = Arch {
    audit: 0xc000_00b7,
    column: 2,
};
#[cfg(any(test, target_arch = "aarch64"))]
pub(super) const ARM: Arch = Arch {
    audit: 0x4000_0028,
    column: 3,
};
/// This machine's 64-bit architecture and the 32-bit one it can also run.
#[cfg(target_arch = "x86_64")]
pub(super) const HOST: [Arch; 2] = [X86_64, I386];
#[cfg(target_arch = "aarch64")]
pub(super) const HOST: [Arch; 2] = [ARM64, ARM];

// Instructions. A jump counts the instructions it skips.
const LOAD: u16 = 0x20;
const AND: u16 = 0x54;
const JUMP: u16 = 0x05;
const IF_EQUAL: u16 = 0x15;
const IF_GREATER: u16 = 0x25;
const IF_GREATER_OR_EQUAL: u16 = 0x35;
const RETURN: u16 = 0x06;

// Offsets in struct seccomp_data on a little-endian machine.
const NUMBER: u32 = 0;
const ARCH: u32 = 4;
const fn low(argument: u8) -> u32 {
    16 + 8 * argument as u32
}
const fn high(argument: u8) -> u32 {
    low(argument) + 4
}

// The 32-bit ABI with 64-bit registers marks its numbers with this bit.
const X32: u32 = 0x4000_0000;
// 32-bit ARM has a few calls outside the normal table.
const ARM_PRIVATE: u32 = 0x0f_0000;
const MAX_PROGRAM: usize = 4096;

type Code = Vec<u64>;

/// What happens to a system call or an argument.
#[derive(Clone, PartialEq, Eq)]
enum Outcome {
    Action(u32),
    /// Instructions that end with a return on every path.
    Tests(Code),
}

const fn jump(code: u16, yes: u8, no: u8, value: u32) -> u64 {
    code as u64 | (yes as u64) << 16 | (no as u64) << 24 | (value as u64) << 32
}
const fn plain(code: u16, value: u32) -> u64 {
    jump(code, 0, 0, value)
}

/// Compile for the given architectures. Calls from any other one kill the
/// process. Unless the default allows them, calls that are newer than every
/// rule report ENOSYS, so that programs use their fallback for older kernels.
pub(super) fn compile(rules: &[Rule], default: u32, arches: &[Arch]) -> Result<Code> {
    // Each call with each rule that names it. Profiles can name calls of
    // other architectures and future kernels.
    let mut calls: Vec<(usize, &Rule)> = Vec::new();
    for rule in rules {
        for name in &rule.names {
            if let Ok(index) = CALLS.binary_search_by_key(name, |(name, _)| name) {
                calls.push((index, rule));
            }
        }
    }
    calls.sort_by_key(|(index, _)| *index);
    let mut code = vec![plain(LOAD, ARCH)];
    for arch in arches {
        let body = search(&ranges(&calls, default, *arch));
        code.push(jump(IF_EQUAL, 1, 0, arch.audit));
        code.push(plain(JUMP, 1 + body.len() as u32));
        code.push(plain(LOAD, NUMBER));
        code.extend(body);
    }
    code.push(plain(RETURN, KILL_PROCESS));
    ensure!(
        code.len() <= MAX_PROGRAM,
        "the system call filter is too large for the kernel"
    );
    Ok(code)
}

/// Consecutive system calls with one outcome, by their first number.
fn ranges(calls: &[(usize, &Rule)], default: u32, arch: Arch) -> Vec<(u32, Outcome)> {
    let mut calls: Vec<(u32, &Rule)> = calls
        .iter()
        .filter_map(|(index, rule)| {
            let number = u32::try_from(CALLS[*index].1[arch.column]).ok()?;
            Some((number, *rule))
        })
        .collect();
    calls.sort_by_key(|(number, _)| *number);
    let last = calls
        .iter()
        .map(|(number, _)| *number)
        .filter(|number| *number < ARM_PRIVATE)
        .max();

    let mut ranges: Vec<(u32, Outcome)> = Vec::new();
    let mut add = |start: u32, outcome: Outcome| match ranges.last_mut() {
        Some((first, previous)) if *first == start => *previous = outcome,
        Some((_, previous)) if *previous == outcome => {}
        _ => ranges.push((start, outcome)),
    };
    let denied = strictness(default) < strictness(TRACE);
    let unknown = if denied && last.is_some() {
        MISSING
    } else {
        default
    };
    add(0, Outcome::Action(default));
    for group in calls.chunk_by(|a, b| a.0 == b.0) {
        let number = group[0].0;
        let matching: Vec<_> = group.iter().map(|(_, rule)| *rule).collect();
        add(number, outcome(&matching, default));
        let known = last.is_some_and(|last| number < last);
        let next = if known { default } else { unknown };
        add(number + 1, Outcome::Action(next));
    }
    if arch == X86_64 {
        add(X32, Outcome::Action(MISSING));
    }
    // Replacing an entry can leave two equal neighbors.
    ranges.dedup_by(|next, previous| next.1 == previous.1);
    ranges
}

/// Find the range that contains the loaded value, by halves.
fn search(ranges: &[(u32, Outcome)]) -> Code {
    let mut tree = Tree::default();
    tree.halve(ranges);
    tree.reversed.reverse();
    tree.reversed
}

/// A program written from its end to its start, because jumps only go forward.
/// A place is the number of instructions from there to the end.
#[derive(Default)]
struct Tree {
    reversed: Code,
    returns: Vec<(u32, usize)>,
}

impl Tree {
    const REACH: usize = u8::MAX as usize;

    /// Put this instruction before all others.
    fn put(&mut self, instruction: u64) -> usize {
        self.reversed.push(instruction);
        self.reversed.len()
    }

    /// The place where the search of these ranges starts.
    fn halve(&mut self, ranges: &[(u32, Outcome)]) -> usize {
        if let [(_, outcome)] = ranges {
            return self.outcome(outcome);
        }
        let (left, right) = ranges.split_at(ranges.len() / 2);
        let start = right[0].0;
        let (mut right, mut left) = (self.halve(right), self.halve(left));
        // A branch skips at most 255 instructions, and one of these jumps
        // could move the other target out of reach.
        for place in [&mut right, &mut left] {
            if self.reversed.len() + 1 - *place > Self::REACH {
                let skip = self.reversed.len() - *place;
                *place = self.put(plain(JUMP, skip as u32));
            }
        }
        let skip = |place| (self.reversed.len() - place) as u8;
        let branch = jump(IF_GREATER_OR_EQUAL, skip(right), skip(left), start);
        self.put(branch)
    }

    fn outcome(&mut self, outcome: &Outcome) -> usize {
        match outcome {
            Outcome::Action(action) => {
                let near = self.returns.iter().rev().find(|(a, _)| a == action);
                match near {
                    // Leave room for the instructions before the branch.
                    Some((_, place)) if self.reversed.len() - place < Self::REACH / 2 => *place,
                    _ => {
                        let place = self.put(plain(RETURN, *action));
                        self.returns.push((*action, place));
                        place
                    }
                }
            }
            Outcome::Tests(code) => {
                self.reversed.extend(code.iter().rev());
                self.reversed.len()
            }
        }
    }
}

/// The kernel orders actions by their value as a signed number.
fn strictness(action: u32) -> i32 {
    action as i32
}

/// All rules of one system call, the strictest first.
fn outcome(rules: &[&Rule], default: u32) -> Outcome {
    let last = rules
        .iter()
        .filter(|rule| rule.tests.is_empty())
        .map(|rule| rule.action)
        .min_by_key(|action| strictness(*action));
    let mut conditional: Vec<_> = rules
        .iter()
        .filter(|rule| !rule.tests.is_empty())
        .filter(|rule| last.is_none_or(|last| strictness(rule.action) < strictness(last)))
        .collect();
    conditional.sort_by_key(|rule| strictness(rule.action));
    let last = last.unwrap_or(default);
    if conditional.is_empty() {
        return Outcome::Action(last);
    }

    let mut code = Vec::new();
    while let Some((rule, rest)) = conditional.split_first() {
        if let Some(values) = value_ranges(&conditional, last) {
            code.extend(values);
            return Outcome::Tests(code);
        }
        let mut tests: Code = rule.tests.iter().flat_map(test).collect();
        // Leave a failed test for the instruction after the return.
        let end = tests.len() + 1;
        for (index, instruction) in tests.iter_mut().enumerate() {
            let skip = (end - index - 1) as u64;
            for shift in [16, 24] {
                if *instruction >> shift & 0xff == FAIL as u64 && is_branch(*instruction) {
                    *instruction = *instruction & !(0xff << shift) | skip << shift;
                }
            }
        }
        code.extend(tests);
        code.push(plain(RETURN, rule.action));
        conditional = rest.to_vec();
    }
    code.push(plain(RETURN, last));
    Outcome::Tests(code)
}

/// Many rules that each allow one value of the same argument become a search
/// for the value. None unless every rule has that form.
fn value_ranges(rules: &[&&Rule], last: u32) -> Option<Code> {
    let action = rules.first()?.action;
    let argument = rules[0].tests[0].argument;
    let mut allowed = Vec::new();
    for rule in rules {
        let [test] = rule.tests[..] else { return None };
        if rule.action != action || test.argument != argument || test.mask != u64::MAX {
            return None;
        }
        let value = u32::try_from(test.value).ok()?;
        let interval = match test.compare {
            Compare::Equal => (value, value.checked_add(1)),
            Compare::Less => (0, Some(value)),
            Compare::LessOrEqual => (0, value.checked_add(1)),
            _ => return None,
        };
        allowed.push(interval);
    }
    let mut edges: Vec<u32> = allowed
        .iter()
        .flat_map(|(start, end)| [Some(*start), *end])
        .flatten()
        .chain([0])
        .collect();
    edges.sort_unstable();
    edges.dedup();
    let mut ranges: Vec<(u32, Outcome)> = Vec::new();
    for edge in edges {
        let inside = allowed
            .iter()
            .any(|(start, end)| edge >= *start && end.is_none_or(|end| edge < end));
        let outcome = Outcome::Action(if inside { action } else { last });
        if ranges
            .last()
            .is_none_or(|(_, previous)| *previous != outcome)
        {
            ranges.push((edge, outcome));
        }
    }
    let mut code = vec![
        plain(LOAD, high(argument)),
        jump(IF_EQUAL, 1, 0, 0),
        plain(RETURN, last),
        plain(LOAD, low(argument)),
    ];
    code.extend(search(&ranges));
    Some(code)
}

// Placeholder for a jump to the end of the rule.
const FAIL: u8 = 0xff;

fn is_branch(instruction: u64) -> bool {
    [IF_EQUAL, IF_GREATER, IF_GREATER_OR_EQUAL].contains(&(instruction as u16))
}

/// Continue after the last instruction if the condition holds.
fn test(test: &Test) -> Code {
    let half = |offset: u32, mask: u32| {
        let load = plain(LOAD, offset);
        if mask == u32::MAX {
            vec![load]
        } else {
            vec![load, plain(AND, mask)]
        }
    };
    let (high_value, low_value) = ((test.value >> 32) as u32, test.value as u32);
    let mut code = half(high(test.argument), (test.mask >> 32) as u32);
    let lower = half(low(test.argument), test.mask as u32);
    // Instructions to skip when the high half alone decides.
    let done = lower.len() as u8 + 1;
    match test.compare {
        Compare::Equal => code.push(jump(IF_EQUAL, 0, FAIL, high_value)),
        Compare::NotEqual => code.push(jump(IF_EQUAL, 0, done, high_value)),
        Compare::Greater | Compare::GreaterOrEqual => code.extend([
            jump(IF_GREATER, done + 1, 0, high_value),
            jump(IF_EQUAL, 0, FAIL, high_value),
        ]),
        Compare::Less | Compare::LessOrEqual => code.extend([
            jump(IF_GREATER, FAIL, 0, high_value),
            jump(IF_EQUAL, 0, done, high_value),
        ]),
    }
    code.extend(lower);
    code.push(match test.compare {
        Compare::Equal => jump(IF_EQUAL, 0, FAIL, low_value),
        Compare::NotEqual => jump(IF_EQUAL, FAIL, 0, low_value),
        Compare::Greater => jump(IF_GREATER, 0, FAIL, low_value),
        Compare::GreaterOrEqual => jump(IF_GREATER_OR_EQUAL, 0, FAIL, low_value),
        Compare::Less => jump(IF_GREATER_OR_EQUAL, FAIL, 0, low_value),
        Compare::LessOrEqual => jump(IF_GREATER, FAIL, 0, low_value),
    });
    code
}
