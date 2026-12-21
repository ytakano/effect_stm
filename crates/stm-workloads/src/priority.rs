// A lower number runs first. The ticket breaks ties in arrival order.
stm::stm_module! {
    pub mod priority {
        pub struct Rank { level: i16, ticket: u64 }
        pub shared { jobs: Map<Rank, u32, 8> }

        pub transaction submit(rank: Rank, job: u32) -> bool { jobs.insert(rank, job) }

        pub transaction promote(current: Rank, level: i16, ticket: u64) -> u32 {
            let job = jobs.remove(current);
            let next = Rank { ticket, level };
            check(next < current);
            check(jobs.insert(next, job));
            job
        }

        pub transaction take() -> u32 {
            let first = jobs.at(0, 1);
            jobs.remove(first)
        }
    }
}
