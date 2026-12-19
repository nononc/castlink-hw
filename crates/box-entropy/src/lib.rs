//! 随机数的来源。
//!
//! 状态机不做 I/O，无法自行获取随机数：运行环境在创建状态机时提供一粒取自操作系统的种子，此后所用的
//! 随机字节均由该种子生成。相同的种子生成相同的字节，仿真因此可以重现。
//!
//! 各个协议的状态机共用此处的来源，彼此之间不因此而依赖。

#![no_std]

use hkdf::Hkdf;
use sha2::Sha512;
use zeroize::Zeroize;

/// HKDF-SHA512 单次展开的字节数上限。
const MOST_AT_ONCE: usize = 255 * 64;

/// 随机数的来源。
pub trait Random {
    /// 用随机字节填满 `out`。
    fn fill(&mut self, out: &mut [u8]);
}

/// 由一粒种子生成的随机字节。
///
/// 每次取用时，由当时的状态派生出本次的字节与下一个状态（HKDF-SHA512，用途分别是 `bytes` 与 `state`），
/// 旧的状态随即清除：取得后来的状态无法反推先前取出的字节。
pub struct Entropy {
    state: [u8; 32],
}

impl Entropy {
    pub fn new(seed: [u8; 32]) -> Self {
        Entropy { state: seed }
    }
}

impl Random for Entropy {
    fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(MOST_AT_ONCE) {
            let derive = Hkdf::<Sha512>::new(None, &self.state);
            let mut next = [0; 32];
            // 两次展开都不超过 HKDF-SHA512 的上限，不会失败。
            let expanded = derive
                .expand(b"bytes", chunk)
                .and(derive.expand(b"state", &mut next));
            debug_assert!(expanded.is_ok());
            self.state.zeroize();
            self.state = next;
        }
    }
}

impl Drop for Entropy {
    fn drop(&mut self) {
        self.state.zeroize();
    }
}
