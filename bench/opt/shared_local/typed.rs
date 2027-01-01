#![forbid(unsafe_code)]

mod timing;

use std::{fmt::Debug, hint::black_box};
use stm::containers::{Codec, TypedLocalArray, TypedLocalQueue, TypedLocalVec};
use timing::measure;

fn probe<T: Codec + Debug + Eq>(capacity: usize, value: T) {
    let mut words = vec![0; capacity * T::WORDS + 2];
    let data = &mut words[2..];
    println!("capacity={capacity} width={}", T::WORDS);

    print!("array_fill ");
    measure(|| {
        TypedLocalArray::filled(black_box(data), black_box(value)).unwrap();
        black_box(&*data);
    });
    let mut array = TypedLocalArray::filled(data, value).unwrap();
    let last = black_box(capacity as u32 - 1);
    print!("array_set_get ");
    measure(|| {
        array.set(last, black_box(value)).unwrap();
        assert_eq!(black_box(&array).get(last).unwrap(), value);
    });

    let data = &mut words[1..];
    print!("vec_reset ");
    measure(|| {
        TypedLocalVec::<T>::new(black_box(data)).unwrap();
        black_box(&*data);
    });
    let mut vector = TypedLocalVec::<T>::new(data).unwrap();
    print!("vec_push_pop ");
    measure(|| {
        vector.push(black_box(value)).unwrap();
        assert_eq!(black_box(&mut vector).pop().unwrap(), value);
    });

    print!("queue_reset ");
    measure(|| {
        TypedLocalQueue::<T>::new(black_box(&mut words)).unwrap();
        black_box(&words);
    });
    let mut queue = TypedLocalQueue::<T>::new(&mut words).unwrap();
    print!("queue_push_pop ");
    measure(|| {
        queue.push_back(black_box(value)).unwrap();
        assert_eq!(black_box(&mut queue).pop_front().unwrap(), value);
    });
}

fn main() {
    for capacity in [32, 4096] {
        probe(capacity, 0x1234_5678u32);
        probe(capacity, 0x1234_5678_9abc_def0u64);
    }
}
