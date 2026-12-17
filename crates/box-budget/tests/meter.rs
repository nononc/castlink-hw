use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use box_budget::{measure, MeteredAllocator};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

#[test]
fn work_without_heap_use_reports_nothing() {
    let (sum, usage) = measure(|| (0..1000u64).fold(0, |total, value| total + black_box(value)));
    assert_eq!(sum, 499_500);
    assert_eq!(usage.allocations, 0);
    assert_eq!(usage.peak_bytes, 0);
    assert_eq!(usage.retained_bytes, 0);
}

#[test]
fn released_memory_counts_toward_the_peak_only() {
    let ((), usage) = measure(|| {
        let buffer = black_box(vec![0u8; 4096]);
        drop(buffer);
    });
    assert_eq!(usage.allocations, 1);
    assert!(usage.peak_bytes >= 4096);
    assert_eq!(usage.retained_bytes, 0);
}

#[test]
fn memory_still_held_is_reported_as_retained() {
    let (buffer, usage) = measure(|| black_box(vec![0u8; 1000]));
    assert_eq!(usage.allocations, 1);
    assert!(usage.retained_bytes >= 1000);
    assert!(usage.peak_bytes >= 1000);
    drop(buffer);
}

#[test]
fn growing_a_buffer_counts_each_reallocation() {
    let (buffer, usage) = measure(|| {
        let mut buffer: Vec<u8> = Vec::with_capacity(16);
        buffer.extend_from_slice(&[0u8; 16]);
        buffer.reserve_exact(4096);
        black_box(buffer)
    });
    assert_eq!(usage.allocations, 2);
    assert!(usage.retained_bytes >= 4096 + 16);
    drop(buffer);
}

#[test]
fn nested_measurements_do_not_hide_the_outer_peak() {
    let ((), outer) = measure(|| {
        let large = black_box(vec![0u8; 8192]);
        drop(large);
        let ((), inner) = measure(|| {
            let small = black_box(vec![0u8; 64]);
            drop(small);
        });
        assert!(inner.peak_bytes >= 64);
        assert!(inner.peak_bytes < 8192);
    });
    assert!(outer.peak_bytes >= 8192);
}

#[test]
fn allocations_on_other_threads_are_not_counted() {
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let started = Arc::clone(&started);
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                drop(black_box(vec![0u8; 1024]));
                started.store(true, Ordering::Relaxed);
            }
        })
    };
    while !started.load(Ordering::Relaxed) {
        thread::yield_now();
    }

    let ((), usage) = measure(|| {
        for _ in 0..1000 {
            thread::yield_now();
        }
    });

    stop.store(true, Ordering::Relaxed);
    worker.join().expect("工作线程正常退出");
    assert_eq!(usage.allocations, 0);
    assert_eq!(usage.peak_bytes, 0);
}
