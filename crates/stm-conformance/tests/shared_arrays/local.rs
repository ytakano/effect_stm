use super::*;

fixture! {
    pub mod scratch {
        pub struct Site { state: u32, peer: u64 }
        pub shared { d: Deque<[Site; 24], 2> }
        pub transaction save(v: [Site; 24], cancel: bool) -> [Site; 24] {
            local { sites: [Site; 24] = [Site {state: 0, peer: 0u64}; 24] }
            sites.copy_from(v);
            let saved = sites.to_array();
            d.push_front(sites);
            sites.set(0, Site { state: 91, peer: 0u64 });
            if cancel { abort(9); }
            saved
        }
        pub transaction replace(i: u32, site: Site) -> [Site; 24] {
            local { sites: [Site; 24] = [site; 24] }
            sites.copy_from(d.pop_back());
            sites.set(i, site);
            d.push_back(sites.to_array());
            sites.copy_from(d.peek_back());
            sites.to_array()
        }
        pub transaction copy(v: [u8; 65]) -> [u8; 65] {
            local { a: [u8; 65] = [0u8; 65] }
            a.copy_from(v);
            a.copy_from(a.to_array());
            a.to_array()
        }
        pub transaction reset(i: u32) -> [u32; 3] {
            local { a: [u32; 3] }
            a.set(i, 1);
            a.to_array()
        }
    }
}

fn logical(sites: [scratch::Site; 24]) -> Value {
    Value::Array(
        sites
            .into_iter()
            .map(|s| Value::Struct {
                id: 0,
                fields: vec![Value::U32(s.state), Value::U64(s.peer)],
            })
            .collect(),
    )
}

#[test]
fn snapshots_are_independent_and_failed_pop_restores_the_original() {
    use scratch::*;
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&m.store);
    let data = core::array::from_fn(|i| Site {
        state: i as u32,
        peer: u64::MAX - i as u64,
    });
    let site = Site {
        state: 99,
        peer: 1u64 << 60,
    };
    let tx = &m.transactions[0];
    for cancel in [true, false] {
        let r = save::bind(&db, data, cancel)
            .unwrap()
            .run_metered(&mut cx, policy(save::K))
            .result;
        let expected = model.run(&tx.args, &tx.code, &[logical(data), Value::Bool(cancel)]);
        assert_eq!(
            r,
            if cancel {
                Err(Failure::Stm(Fault::Aborted(9)))
            } else {
                Ok(data)
            }
        );
        assert_eq!(
            expected,
            if cancel {
                Err(ModelFailure::Stm(Fault::Aborted(9)))
            } else {
                Ok(logical(data))
            }
        );
    }
    let tx = &m.transactions[1];
    let mut changed = data;
    changed[23] = site;
    for i in [24, 23] {
        let r = replace::bind(&db, i, site)
            .unwrap()
            .run(&mut cx, policy(replace::K))
            .result;
        let expected = model.run(
            &tx.args,
            &tx.code,
            &[
                Value::U32(i),
                Value::Struct {
                    id: 0,
                    fields: vec![Value::U32(site.state), Value::U64(site.peer)],
                },
            ],
        );
        if i == 24 {
            assert_eq!(r, Err(Failure::Stm(Fault::OutOfBounds)));
            assert_eq!(expected, Err(ModelFailure::Stm(Fault::OutOfBounds)));
        } else {
            assert_eq!(r, Ok(changed));
            assert_eq!(expected, Ok(logical(changed)));
        }
    }
    assert!(db.into_values().d().eq([changed]));
}

#[test]
fn exact_transfer_budget_and_reuse_after_partial_execution() {
    use scratch::*;
    let db = Stm::<Tl2>::new().unwrap();
    let mut cx = Context::<Tl2>::new();
    let bytes = core::array::from_fn(|i| i as u8);
    let call = copy::bind(&db, bytes).unwrap();
    // Input, literal, fill, copy, snapshot, copy, snapshot, return.
    assert_eq!(
        (copy::K, copy::READ_BOUND, copy::WRITE_BOUND),
        (7 * 65 + 1, 0, 0)
    );
    for cost in [65, 131, 196, 261, 326, 391, copy::K] {
        assert_eq!(
            call.run_metered(&mut cx, policy(cost - 1)).result,
            Err(Failure::Stm(Fault::Budget))
        );
    }
    assert_eq!(call.run_metered(&mut cx, policy(copy::K)).result, Ok(bytes));
    assert_eq!(
        reset::bind(&db, 0)
            .unwrap()
            .run_metered(&mut cx, policy(reset::K - 1))
            .result,
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(
        reset::bind(&db, 2)
            .unwrap()
            .run(&mut cx, policy(reset::K))
            .result,
        Ok([0, 0, 1])
    );
}

#[test]
fn log_exhaustion_does_not_leave_partial_arrays() {
    use scratch::*;
    let db = Stm::<Tl2>::new().unwrap();
    let item = Site {
        state: 5,
        peer: u64::MAX,
    };
    let call = save::bind(&db, [item; 24], false).unwrap();
    let p = policy(u32::MAX);
    let mut small = Context::<Tl2, 80, 71>::new();
    assert_eq!(
        call.run(&mut small, p).result,
        Err(Failure::Stm(Fault::WriteFull))
    );
    assert_eq!(
        reset::bind(&db, 0).unwrap().run(&mut small, p).result,
        Ok([1, 0, 0])
    );
    let mut cx = Context::<Tl2>::new();
    assert_eq!(call.run(&mut cx, p).result, Ok([item; 24]));
    let mut small = Context::<Tl2, 71, 80>::new();
    let edit = replace::bind(&db, 1, Site { state: 7, peer: 1 }).unwrap();
    assert_eq!(
        edit.run(&mut small, p).result,
        Err(Failure::Stm(Fault::ReadFull))
    );
    assert_eq!(
        reset::bind(&db, 2).unwrap().run(&mut small, p).result,
        Ok([0, 0, 1])
    );
    assert!(db.into_values().d().eq([[item; 24]]));
}

stm::stm_module! {
    pub mod max_block {
        pub shared { queue: Queue<[f64; 2048], 1> }
        pub transaction round_trip(input: [f64; 2048]) -> [f64; 2048] {
            local { data: [f64; 2048] = [0.0f64; 2048] }
            data.copy_from(input);
            queue.push_back(data);
            queue.pop_front()
        }
    }
}

#[test]
fn maximum_block_preserves_float_bits_in_generated_code() {
    // The unoptimized call and default log arrays can coexist in several frames.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            use max_block::*;
            let db = Stm::<Tl2>::new().unwrap();
            let mut cx = Context::<Tl2>::new();
            let mut data = core::array::from_fn(|i| i as f64);
            data[0] = -0.0;
            data[2047] = f64::from_bits(0x7ff8_0000_0000_1234);
            let call = round_trip::bind(&db, data).unwrap();
            let output = call
                .run_metered(&mut cx, policy(round_trip::K))
                .result
                .unwrap();
            assert!(
                data.iter()
                    .zip(output)
                    .all(|(x, y)| x.to_bits() == y.to_bits())
            );
            assert_eq!(db.into_values().queue().len(), 0);
        })
        .unwrap()
        .join()
        .unwrap();
}
