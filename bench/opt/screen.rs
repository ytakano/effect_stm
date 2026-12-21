// Append only to the private experiment's opacity/extensions.rs. Use a
// distinct log prefix to keep the ordinary exhaustive run replayable.
#[cfg(feature = "version64")]
#[test]
fn opt_screen() {
    fn check_backend<B: Backend>() {
        exhaust::<B, _>("opt-", CASES);
        exhaust::<B, _>("opt-loops-", &[SumFill]);
    }

    check_backend::<Global<Recorder>>();
    check_backend::<ModelTl2<Recorder>>();
    check_backend::<ModelNorec<Recorder>>();
    check_backend::<stm_backends::model::Tl2Wide<Recorder>>();
    check_backend::<stm_backends::model::NorecWide<Recorder>>();
}
