use super::*;

include!("literal_cases.rs");

stm::stm_module! {
    pub mod positive {
        pub shared { sample: f64 = 0f64 }
        pub transaction get() -> f64 { read(sample) }
        pub transaction constant() -> f64 { 0f64 }
    }
}

stm::stm_module! {
    pub mod negative {
        pub shared { sample: f64 = -0f64 }
        pub transaction get() -> f64 { read(sample) }
        pub transaction constant() -> f64 { -0f64 }
    }
}

#[test]
fn the_program_hash_identifies_code_and_layout_independently_of_the_initial_image() {
    // Defaults and caller-supplied initial values are inputs to the same read.
    assert_eq!(positive::get::PROGRAM_HASH, negative::get::PROGRAM_HASH);
    assert_ne!(
        positive::constant::PROGRAM_HASH,
        negative::constant::PROGRAM_HASH
    );
    let pos = positive::Stm::<GlobalLock>::new().unwrap();
    let neg = negative::Stm::<GlobalLock>::new().unwrap();
    assert_eq!(pos.into_values().sample.to_bits(), 0);
    assert_eq!(neg.into_values().sample.to_bits(), 1 << 63);

    let bits = 0xfff0_1234_0000_0001;
    let db = positive::Stm::<GlobalLock>::with_initial(positive::Initial {
        sample: f64::from_bits(bits),
    })
    .unwrap();
    let mut cx = positive::Context::<GlobalLock>::new();
    let report = positive::get::bind(&db)
        .unwrap()
        .run(&mut cx, budget(positive::get::K));
    assert_eq!(report.result.map(f64::to_bits), Ok(bits));
    assert_eq!(db.into_values().sample.to_bits(), bits);
}

#[test]
fn decimal_tokens_round_directly_to_the_declared_precision() {
    let direct = stm_compiler::compile(DIRECT.parse().unwrap()).unwrap();
    let p = &direct.transactions[0].program;
    let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
    let tx = &schema.transactions[0];
    let mut model = Model::new(&schema.store)
        .with_initial(vec![vec![Value::U32(0)]])
        .unwrap();
    let db = direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
    let mut cx = direct::Context::<_, 0, 0>::new();
    let table = shared::Stm::<GlobalLock>::new().unwrap();
    let mut scratch = shared::Context::<GlobalLock>::new();
    for (i, (x, y)) in EXPECTED.into_iter().enumerate() {
        let i = i as u32;
        let r = stm_reference::run_typed(
            p,
            &[Input::Scalar(i)],
            &mut Empty,
            NonZeroU32::MIN,
            direct::constants::K,
        )
        .unwrap();
        assert_eq!(
            r.result,
            Ok(Output::Struct {
                id: 0,
                fields: vec![Scalar::F32Bits(x), Scalar::F64Bits(y)],
            }),
            "literal {i}"
        );
        let v = direct::constants::bind(&db, i)
            .unwrap()
            .run(&mut cx, budget(direct::constants::K))
            .result
            .unwrap();
        assert_eq!((v.x.to_bits(), v.y.to_bits()), (x, y));
        assert_eq!(
            model.run(&tx.args, &tx.code, &[Value::U32(i)]),
            Ok(Value::Struct {
                id: 0,
                fields: vec![Value::F32Bits(x), Value::F64Bits(y)],
            })
        );
        let call = shared::constants::bind(&table, i).unwrap();
        let policy = budget(shared::constants::K);
        for r in [
            call.run(&mut scratch, policy),
            call.run_metered(&mut scratch, policy),
        ] {
            let v = r.result.unwrap();
            assert_eq!((v.x.to_bits(), v.y.to_bits()), (x, y));
        }
    }
}
