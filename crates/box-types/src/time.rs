use core::ops::{Add, Sub};
use core::time::Duration;

/// 单调时刻，以距某一固定起点的时长表示。
///
/// 起点由运行环境决定，时刻只在同一次运行内可比较。状态机不读取时钟，时刻一律由调用方传入。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(Duration);

impl Instant {
    pub const ORIGIN: Instant = Instant(Duration::ZERO);

    pub const fn from_origin(elapsed: Duration) -> Self {
        Instant(elapsed)
    }

    pub const fn since_origin(self) -> Duration {
        self.0
    }

    pub fn checked_add(self, duration: Duration) -> Option<Instant> {
        self.0.checked_add(duration).map(Instant)
    }

    /// `earlier` 晚于 `self` 时返回零。
    pub fn saturating_duration_since(self, earlier: Instant) -> Duration {
        self.0.saturating_sub(earlier.0)
    }
}

impl Add<Duration> for Instant {
    type Output = Instant;

    fn add(self, duration: Duration) -> Instant {
        Instant(self.0 + duration)
    }
}

impl Sub<Instant> for Instant {
    type Output = Duration;

    /// 等同于 [`Instant::saturating_duration_since`]。
    fn sub(self, earlier: Instant) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_follows_elapsed_time() {
        let early = Instant::from_origin(Duration::from_millis(5));
        let late = early + Duration::from_millis(1);
        assert!(early < late);
        assert_eq!(late.since_origin(), Duration::from_millis(6));
    }

    #[test]
    fn subtraction_saturates_at_zero() {
        let early = Instant::from_origin(Duration::from_secs(1));
        let late = Instant::from_origin(Duration::from_secs(3));
        assert_eq!(late - early, Duration::from_secs(2));
        assert_eq!(early - late, Duration::ZERO);
    }

    #[test]
    fn checked_add_reports_overflow() {
        let end = Instant::from_origin(Duration::MAX);
        assert_eq!(end.checked_add(Duration::from_nanos(1)), None);
        assert_eq!(
            Instant::ORIGIN.checked_add(Duration::from_secs(1)),
            Some(Instant::from_origin(Duration::from_secs(1)))
        );
    }
}
