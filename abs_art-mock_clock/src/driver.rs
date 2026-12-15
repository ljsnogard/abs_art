//! 统一驱动：把测试主体包一层「Pending 时先 tick 执行器；执行器没活才推进时钟；再自唤醒」。

use alloc::boxed::Box;
use core::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use crate::clock::ManualClockApi;

/// 连续「既没跑到任务、也没推进时钟」的轮数上限；超过即判定为真死锁。
const STALL_LIMIT_: u32 = 64;

/// 一轮观测信息：主体 `Pending` 后、策略决定是否推进时钟之前的值。
#[derive(Clone, Copy, Debug)]
pub struct RoundInfo {
    /// 本轮后端 tick 是否报告「执行器还有活」。
    pub ran: bool,
    /// 截至本轮连续「没活」的轮数。
    pub idle_streak: u32,
    /// 时钟是否处于冻结状态。
    pub frozen: bool,
}

/// 策略对本轮是否推进时钟的决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundAction {
    /// 不推进时钟，继续自唤醒下一轮。
    Wait,
    /// 尝试推进到下一个到期时刻。
    Advance,
}

/// 停滞观测信息：本轮既没跑到任务、也没推进时钟。
#[derive(Clone, Copy, Debug)]
pub struct StallInfo {
    /// 连续停滞轮数（已经包含本轮）。
    pub stalled: u32,
    /// 连续「没活」的轮数。
    pub idle_streak: u32,
    /// 时钟是否处于冻结状态。
    pub frozen: bool,
}

/// 停滞时的处理动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallAction {
    /// 继续自唤醒，下一轮再试。
    Continue,
    /// 停止自唤醒，返回 `Pending`，等待主体或外部事件唤醒。
    Park,
    /// panic（默认策略在停滞上限后采用）。
    Panic,
}

/// 驱动策略：选择何时推进虚拟时间、以及一直停滞时怎么处理。
///
/// 默认策略是 [`TwoIdleRounds`]：连续两轮没活且时钟未冻结才推进，停滞 64 轮后
/// panic。用户可以实现本 trait 传入自定义类型，也可以直接把闭包
/// `FnMut(&RoundInfo) -> RoundAction` 交给 [`Supervisor::with_policy`]（只决定推进
/// 时机，停滞处理使用默认的 64 轮后 panic）。
///
/// # 保证边界
///
/// 策略看到的 `ran` 与 `idle_streak` 只来自后端 tick 钩子的回答，不是执行器严格
/// 静止的证明。本 trait 允许调用方选择更保守或更激进的推进方式，但不会改变这一
/// 事实。
pub trait SupervisorPolicy {
    /// 主体 `Pending` 且 tick 已执行后调用，决定本轮是否尝试推进时钟。
    fn decide(&mut self, round: &RoundInfo) -> RoundAction;

    /// 本轮既没跑到任务、也没推进时钟时调用。
    ///
    /// 默认实现在连续停滞达到 64 轮时返回 [`StallAction::Panic`]，否则
    /// [`StallAction::Continue`]；需要“挂起等待外部事件”时可覆盖为
    /// [`StallAction::Park`]。
    fn on_stall(&mut self, stall: &StallInfo) -> StallAction {
        if stall.stalled >= STALL_LIMIT_ {
            StallAction::Panic
        } else {
            StallAction::Continue
        }
    }
}

impl<F> SupervisorPolicy for F
where
    F: FnMut(&RoundInfo) -> RoundAction,
{
    fn decide(&mut self, round: &RoundInfo) -> RoundAction {
        self(round)
    }
}

/// 默认驱动策略：连续 `idle_rounds` 轮没活才推进，停滞达到上限时按
/// `stall_action` 处理。
///
/// 默认值是 `idle_rounds = 2`、`stall_limit = 64`、`stall_action = Panic`，与早先
/// 写死在 [`Supervisor`] 里的行为一致。
#[derive(Clone, Copy, Debug)]
pub struct TwoIdleRounds {
    idle_rounds_: u32,
    stall_limit_: u32,
    stall_action_: StallAction,
}

impl TwoIdleRounds {
    /// 造默认策略：连续 2 轮没活推进，停滞 64 轮后 panic。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            idle_rounds_: 2,
            stall_limit_: STALL_LIMIT_,
            stall_action_: StallAction::Panic,
        }
    }

    /// 设置需要连续多少轮「没活」才推进。
    #[must_use]
    pub const fn with_idle_rounds(mut self, idle_rounds: u32) -> Self {
        self.idle_rounds_ = idle_rounds;
        self
    }

    /// 设置停滞轮数上限。
    #[must_use]
    pub const fn with_stall_limit(mut self, stall_limit: u32) -> Self {
        self.stall_limit_ = stall_limit;
        self
    }

    /// 设置达到停滞上限后的动作。
    #[must_use]
    pub const fn with_stall_action(mut self, stall_action: StallAction) -> Self {
        self.stall_action_ = stall_action;
        self
    }
}

impl Default for TwoIdleRounds {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorPolicy for TwoIdleRounds {
    fn decide(&mut self, round: &RoundInfo) -> RoundAction {
        if !round.ran && !round.frozen && round.idle_streak >= self.idle_rounds_ {
            RoundAction::Advance
        } else {
            RoundAction::Wait
        }
    }

    fn on_stall(&mut self, stall: &StallInfo) -> StallAction {
        if stall.stalled >= self.stall_limit_ {
            self.stall_action_
        } else {
            StallAction::Continue
        }
    }
}

/// 「执行器没活才推进」的驱动适配器。
///
/// 把它交给后端的阻塞驱动入口（`block_on`）即可：
///
/// ```text
/// // smol（本地队列有同步 tick）
/// smol::block_on(Supervisor::new(body, clock.clone(), || executor.try_tick()))
/// // compio（`Runtime::run` 返回「队列里还有任务吗」）
/// runtime.block_on(Supervisor::new(body, clock.clone(), || runtime.run()))
/// // tokio（`LocalSet::tick` 是 crate 私有的；由本后端的「唤醒登记」折算出同义信号）
/// handle.block_on(local.run_until(Supervisor::new(body, clock.clone(), || woke.take())))
/// ```
///
/// # 它做什么
///
/// 每次被 poll：先驱动主体；主体 `Pending` 时依次
///
/// 1. 调 `tick`（后端的执行器钩子：**执行器这一轮还有活吗**）；
/// 2. **连续两轮都没有活、且时钟未冻结**时，才推进到下一个到期时刻（唤醒到期任务）；
/// 3. 自唤醒，请求外层驱动循环立刻再进一次。
///
/// 第 1、2 步的 `ran` 判据不可省：执行器还有就绪任务时推进，等于把本该由任务链一步
/// 一步走完的事件顺序，压缩进「一个定时器周期」的虚拟时间里——凡是拿 `now` 做
/// 判据的逻辑（空闲超时、保活、退避）都会在握手 / 事件链走完之前误触发。
///
/// **为什么是「连续两轮」而不是「一轮」**：唤醒是链式的，后端一次 tick 跑完当前
/// 就绪任务后队列可能正好为空，而它刚刚唤醒的下一环还没被驱动。要求连续两轮都报
/// 「没活」，才能把「链条真的走完了」与「链条正卡在两环之间」区分开。这样一来，
/// 后端只需要回答「有没有活」，不必回答「唤醒链是否已经走完」——后者在 tokio /
/// compio 的公开 API 上都拿不到。
///
/// # 策略与停滞处理
///
/// 上述“连续两轮”只是默认策略 [`TwoIdleRounds`]。需要不同启发式或不同停滞处理
/// （例如长时间等外部事件时 [`StallAction::Park`]）时，用
/// [`Supervisor::with_policy`] 传入自定义策略类型，或传闭包决定推进时机；默认策略
/// 仍在连续停滞 64 轮后 panic，把「忘了推进时钟 / 时钟被冻结却没人推」这类静默挂起
/// 变成响亮失败。
///
/// 注意：`tick` 的回答只是后端可提供的近似信号（Tokio 只能靠唤醒登记折算），
/// `Supervisor` 的自动推进是实用启发式，不保证任意复杂任务链下的严格确定性调度。
pub struct Supervisor<F, C: ManualClockApi, T: FnMut() -> bool, P: SupervisorPolicy = TwoIdleRounds>
{
    /// 测试主体。
    body_: Box<F, C::Alloc>,
    /// 手动时钟。
    clock_: C,
    /// 后端的执行器 tick 钩子（返回「本轮有没有跑到任务」）。
    tick_: Box<T, C::Alloc>,
    /// 推进与停滞策略。
    policy_: Box<P, C::Alloc>,
    /// 连续停滞轮数。
    stalled_: u32,
    /// 连续「执行器没活」的轮数。
    idle_streak_: u32,
}

impl<F, C: ManualClockApi, T: FnMut() -> bool> Supervisor<F, C, T, TwoIdleRounds> {
    /// 用主体、时钟与 tick 钩子构造默认策略的驱动适配器。
    ///
    /// 默认策略为 [`TwoIdleRounds::new`]：连续两轮没活且未冻结才推进，停滞 64 轮后
    /// panic。
    pub fn new(body: F, clock: C, tick: T) -> Self {
        Self::with_policy(body, clock, tick, TwoIdleRounds::new())
    }

    /// 用闭包决定推进时机，停滞处理使用默认的 64 轮后 panic。
    ///
    /// 这是给一次性闭包用的便捷入口，避免闭包参数类型在 [`Supervisor::with_policy`]
    /// 的泛型边界处难以推断。
    pub fn with_policy_fn<D>(body: F, clock: C, tick: T, decide: D) -> Supervisor<F, C, T, D>
    where
        D: FnMut(&RoundInfo) -> RoundAction,
    {
        Supervisor::with_policy(body, clock, tick, decide)
    }
}

impl<F, C: ManualClockApi, T: FnMut() -> bool, P: SupervisorPolicy> Supervisor<F, C, T, P> {
    /// 用主体、时钟、tick 钩子与自定义策略构造驱动适配器。
    pub fn with_policy(body: F, clock: C, tick: T, policy: P) -> Self {
        let alloc = clock.allocator().clone();
        Self {
            body_: Box::new_in(body, alloc.clone()),
            clock_: clock,
            tick_: Box::new_in(tick, alloc.clone()),
            policy_: Box::new_in(policy, alloc),
            stalled_: 0,
            idle_streak_: 0,
        }
    }

    /// 本驱动使用的手动时钟。
    pub fn clock(&self) -> &C {
        &self.clock_
    }
}

impl<F: Future, C: ManualClockApi, T: FnMut() -> bool, P: SupervisorPolicy> Future
    for Supervisor<F, C, T, P>
{
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // 所有字段都是 `Unpin`（`Box<_, _>` 恒为 `Unpin`，时钟 trait 要求 `Unpin`），
        // 因此 `Supervisor` 自动 `Unpin`。
        let this = self.get_mut();

        // SAFETY：`body_` 是 `Box` 的堆分配，移动 `Supervisor` 不会移动堆上的 future；
        // 本类型没有暴露把 future 移出盒子的接口，也没有在 poll 间替换该盒子，因此堆上
        // 地址在 pin 期间保持稳定。这里只交出按 `&mut` 借用的 pinned 视图，不移动它。
        let body = unsafe { Pin::new_unchecked(&mut *this.body_) };
        if let Poll::Ready(value) = body.poll(cx) {
            return Poll::Ready(value);
        }

        // 「执行器还有活吗」由后端钩子回答。**有活就不推进**：此刻该做的是把执行器
        // 继续跑下去，而不是把虚拟时间往前拨一个定时器周期。
        let ran = (this.tick_)();
        if ran {
            this.idle_streak_ = 0;
        } else {
            this.idle_streak_ = this.idle_streak_.saturating_add(1);
        }
        // 何时推进由策略决定；默认的「连续两轮没活」只是一份 TwoIdleRounds 实现。
        // 时钟冻结是 ManualClockApi 的制度性约定，任何策略都不能绕过它自动推进。
        let round = RoundInfo {
            ran,
            idle_streak: this.idle_streak_,
            frozen: this.clock_.is_frozen(),
        };
        let advanced = match this.policy_.decide(&round) {
            RoundAction::Advance if !round.frozen => {
                let did = this.clock_.try_advance_to_next();
                if did {
                    this.idle_streak_ = 0;
                }
                did
            }
            _ => false,
        };

        let mut park = false;
        if ran || advanced {
            this.stalled_ = 0;
        } else {
            this.stalled_ = this.stalled_.saturating_add(1);
            let stall = StallInfo {
                stalled: this.stalled_,
                idle_streak: this.idle_streak_,
                frozen: round.frozen,
            };
            match this.policy_.on_stall(&stall) {
                StallAction::Continue => {}
                StallAction::Park => park = true,
                StallAction::Panic => panic!(
                    "手动时钟驱动停滞：既没有就绪任务、也没有可推进的定时器。\
                     常见原因：忘了 advance、时钟被 set_paused(true) 冻结、或主体真的在等一个\
                     永远不会到来的事件。"
                ),
            }
        }

        if !park {
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    //! [`Supervisor`] 的推进与死锁判定。

    use alloc::{
        string::{String, ToString},
        task::Wake,
    };
    use core::{
        future::{Future, pending},
        pin::{Pin, pin},
        task::{Context, Poll, Waker},
        time::Duration,
    };
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use abs_art::{TrClock, TrDelay};

    use super::{RoundAction, StallAction, Supervisor, TwoIdleRounds};
    use crate::{
        clock::{ManualClock, ManualClockApi},
        decorator::ManualTime,
        instant::MockInstant,
        support_::{CountingAlloc_, FakeRt_},
    };

    /// 非零大小、永不就绪的测试主体，用来确认 `Supervisor` 的 `Box` 真的发生分配。
    struct NonZeroFuture_ {
        value_: u64,
    }

    impl Future for NonZeroFuture_ {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            let _ = self.value_;
            Poll::Pending
        }
    }

    /// 记录 `wake` 调用次数的 waker，用来验证 `Park` 是否真的停止自唤醒。
    struct CountingWake_(Arc<AtomicUsize>);

    impl Wake for CountingWake_ {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// 目的：验证驱动会把主体推进到 delay 到期（无需任何真实运行时）。
    ///
    /// 手段：手工 poll `Supervisor`（`Waker::noop()`），主体是 `ManualTime::delay(1s)`。
    ///
    /// 判断：有限轮内 `Ready`，且时钟停在 1000ms。
    #[test]
    fn supervisor_advances_until_the_body_finishes() {
        let clock = ManualClock::new();
        let value = ManualTime::new(FakeRt_, clock.clone());
        let body_clock = clock.clone();
        let mut supervisor = pin!(Supervisor::new(
            async move {
                value.delay(Duration::from_millis(1_000)).await;
                body_clock.now().as_millis()
            },
            clock.clone(),
            || false,
        ));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        let mut out = None;
        for _ in 0..64 {
            if let Poll::Ready(value) = supervisor.as_mut().poll(&mut cx) {
                out = Some(value);
                break;
            }
        }

        assert_eq!(out, Some(1_000));
        assert_eq!(clock.now().as_millis(), 1_000);
    }

    /// 目的：验证测试主体可以自己 `advance(..).await` 推动时间（tokio 风格用法）。
    ///
    /// 手段：主体先 `advance(60s).await`，再 `delay(60s).await`，随后读时刻；
    /// 驱动负责把后面那 60 秒补上。
    ///
    /// 判断：取回 120_000ms。
    #[test]
    fn body_can_advance_the_clock_itself() {
        use abs_art::TrMockClock;

        let clock = ManualClock::new();
        let value = ManualTime::new(FakeRt_, clock.clone());
        let body_clock = clock.clone();
        let mut supervisor = pin!(Supervisor::new(
            async move {
                value.advance(Duration::from_secs(60)).await;
                value.delay(Duration::from_secs(60)).await;
                body_clock.now().as_millis()
            },
            clock.clone(),
            || false,
        ));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        let mut out = None;
        for _ in 0..128 {
            if let Poll::Ready(value) = supervisor.as_mut().poll(&mut cx) {
                out = Some(value);
                break;
            }
        }

        assert_eq!(out, Some(120_000));
    }

    /// 目的：验证「没有定时器可推进」时驱动会响亮 panic，而不是静默挂起。
    ///
    /// 手段：主体是 `pending()`，连续 poll 超过停滞上限。
    ///
    /// 判断：发生 panic 且消息含「停滞」。
    #[test]
    fn supervisor_panics_on_real_deadlock() {
        let clock = ManualClock::new();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut supervisor = pin!(Supervisor::new(pending::<()>(), clock.clone(), || false));
            let waker = Waker::noop();
            let mut cx = Context::from_waker(waker);
            for _ in 0..200 {
                let _ = supervisor.as_mut().poll(&mut cx);
            }
        }));
        let payload = outcome.expect_err("应当 panic");
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
            .unwrap_or_default();
        assert!(message.contains("停滞"), "实际消息：{message}");
    }

    /// 目的：验证时钟被冻结时驱动**不**自动推进（冻结即「只有显式 `advance` 才动」）。
    ///
    /// 手段：`set_paused(true)` 后驱动一个等 1s 的主体。
    ///
    /// 判断：发生停滞 panic。
    #[test]
    fn paused_clock_is_not_advanced_by_the_driver() {
        let clock = ManualClock::new();
        clock.set_frozen(true);
        let value = ManualTime::new(FakeRt_, clock.clone());
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut supervisor = pin!(Supervisor::new(
                async {
                    value.delay(Duration::from_millis(1_000)).await;
                },
                clock.clone(),
                || false,
            ));
            let waker = Waker::noop();
            let mut cx = Context::from_waker(waker);
            for _ in 0..200 {
                let _ = supervisor.as_mut().poll(&mut cx);
            }
        }));
        assert!(outcome.is_err(), "冻结的时钟不该被驱动推进");
    }

    /// 目的：验证 `Supervisor` 持有的主体与 tick 钩子 `Box` 都走时钟的 `A` 分配器。
    ///
    /// 手段：用计数分配器构造时钟，创建 `Supervisor` 时分别把非零大小的 future 与
    /// 捕获了状态的闭包装进 `Box`；记录并比较构造前后的分配次数。
    ///
    /// 判断：构造后分配计数至少增加 2（body 与 tick 各一次），且不经过 `Global`。
    #[test]
    fn supervisor_boxes_use_the_provided_allocator_() {
        let alloc = CountingAlloc_::new_();
        let clock = ManualClock::new_in(alloc.clone());
        let before = alloc.count_();
        let tick_capture = 0u64;
        let supervisor = Supervisor::new(NonZeroFuture_ { value_: 1 }, clock, move || {
            tick_capture == 1
        });
        assert!(
            alloc.count_() >= before + 2,
            "Supervisor 的 body 与 tick Box 应当使用传入的 A 分配"
        );
        drop(supervisor);
    }

    /// 目的：验证用户可以通过闭包选择推进启发式，而不必使用默认的连续两轮。
    ///
    /// 手段：主体是 `sleep(1s)`；用 `Supervisor::with_policy_fn` 传入恒返回
    /// `RoundAction::Advance` 的闭包，手工 poll 一次后读时钟。
    ///
    /// 判断：第一次 poll（`idle_streak == 1`）就推进了时钟到 1000ms，说明闭包策略
    /// 生效，而不是被硬编码的两轮规则覆盖。
    #[test]
    fn closure_policy_can_advance_on_first_idle_round_() {
        let clock = ManualClock::new();
        let body_clock = clock.clone();
        let mut supervisor = pin!(Supervisor::with_policy_fn(
            clock.sleep(Duration::from_millis(1_000)),
            clock.clone(),
            || false,
            |_round| RoundAction::Advance,
        ));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        assert!(supervisor.as_mut().poll(&mut cx).is_pending());
        assert_eq!(body_clock.now().as_millis(), 1_000);
    }

    /// 目的：验证停滞策略 `Park` 会停止自唤醒，把等待交给外部 waker。
    ///
    /// 手段：主体是 `pending()`，策略设为 `TwoIdleRounds`（停滞上限 1、动作 Park），
    /// 用计数 waker poll 一次。
    ///
    /// 判断：poll 返回 `Pending` 且 waker 没有被 Supervisor 自唤醒（计数为 0）。
    #[test]
    fn park_stall_policy_does_not_self_wake_() {
        let clock = ManualClock::new();
        let policy = TwoIdleRounds::new()
            .with_stall_limit(1)
            .with_stall_action(StallAction::Park);
        let wake_count = Arc::new(AtomicUsize::new(0));
        let waker = Waker::from(Arc::new(CountingWake_(Arc::clone(&wake_count))));
        let mut cx = Context::from_waker(&waker);
        let mut supervisor = pin!(Supervisor::with_policy(
            pending::<()>(),
            clock,
            || false,
            policy,
        ));

        assert!(supervisor.as_mut().poll(&mut cx).is_pending());
        assert_eq!(wake_count.load(Ordering::SeqCst), 0, "Park 应当停止自唤醒");
    }
}
