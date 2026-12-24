fn main() {
    #[cfg(feature = "ss-stm")]
    assert!(stm_baremetal::wait_ss_stm());
    #[cfg(feature = "global-try")]
    assert!(stm_baremetal::wait_global());
    #[cfg(feature = "tl2-bounded")]
    assert!(stm_baremetal::events::trial::<effect_stm::backends::Tl2>().unwrap());
    #[cfg(feature = "norec-bounded")]
    assert!(stm_baremetal::events::trial::<effect_stm::backends::Norec>().unwrap());
}
