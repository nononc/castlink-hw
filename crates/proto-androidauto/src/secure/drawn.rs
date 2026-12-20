//! 握手所用的随机字节的来处。
//!
//! 握手由 rustls 进行，它经若干个全局的对象索取随机字节与密钥交换的临时密钥：这些对象没有属于某一次握手的
//! 状态。握手的每一步是一项交给运行环境的计算（见 [`super::Work`]），它自身带有一粒种子；计算进行期间，
//! 上述对象所取的随机字节由该种子生成。相同的种子与相同的输入因此得出相同的结果，与进程中的其他握手、
//! 与操作系统的随机数均无关：仿真可以重现，录下的一次运行可以重放。
//!
//! 全局的状态只在一项计算进行期间有内容，同一时刻至多有一项计算在进行：其余的在 [`with`] 处等待。
//!
//! 签名与密钥的生成另有它们规定的随机数接口：[`Rng`] 把随机字节的来源接入该接口。

use core::convert::Infallible;

use box_entropy::{Entropy, Random};
use rsa::rand_core::{TryCryptoRng, TryRng};
use spin::Mutex;

/// 正在进行的计算持有。
static BUSY: Mutex<()> = Mutex::new(());
/// 正在进行的计算的随机字节的来源。
static SOURCE: Mutex<Option<Entropy>> = Mutex::new(None);

/// 进行 `work`：其间握手所用的随机字节由 `seed` 生成。
pub(crate) fn with<T>(seed: [u8; 32], work: impl FnOnce() -> T) -> T {
    let _busy = BUSY.lock();
    *SOURCE.lock() = Some(Entropy::new(seed));
    let done = work();
    *SOURCE.lock() = None;
    done
}

/// 此刻是否处于 [`with`] 之内。
pub(crate) fn ready() -> bool {
    SOURCE.lock().is_some()
}

/// 用随机字节填满 `out`。不在 [`with`] 之内时不填写，返回 `false`。
pub(crate) fn fill(out: &mut [u8]) -> bool {
    match SOURCE.lock().as_mut() {
        Some(entropy) => {
            entropy.fill(out);
            true
        }
        None => false,
    }
}

/// 正在进行的计算的随机字节。不在 [`with`] 之内时不填写：使用之前须确认 [`ready`]。
pub(crate) struct Slot;

impl Random for Slot {
    fn fill(&mut self, out: &mut [u8]) {
        fill(out);
    }
}

/// 把随机字节的来源接入签名与密钥的生成所要求的随机数接口。
pub(crate) struct Rng<R>(pub(crate) R);

impl<R: Random> Rng<R> {
    fn word<const N: usize>(&mut self) -> [u8; N] {
        let mut word = [0; N];
        self.0.fill(&mut word);
        word
    }
}

impl<R: Random> TryRng for Rng<R> {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        Ok(u32::from_le_bytes(self.word()))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        Ok(u64::from_le_bytes(self.word()))
    }

    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Infallible> {
        self.0.fill(out);
        Ok(())
    }
}

impl<R: Random> TryCryptoRng for Rng<R> {}

/// 进行 `work`：其间没有任何计算在进行。供核对「不在计算之内」的用例使用。
#[cfg(test)]
pub(crate) fn idle<T>(work: impl FnOnce() -> T) -> T {
    let _busy = BUSY.lock();
    work()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_exist_only_within_a_computation_and_follow_its_seed() {
        idle(|| {
            let mut out = [7; 8];
            assert!(!ready() && !fill(&mut out));
            assert_eq!(out, [7; 8], "不在计算之内时不填写");
        });
        let draw = |seed| {
            with([seed; 32], || {
                let mut out = [0; 8];
                assert!(ready() && fill(&mut out));
                out
            })
        };
        assert_eq!(draw(1), draw(1));
        assert_ne!(draw(1), draw(2));
        // 先后取出的字节出自同一串：与一次取出的相同。
        let whole = with([1; 32], || {
            let mut out = [0; 8];
            Slot.fill(&mut out);
            out
        });
        assert_eq!(whole, draw(1));
    }

    #[test]
    fn numbers_are_drawn_from_the_same_source_as_bytes() {
        let bytes = |len: usize| {
            let mut out = [0; 8];
            Entropy::new([3; 32]).fill(&mut out[..len]);
            out
        };
        let mut rng = Rng(Entropy::new([3; 32]));
        let [a, b, c, d, ..] = bytes(4);
        assert_eq!(rng.try_next_u32(), Ok(u32::from_le_bytes([a, b, c, d])));
        let mut rng = Rng(Entropy::new([3; 32]));
        assert_eq!(rng.try_next_u64(), Ok(u64::from_le_bytes(bytes(8))));
        let mut rng = Rng(Entropy::new([3; 32]));
        let mut out = [0; 8];
        assert_eq!(rng.try_fill_bytes(&mut out), Ok(()));
        assert_eq!(out, bytes(8));
    }
}
