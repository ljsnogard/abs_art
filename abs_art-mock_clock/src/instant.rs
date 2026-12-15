//! 手动时钟的时刻类型：把内部纳秒刻度映射到具体类型（可扩展）。

use core::{
    ops::{Add, Sub},
    time::Duration,
};

/// 手动时钟的时刻类型。
///
/// 这是本 crate 的**扩展点**之一：内置实现是 [`NanosInstant`] 与兼容用的
/// [`MillisInstant`]；第三方时刻类型
/// （例如 `embedded-timers` 的 `Instant64<FREQ>`）只要满足这里的三条要求，就可以
/// 让手动时钟跑在自己的时刻类型上。
///
/// # 约束来自哪里
///
/// 前四条与 [`abs_art::TrClock::Instant`] 的结构约束一致（`Copy + Ord + Add + Sub`），
/// 因为装饰器会把本类型直接当成 `TrClock::Instant` 报出去；`from_millis` / `as_millis`
/// 是毫秒换算接口。
///
/// `from_nanos` / `as_nanos` 用于手动时钟内部的纳秒刻度：默认实现退化为毫秒，因此
/// 既有的第三方实现无需修改；希望保留亚毫秒精度时覆盖它们即可（内置
/// [`NanosInstant`] 已经覆盖）。
///
/// # Examples
///
/// ```
/// use core::time::Duration;
/// use abs_art_mock_clock::{MillisInstant, MockInstant};
///
/// let a = MillisInstant::from_millis(1_000);
/// let b = a + Duration::from_millis(500);
/// assert_eq!(b - a, Duration::from_millis(500));
/// assert_eq!(b.as_millis(), 1_500);
/// ```
pub trait MockInstant
where
    Self: 'static + Copy + Ord + Add<Duration, Output = Self> + Sub<Self, Output = Duration>,
{
    /// 从毫秒刻度构造时刻。
    fn from_millis(millis: u64) -> Self;

    /// 折算成毫秒刻度。
    fn as_millis(self) -> u64;

    /// 从纳秒刻度构造时刻。
    ///
    /// 默认实现退化为毫秒（向下取整），以兼容只实现毫秒方法的旧类型。
    fn from_nanos(nanos: u128) -> Self {
        Self::from_millis((nanos / 1_000_000).min(u64::MAX as u128) as u64)
    }

    /// 折算成纳秒刻度。
    ///
    /// 默认实现按毫秒展开，以兼容只实现毫秒方法的旧类型。
    fn as_nanos(self) -> u128 {
        u128::from(self.as_millis()) * 1_000_000
    }
}

/// 内置毫秒时刻类型：毫秒计数器。
///
/// 保留它用于显式选择毫秒语义；小于 1ms 的推进会被截断到 0ms。默认时刻类型是
/// 保留纳秒精度的 [`NanosInstant`]。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MillisInstant(u64);

impl MillisInstant {
    /// 零时刻。
    pub const ZERO: Self = Self(0);

    /// 从毫秒数构造。
    #[must_use]
    pub const fn new(millis: u64) -> Self {
        Self(millis)
    }

    /// 取毫秒数。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl Add<Duration> for MillisInstant {
    type Output = Self;

    fn add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(duration.as_millis() as u64))
    }
}

impl Sub<Self> for MillisInstant {
    type Output = Duration;

    /// 饱和相减：`earlier - later` 得 `Duration::ZERO`，不 panic。
    fn sub(self, other: Self) -> Duration {
        Duration::from_millis(self.0.saturating_sub(other.0))
    }
}

impl MockInstant for MillisInstant {
    fn from_millis(millis: u64) -> Self {
        Self(millis)
    }

    fn as_millis(self) -> u64 {
        self.0
    }
}

/// 内置高精度时刻类型：纳秒计数器。
///
/// 内部以 `u128` 纳秒存储，覆盖 `Duration::as_nanos()` 的完整范围；加法与减法都采用
/// 饱和语义，不 panic。它是 [`ManualClock`](crate::ManualClock) 的默认时刻类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NanosInstant(u128);

impl NanosInstant {
    /// 零时刻。
    pub const ZERO: Self = Self(0);

    /// 从纳秒数构造。
    #[must_use]
    pub const fn new(nanos: u128) -> Self {
        Self(nanos)
    }

    /// 取纳秒数。
    #[must_use]
    pub const fn get(self) -> u128 {
        self.0
    }
}

impl Add<Duration> for NanosInstant {
    type Output = Self;

    fn add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(duration.as_nanos()))
    }
}

impl Sub<Self> for NanosInstant {
    type Output = Duration;

    /// 饱和相减：`earlier - later` 得 `Duration::ZERO`，不 panic。
    fn sub(self, other: Self) -> Duration {
        let nanos = self.0.saturating_sub(other.0);
        let secs = nanos / 1_000_000_000;
        if secs > u128::from(u64::MAX) {
            return Duration::MAX;
        }
        Duration::new(secs as u64, (nanos % 1_000_000_000) as u32)
    }
}

impl MockInstant for NanosInstant {
    fn from_millis(millis: u64) -> Self {
        Self(u128::from(millis).saturating_mul(1_000_000))
    }

    fn as_millis(self) -> u64 {
        (self.0 / 1_000_000).min(u128::from(u64::MAX)) as u64
    }

    fn from_nanos(nanos: u128) -> Self {
        Self(nanos)
    }

    fn as_nanos(self) -> u128 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    //! [`MillisInstant`] 的加减与刻度换算。

    use core::time::Duration;

    use super::{MillisInstant, MockInstant, NanosInstant};

    /// 目的：验证时刻加减与毫秒换算是自洽的。
    ///
    /// 手段：用 `from_millis` / `Add<Duration>` / `Sub<Self>` / `as_millis` 走一遍。
    ///
    /// 判断：加法后毫秒数为两者之和，减法取回原 `Duration`。
    #[test]
    fn arithmetic_round_trips() {
        let start = MillisInstant::from_millis(1_000);
        let later = start + Duration::from_millis(250);
        assert_eq!(later.as_millis(), 1_250);
        assert_eq!(later - start, Duration::from_millis(250));
    }

    /// 目的：验证「早减晚」饱和到 0 而不是 panic 或回绕。
    ///
    /// 手段：用较小时刻减去较大时刻。
    ///
    /// 判断：结果为 `Duration::ZERO`。
    #[test]
    fn subtraction_saturates() {
        let early = MillisInstant::new(10);
        let late = MillisInstant::new(99);
        assert_eq!(early - late, Duration::ZERO);
    }

    /// 目的：验证亚毫秒推进被截断（本类型的既定精度）。
    ///
    /// 手段：推进 999µs。
    ///
    /// 判断：毫秒数不变。
    #[test]
    fn sub_millisecond_advance_truncates() {
        let start = MillisInstant::ZERO;
        let later = start + Duration::from_micros(999);
        assert_eq!(later.as_millis(), 0);
    }

    /// 目的：验证 `NanosInstant` 保留亚毫秒精度，并能精确换算纳秒刻度。
    ///
    /// 手段：用 `NanosInstant::from_nanos` 构造 500µs，再做加法、减法与毫秒换算。
    ///
    /// 判断：纳秒数恰为 500_000，毫秒换算为 0，减去零点得到 500µs。
    ///
    /// Purpose: verify `NanosInstant` preserves sub-millisecond precision and
    /// nanosecond conversion.
    ///
    /// Method: construct 500µs via `NanosInstant::from_nanos`, then exercise
    /// addition, subtraction, and conversion to milliseconds.
    ///
    /// Criteria: nanosecond value is exactly 500_000, millisecond conversion is
    /// 0, and subtracting the zero instant yields 500µs.
    #[test]
    fn nanos_instant_preserves_sub_millisecond_precision_() {
        let instant = NanosInstant::from_nanos(500_000);
        assert_eq!(instant.get(), 500_000);
        assert_eq!(instant.as_millis(), 0);
        assert_eq!(instant.as_nanos(), 500_000);
        assert_eq!(instant - NanosInstant::ZERO, Duration::from_micros(500));
        assert_eq!(
            instant + Duration::from_micros(250),
            NanosInstant::new(750_000)
        );
    }
}
