//! Compare the explicit and shared transfer entry points on identical stores.
//! Use bench/shared_watermark.gdb to observe the four intervals between markers.
#![forbid(unsafe_code)]

#[path = "../tests/support/backends.rs"]
mod backends;

use std::{hint::black_box, mem::size_of_val};
use stm::{Backend, Error, Fault, Policy, Report, containers};
use stm_workloads::{bank, explicit::bank as legacy};

const N: usize = 1024;
const R: usize = 8;
const W: usize = 2;
type Image = [u32; N];
type Request = (u32, u32, u32);
type Explicit<B> = (legacy::Stm<B, N>, legacy::Context<B, R, W>);
type Shared<B> = (bank::Stm<B>, bank::Context<B, R, W>);

fn image() -> Image {
    let mut values = [1; N];
    values[..3].copy_from_slice(&[2, 0, u32::MAX]);
    values
}

#[inline(never)]
fn initialize_explicit<B: Backend>() -> Explicit<B> {
    let db = legacy::Stm::<B>::with_layout(legacy::Layout::fixed(black_box(image()))).unwrap();
    (db, legacy::Context::new())
}

#[inline(never)]
fn initialize_shared<B: Backend>() -> Shared<B> {
    let db = bank::Stm::<B>::with_initial(bank::Initial {
        values: black_box(image()),
    })
    .unwrap();
    (db, bank::Context::new())
}

#[inline(never)]
fn transfer_explicit<B: Backend>(
    (db, cx): &mut Explicit<B>,
    (from, to, amount): Request,
    policy: Policy,
) -> Report<u32> {
    let src = db.values().at(from as usize).unwrap();
    let dst = db.values().at(to as usize).unwrap();
    legacy::transfer::bind(db, src, dst, amount)
        .unwrap()
        .run(cx, policy)
}

#[inline(never)]
fn transfer_shared<B: Backend>(
    (db, cx): &mut Shared<B>,
    (from, to, amount): Request,
    policy: Policy,
) -> containers::Report<u32> {
    bank::transfer::bind(db, from, to, amount)
        .unwrap()
        .run(cx, policy)
}

#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 1024 * 1024]);
}

#[inline(never)]
fn marker() {
    black_box(());
}

#[inline(never)]
fn exercise<S, T>(
    initialize: impl FnOnce() -> S,
    transfer: impl Fn(&mut S, Request, Policy) -> T,
) -> (S, [T; 3]) {
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    marker();
    let mut state = initialize();
    marker();
    let success = black_box(transfer(
        &mut state,
        black_box((0, 1, 1)),
        black_box(policy),
    ));
    marker();
    // The destination overflows after the tentative debit. Reuse the same
    // context and source account to verify that the debit was discarded.
    let failure = black_box(transfer(
        &mut state,
        black_box((0, 2, 1)),
        black_box(policy),
    ));
    marker();
    let recovery = black_box(transfer(
        &mut state,
        black_box((0, 1, 1)),
        black_box(policy),
    ));
    marker();
    (state, [success, failure, recovery])
}

fn layout<B: Backend, Initial, Values>(
    api: &str,
    db: &impl Sized,
    cx: &impl Sized,
    call: &impl Sized,
    report: &impl Sized,
) {
    println!(
        "{},{api},{},{},{},{},{},{}",
        B::ID,
        size_of_val(db),
        size_of_val(cx),
        size_of_val(call),
        size_of_val(report),
        size_of::<Initial>(),
        size_of::<Values>(),
    );
}

fn probe<B: Backend>() {
    let mut expected = image();
    expected[..2].copy_from_slice(&[0, 2]);
    let ((db, cx), reports) = exercise(initialize_explicit::<B>, transfer_explicit::<B>);
    let call = legacy::transfer::bind(
        &db,
        db.values().at(0).unwrap(),
        db.values().at(1).unwrap(),
        1,
    )
    .unwrap();
    layout::<B, Image, Image>("explicit", &db, &cx, &call, &reports[0]);
    assert_eq!(
        reports.map(|r| {
            assert_eq!((r.attempts, r.conflicts), (1, 0));
            r.result
        }),
        [Ok(1), Err(Error::Arithmetic), Ok(0)]
    );
    assert_eq!(db.into_values(), expected);

    let ((db, cx), reports) = exercise(initialize_shared::<B>, transfer_shared::<B>);
    let call = bank::transfer::bind(&db, 0, 1, 1).unwrap();
    layout::<B, bank::Initial, bank::Values>("shared", &db, &cx, &call, &reports[0]);
    assert_eq!(
        reports.map(|r| {
            assert_eq!((r.attempts, r.conflicts), (1, 0));
            assert_eq!(r.reasons, [0; 5]);
            assert_eq!(r.shortage, None);
            r.result
        }),
        [
            Ok(1),
            Err(containers::Failure::Stm(Fault::Arithmetic)),
            Ok(0)
        ]
    );
    assert_eq!(db.into_values().values, expected);
}

fn main() {
    warm();
    println!(
        "backend,api,store_bytes,context_bytes,call_bytes,report_bytes,initial_bytes,values_bytes"
    );
    backends::for_backends!(B => probe::<B>());
}
