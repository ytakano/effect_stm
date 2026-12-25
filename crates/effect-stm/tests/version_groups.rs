#![cfg(feature = "version-groups")]
#![forbid(unsafe_code)]

use effect_stm::{containers::Symbols, prelude::*, spi::VersionGroups};
use stm_backends::{GroupedSsStm, SsStm as Wide};

#[cfg(any(feature = "version64", not(feature = "version32")))]
type DefaultBackend = Wide;
#[cfg(all(feature = "version32", not(feature = "version64")))]
type DefaultBackend = SsStm32;

stm_module! {
    pub mod pair {
        // A user-defined DSL type can keep the same name as the facade alias.
        pub struct GroupedStm { left: u32, right: u32 }

        pub shared { left: u32 = 10, right: u32 = 0 }

        pub transaction snapshot() -> GroupedStm {
            GroupedStm { left: read(left), right: read(right) }
        }

        pub transaction received() -> u32 {
            check(read(right) != 0);
            read(right)
        }

        pub transaction transfer(amount: u32) -> u32 {
            write(left, read(left) - amount);
            write(right, read(right) + amount);
            read(left)
        }
    }
}

#[test]
fn module_defaults_follow_inference_and_preserve_the_configured_width() {
    let db: effect_stm::DefaultStm<pair::Initial> = pair::new().unwrap();
    #[cfg(any(feature = "version64", not(feature = "version32")))]
    let _: &effect_stm::GroupedStm<pair::Initial> = &db;
    #[cfg(all(feature = "version32", not(feature = "version64")))]
    let _: &pair::Stm<SsStm32> = &db;
    let initialized = pair::with_initial(pair::Initial { left: 2, right: 8 }).unwrap();
    for db in [db, initialized] {
        let mut worker = db.worker();
        let before = worker.snapshot().unwrap();
        assert_eq!(
            worker.transfer(before.left + 1),
            Err(Failure::Stm(Fault::Arithmetic))
        );
        assert_eq!(worker.transfer(1), Ok(before.left - 1));
        assert_eq!(db.into_values().right, before.right + 1);
    }
    let db: effect_stm::DefaultStm<split::Initial> = split::new().unwrap();
    let _: &split::Stm<DefaultBackend> = &db;
}

#[test]
fn opting_out_preserves_worker_limits_and_initializers() {
    assert!(pair::__VersionGroups::FIXED.contains(&(1, 0)));
    let ordinary: pair::Stm<DefaultBackend> = pair::new_ungrouped().unwrap();
    let grouped: effect_stm::GroupedStm<pair::Initial> = pair::Stm::new_grouped().unwrap();
    let _: &pair::Stm<GroupedSsStm<pair::__VersionGroups>> = &grouped;
    let short = Policy::max_attempts(1).unwrap().with_instruction_budget(0);
    assert_eq!(
        grouped.worker_with(short).transfer(4),
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(grouped.worker().transfer(4), Ok(6));
    let snapshot: pair::GroupedStm = grouped.worker().snapshot().unwrap();
    assert_eq!((snapshot.left, snapshot.right), (6, 4));
    assert_eq!(ordinary.worker().transfer(4), Ok(6));
    assert_eq!(grouped.into_values().right, ordinary.into_values().right);

    let db = pair::Stm::with_initial_grouped(pair::Initial {
        left: 3,
        right: u32::MAX,
    })
    .unwrap();
    assert_eq!(
        db.worker().transfer(1),
        Err(Failure::Stm(Fault::Arithmetic))
    );
    assert_eq!(db.into_values().left, 3);
}

stm_module! {
    pub mod split {
        pub shared { left: u32 = 10, right: u32 = 0 }

        pub transaction transfer(amount: u32) -> u32 {
            write(left, read(left) - amount);
            write(right, read(right) + amount);
            read(left)
        }

        pub transaction deposit(amount: u32) -> u32 {
            write(left, read(left) + amount);
            read(left)
        }
    }
}

#[test]
fn a_later_independent_writer_selects_ordinary_ss_stm() {
    assert_eq!(split::__VersionGroups::FIXED, &[]);
    assert_eq!(split::__VersionGroups::FAMILIES.len(), 0);
    let db: effect_stm::GroupedStm<split::Initial> = split::Stm::new_grouped().unwrap();
    let _: &split::Stm<Wide> = &db;
    let mut worker = db.worker();
    assert_eq!(worker.deposit(1), Ok(11));
    assert_eq!(worker.transfer(5), Ok(6));
    assert_eq!(db.into_values().right, 5);
}

stm_module! {
    pub mod names {
        pub shared {
            seen: Set<SymbolId, 2>,
            total: u32,
            calls: u32 = 0,
        }

        pub transaction register(id: SymbolId, amount: u32) -> bool {
            write(total, read(total) + amount);
            write(calls, read(calls) + 1);
            seen.insert(id)
        }
    }
}

#[test]
fn required_values_and_symbol_table_are_forwarded() {
    let table = Symbols::new(["a"]).unwrap();
    let foreign = Symbols::new(["a"]).unwrap();
    let initial = names::Initial {
        total: 11,
        calls: 2,
    };
    let ordinary: names::Stm<DefaultBackend> = names::with_initial_ungrouped(
        names::Initial {
            total: 11,
            calls: 2,
        },
        &table,
    )
    .unwrap();
    assert_eq!(
        ordinary.worker().register(table.id("a").unwrap(), 3),
        Ok(true)
    );
    assert_eq!(ordinary.into_values().total, 14);
    let db: effect_stm::GroupedStm<names::Initial> =
        names::Stm::with_initial_grouped(initial, &table).unwrap();
    let mut worker = db.worker();
    assert_eq!(
        worker.register(foreign.id("a").unwrap(), 3),
        Err(Failure::Invalid)
    );
    assert_eq!(worker.register(table.id("a").unwrap(), 3), Ok(true));
    let values = db.into_values();
    assert_eq!((values.total, values.calls), (14, 3));
    assert_eq!(values.seen().next(), Some(table.id("a").unwrap()));
}

#[cfg(feature = "std")]
#[test]
fn fixed_builders_preserve_logical_wait_dependencies_and_wide_fallback() {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    let default: effect_stm::DefaultStm<pair::Initial> = pair::builder().build().unwrap();
    assert_eq!(default.worker().transfer(1), Ok(9));
    let plain = pair::builder()
        .version_groups()
        .delegation(1)
        .without_version_groups()
        .build()
        .unwrap();
    let _: &pair::Stm<DefaultBackend> = plain.store();
    assert_eq!(plain.worker().unwrap().transfer(3).unwrap(), 7);
    let db = pair::builder()
        .without_version_groups()
        .waiters(1)
        .version_groups()
        .build()
        .unwrap();
    fn grouped(
        _: &impl effect_stm::dispatch::AsyncStore<Backend = GroupedSsStm<pair::__VersionGroups>>,
    ) {
    }
    grouped(&db);
    let mut reader = db.worker();
    let mut cx = Context::from_waker(Waker::noop());
    {
        let mut pending = pin!(reader.wait_async().received());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert_eq!(db.worker().transfer(1), Ok(9));
        assert_eq!(pending.as_mut().poll(&mut cx), Poll::Ready(Ok(1)));
    }
    assert_eq!(reader.wait().received(), Ok(1));
    assert_eq!(db.into_values().right, 1);

    let rt = pair::builder()
        .version_groups()
        .delegation(2)
        .waiters(1)
        .with_initial(pair::Initial { left: 4, right: 0 })
        .unwrap();
    {
        let mut reader = rt.worker().unwrap();
        let mut pending = pin!(reader.wait_async().received());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert_eq!(rt.worker().unwrap().transfer(3), Ok(1));
        assert_eq!(pending.as_mut().poll(&mut cx), Poll::Ready(Ok(3)));
    }
    assert_eq!(rt.into_store().into_values().right, 3);

    let rt = split::builder()
        .delegation(1)
        .version_groups()
        .build()
        .unwrap();
    let _: &split::Stm<Wide> = rt.store();
    assert_eq!(rt.worker().unwrap().deposit(1), Ok(11));
}
