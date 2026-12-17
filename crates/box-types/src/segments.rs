use alloc::vec::Vec;

use bytes::Bytes;

/// 一次发送交出的若干段字节。各段按先后连续发出，段与段之间不需要在内存中相连。
///
/// 协议头与载荷可以各占一段，不必为发送而拼接为一块。
#[derive(Debug, Default)]
pub struct Segments {
    parts: Vec<Bytes>,
    bytes: usize,
}

impl Segments {
    pub const fn new() -> Self {
        Segments {
            parts: Vec::new(),
            bytes: 0,
        }
    }

    /// 在末尾追加一段。空的段不记入。
    pub fn push(&mut self, part: Bytes) {
        if !part.is_empty() {
            self.bytes += part.len();
            self.parts.push(part);
        }
    }

    /// 在第 `index` 段之前插入一段，用于在取得载荷之后补上位于其前的头。空的段不记入。
    ///
    /// `index` 大于 [`count`](Segments::count) 时 panic。
    pub fn insert(&mut self, index: usize, part: Bytes) {
        if !part.is_empty() {
            self.bytes += part.len();
            self.parts.insert(index, part);
        }
    }

    /// 各段的总长。
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// 段数。
    pub fn count(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    pub fn parts(&self) -> &[Bytes] {
        &self.parts
    }

    /// 丢弃最前面的 `len` 字节，用于一次只写出了一部分的情形。
    ///
    /// `len` 大于 [`bytes`](Segments::bytes) 时 panic。
    pub fn advance(&mut self, len: usize) {
        assert!(len <= self.bytes, "丢弃的长度超出各段的总长");
        self.bytes -= len;
        let mut remaining = len;
        let mut whole = 0;
        for part in &mut self.parts {
            if part.len() > remaining {
                let _ = part.split_to(remaining);
                break;
            }
            remaining -= part.len();
            whole += 1;
        }
        self.parts.drain(..whole);
    }

    /// 把最前面至多 `budget` 字节移到 `out` 的末尾，返回移走的字节数。
    /// 界线落在某一段中间时，该段被切成两段，不发生复制。
    pub fn transfer(&mut self, budget: usize, out: &mut Segments) -> usize {
        let mut moved = 0;
        let mut whole = 0;
        for part in &self.parts {
            if part.len() > budget - moved {
                break;
            }
            moved += part.len();
            whole += 1;
        }
        out.parts.extend(self.parts.drain(..whole));
        if let Some(part) = self.parts.first_mut() {
            let rest = budget - moved;
            if rest > 0 {
                out.parts.push(part.split_to(rest));
                moved += rest;
            }
        }
        self.bytes -= moved;
        out.bytes += moved;
        moved
    }

    /// 只保留最前面的 `count` 段。
    pub fn truncate(&mut self, count: usize) {
        if count < self.parts.len() {
            self.parts.truncate(count);
            self.bytes = self.parts.iter().map(Bytes::len).sum();
        }
    }

    /// 清空，保留已分配的容量。
    pub fn clear(&mut self) {
        self.parts.clear();
        self.bytes = 0;
    }
}

impl Extend<Bytes> for Segments {
    fn extend<I: IntoIterator<Item = Bytes>>(&mut self, parts: I) {
        for part in parts {
            self.push(part);
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn flatten(segments: &Segments) -> Vec<u8> {
        segments
            .parts()
            .iter()
            .flat_map(|part| part.iter().copied())
            .collect()
    }

    fn sample() -> Segments {
        let mut segments = Segments::new();
        segments.push(Bytes::from_static(b"ab"));
        segments.push(Bytes::from_static(b"cde"));
        segments.push(Bytes::from_static(b"f"));
        segments
    }

    #[test]
    fn parts_keep_their_order_and_the_total_is_tracked() {
        let segments = sample();

        assert_eq!(segments.count(), 3);
        assert_eq!(segments.bytes(), 6);
        assert_eq!(flatten(&segments), b"abcdef");
    }

    #[test]
    fn empty_parts_are_not_recorded() {
        let mut segments = Segments::new();
        segments.push(Bytes::new());
        segments.insert(0, Bytes::new());

        assert!(segments.is_empty());
        assert_eq!(segments.bytes(), 0);
    }

    #[test]
    fn a_header_can_be_placed_before_a_payload_pushed_earlier() {
        let mut segments = Segments::new();
        segments.push(Bytes::from_static(b"first"));
        let mark = segments.count();
        segments.push(Bytes::from_static(b"payload"));
        segments.insert(mark, Bytes::from_static(b"<7>"));

        assert_eq!(flatten(&segments), b"first<7>payload");
        assert_eq!(segments.bytes(), 15);
    }

    #[test]
    fn advancing_drops_whole_parts_and_trims_the_next() {
        let mut segments = sample();
        segments.advance(3);
        assert_eq!(flatten(&segments), b"def");
        assert_eq!(segments.count(), 2);
        assert_eq!(segments.bytes(), 3);

        segments.advance(2);
        assert_eq!(flatten(&segments), b"f");
        assert_eq!(segments.count(), 1);

        segments.advance(1);
        assert!(segments.is_empty());
        assert_eq!(segments.bytes(), 0);
    }

    #[test]
    fn advancing_by_nothing_changes_nothing() {
        let mut segments = sample();
        segments.advance(0);

        assert_eq!(flatten(&segments), b"abcdef");
        assert_eq!(segments.count(), 3);
    }

    #[test]
    #[should_panic(expected = "超出各段的总长")]
    fn advancing_past_the_end_is_reported() {
        sample().advance(7);
    }

    #[test]
    fn transferring_moves_whole_parts_and_cuts_the_one_on_the_boundary() {
        let mut source = sample();
        let cut_part = source.parts()[1].as_ptr();
        let mut out = Segments::new();
        out.push(Bytes::from_static(b">"));

        assert_eq!(source.transfer(4, &mut out), 4);

        assert_eq!(flatten(&out), b">abcd");
        assert_eq!(out.count(), 3);
        assert_eq!(out.bytes(), 5);
        assert_eq!(out.parts()[2].as_ptr(), cut_part);
        assert_eq!(flatten(&source), b"ef");
        assert_eq!(source.count(), 2);
        assert_eq!(source.bytes(), 2);
    }

    #[test]
    fn transferring_stops_at_a_part_boundary_without_cutting() {
        let mut source = sample();
        let mut out = Segments::new();

        assert_eq!(source.transfer(2, &mut out), 2);

        assert_eq!(flatten(&out), b"ab");
        assert_eq!(out.count(), 1);
        assert_eq!(flatten(&source), b"cdef");
        assert_eq!(source.count(), 2);
    }

    #[test]
    fn transferring_more_than_there_is_moves_everything() {
        let mut source = sample();
        let mut out = Segments::new();

        assert_eq!(source.transfer(100, &mut out), 6);

        assert!(source.is_empty());
        assert_eq!(source.bytes(), 0);
        assert_eq!(flatten(&out), b"abcdef");
        assert_eq!(source.transfer(100, &mut out), 0);
    }

    #[test]
    fn transferring_nothing_changes_nothing() {
        let mut source = sample();
        let mut out = Segments::new();

        assert_eq!(source.transfer(0, &mut out), 0);

        assert!(out.is_empty());
        assert_eq!(flatten(&source), b"abcdef");
        assert_eq!(source.count(), 3);
    }

    #[test]
    fn truncating_and_clearing_keep_the_total_in_step() {
        let mut segments = sample();
        segments.truncate(5);
        assert_eq!(segments.bytes(), 6);

        segments.truncate(1);
        assert_eq!(flatten(&segments), b"ab");
        assert_eq!(segments.bytes(), 2);

        segments.clear();
        assert!(segments.is_empty());
        assert_eq!(segments.bytes(), 0);
    }
}
