//! 测试替身：一个最小的「运行时 + join handle」，供本 crate 的单元测试使用。

use alloc::alloc::Global;
use core::{
    alloc::{AllocError, Allocator, AllocatorClone, Layout},
    cell::Cell,
    fmt,
    future::Future,
    pin::Pin,
    ptr::NonNull,
    task::{Context, Poll},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use abs_art::{RuntimeTag, TrAsyncRuntime, TrJoinHandle};

/// 转发给 `Global` 并统计 `allocate` 次数的测试分配器；克隆共享同一计数。
#[derive(Clone)]
pub(crate) struct CountingAlloc_(Arc<AtomicUsize>);

impl CountingAlloc_ {
    /// 造一个计数为 0 的分配器。
    pub(crate) fn new_() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }

    /// 读取累计分配次数。
    pub(crate) fn count_(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

// SAFETY：所有分配都转发给 `Global`，只额外记录计数；`CountingAlloc_` 不保存
// 任何需要维持生命周期的状态，分配块可由任意克隆（同样转发到 `Global`）释放。
unsafe impl Allocator for CountingAlloc_ {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY：调用方保证 `ptr`/`layout` 来自本分配器（实际是 `Global`）的分配。
        unsafe { Global.deallocate(ptr, layout) }
    }
}

// SAFETY：克隆共享同一份计数器并同样把所有操作转发给 `Global`，克隆与原件的
// 分配器等价：任一克隆分配的块可由任一克隆释放，计数器的共享不会失效分配块。
unsafe impl AllocatorClone for CountingAlloc_ {}

/// 假 join 错误：只需要实现 `core::error::Error`。
#[derive(Debug)]
pub struct FakeJoinErr_;

impl fmt::Display for FakeJoinErr_ {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("fake join error")
    }
}

impl core::error::Error for FakeJoinErr_ {}

/// 假 join handle：第一次 poll 就返回 `Ok(value)`。
pub struct FakeJoin_<T>(Cell<Option<T>>);

impl<T> Future for FakeJoin_<T> {
    type Output = Result<T, FakeJoinErr_>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.0.replace(None) {
            Some(value) => Poll::Ready(Ok(value)),
            None => panic!("FakeJoin_ 被重复 poll"),
        }
    }
}

impl<T: 'static> TrJoinHandle<T> for FakeJoin_<T> {
    type JoinErr = FakeJoinErr_;

    fn detach(self) {}
}

/// 假运行时：只有身份，没有调度。
///
/// 派生了 `Clone` / `Copy`：真实的运行时值（各后端的 `Runtime`）都可克隆，
/// 本替身据此保持一致，才能测 [`crate::ManualTime`] 的 `Clone`。
#[derive(Clone, Copy)]
pub struct FakeRt_;

impl TrAsyncRuntime for FakeRt_ {
    type JoinHandle<T> = FakeJoin_<T> where T: 'static;

    const FULL_CAP: usize = usize::MAX;

    #[inline]
    fn current() -> Self where Self: Sized {
        FakeRt_
    }

    #[inline]
    fn try_current() -> Option<Self> where Self: Sized {
        Option::Some(Self::current())
    }

    #[inline]
    fn about(&self) -> RuntimeTag {
        RuntimeTag::Smol
    }
}
