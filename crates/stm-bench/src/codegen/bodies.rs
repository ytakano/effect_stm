//! Private comparison modules. The low-budget fallback is always generated.

include!(concat!(env!("OUT_DIR"), "/codegen.rs"));

pub(super) fn source_hash(handwritten: bool) -> &'static str {
    if handwritten {
        env!("CODEGEN_HANDWRITTEN")
    } else {
        env!("CODEGEN_GENERATED")
    }
}

macro_rules! same_program {
    ($module:ident, $tx:ident, $original:path) => {
        const _: () = {
            use $module::$tx as here;
            use $original as original;
            assert!($module::CELLS == 1024);
            assert!(here::PROGRAM_HASH == original::PROGRAM_HASH);
            assert!(here::K == original::K);
            assert!(here::READ_BOUND == original::READ_BOUND);
            assert!(here::WRITE_BOUND == original::WRITE_BOUND);
        };
    };
}

same_program!(bank, transfer, stm_workloads::bank::transfer);
same_program!(bits, bit_flip, stm_workloads::bits::bit_flip);
same_program!(loops, sum8, stm_workloads::loops::sum8);
same_program!(ring, enqueue, stm_workloads::measured::ring::enqueue);
same_program!(ring, dequeue, stm_workloads::measured::ring::dequeue);
same_program!(nodes, contains8, stm_workloads::measured::nodes::contains8);
same_program!(
    nodes,
    swap_front,
    stm_workloads::measured::nodes::swap_front
);

#[cfg(test)]
mod tests;
