use std::any::Any;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

/// 运行一次 `scenario`，给出它的结果。它 panic 时，以注明了 `when` 的说明再次 panic：`when` 说明这是哪一次运行。
pub fn labelled<T>(when: &str, scenario: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(scenario)) {
        Ok(result) => result,
        Err(payload) => match reason(payload.as_ref()) {
            Some(reason) => panic!("{when}失败：{reason}"),
            None => resume_unwind(payload),
        },
    }
}

/// 以 `seeds` 中的每个种子各运行一次 `scenario`。
///
/// 某一次运行 panic 时停止，并以注明了种子的说明再次 panic，凭该种子可以单独重现该次运行。
pub fn sweep(seeds: impl IntoIterator<Item = u64>, scenario: impl Fn(u64)) {
    for seed in seeds {
        labelled(&format!("种子 {seed} 下"), || scenario(seed));
    }
}

/// panic 时给出的说明。说明不是文字时为 `None`。
fn reason(payload: &(dyn Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::panic::panic_any;

    use super::*;

    #[test]
    fn every_seed_is_run_once_in_order() {
        let seen = RefCell::new(Vec::new());

        sweep(3..7, |seed| seen.borrow_mut().push(seed));

        assert_eq!(seen.into_inner(), [3, 4, 5, 6]);
    }

    #[test]
    #[should_panic(expected = "种子 5 下失败：第 5 次不一致")]
    fn a_failing_run_is_reported_with_its_seed() {
        sweep(0..10, |seed| assert!(seed != 5, "第 {seed} 次不一致"));
    }

    #[test]
    #[should_panic(expected = "种子 2 下失败：固定的说明")]
    fn a_failure_with_a_fixed_message_is_reported_with_its_seed() {
        sweep(0..10, |seed| {
            if seed == 2 {
                panic!("固定的说明");
            }
        });
    }

    #[test]
    #[should_panic(expected = "链路最窄时失败：没有送达")]
    fn a_failing_run_is_reported_with_its_label() {
        labelled("链路最窄时", || panic!("没有送达"));
    }

    #[test]
    fn a_run_that_does_not_fail_gives_its_result() {
        assert_eq!(labelled("任意一次", || 7), 7);
    }

    #[test]
    fn the_sweep_stops_at_the_first_failure() {
        let seen = RefCell::new(Vec::new());

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            sweep(0..10, |seed| {
                seen.borrow_mut().push(seed);
                assert!(seed < 2);
            });
        }));

        assert!(outcome.is_err());
        assert_eq!(seen.into_inner(), [0, 1, 2]);
    }

    #[test]
    fn a_failure_that_carries_no_text_is_passed_on_unchanged() {
        let outcome = catch_unwind(|| sweep(0..3, |_| panic_any(42_u8)));

        let payload = outcome.expect_err("该次运行应当失败");
        assert_eq!(payload.downcast_ref::<u8>(), Some(&42));
    }
}
