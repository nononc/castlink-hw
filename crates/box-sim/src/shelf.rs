//! 内存中的存放处。

use std::convert::Infallible;

use box_types::{Boundary, Input, InputOf, Instant, Machine, Nothing, OutputOf};

/// 内存中的存放处，在仿真中替代存储：上方是一道只有要求的边界，每一项要求是一份交来保存的内容；
/// 下方不需要任何边界。只保留最近交来的一份。
pub struct Shelf<B: Boundary> {
    kept: Option<B::Request>,
}

impl<B: Boundary> Shelf<B> {
    pub fn new() -> Self {
        Shelf { kept: None }
    }

    /// 最近交来的一份内容。尚未交来过时为 `None`。
    pub fn kept(&self) -> Option<&B::Request> {
        self.kept.as_ref()
    }
}

impl<B: Boundary> Default for Shelf<B> {
    fn default() -> Self {
        Shelf::new()
    }
}

impl<B> Machine for Shelf<B>
where
    B: Boundary<Notice = Infallible, Lane = Infallible>,
{
    type Down = Nothing;
    type Up = B;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        if let Input::Above(content) = input {
            self.kept = Some(content);
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use box_types::Strict;

    use super::*;

    /// 交来保存的内容是一个数。
    enum Numbers {}

    impl Boundary for Numbers {
        type Request = u32;
        type Notice = Infallible;
        type Lane = Infallible;
    }

    #[test]
    fn the_shelf_keeps_the_latest_content_handed_to_it() {
        let mut shelf = Strict::new(Shelf::<Numbers>::new());
        assert!(shelf.poll_output(Instant::ORIGIN).is_none());
        assert_eq!(shelf.inner().kept(), None);

        for content in [7, 9] {
            shelf.handle(Instant::ORIGIN, Input::Above(content));
            assert!(shelf.poll_output(Instant::ORIGIN).is_none());
            assert_eq!(shelf.inner().kept(), Some(&content));
        }
    }
}
