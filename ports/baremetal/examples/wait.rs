fn main() {
    #[cfg(feature = "ss-stm")]
    assert!(stm_baremetal::wait_ss_stm());
    #[cfg(feature = "global-try")]
    assert!(stm_baremetal::wait_global());
    #[cfg(all(
        feature = "tl2-bounded",
        any(feature = "version64", not(feature = "version32"))
    ))]
    assert!(stm_baremetal::events::trial::<effect_stm::backends::Tl2>().unwrap());
    #[cfg(all(feature = "tl2-bounded", feature = "version32"))]
    assert!(stm_baremetal::events::trial::<effect_stm::backends::Tl232>().unwrap());
    #[cfg(all(
        feature = "norec-bounded",
        any(feature = "version64", not(feature = "version32"))
    ))]
    assert!(stm_baremetal::events::trial::<effect_stm::backends::Norec>().unwrap());
    #[cfg(all(feature = "norec-bounded", feature = "version32"))]
    assert!(stm_baremetal::events::trial::<effect_stm::backends::Norec32>().unwrap());
}
