stm::stm_module! {
    pub mod fixed_values {
        pub struct Account { balance: u64, frozen: bool }

        pub layout Accounts {
            accounts: Fixed<2, Account>,
            flag: Fixed<1, bool>,
        }

        fn deposit(account: Var<Account>, amount: u64) -> u64 {
            let old = read(account);
            check(!old.frozen);
            let balance = old.balance + amount;
            write(account, Account { balance, frozen: true });
            balance
        }

        pub transaction post(accounts: Array<2, Account>, target: Var<Account>,
                             flag: Var<bool>, index: u32, amount: u64, cancel: bool) -> Account {
            write(flag, !read(flag));
            check(same_slot(accounts[index], target));
            let total = deposit(target, amount);
            if cancel { abort(17); }
            let updated = read(accounts[index]);
            check(updated.balance == total);
            updated
        }

        pub struct Meta { stamp: u32 }
        pub enum Status { Empty, Paid { amount: i64 } }
        pub struct Entry { meta: Meta, status: Status }
        pub layout Records {
            signed: Fixed<1, i32>,
            delta: Fixed<1, i64>,
            counter: Fixed<1, u64>,
            entries: Fixed<1, Entry>,
            last: Fixed<1, Status>,
        }

        pub transaction swap(signed: Var<i32>, delta: Var<i64>, counter: Var<u64>,
                             entries: Array<1, Entry>, last: Var<Status>) -> Status {
            write(signed, -read(signed));
            write(delta, read(delta) + 1i64);
            write(counter, read(counter) - 1u64);
            let old = read(entries[0]);
            write(entries[0], Entry { meta: old.meta, status: read(last) });
            write(last, old.status);
            read(entries[0]).status
        }
    }
}
