//! 按线程统计堆分配，供内存预算与「稳定后不再分配」一类断言使用。
//!
//! 使用方把 [`MeteredAllocator`] 设为全局分配器，再用 [`measure`] 包裹待测的代码：
//!
//! ```
//! use box_budget::{measure, MeteredAllocator};
//!
//! #[global_allocator]
//! static ALLOCATOR: MeteredAllocator = MeteredAllocator;
//!
//! fn main() {
//!     let (sum, usage) = measure(|| (0..100u64).sum::<u64>());
//!     assert_eq!(sum, 4950);
//!     assert_eq!(usage.allocations, 0);
//! }
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

/// 统计堆分配的全局分配器。分配与释放都转交系统分配器。
pub struct MeteredAllocator;

/// 一段代码在当前线程上的堆使用情况。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// 分配次数，重新分配计为一次。
    pub allocations: u64,
    /// 在用字节数超出起始水平的最大值。
    pub peak_bytes: usize,
    /// 结束时在用字节数相对起始水平的变化。
    pub retained_bytes: isize,
}

struct Counters {
    allocations: Cell<u64>,
    live: Cell<isize>,
    peak: Cell<isize>,
}

// 计数器不带析构函数并在编译期初始化，分配器在线程启动与退出的任何阶段都可以访问它。
thread_local! {
    static COUNTERS: Counters = const {
        Counters {
            allocations: Cell::new(0),
            live: Cell::new(0),
            peak: Cell::new(0),
        }
    };
}

fn record_allocation(size: usize) {
    let _ = COUNTERS.try_with(|counters| {
        counters
            .allocations
            .set(counters.allocations.get().wrapping_add(1));
        let live = counters.live.get().wrapping_add(size as isize);
        counters.live.set(live);
        if live > counters.peak.get() {
            counters.peak.set(live);
        }
    });
}

fn record_release(size: usize) {
    let _ = COUNTERS.try_with(|counters| {
        counters
            .live
            .set(counters.live.get().wrapping_sub(size as isize));
    });
}

#[allow(unsafe_code)]
// SAFETY: 每个方法把调用方给出的参数原样转交系统分配器，前置条件与返回值的约定均由后者保证。
unsafe impl GlobalAlloc for MeteredAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            record_allocation(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            record_allocation(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        record_release(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            record_release(layout.size());
            record_allocation(new_size);
        }
        moved
    }
}

/// 当前线程自启动以来的分配次数。线程上无法包裹在 [`measure`] 中的代码，由相继两次读数之差得知其分配次数。
pub fn allocations_so_far() -> u64 {
    COUNTERS.with(|counters| counters.allocations.get())
}

/// 运行 `work`，返回其结果与期间当前线程的堆使用情况。可以嵌套调用。
///
/// 其他线程上的分配不计入。
///
/// # Panics
///
/// [`MeteredAllocator`] 未被设为全局分配器时 panic。此时所有读数恒为零，断言会失去意义。
pub fn measure<R>(work: impl FnOnce() -> R) -> (R, Usage) {
    let before_probe = allocations_so_far();
    drop(black_box(Box::new(0u8)));
    assert!(
        allocations_so_far() != before_probe,
        "MeteredAllocator 未被设为全局分配器，无法统计堆分配"
    );

    let (start_allocations, start_live, outer_peak) = COUNTERS.with(|counters| {
        let live = counters.live.get();
        let outer_peak = counters.peak.replace(live);
        (counters.allocations.get(), live, outer_peak)
    });

    let result = work();

    let usage = COUNTERS.with(|counters| {
        let live = counters.live.get();
        let peak = counters.peak.get();
        counters.peak.set(peak.max(outer_peak));
        Usage {
            allocations: counters.allocations.get().wrapping_sub(start_allocations),
            peak_bytes: peak.saturating_sub(start_live).max(0) as usize,
            retained_bytes: live.wrapping_sub(start_live),
        }
    });
    (result, usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "未被设为全局分配器")]
    fn measuring_without_the_allocator_installed_is_refused() {
        let _ = measure(|| ());
    }
}
