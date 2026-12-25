//! All records have four independently addressable words. Each mutation
//! replaces the entire record. At most eight records can await consumption.

stm::stm_module! {
    pub mod fixed_keys {
        pub struct Record { a:u32,b:u32,c:u32,d:u32 }
        pub shared { keys:[Record;16] }
        pub transaction increment(key:u32) -> u32 {
            let old=read(keys[key]);
            check(old.a==old.b);
            check(old.a==old.c);
            check(old.a==old.d);
            let v=old.a+1;
            write(keys[key],Record{a:v,b:v,c:v,d:v});
            v
        }
    }
}

stm::stm_module! {
    pub mod grow_keys {
        pub struct Record { a:u32,b:u32,c:u32,d:u32 }
        pub shared { #[growable] keys:Map<u32, Record,16> }
        pub transaction add(key:u32) -> bool {
            keys.insert(key,Record{a:0,b:0,c:0,d:0})
        }
        pub transaction increment(key:u32) -> u32 {
            let old=keys.get(key);
            check(old.a==old.b);
            check(old.a==old.c);
            check(old.a==old.d);
            let v=old.a+1;
            check(!keys.insert(key,Record{a:v,b:v,c:v,d:v}));
            v
        }
    }
}

stm::stm_module! {
    pub mod fixed_queue {
        pub struct Record { a:u32,b:u32,c:u32,d:u32 }
        pub shared { data:[Record;8], head:u32, count:u32 }
        pub transaction exchange(push:bool, token:u32) -> u32 {
            let n=read(count);
            let h=read(head);
            if push {
                check(n<8);
                write(data[(h+n)%8],Record{a:token,b:token,c:token,d:token});
                write(count,n+1);
                return token;
            }
            check(n>0);
            let v=read(data[h]);
            check(v.a==v.b);
            check(v.a==v.c);
            check(v.a==v.d);
            write(head,(h+1)%8);
            write(count,n-1);
            v.a
        }
    }
}

stm::stm_module! {
    pub mod grow_queue {
        pub struct Record { a:u32,b:u32,c:u32,d:u32 }
        pub shared { #[growable] data:List<Record,1024> }
        pub transaction exchange(push:bool,token:u32) -> u32 {
            let n=data.len();
            if push {
                check(n<8);
                data.push_back(Record{a:token,b:token,c:token,d:token});
                return token;
            }
            check(n>0);
            let v=data.pop_front();
            check(v.a==v.b);
            check(v.a==v.c);
            check(v.a==v.d);
            v.a
        }
        pub transaction append(token:u32) -> u32 {
            data.push_back(Record{a:token,b:token,c:token,d:token});
            data.len()
        }
    }
}
