#![forbid(unsafe_code)]
use stm::{
    Backend, Fault, Policy,
    containers::{Codec, Context, Failure, FixedStr, Symbols},
};
use stm_backends::*;
use stm_spi::SegmentedBackend;
use stm_workloads::{dictionary as text, dispatch as d};

fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}
macro_rules! call {
    ($db:ident,$cx:ident,$op:ident $(,$arg:expr)*)=>{
        d::$op::bind(&$db,$($arg),*).unwrap().run(&mut $cx,policy()).result
    };
}
fn common<B: SegmentedBackend>() {
    let db = d::Stm::<B>::new();
    let mut cx = Context::<B, 192, 192>::new();
    assert_eq!(call!(db, cx, first), Err(Failure::Empty));
    for k in 1..=4 {
        assert_eq!(call!(db, cx, enqueue, k), Ok(k));
    }
    assert_eq!(call!(db, cx, enqueue, 5), Err(Failure::Full));
    assert_eq!(call!(db, cx, move_job), Ok(1));
    assert_eq!(call!(db, cx, move_job), Ok(2));
    assert_eq!(call!(db, cx, move_job), Err(Failure::Full));
    assert_eq!(call!(db, cx, first), Ok(3));
    assert_eq!(call!(db, cx, receive), Ok(1));
    assert_eq!(call!(db, cx, receive), Ok(2));
    assert_eq!(
        call!(db, cx, register, 22, true),
        Err(Failure::Stm(Fault::Aborted(7)))
    );
    assert_eq!(call!(db, cx, completed), Ok(0));
    assert_eq!(call!(db, cx, first), Ok(3));
    assert_eq!(call!(db, cx, lookup, 3), Err(Failure::Missing));
    assert_eq!(call!(db, cx, register, 22, false), Ok(3));
    assert_eq!(call!(db, cx, completed), Ok(1));
    assert_eq!(call!(db, cx, lookup, 3), Ok(22));
    assert_eq!(call!(db, cx, erase, 3), Ok(22));
    for k in 0..22 {
        assert_eq!(call!(db, cx, put, k, 2 * k), Ok(true));
    }
    assert_eq!(call!(db, cx, scan, 5, 14), Ok(9));
    assert_eq!(call!(db, cx, select, 5, 14, 7), Ok(12));
    for k in 0..22 {
        assert_eq!(call!(db, cx, nth, 0), Ok(k));
        assert_eq!(call!(db, cx, erase, k), Ok(2 * k));
    }
    assert_eq!(
        call!(db, cx, roll, u32::MAX),
        Err(Failure::Stm(Fault::Arithmetic))
    );
    assert_eq!(call!(db, cx, pop), Err(Failure::Empty));
    for i in 0..9 {
        assert_eq!(call!(db, cx, front, i), Ok(i * 2 + 1));
        assert_eq!(call!(db, cx, back, i), Ok(i * 2 + 2));
    }
    for i in (0..9).rev() {
        assert_eq!(call!(db, cx, pop), Ok(i));
        assert_eq!(call!(db, cx, shift), Ok(i));
    }
    for i in 0..32 {
        assert_eq!(call!(db, cx, append, i), Ok(i + 1));
    }
    assert_eq!(call!(db, cx, append, 99), Err(Failure::PoolExhausted));
    assert_eq!(call!(db, cx, found, 28), Ok(true));
    for i in 0..32 {
        assert_eq!(call!(db, cx, move_node, 0), Ok(1));
        assert_eq!(call!(db, cx, finish), Ok(i));
    }
    for i in 0..13 {
        assert_eq!(call!(db, cx, add_key, i), Ok(true));
        assert_eq!(call!(db, cx, add_key, i), Ok(false));
    }
    for i in 0..13 {
        assert_eq!(call!(db, cx, del_key, i), Ok(12 - i));
    }
    assert_eq!(call!(db, cx, left, 45), Ok(1));
    assert_eq!(call!(db, cx, right), Ok(45));
    // Reconstruct the entire free set without using the runtime's decoder.
    let image = db.into_values();
    let p = d::LAYOUT.prefix;
    let stride = d::LAYOUT.width + 3;
    assert_eq!(image[p + 3], 32);
    let mut head = image[p + 2];
    let mut seen = [false; 32];
    for _ in 0..32 {
        let index = head as usize - 1;
        assert!(!std::mem::replace(&mut seen[index], true));
        let slot = p + 14 + index * stride;
        assert_eq!(image[slot] & 1, 0);
        head = image[slot + stride - 1];
    }
    assert_eq!(head, 0);
}

fn segmented<B: SegmentedBackend>() {
    type Store<B> =
        stm_host::ContainerStore<B, { d::LAYOUT.prefix + 14 }, 16, 2, { d::LAYOUT.width }>;
    let db = d::Database::<Store<B>>::segmented(1, 1 << 22).unwrap();
    let mut cx = Context::<B, 128, 128>::new();
    let mut manager = stm_host::Manager::<B>::new(policy()).unwrap();
    assert_eq!(call!(db, cx, back, 12), Ok(1));
    assert_eq!(call!(db, cx, append, 19), Ok(1));
    for k in 0..2 {
        assert_eq!(call!(db, cx, enqueue, k), Ok(1));
        let stopped = d::register::bind(&db, 77, false)
            .unwrap()
            .run(&mut cx, policy());
        assert_eq!(stopped.result, Err(Failure::PoolExhausted));
        assert_eq!(call!(db, cx, first), Ok(k));
        let management = db.management();
        let reserved = management
            .reserve(stopped.shortage.unwrap(), &mut manager)
            .result
            .unwrap()
            .unwrap();
        reserved
            .prepare(&mut manager)
            .ok()
            .unwrap()
            .publish(&mut manager)
            .result
            .ok()
            .unwrap();
        assert_eq!(call!(db, cx, register, 77, false), Ok(k));
        assert_eq!(call!(db, cx, erase, k), Ok(77));
        let mut trim = management.trim_manager::<96, 32>(policy()).unwrap();
        assert!(matches!(
            management.try_trim(&mut trim, stm_host::Spare::None).result,
            Ok(stm_host::TrimOutcome::Removed { .. })
        ));
    }
    assert_eq!(call!(db, cx, pop), Ok(12));
    assert_eq!(call!(db, cx, move_node, 0), Ok(1));
    assert_eq!(call!(db, cx, finish), Ok(19));
}
macro_rules! backend {
    ($name:ident,$ty:ty) => {
        #[test]
        fn $name() {
            common::<$ty>();
            segmented::<$ty>();
        }
    };
}
backend!(global, GlobalLock);
backend!(tl2, Tl2);
backend!(norec, Norec);
backend!(dctl, Dctl);
backend!(dcotl, Dcotl);
backend!(two_plsf, TwoPlsf);
backend!(multiverse, Multiverse);
#[cfg(feature = "version64")]
mod wide {
    use super::*;
    backend!(tl2, Tl2Wide);
    backend!(norec, NorecWide);
    backend!(dctl, DctlWide);
    backend!(dcotl, DcotlWide);
    backend!(two_plsf, TwoPlsfWide);
    backend!(multiverse, MultiverseWide);
}
#[test]
fn text_and_records() {
    let table = Symbols::new(["z", "青"]).unwrap();
    let other = Symbols::new(["z", "青"]).unwrap();
    let db = text::Stm::<Tl2>::with_symbols(&table);
    let mut cx = Context::<Tl2, 128, 128>::new();
    let id = table.id("青").unwrap();
    assert!(text::status::bind(&db, other.id("青").unwrap()).is_err());
    assert_eq!(table.get(id), Ok("青"));
    let status = text::Status::Sent { seq: u64::MAX };
    assert_eq!(
        text::mark::bind(&db, id, status)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(true)
    );
    assert_eq!(
        text::status::bind(&db, id)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(status)
    );
    assert_eq!(FixedStr::<2>::new("青"), Err(Failure::Full));
    assert_eq!(FixedStr::<3>::decode(&[2, 0x9780]), Err(Failure::Invalid));
    let item = text::Entry {
        id: u64::MAX,
        amount: i32::MIN,
        flag: true,
    };
    for k in ["青", "b", "b\0", "a"] {
        let key = FixedStr::new(k).unwrap();
        assert_eq!(
            text::save::bind(&db, key, item)
                .unwrap()
                .run(&mut cx, policy())
                .result,
            Ok(true)
        );
        assert_eq!(
            text::find::bind(&db, key)
                .unwrap()
                .run(&mut cx, policy())
                .result,
            Ok(item)
        );
    }
    let a = FixedStr::new("a").unwrap();
    assert_eq!(
        text::first::bind(&db)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(a)
    );
    assert_eq!(
        text::copy::bind(&db, a)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(u64::MAX)
    );
    assert_eq!(
        text::take::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(item)
    );
}

#[path = "containers/differential.rs"]
mod differential;
#[path = "containers/failures.rs"]
mod failures;

#[test]
fn segmented_symbol_table_is_checked_at_bind() {
    type Store =
        stm_host::ContainerStore<Tl2, { text::LAYOUT.prefix + 14 }, 4, 4, { text::LAYOUT.width }>;
    let dict = Symbols::new(["赤", "青"]).unwrap();
    let bad = Symbols::new(["青"]).unwrap().id("青").unwrap();
    let db = text::Database::<Store>::segmented_with_symbols(1, 1 << 22, &dict).unwrap();
    let mut cx = Context::<Tl2, 96, 96>::new();
    let k = dict.id("青").unwrap();
    assert!(text::mark::bind(&db, bad, text::Status::Pending).is_err());
    assert_eq!(
        text::mark::bind(&db, k, text::Status::Pending)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(true)
    );
    assert_eq!(
        text::status::bind(&db, k)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(text::Status::Pending)
    );
}

#[test]
fn parked_growth_and_values_survive_maintenance() {
    let mut fixed = d::Stm::<Tl2>::new();
    let mut cx = Context::<Tl2, 128, 128>::new();
    assert_eq!(call!(fixed, cx, enqueue, 7), Ok(1));
    fixed.rebase().unwrap();
    assert_eq!(call!(fixed, cx, first), Ok(7));
    type Store =
        stm_host::ContainerStore<Tl2, { d::LAYOUT.prefix + 14 }, 32, 1, { d::LAYOUT.width }>;
    let mut db = d::Database::<Store>::segmented(1, 1 << 22).unwrap();
    assert_eq!(call!(db, cx, back, 73), Ok(1));
    let shortage = d::append::bind(&db, 31)
        .unwrap()
        .run(&mut cx, policy())
        .shortage
        .unwrap();
    let mut manager = stm_host::Manager::<Tl2>::new(policy()).unwrap();
    for cancel in [true, false] {
        let r = db
            .management()
            .reserve(shortage, &mut manager)
            .result
            .unwrap()
            .unwrap();
        let prepared = r.prepare(&mut manager).ok().unwrap();
        assert!(prepared.park().is_ok());
        db.rebase().unwrap();
        let Some(stm_host::Resumed::Prepared(right)) = db.resume_growth().unwrap() else {
            panic!("lost prepared segment")
        };
        if cancel {
            assert!(right.cancel(&mut manager).result.is_ok());
        } else {
            assert!(right.publish(&mut manager).result.is_ok());
        }
    }
    assert_eq!(call!(db, cx, append, 31), Ok(1));
    assert_eq!(call!(db, cx, pop), Ok(73));
}

#[path = "containers/oracle.rs"]
mod oracle;
