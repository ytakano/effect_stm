use super::*;
use stm_host::{GrowthPolicy, Host, Manager, Spare, TrimOutcome, run_with_growth};

fixture! {
    pub mod graph {
        pub struct Site { state:u32, peer:u32 }
        pub shared {
            #[growable(initial = 4)]
            blocks: Deque<[Site;256],4096>,
        }
        pub transaction append(n:u32)->u32 {
            blocks.push_back([Site {state:n, peer:n};256]);
            let b=blocks.len()-1;
            write(blocks[b][255].peer,n+1);
            read(blocks[b][255].peer)
        }
        pub transaction remove()->u32 {
            blocks.pop_back();
            blocks.len()
        }
        pub transaction peer(i:u32)->u32 { read(blocks[i/256][i%256].peer) }
        pub transaction connect(i:u32,j:u32)->bool {
            write(blocks[i/256][i%256].peer,j);
            write(blocks[j/256][j%256].peer,i);
            true
        }
        pub transaction discard(cancel:bool)->u32 {
            or_else({
                blocks.pop_front();
                blocks.push_front([Site {state:99,peer:0};256]);
                write(blocks[0][255].peer,42);
                if cancel { abort(7); }
                retry();
            },{
                read(blocks[0][255].peer)
            })
        }
    }
}

fn verify_graph() {
    use graph::*;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store);
    let indices = [Value::U32(255), Value::U32(256)];
    macro_rules! compare {
        ($name:ident, $result:expr, $input:expr) => {
            assert_eq!(
                $result,
                reference(
                    &module,
                    &mut model,
                    stringify!($name),
                    $name::PROGRAM_HASH,
                    $input
                )
            );
        };
    }
    let p = policy(u32::MAX);
    let growth = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };
    let builder = Stm::<SsStm>::hosted(Host);
    let initial = builder.initial_bytes().unwrap();
    let max = builder.maximum_bytes().unwrap();
    let db = builder.budget(max).new().unwrap();
    let mut manager = Manager::new(p).unwrap();
    let mut cx = Context::<SsStm>::new();
    assert_eq!(
        (FIXED_CELLS, INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS),
        (4115, 1, 7, 586)
    );
    assert_eq!((connect::READ_BOUND, connect::WRITE_BOUND), (13, 2));
    println!(
        "graph initial={initial} max={max} store={} context={} connect K={} temp={}",
        size_of_val(&db),
        size_of_val(&cx),
        connect::K,
        connect::TEMP_WORDS
    );
    let pair = connect::bind(&db, 255, 256).unwrap();
    let first = peer::bind(&db, 255).unwrap();
    let second = peer::bind(&db, 256).unwrap();
    let added = append::bind(&db, 10).unwrap().run(&mut cx, p).result;
    assert_eq!(added, Ok(11));
    compare!(append, added.map(Value::U32), &[Value::U32(10)]);
    let failed = run_with_growth(
        connect::bind(&db, 255, 256).unwrap(),
        &mut cx,
        p,
        &mut manager,
        growth,
    );
    assert_eq!(
        (failed.user.result, failed.additions, failed.resubmissions),
        (Err(Failure::Stm(Fault::OutOfBounds)), 0, 0)
    );
    compare!(connect, failed.user.result.map(Value::Bool), &indices);
    compare!(
        peer,
        first.run(&mut cx, p).result.map(Value::U32),
        &indices[..1]
    );
    let added = append::bind(&db, 20).unwrap().run(&mut cx, p).result;
    assert_eq!(added, Ok(21));
    compare!(append, added.map(Value::U32), &[Value::U32(20)]);
    for cancel in [true, false] {
        let r = discard::bind(&db, cancel).unwrap().run_metered(&mut cx, p);
        compare!(discard, r.result.map(Value::U32), &[Value::Bool(cancel)]);
        assert_eq!(
            r.result,
            if cancel {
                Err(Failure::Stm(Fault::Aborted(7)))
            } else {
                Ok(11)
            }
        );
    }
    let mut short = Context::<SsStm, 10, 1>::new();
    assert_eq!(
        pair.run(&mut short, p).result,
        Err(Failure::Stm(Fault::WriteFull))
    );
    assert_eq!(first.run(&mut short, p).result, Ok(11));
    let mut small = Context::<SsStm, 9, 2>::new();
    assert_eq!(
        pair.run(&mut small, p).result,
        Err(Failure::Stm(Fault::ReadFull))
    );
    assert_eq!(first.run(&mut small, p).result, Ok(11));
    assert_eq!(
        pair.run_metered(&mut cx, policy(connect::K - 1)).result,
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(first.run(&mut cx, p).result, Ok(11));
    assert_eq!(second.run(&mut cx, p).result, Ok(20));
    let mut exact = Context::<SsStm, 10, 2>::new();
    let result = pair.run_metered(&mut exact, policy(connect::K)).result;
    assert_eq!(result, Ok(true));
    compare!(connect, result.map(Value::Bool), &indices);
    compare!(
        peer,
        second.run(&mut exact, p).result.map(Value::U32),
        &indices[1..]
    );
    assert_eq!(first.run(&mut exact, p).result, Ok(256));
    assert_eq!(second.run(&mut exact, p).result, Ok(255));
    let mut same = Context::<SsStm, 7, 1>::new();
    assert_eq!(
        connect::bind(&db, 0, 0).unwrap().run(&mut same, p).result,
        Ok(true)
    );
    for n in 3..=7 {
        assert_eq!(
            append::bind(&db, n).unwrap().run_metered(&mut cx, p).result,
            Ok(n + 1)
        );
    }
    for n in [8, 9] {
        let run = run_with_growth(
            append::bind(&db, n).unwrap(),
            &mut cx,
            p,
            &mut manager,
            growth,
        );
        assert_eq!(
            (run.user.result, run.additions, run.resubmissions),
            (Ok(n + 1), 1, 1)
        );
        assert_eq!(
            peer::bind(&db, 2047).unwrap().run(&mut cx, p).result,
            Ok(n + 1)
        );
        if n == 8 {
            assert_eq!(remove::bind(&db).unwrap().run(&mut cx, p).result, Ok(7));
            let mut trim = db.management().trim_manager::<42, 12>(p, 2).unwrap();
            assert!(matches!(
                db.management().try_trim(&mut trim, Spare::None).result,
                Ok(TrimOutcome::Removed { id: 1, .. })
            ));
        }
    }
    let image = db.into_values().unwrap();
    assert_eq!(image.blocks().len(), 8);
    for (i, block) in image.blocks().enumerate() {
        let n = [10, 20, 3, 4, 5, 6, 7, 9][i];
        for (j, site) in block.into_iter().enumerate() {
            let peer = match (i, j) {
                (0, 0) => 0,
                (0, 255) => 256,
                (1, 0) => 255,
                (_, 255) => n + 1,
                _ => n,
            };
            assert_eq!(site, Site { state: n, peer });
        }
    }
}

#[test]
fn graph_bounds_rollback_growth_and_republication() {
    // The debug build passes the fixed store and recovery arrays by value.
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(verify_graph)
        .unwrap()
        .join()
        .unwrap();
}
