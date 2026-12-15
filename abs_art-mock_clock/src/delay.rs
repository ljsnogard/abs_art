//! 手动时钟上的 delay 与周期源。

use alloc::alloc::Global;
use core::{
    alloc::AllocatorClone,
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
};

use abs_art::TrInterval;

use crate::{clock::ManualClock, instant::MockInstant};

/// 手动时钟上的 delay future（即 [`crate::ManualClockApi::Delay`]）。
///
/// 首次 poll 时把 waker 登记进时钟的到期表；时钟被推进到截止时刻后由时钟唤醒。
/// 重复 poll 只在 waker 变化时重新登记（避免到期表无限增长）。
pub struct MockDelay<I: MockInstant, A: AllocatorClone = Global> {
    /// 时钟句柄。
    clock_: ManualClock<I, A>,
    /// 截止时刻（纳秒刻度）。
    deadline_nanos_: u128,
    /// 上次登记的 waker。
    registered_: Option<Waker>,
}

impl<I: MockInstant, A: AllocatorClone> MockDelay<I, A> {
    /// 后端起构造：由 [`crate::ManualClockApi::sleep`] 调用。
    pub(crate) fn new_(clock: ManualClock<I, A>, deadline_nanos: u128) -> Self {
        Self {
            clock_: clock,
            deadline_nanos_: deadline_nanos,
            registered_: None,
        }
    }

    /// 本 delay 的截止时刻（兼容接口：向下取整到毫秒）。
    ///
    /// 需要精确的亚毫秒截止时刻时用 [`deadline_nanos`](Self::deadline_nanos)。
    #[must_use]
    pub fn deadline_millis(&self) -> u64 {
        (self.deadline_nanos_ / 1_000_000).min(u128::from(u64::MAX)) as u64
    }

    /// 本 delay 的精确截止时刻（纳秒刻度）。
    #[must_use]
    pub fn deadline_nanos(&self) -> u128 {
        self.deadline_nanos_
    }
}

impl<I: MockInstant, A: AllocatorClone> Future for MockDelay<I, A> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // `MockDelay` 的所有字段都是 `Unpin`，因此可以安全地取 `&mut self`。
        let this = self.as_mut().get_mut();
        let stale = this
            .registered_
            .as_ref()
            .is_none_or(|waker| !waker.will_wake(cx.waker()));
        // waker 的 clone 留在锁外；检查 now 与登记 waker 由时钟在同一个临界区完成，
        // 消除「读到未到期 → 时钟被推进 → 才登记」导致的永久 Pending 竞态。
        let candidate = stale.then(|| cx.waker().clone());
        if this
            .clock_
            .is_elapsed_or_register_(this.deadline_nanos_, candidate)
        {
            return Poll::Ready(());
        }
        if stale {
            this.registered_ = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// 手动时钟上的周期源（即 [`crate::ManualClockApi::Interval`]）。
///
/// 与三个后端的契约一致：**首次 tick 立即完成**，此后按构造时刻相位对齐；
/// 落后多个周期时**跳过**已错过的时刻，下一次 tick 取严格晚于当前时刻的下一个对齐点。
pub struct MockInterval<I: MockInstant, A: AllocatorClone = Global> {
    /// 时钟句柄。
    clock_: ManualClock<I, A>,
    /// 周期起点（构造时刻，纳秒刻度）。
    start_nanos_: u128,
    /// 周期（纳秒）。
    period_nanos_: u128,
    /// 是否还没交付首次 tick。
    first_: bool,
}

impl<I: MockInstant, A: AllocatorClone> MockInterval<I, A> {
    /// 后端起构造：由 [`crate::ManualClockApi::interval`] 调用。
    pub(crate) fn new_(clock: ManualClock<I, A>, period_nanos: u128) -> Self {
        debug_assert!(period_nanos > 0, "`period` must be non-zero.");
        let start = clock.now_nanos_();
        Self {
            clock_: clock,
            start_nanos_: start,
            period_nanos_: period_nanos,
            first_: true,
        }
    }

    /// 周期（兼容接口：向下取整到毫秒）。
    ///
    /// 需要精确的亚毫秒周期时用 [`period_nanos`](Self::period_nanos)。
    #[must_use]
    pub fn period_millis(&self) -> u64 {
        (self.period_nanos_ / 1_000_000).min(u128::from(u64::MAX)) as u64
    }

    /// 周期（精确纳秒刻度）。
    #[must_use]
    pub fn period_nanos(&self) -> u128 {
        self.period_nanos_
    }
}

impl<I: MockInstant, A: AllocatorClone> TrInterval for MockInterval<I, A> {
    type Tick<'a>
        = MockDelay<I, A>
    where
        Self: 'a;

    fn tick(&mut self) -> Self::Tick<'_> {
        if self.first_ {
            self.first_ = false;
            return MockDelay::new_(self.clock_.clone(), self.start_nanos_);
        }
        let now = self.clock_.now_nanos_();
        let elapsed = now.saturating_sub(self.start_nanos_);
        let periods = (elapsed / self.period_nanos_).saturating_add(1);
        let deadline = self
            .start_nanos_
            .saturating_add(periods.saturating_mul(self.period_nanos_));
        MockDelay::new_(self.clock_.clone(), deadline)
    }
}

#[cfg(test)]
mod tests {
    //! [`MockDelay`] / [`MockInterval`] 的行为。

    use core::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
        time::Duration,
    };
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
        task::{RawWaker, RawWakerVTable},
        thread,
        time::Instant,
    };

    use abs_art::{TrClock, TrInterval};

    use crate::{
        clock::{ManualClock, ManualClockApi},
        instant::MockInstant,
    };

    /// 目的：验证 delay 在时钟未推进时是 `Pending`、推进到点后变 `Ready`。
    ///
    /// 手段：手工 poll（用 `Waker::noop()`，不需要任何运行时）。
    ///
    /// 判断：初始 `Pending`；`advance` 到 1000ms 后 `Ready(())`。
    #[test]
    fn delay_completes_only_after_the_clock_reaches_it() {
        let clock = ManualClock::new();
        let mut delay = pin!(clock.sleep(Duration::from_millis(1_000)));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Pending));

        clock.advance_by(Duration::from_millis(999));
        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Pending));

        clock.advance_by(Duration::from_millis(1));
        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Ready(())));
    }

    /// 目的：验证零延时立即完成（`now() >= deadline` 的边界）。
    ///
    /// 手段：`sleep(Duration::ZERO)` 后直接 poll。
    ///
    /// 判断：`Ready(())`。
    #[test]
    fn zero_delay_is_immediately_ready() {
        let clock = ManualClock::new();
        let mut delay = pin!(clock.sleep(Duration::ZERO));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Ready(())));
    }

    /// 目的：验证亚毫秒 `sleep` 能精确等待，不再被截断为 0ms。
    ///
    /// 手段：构造 500µs 的 delay，手工 poll；先推进 499µs，再推进 1µs。
    ///
    /// 判断：499µs 时仍 `Pending`，累计 500µs 时 `Ready`，且 `now()` 精确为
    /// 500_000ns。
    ///
    /// Purpose: verify sub-millisecond `sleep` waits precisely without being
    /// truncated to 0ms.
    ///
    /// Method: poll a 500µs delay, advance 499µs, then advance 1µs.
    ///
    /// Criteria: still `Pending` at 499µs, `Ready` at 500µs, and `now()` is
    /// exactly 500_000ns.
    #[test]
    fn sub_millisecond_delay_waits_exactly_() {
        let clock = ManualClock::new();
        let mut delay = pin!(clock.sleep(Duration::from_micros(500)));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Pending));
        clock.advance_by(Duration::from_micros(499));
        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Pending));
        clock.advance_by(Duration::from_micros(1));
        assert!(matches!(delay.as_mut().poll(&mut cx), Poll::Ready(())));
        assert_eq!(clock.now().as_nanos(), 500_000);
    }

    /// 目的：验证亚毫秒 `interval` 保留周期与相位的精确纳秒计算。
    ///
    /// 手段：构造 500µs 周期并消费首次 tick；一次推进 1_200µs 后请求下一次 tick，
    /// 再推进 299µs 与 1µs。
    ///
    /// 判断：下一次 tick 对齐到 1_500µs（1_200µs 时仍 `Pending`，1_499µs 仍
    /// `Pending`，1_500µs 才 `Ready`），不补齐 500µs/1_000µs 两个错过的格子。
    ///
    /// Purpose: verify sub-millisecond `interval` preserves exact nanosecond
    /// period and phase.
    ///
    /// Method: create a 500µs interval and consume the first tick; advance
    /// 1_200µs, request the next tick, then advance 299µs and 1µs.
    ///
    /// Criteria: the next tick aligns to 1_500µs (`Pending` at 1_200µs and
    /// 1_499µs, `Ready` only at 1_500µs) and skips the missed 500/1_000µs ticks.
    #[test]
    fn sub_millisecond_interval_preserves_phase_and_skips_missed_() {
        let clock = ManualClock::new();
        let mut interval = clock.interval(Duration::from_micros(500));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        {
            let mut first = pin!(interval.tick());
            assert!(matches!(first.as_mut().poll(&mut cx), Poll::Ready(())));
        }

        clock.advance_by(Duration::from_micros(1_200));
        {
            let mut second = pin!(interval.tick());
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Pending));
            clock.advance_by(Duration::from_micros(299));
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Pending));
            clock.advance_by(Duration::from_micros(1));
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Ready(())));
        }
        assert_eq!(clock.now().as_nanos(), 1_500_000);
    }

    /// 目的：验证周期源首次 tick 立即完成、之后每周期一次。
    ///
    /// 手段：取周期 100ms 的 interval，连续 poll 三次 tick（每次推进 100ms）。
    ///
    /// 判断：第一次立即 `Ready`；第二次在推进 100ms 后 `Ready`；第三次同理。
    #[test]
    fn interval_ticks_immediately_then_periodically() {
        let clock = ManualClock::new();
        let mut interval = clock.interval(Duration::from_millis(100));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        {
            let mut first = pin!(interval.tick());
            assert!(matches!(first.as_mut().poll(&mut cx), Poll::Ready(())));
        }

        {
            let mut second = pin!(interval.tick());
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Pending));
            clock.advance_by(Duration::from_millis(100));
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Ready(())));
        }

        {
            let mut third = pin!(interval.tick());
            assert!(matches!(third.as_mut().poll(&mut cx), Poll::Pending));
            clock.advance_by(Duration::from_millis(100));
            assert!(matches!(third.as_mut().poll(&mut cx), Poll::Ready(())));
        }
    }

    /// 目的：验证零周期被拒绝（与三后端 `interval` 契约一致）。
    ///
    /// 手段：`interval(Duration::ZERO)` 并捕获 panic。
    ///
    /// 判断：发生 panic。
    #[test]
    #[should_panic(expected = "`period` must be non-zero.")]
    fn zero_period_panics() {
        let clock = ManualClock::new();
        let _ = clock.interval(Duration::ZERO);
    }

    /// 目的：验证周期源落后多个周期时跳过已错过的时刻，不连续补齐。
    ///
    /// 手段：构造 100ms 周期，首次 tick 立即完成；把时钟一次推进到 500ms，
    /// 然后请求下一次 tick，再分别推进 99ms 与 1ms。
    ///
    /// 判断：500ms 时下一次 tick 应为 `Pending`（下一次对齐时刻是 600ms），
    /// 599ms 仍 `Pending`，600ms 才 `Ready`；随后下一轮对齐在 700ms。
    ///
    /// Purpose: verify that an interval skips missed ticks after falling behind
    /// instead of bursting them out.
    ///
    /// Method: create a 100ms interval, consume the immediate first tick,
    /// advance the clock to 500ms, then request the next tick and advance by
    /// 99ms and 1ms in turn.
    ///
    /// Criteria: the tick must be `Pending` at 500ms (next aligned instant is
    /// 600ms), still `Pending` at 599ms, and `Ready` at 600ms; the following
    /// tick is aligned to 700ms.
    #[test]
    fn interval_skips_missed_ticks_after_overshoot_() {
        let clock = ManualClock::new();
        let mut interval = clock.interval(Duration::from_millis(100));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        {
            let mut first = pin!(interval.tick());
            assert!(matches!(first.as_mut().poll(&mut cx), Poll::Ready(())));
        }

        clock.advance_by(Duration::from_millis(500));

        {
            let mut second = pin!(interval.tick());
            assert!(
                matches!(second.as_mut().poll(&mut cx), Poll::Pending),
                "500ms 时下一次 tick 停在 600ms，不应立即补齐错过的周期"
            );
            clock.advance_by(Duration::from_millis(99));
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Pending));
            clock.advance_by(Duration::from_millis(1));
            assert!(matches!(second.as_mut().poll(&mut cx), Poll::Ready(())));
        }

        {
            let mut third = pin!(interval.tick());
            assert!(matches!(third.as_mut().poll(&mut cx), Poll::Pending));
            clock.advance_by(Duration::from_millis(100));
            assert!(matches!(third.as_mut().poll(&mut cx), Poll::Ready(())));
        }
    }

    /// 目的：验证「时钟在 delay 判断未到期之后、登记 waker 之前被推进」时，
    /// 已到期的 delay 仍然返回 `Ready`，不会永久挂起。
    ///
    /// 手段：自定义一个第一次 `clone` 会阻塞的 waker；在 poll 线程里 poll
    /// `sleep(100ms)`，等它卡在「读取 now」与「登记 waker」之间后，主线程把
    /// 时钟推进到 100ms，再放行 poll 线程。
    ///
    /// 判断：poll 必须返回 `Ready(())`；若返回 `Pending`，说明检查与登记之间
    /// 存在竞态，任务会因无人再次唤醒而挂起。
    ///
    /// Purpose: verify that a delay which becomes due between the current-time
    /// check and waker registration still resolves to `Ready` instead of hanging.
    ///
    /// Method: use a custom waker whose first `clone` blocks; poll `sleep(100ms)`
    /// on another thread until it is stuck between reading `now` and registering
    /// the waker, advance the clock to 100ms on the main thread, then release it.
    ///
    /// Criteria: poll must return `Ready(())`; a `Pending` result exposes the
    /// check-then-register race and leaves the task un-woken.
    #[test]
    fn delay_is_ready_when_clock_advances_before_registration_() {
        let clock = ManualClock::new();
        let state = Arc::new(BlockingCloneWaker_ {
            clone_entered_: AtomicBool::new(false),
            release_: AtomicBool::new(false),
            clone_count_: AtomicUsize::new(0),
            wakes_: AtomicUsize::new(0),
        });
        let waker = blocking_clone_waker_(&state);
        let clock_in_thread = clock.clone();
        let (poll_tx, poll_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut delay = pin!(clock_in_thread.sleep(Duration::from_millis(100)));
            let mut cx = Context::from_waker(&waker);
            let ready = delay.as_mut().poll(&mut cx).is_ready();
            let _ = poll_tx.send(ready);
        });

        let wait_until = Instant::now() + Duration::from_secs(5);
        while !state.clone_entered_.load(Ordering::SeqCst) {
            assert!(Instant::now() < wait_until, "poll 未进入预期的竞态窗口");
            thread::yield_now();
        }

        // 此时 poll 线程已读过 now=0、尚未登记 waker：把时钟推到 deadline。
        clock.advance_by(Duration::from_millis(100));
        state.release_.store(true, Ordering::SeqCst);

        let ready = poll_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("poll 应当返回");
        handle.join().expect("poll 线程不应 panic");
        assert!(
            ready,
            "已到期的 delay 返回了 Pending，check-then-register 竞态仍存在"
        );
        assert_eq!(
            state.wakes_.load(Ordering::SeqCst),
            0,
            "poll 返回 Ready 不需要额外唤醒"
        );
    }

    /// 第一次 `clone` 会阻塞的 waker 状态（仅用于竞态回归测试）。
    struct BlockingCloneWaker_ {
        /// 是否已经进入第一次 `clone`。
        clone_entered_: AtomicBool,
        /// 放行第一次 `clone` 的开关。
        release_: AtomicBool,
        /// `clone` 调用计数（只卡第一次）。
        clone_count_: AtomicUsize,
        /// `wake` 调用计数。
        wakes_: AtomicUsize,
    }

    /// 上述自定义 waker 的虚表。
    static RACE_WAKER_VTABLE_: RawWakerVTable =
        RawWakerVTable::new(race_clone_, race_wake_, race_wake_by_ref_, race_drop_);

    /// 克隆 waker：第一次调用时用自旋等待测试主线程放行。
    ///
    /// # Safety
    ///
    /// `data` 必须是 [`blocking_clone_waker_`] 用 `Arc::into_raw` 交出的有效指针。
    unsafe fn race_clone_(data: *const ()) -> RawWaker {
        let state = data as *const BlockingCloneWaker_;
        unsafe { Arc::increment_strong_count(state) };
        let state = unsafe { &*state };
        if state.clone_count_.fetch_add(1, Ordering::SeqCst) == 0 {
            state.clone_entered_.store(true, Ordering::SeqCst);
            while !state.release_.load(Ordering::SeqCst) {
                core::hint::spin_loop();
            }
        }
        RawWaker::new(data, &RACE_WAKER_VTABLE_)
    }

    /// 消费一次 waker 并计数。
    ///
    /// # Safety
    ///
    /// `data` 必须是 [`blocking_clone_waker_`] 交出的有效指针，且本次调用取得一份所有权。
    unsafe fn race_wake_(data: *const ()) {
        let state = unsafe { Arc::from_raw(data as *const BlockingCloneWaker_) };
        state.wakes_.fetch_add(1, Ordering::SeqCst);
    }

    /// 借用地唤醒并计数。
    ///
    /// # Safety
    ///
    /// `data` 必须指向仍然存活的 waker 状态。
    unsafe fn race_wake_by_ref_(data: *const ()) {
        let state = unsafe { &*(data as *const BlockingCloneWaker_) };
        state.wakes_.fetch_add(1, Ordering::SeqCst);
    }

    /// 释放一份 waker 所有权。
    ///
    /// # Safety
    ///
    /// `data` 必须是 [`blocking_clone_waker_`] 交出的有效指针，且本次调用持有相应的
    /// `Arc` 强引用计数。
    unsafe fn race_drop_(data: *const ()) {
        unsafe { Arc::decrement_strong_count(data as *const BlockingCloneWaker_) };
    }

    /// 用给定的状态构造会阻塞第一次 `clone` 的 waker。
    fn blocking_clone_waker_(state: &Arc<BlockingCloneWaker_>) -> Waker {
        let data = Arc::into_raw(Arc::clone(state)) as *const ();
        let raw = RawWaker::new(data, &RACE_WAKER_VTABLE_);
        // SAFETY：`data` 来自 `Arc::into_raw`，虚表与状态类型一致；waker 被 drop 时
        // 通过 `race_drop_` 归还这份强引用。
        unsafe { Waker::from_raw(raw) }
    }
}
