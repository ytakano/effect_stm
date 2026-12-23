use super::spi::{Pool, Reservation, TypedArena, TypedPool};
use super::*;

fn retry(state: AttemptState, reason: ConflictReason) -> AttemptState {
    state
        .finish::<()>(Err(Fault::Conflict(reason)))
        .continue_value()
        .unwrap()
}

#[test]
fn limit_includes_first_begin() {
    assert_eq!(Policy::max_attempts(0), Err(Error::InvalidMaxAttempts));
    let policy = Policy::max_attempts(1).unwrap();
    let last = ConflictReason::Begin;
    let conflict = policy.start().finish::<()>(Err(Fault::Conflict(last)));
    assert_eq!(
        conflict.break_value().unwrap(),
        Report {
            result: Err(Error::RetryLimit { last }),
            attempts: 1,
            conflicts: 1,
        }
    );
    assert_eq!(
        policy.start().finish(Ok(42)).break_value().unwrap(),
        Report {
            result: Ok(42),
            attempts: 1,
            conflicts: 0,
        }
    );
}

#[test]
fn two_conflicts_then_success_or_limit() {
    let first = ConflictReason::Begin;
    let last = ConflictReason::Validation;
    let policy = Policy::max_attempts(3).unwrap();
    let state = policy.start();
    assert_eq!(state.prior_conflicts(), 0);
    let state = retry(state, first);
    assert_eq!(state.prior_conflicts(), 1);
    let state = retry(state, last);
    assert_eq!(state.prior_conflicts(), 2);
    assert_eq!(
        state.finish(Ok(42)).break_value().unwrap(),
        Report {
            result: Ok(42),
            attempts: 3,
            conflicts: 2,
        }
    );
    assert_eq!(policy.start().prior_conflicts(), 0);
    let state = retry(Policy::max_attempts(2).unwrap().start(), first);
    let conflict = state.finish::<()>(Err(Fault::Conflict(last)));
    assert_eq!(
        conflict.break_value().unwrap(),
        Report {
            result: Err(Error::RetryLimit { last }),
            attempts: 2,
            conflicts: 2,
        }
    );
}

#[test]
fn maximum_limit_does_not_wrap() {
    let mut state = Policy::max_attempts(u32::MAX).unwrap().start();
    // Skip directly to the penultimate attempt.
    state.conflicts = u32::MAX - 2;
    let state = retry(state, ConflictReason::WriteLock);
    let last = ConflictReason::ClockReservation;
    let conflict = state.finish::<()>(Err(Fault::Conflict(last)));
    assert_eq!(
        conflict.break_value().unwrap(),
        Report {
            result: Err(Error::RetryLimit { last }),
            attempts: u32::MAX,
            conflicts: u32::MAX,
        }
    );
}

#[test]
fn non_conflicts_stop_even_with_attempts_left() {
    for (fault, error) in [
        (Fault::Aborted(u32::MAX), Error::Aborted(u32::MAX)),
        (Fault::WouldBlock, Error::WouldBlock),
        (Fault::ReadFull, Error::ReadFull),
        (Fault::WriteFull, Error::WriteFull),
        (Fault::Arithmetic, Error::Arithmetic),
        (Fault::Budget, Error::Budget),
        (Fault::VersionExhausted, Error::VersionExhausted),
        (Fault::WriterIdExhausted, Error::WriterIdExhausted),
        (Fault::OutOfBounds, Error::OutOfBounds),
        (Fault::InvalidRef, Error::InvalidRef),
        (Fault::GenerationExhausted, Error::GenerationExhausted),
    ] {
        let state = retry(
            Policy::max_attempts(3).unwrap().start(),
            ConflictReason::Read,
        );
        assert_eq!(
            state.finish::<()>(Err(fault)).break_value().unwrap(),
            Report {
                result: Err(error),
                attempts: 2,
                conflicts: 1,
            }
        );
    }
}

fn increment(state: &mut AttemptState, value: &mut u32) -> Result<(), Fault> {
    state.charge()?;
    *value += 1;
    Ok(())
}

#[test]
fn charge_precedes_effect_even_at_zero() {
    let policy = Policy::max_attempts(1).unwrap();
    for (policy, budget) in [
        (policy.with_instruction_budget(0), 0),
        (policy.with_instruction_budget(1), 1),
        (policy, 256),
    ] {
        assert_eq!(policy.instruction_budget(), budget);
        let mut state = policy.start();
        let mut value = 0;
        for _ in 0..budget {
            increment(&mut state, &mut value).unwrap();
        }
        assert_eq!(increment(&mut state, &mut value), Err(Fault::Budget));
        assert_eq!(increment(&mut state, &mut value), Err(Fault::Budget));
        assert_eq!(value, budget);
    }
}

#[test]
fn retry_restores_exact_budget() {
    let policy = Policy::max_attempts(2).unwrap().with_instruction_budget(1);
    let mut state = policy.start();
    state.charge().unwrap();
    let mut state = retry(state, ConflictReason::Read);
    state.charge().unwrap();
    assert_eq!(state.charge(), Err(Fault::Budget));
}

#[test]
fn typed_arena_reserves_exactly_one_half_open_range() {
    type Layout = TypedArena<2, ()>;
    let r = Layout::reserve(5, 12, 3).unwrap();
    assert_eq!(r.base(), 5);
    for (start, end) in [(0, 5), (4, 5), (12, 13)] {
        assert!(!r.overlaps(start, end));
    }
    for (start, end) in [(0, 6), (5, 6), (5, 12), (10, 11), (11, 13), (0, usize::MAX)] {
        assert!(r.overlaps(start, end));
    }
    for (base, capacity, cells) in [
        (1, 7, 3),
        (0, 6, 3),
        (0, usize::MAX, 0),
        (usize::MAX - 6, usize::MAX, 3),
        (0, usize::MAX, usize::MAX),
        (1, usize::MAX, usize::MAX / 2),
    ] {
        assert!(matches!(
            Layout::reserve(base, capacity, cells),
            Err(Error::OutOfBounds)
        ));
    }
    assert!(TypedArena::<0, ()>::reserve(0, 12, 2).is_err());
    assert!(TypedArena::<1, ()>::reserve(0, 5, 4).is_ok());
    assert!(Layout::reserve(0, usize::MAX, usize::MAX / 2).is_ok());
}

#[test]
fn typed_pool_initialization_keeps_values_and_management_disjoint() {
    type Layout<M> = TypedPool<4, (), M>;
    let mut cells = [99; 21];
    let pool = Layout::<FreeList>::initialize_with_cells(&mut cells, 1, 3).unwrap();
    assert_eq!(pool.base(), 1);
    assert_eq!(
        cells,
        [
            99, 0, 0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0, 0, 1, 99
        ]
    );
    for (start, end) in [(0, 1), (20, 21)] {
        assert!(!pool.overlaps(start, end));
    }
    for (start, end) in [(0, 2), (1, 2), (3, 7), (19, 21), (0, usize::MAX)] {
        assert!(pool.overlaps(start, end));
    }
    Layout::<WorkerFreeList<2>>::initialize_with_cells(&mut cells, 1, 3).unwrap();
    assert_eq!(
        cells,
        [
            99, 0, 0, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2
        ]
    );
    Layout::<Bitmap>::initialize_with_cells(&mut cells, 0, 3).unwrap();
    assert_eq!(&cells[..18], &[0; 18]);
    assert_eq!(&cells[18..], &[15, 1, 2]);

    // 1,025 leaves span 33 words, summarized by two words and a root.
    let mut tree = [99; 4138];
    TypedPool::<1025, (), HierarchicalBitmap>::initialize_with_cells(&mut tree, 0, 3).unwrap();
    assert_eq!(&tree[..4102], &[0; 4102]);
    assert_eq!(&tree[4102..4134], &[u32::MAX; 32]);
    assert_eq!(&tree[4134..], &[1, u32::MAX, 1, 3]);
}

#[test]
fn invalid_typed_pool_layout_does_not_start_initialization() {
    type Layout<M> = TypedPool<2, (), M>;
    let mut cells = [99; 9];
    for (base, width) in [
        (1, 2),
        (0, 0),
        (usize::MAX - 1, 2),
        (0, usize::MAX),
        (0, usize::MAX / 2),
    ] {
        assert!(matches!(
            Layout::<FreeList>::initialize_with_cells(&mut cells, base, width),
            Err(Error::OutOfBounds)
        ));
    }
    assert!(Layout::<WorkerFreeList<0>>::initialize_with_cells(&mut cells, 0, 2).is_err());
    assert!(Layout::<WorkerFreeList<3>>::initialize_with_cells(&mut cells, 0, 2).is_err());
    assert!(TypedPool::<0, (), FreeList>::initialize_with_cells(&mut cells, 0, 2).is_err());
    assert!(
        TypedPool::<0x8000_0000, (), FreeList>::initialize_with_cells(&mut cells, 0, 2).is_err()
    );
    assert_eq!(cells, [99; 9]);
    Layout::<FreeList>::initialize_with_cells(&mut cells, 0, 2).unwrap();
    assert_eq!(cells, [0, 0, 0, 0, 2, 0, 0, 0, 1]);
}

#[test]
fn scalar_pool_borrows_the_only_payload_cell_while_free() {
    let mut cells = [99; 10];
    Pool::<3, FreeList>::initialize(&mut cells, 0).unwrap();
    assert_eq!(cells, [0, 0, 0, 2, 0, 3, 0, 0, 1, 99]);
    Pool::<3, WorkerFreeList<2>>::initialize(&mut cells, 0).unwrap();
    assert_eq!(cells, [0, 0, 0, 3, 0, 0, 0, 0, 1, 2]);
    Pool::<3, Bitmap>::initialize(&mut cells, 0).unwrap();
    assert_eq!(cells, [0, 0, 0, 0, 0, 0, 0, 0, 7, 2]);
}
