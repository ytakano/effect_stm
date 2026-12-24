// Keep the direct and differential comparisons on the same backend matrix.
// Global Lock has no version word and runs only once.
macro_rules! for_backends {
    // Retain the seven-backend matrix for historical measurement programs.
    (segmented $backend:ident => $check:expr) => {{
        backends::for_backends!(fixed $backend => $check);
    }};
    (fixed $backend:ident => $check:expr) => {{
        backends::for_backends!($backend => $check);
        { type $backend = stm_backends::SsStm; $check; }
        { type $backend = stm_backends::SsStmBase; $check; }
        #[cfg(feature = "version32")]
        {
            { type $backend = stm_backends::v32::SsStm; $check; }
            { type $backend = stm_backends::v32::SsStmBase; $check; }
        }
    }};
    ($backend:ident => $check:expr) => {{
        macro_rules! run {
            ($ty:ty) => {{
                type $backend = $ty;
                $check;
            }};
        }
        run!(stm_backends::GlobalLock);
        // Preserve the order used by the host measurement scripts.
        #[cfg(feature = "version32")]
        {
            run!(stm_backends::v32::Tl2);
            run!(stm_backends::v32::Dctl);
            run!(stm_backends::v32::Dcotl);
            run!(stm_backends::v32::TwoPlsf);
            run!(stm_backends::v32::Multiverse);
            run!(stm_backends::v32::Norec);
        }
        run!(stm_backends::Tl2);
        run!(stm_backends::Dctl);
        run!(stm_backends::Dcotl);
        run!(stm_backends::TwoPlsf);
        run!(stm_backends::Multiverse);
        run!(stm_backends::Norec);
    }};
}

pub(crate) use for_backends;
