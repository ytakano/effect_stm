//! G02-G04. Share the verified program and observation format only.
#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/nodes.rs");
    include!("../../stm-workloads/src/layout.rs");
    include!("../../stm-workloads/src/pools.rs");
    include!("../../stm-workloads/src/words.rs");
    include!("../../stm-workloads/src/structures.rs");
    include!("../../stm-workloads/src/chains.rs");
    include!("../../stm-workloads/src/samples.rs");
    include!("../../stm-workloads/src/states.rs");
    include!("../../stm-workloads/src/readings.rs");
    include!("../../stm-workloads/src/named_references.rs");
    include!("../../stm-workloads/src/seglist.rs");
    include!("../../stm-workloads/src/pool_eval.rs");
}

#[path = "support/backends.rs"]
mod backends;

#[path = "differential/aot.rs"]
mod aot;
#[path = "differential/comparison.rs"]
mod comparison;
#[path = "differential/diagnostics.rs"]
mod diagnostics;
#[path = "differential/extensions.rs"]
mod extensions;
#[path = "differential/float_fixed.rs"]
mod float_fixed;
#[path = "differential/float_nodes.rs"]
mod float_nodes;
#[path = "differential/model.rs"]
mod model;
#[path = "differential/segmented.rs"]
mod segmented;
#[path = "differential/small.rs"]
mod small;
#[path = "differential/typed_layout.rs"]
mod typed_layout;
include!("differential/fixtures.rs");

use Request::*;
use std::collections::BTreeMap;
use stm_compiler::Module;
use stm_ir::VerifiedProgram;
use stm_reference::{
    Input::{self, Scalar, Slot},
    Outcome,
};
use stm_spi::{ConflictReason, Fault};
use stm_workloads::explicit::bank;

const N: usize = 8;
const INITIAL: [u32; N] = [100, 200, 300, 400, 500, 600, 700, 800];
const ALL: [usize; 8] = [3, 1, 2, 0, 7, 6, 4, 5];

#[derive(Debug, Clone, Copy)]
enum Request {
    Increment(usize),
    Read8([usize; 8]),
    Transfer(usize, usize, u32),
    Probe(usize, u32, usize),
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Conflict(ConflictReason),
    Read(u32),
}

// Attempts start at 1. Operation 0 is begin, then each attempted read/write,
// then commit or abort. Read overrides simulate a response, not a store write.
type Script = BTreeMap<(usize, usize), Action>;

#[derive(Debug, Clone)]
struct Case<const S: usize = N, Q = Request> {
    initial: [u32; S],
    request: Q,
    script: Script,
    limit: u32,
    budget: u32,
}

impl<const S: usize, Q> Case<S, Q> {
    fn new(initial: [u32; S], request: Q) -> Self {
        Self {
            initial,
            request,
            script: Script::new(),
            limit: 3,
            budget: 256,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Begin(Result<(), Fault>),
    Read(usize, Result<u32, Fault>),
    Write(usize, u32, Result<(), Fault>),
    Abort(Option<Fault>),
    Commit(Result<(), Fault>),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct History {
    events: Vec<Event>,
    reads: BTreeMap<usize, u32>,
    writes: BTreeMap<usize, u32>,
}

#[derive(Debug, PartialEq, Eq)]
struct Trace<const S: usize = N, T = u32> {
    attempts: Vec<History>,
    outcome: Outcome<T>,
    cells: [u32; S],
}

struct Definition {
    dsl: &'static str,
    module: Module,
    name: &'static str,
    transaction: usize,
    hash: u64,
    k: u32,
    metadata_mismatch: Option<(u64, usize)>,
    inputs: Vec<Input>,
}

impl Definition {
    fn new(request: Request) -> Self {
        let dsl = match request {
            Probe(..) => include_str!("differential/fixtures.rs"),
            _ => include_str!("../../stm-workloads/src/transactions.rs"),
        };
        let (name, hash, k, inputs) = match request {
            Increment(i) => (
                "increment",
                bank::increment::PROGRAM_HASH,
                bank::increment::K,
                vec![Slot(i)],
            ),
            Read8(slots) => (
                "read8",
                bank::read8::PROGRAM_HASH,
                bank::read8::K,
                slots.map(Slot).to_vec(),
            ),
            Transfer(i, j, n) => (
                "transfer",
                bank::transfer::PROGRAM_HASH,
                bank::transfer::K,
                vec![Slot(i), Slot(j), Scalar(n)],
            ),
            Probe(i, n, j) => (
                "probe",
                paths::probe::PROGRAM_HASH,
                paths::probe::K,
                vec![Slot(i), Scalar(n), Slot(j)],
            ),
        };
        Self::compile(dsl, name, hash, k, inputs)
    }

    fn compile(
        dsl: &'static str,
        name: &'static str,
        hash: u64,
        k: u32,
        inputs: Vec<Input>,
    ) -> Self {
        Self::for_policy(dsl, name, hash, k, inputs, stm_ir::PoolPolicy::FreeList)
    }

    fn for_policy(
        dsl: &'static str,
        name: &'static str,
        hash: u64,
        k: u32,
        inputs: Vec<Input>,
        selection: impl Into<stm_compiler::Selection>,
    ) -> Self {
        Self::for_policies(dsl, name, hash, k, inputs, &[selection.into()])
    }

    fn for_policies(
        dsl: &'static str,
        name: &'static str,
        hash: u64,
        k: u32,
        inputs: Vec<Input>,
        selections: &[stm_compiler::Selection],
    ) -> Self {
        let invocation: syn::Macro = syn::parse_str(dsl).unwrap();
        let (module, _) = stm_compiler::compile_variants(invocation.tokens, selections).unwrap();
        let transaction = module
            .transactions
            .iter()
            .position(|t| t.name == name)
            .unwrap();
        let program = &module.transactions[transaction].program;
        let rebuilt = (program.program_hash(), program.longest_path());
        Self {
            dsl,
            module,
            name,
            transaction,
            hash,
            k,
            metadata_mismatch: (rebuilt != (hash, k as usize)).then_some(rebuilt),
            inputs,
        }
    }
    fn program(&self) -> &VerifiedProgram {
        &self.module.transactions[self.transaction].program
    }
    fn compare<const R: usize, const W: usize>(&self, case: &Case) -> Trace {
        let program = self.program();
        let reference = model::execute::<R, W>(program, &self.inputs, case);
        let actual = aot::execute::<R, W>(case);
        if self.metadata_mismatch.is_some() || reference != actual {
            let path = diagnostics::save::<R, W, N, _>(self, case, &reference, &actual).unwrap();
            panic!("differential mismatch saved in {}", path.display());
        }
        // The real backends expose reports and committed values only.
        // Injected events and private log histories remain Mock checks.
        if case.script.is_empty() {
            backends::for_backends!(B => aot::compare::<B, R, W>(case, &reference));
        }
        actual
    }
}

// Sweep every budget through K+1. This includes the neighbors of each
// executed length k, even for failed instructions, across both AOT paths.
fn boundaries<const R: usize, const W: usize>(
    initial: [u32; N],
    request: Request,
    expected: Result<u32, Fault>,
) -> Trace {
    let mut case = Case::new(initial, request);
    let definition = Definition::new(request);
    let baseline = definition.compare::<R, W>(&case);
    assert_eq!(
        baseline.outcome,
        Outcome {
            result: expected,
            attempts: 1,
            conflicts: 0
        }
    );
    if expected.is_err() {
        assert_eq!(baseline.cells, initial);
    }
    for budget in 0..=definition.k + 1 {
        case.budget = budget;
        definition.compare::<R, W>(&case);
    }
    baseline
}

#[test]
fn g02_g04_five_workloads_and_mixed_group_total() {
    let mut private = [0; N];
    private[7] = 1;
    assert_eq!(
        boundaries::<1, 1>([0; N], Increment(7), Ok(1)).cells,
        private
    );
    assert_eq!(boundaries::<1, 1>([0; N], Increment(0), Ok(1)).cells[0], 1);
    boundaries::<8, 0>(INITIAL, Read8(ALL), Ok(3600));
    boundaries::<2, 2>(INITIAL, Transfer(0, 1, 1), Ok(99));

    let mut group = INITIAL;
    for step in 0..10 {
        if step == 4 {
            group = boundaries::<8, 2>(group, Transfer(2, 4, 1), Ok(299)).cells;
        } else {
            group = boundaries::<8, 2>(group, Read8(ALL), Ok(3600)).cells;
        }
    }
    assert_eq!(group, [100, 200, 299, 400, 501, 600, 700, 800]);
}

#[test]
fn g02_g04_branches_arithmetic_capacity_and_aliases() {
    use Fault::*;
    boundaries::<2, 2>(INITIAL, Transfer(0, 0, 101), Err(Aborted(1)));
    boundaries::<2, 2>(INITIAL, Transfer(0, 1, 101), Err(Aborted(2)));
    boundaries::<2, 2>(INITIAL, Transfer(0, 1, 100), Ok(0));
    boundaries::<2, 2>(INITIAL, Transfer(0, 1, 0), Ok(100));
    boundaries::<1, 2>(INITIAL, Transfer(0, 1, 1), Err(ReadFull));
    boundaries::<2, 1>(INITIAL, Transfer(0, 1, 1), Err(WriteFull));
    boundaries::<0, 1>(INITIAL, Increment(1), Err(ReadFull));
    boundaries::<1, 0>(INITIAL, Increment(1), Err(WriteFull));
    boundaries::<7, 0>(INITIAL, Read8(ALL), Err(ReadFull));
    boundaries::<1, 0>(INITIAL, Read8([2; 8]), Ok(2400));

    let mut max = INITIAL;
    max[1] = u32::MAX;
    boundaries::<1, 1>(max, Increment(1), Err(Arithmetic));
    boundaries::<8, 0>(max, Read8(ALL), Err(Arithmetic));
    let trace = boundaries::<2, 2>(max, Transfer(0, 1, 1), Err(Arithmetic));
    assert_eq!(
        trace.attempts[0].events,
        [
            Event::Begin(Ok(())),
            Event::Read(0, Ok(100)),
            Event::Read(1, Ok(u32::MAX)),
            Event::Write(0, 99, Ok(())),
            Event::Abort(Some(Arithmetic)),
        ]
    );
    max[1] -= 1;
    assert_eq!(
        boundaries::<2, 2>(max, Transfer(0, 1, 1), Ok(99)).cells[1],
        u32::MAX
    );
}

#[test]
fn g02_g04_nested_return_check_retry_and_read_your_writes() {
    use stm_ir::{Expression, Instruction, Type};
    let definition = Definition::new(Probe(0, 0, 1));
    let program = definition.program();
    for ty in [Type::U32, Type::Bool] {
        assert!(program.instructions().iter().any(|instruction|
            matches!(instruction, Instruction::Let(dst, Expression::Copy(_)) if program.registers()[*dst] == ty)
        ));
    }
    boundaries::<1, 0>(INITIAL, Probe(0, 0, 1), Ok(100));
    let trace = boundaries::<0, 1>(INITIAL, Probe(0, 1, 0), Ok(2));
    assert_eq!(trace.attempts[0].writes, BTreeMap::from([(0, 2)]));
    assert!(trace.attempts[0].reads.is_empty());
    for (mode, result) in [
        (1, Ok(1)),
        (2, Err(Fault::WouldBlock)),
        (3, Err(Fault::Aborted(3))),
        (4, Err(Fault::Arithmetic)),
        (5, Err(Fault::WouldBlock)),
    ] {
        boundaries::<0, 2>(INITIAL, Probe(0, mode, 1), result);
    }
}

#[test]
fn g03_g04_conflict_at_every_operation_and_exhaustion() {
    use ConflictReason::*;
    for request in [
        Increment(0),
        Increment(7),
        Read8(ALL),
        Transfer(0, 1, 1),
        Probe(0, 1, 0),
        Probe(0, 0, 1),
    ] {
        let definition = Definition::new(request);
        let mut case = Case::new(INITIAL, request);
        let baseline = definition.compare::<8, 2>(&case);
        for (op, event) in baseline.attempts[0].events.iter().enumerate() {
            let reason = match event {
                Event::Begin(_) => Begin,
                Event::Read(..) => Read,
                Event::Write(..) => WriteLock,
                Event::Commit(_) => Validation,
                Event::Abort(_) => panic!("expected a successful baseline"),
            };
            case.script = Script::from([((1, op), Action::Conflict(reason))]);
            for limit in [1, 2] {
                case.limit = limit;
                for budget in 0..=definition.k + 1 {
                    case.budget = budget;
                    let trace = definition.compare::<8, 2>(&case);
                    if budget >= definition.k {
                        assert_eq!(trace.outcome.conflicts, 1);
                        assert_eq!(trace.outcome.attempts, limit);
                        if limit == 1 {
                            assert_eq!(trace.outcome.result, Err(Fault::Conflict(reason)));
                            assert_eq!(trace.cells, INITIAL);
                        } else {
                            assert_eq!(trace.outcome.result, baseline.outcome.result);
                            assert_eq!(trace.cells, baseline.cells);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn g03_g04_metered_retry_resets_budget_and_discards_previous_result() {
    let mut case = Case::new(INITIAL, Probe(0, 0, 1));
    let definition = Definition::new(case.request);
    case.script = Script::from([
        ((1, 0), Action::Conflict(ConflictReason::Begin)),
        ((2, 1), Action::Read(19)),
        ((2, 2), Action::Conflict(ConflictReason::ClockReservation)),
        ((3, 1), Action::Read(31)),
    ]);
    // Give each successful path exactly enough instructions for one run.
    let k = (1..definition.k)
        .find(|&budget| {
            case.budget = budget;
            model::execute::<1, 0>(definition.program(), &definition.inputs, &case)
                .outcome
                .result
                == Ok(31)
        })
        .unwrap();
    case.budget = k - 1;
    assert_eq!(
        definition.compare::<1, 0>(&case).outcome.result,
        Err(Fault::Budget)
    );
    case.budget = k;
    let trace = definition.compare::<1, 0>(&case);
    assert_eq!(
        trace.outcome,
        Outcome {
            result: Ok(31),
            attempts: 3,
            conflicts: 2
        }
    );
    assert_eq!(trace.attempts[1].reads[&0], 19);
    case.limit = 2;
    let trace = definition.compare::<1, 0>(&case);
    assert_eq!(
        trace.outcome,
        Outcome {
            result: Err(Fault::Conflict(ConflictReason::ClockReservation)),
            attempts: 2,
            conflicts: 2
        }
    );
    assert_eq!(trace.cells, INITIAL);
}

#[test]
fn g03_changed_repeated_observation_conflicts_before_returning_it() {
    let mut case = Case::new(INITIAL, Read8([0; 8]));
    case.script.insert((1, 2), Action::Read(99));
    let trace = Definition::new(case.request).compare::<1, 0>(&case);
    assert_eq!(
        trace.outcome,
        Outcome {
            result: Ok(800),
            attempts: 2,
            conflicts: 1
        }
    );
    assert_eq!(
        trace.attempts[0].events[2],
        Event::Read(0, Err(Fault::Conflict(ConflictReason::Read)))
    );
}

#[test]
fn counterexample_includes_first_difference_and_reproduction_data() {
    let mut case = Case::new(INITIAL, Increment(1));
    case.script
        .insert((1, 0), Action::Conflict(ConflictReason::Begin));
    let definition = Definition::new(case.request);
    let expected = definition.compare::<1, 1>(&case);
    let mut changed = aot::execute::<1, 1>(&case);
    changed.outcome.result = Ok(999);
    assert!(diagnostics::difference(&expected, &changed).starts_with("attempt=2 operation=<end>"));
    changed.outcome.result = expected.outcome.result;
    changed.attempts[1].events[2] = Event::Write(1, 999, Ok(()));
    let path = diagnostics::save::<1, 1, N, _>(&definition, &case, &expected, &changed).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    for field in [
        "attempt=2 operation=2",
        "R=1 W=1",
        "initial",
        "Increment",
        "budget",
        "limit",
        "script",
        "Conflict",
        "reference=",
        "aot=",
        "999",
        "TIR:",
        "CheckedAdd",
        "Generated Rust:",
        "run_inner",
        "rustc ",
        "OPT_LEVEL=",
    ] {
        assert!(text.contains(field), "missing {field}");
    }
    let mut stale = definition;
    stale.metadata_mismatch = Some((stale.hash, stale.k as usize));
    stale.hash ^= 1;
    stale.k += 1;
    let path = diagnostics::save::<1, 1, N, _>(&stale, &case, &expected, &expected).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(text.contains("program metadata before begin"));
    assert!(text.contains(&format!("AOT hash={} K={}", stale.hash, stale.k)));
    assert!(text.contains(&format!(
        "rebuilt hash={} K={}",
        bank::increment::PROGRAM_HASH,
        bank::increment::K
    )));
}

#[path = "support/catalog_calls.rs"]
mod catalog_calls;
#[path = "oracle/catalog.rs"]
pub mod catalog_oracle;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "oracle/pool.rs"]
pub mod pool_oracle;
#[path = "differential/state_values.rs"]
mod state_values;
#[path = "oracle/structures.rs"]
pub mod structure_oracle;
