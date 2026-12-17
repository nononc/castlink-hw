/// SplitMix64 伪随机数发生器。输出序列只取决于种子，与目标平台的字长和字节序无关。
///
/// 仿真自身的随机量取自它；其他 crate 的用例需要可重现的随机输入时也使用它。
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// 返回 `0..bound` 内的值。`bound` 为零时返回零。
    pub fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            0
        } else {
            self.next_u64() % bound
        }
    }

    /// 返回 `len` 个随机字节。
    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u64().to_le_bytes()[0]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_matches_the_reference_values() {
        let mut zero = Rng::new(0);
        assert_eq!(zero.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(zero.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(zero.next_u64(), 0x06C4_5D18_8009_454F);

        let mut seeded = Rng::new(1_234_567);
        assert_eq!(seeded.next_u64(), 0x599E_D017_FB08_FC85);
        assert_eq!(seeded.next_u64(), 0x2C73_F084_5854_0FA5);
    }

    #[test]
    fn bounded_values_stay_below_the_bound() {
        let mut rng = Rng::new(7);
        for bound in [1u64, 2, 3, 10, 1460] {
            for _ in 0..200 {
                assert!(rng.below(bound) < bound);
            }
        }
        assert_eq!(rng.below(0), 0);
    }

    #[test]
    fn random_bytes_have_the_requested_length_and_depend_on_the_seed() {
        assert_eq!(Rng::new(3).bytes(0), Vec::<u8>::new());
        assert_eq!(Rng::new(3).bytes(64).len(), 64);
        assert_eq!(Rng::new(3).bytes(64), Rng::new(3).bytes(64));
        assert_ne!(Rng::new(3).bytes(64), Rng::new(4).bytes(64));
    }
}
