//! 内容加密的密钥交换：车机给出一把 RSA 公钥，手机生成内容加密的密钥，以该公钥加密之后交给车机。
//!
//! 公钥以文本给出：X.509 的公钥结构或其中的 RSA 公钥的 DER 编码，再按 base64 写出。
//! 加密采用 PKCS#1 v1.5 的填充：`00 02`、至少 8 个非零的随机字节、`00`，然后是明文。
//!
//! 车机把解密所得的字节当作一段文本保存，使用时再取该文本的字节：密钥的每个字节因此须各是一个字符。
//! 此处生成的密钥由 16 个字母与数字组成。
//!
//! 公钥来自对端，按不可信的输入处理。结构上，每个元素须完整地位于它所在的元素之内，长度须采用最短的写法，
//! 末尾不得有多余的字节；数值上，模数与指数的大小均有上限，模幂的耗时因此有界。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeKeyExchange.swift` 写成；车机保存密钥的方式另参照
//! Apollo-DuerOS 中车机一侧的实现。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;
use alloc::vec::Vec;

use box_entropy::{Entropy, Random};
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use rsa::pkcs8::EncodePublicKey;
use rsa::rand_core::{TryCryptoRng, TryRng};

use crate::cipher::KEY;

/// 模数的字节数下限：512 位。
pub const LEAST_MODULUS: usize = 64;
/// 模数的字节数上限：4096 位。
pub const MOST_MODULUS: usize = 512;
/// 指数的字节数上限：64 位。
pub const MOST_EXPONENT: usize = 8;
/// 公钥的文本除去空白之后的字符数上限。4096 位的公钥写成文本约 740 个字符。
pub const MOST_TEXT: usize = 800;

/// 填充中随机字节的个数下限。
const LEAST_PADDING: usize = 8;

/// 为抽得一个合乎要求的随机字节而抽取的次数上限。
const DRAWS: u32 = 64;

/// RSA 加密在 X.509 公钥结构中的算法标识：`1.2.840.113549.1.1.1`。
const RSA_ENCRYPTION: [u8; 9] = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];

const SEQUENCE: u8 = 0x30;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const NULL: u8 = 0x05;
const OBJECT: u8 = 0x06;

/// 公钥无法使用：文本不是 base64，结构不符，模数或指数超出范围，或明文过长。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unusable;

/// base64 的一个字符所表示的 6 位。
fn sextet(character: u8) -> Option<u32> {
    let value = match character {
        b'A'..=b'Z' => character - b'A',
        b'a'..=b'z' => character - b'a' + 26,
        b'0'..=b'9' => character - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

/// 6 位对应的 base64 字符。
fn character(sextet: u32) -> char {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let index = usize::try_from(sextet & 0x3F).unwrap_or_default();
    ALPHABET.get(index).copied().map_or('A', char::from)
}

/// 把 base64 文本还原为字节。文本中的空白（空格、制表符、回车与换行）被略过；除去空白之后超过 `most`
/// 个字符、长度不是 4 的倍数、含有其他字符或填充不合规则时没有结果。
pub fn decode(text: &str, most: usize) -> Option<Vec<u8>> {
    let blank = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
    let characters = || text.bytes().filter(|byte| !blank(byte));
    let count = characters().count();
    if count > most || count % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(count / 4 * 3);
    let mut characters = characters();
    for group in 0..count / 4 {
        let mut quad = [0; 4];
        for slot in &mut quad {
            *slot = characters.next()?;
        }
        // 填充只出现在最后一组的末尾：一个或两个等号。
        let last = group + 1 == count / 4;
        let padded = match quad {
            [_, _, b'=', b'='] if last => 2,
            [_, _, _, b'='] if last => 1,
            _ => 0,
        };
        let mut bits = 0;
        for (index, byte) in quad.iter().enumerate() {
            let value = if index >= 4 - padded {
                0
            } else {
                sextet(*byte)?
            };
            bits = bits << 6 | value;
        }
        // 被填充占去的位须为零。
        if padded > 0 && bits & ((1 << (8 * padded)) - 1) != 0 {
            return None;
        }
        let [_, first, second, third] = bits.to_be_bytes();
        out.extend([first, second, third].into_iter().take(3 - padded));
    }
    Some(out)
}

/// 把字节写成 base64 文本，不折行，末尾按规则填充。
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut bits = 0;
        for index in 0..3 {
            bits = bits << 8 | u32::from(chunk.get(index).copied().unwrap_or_default());
        }
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(character(bits >> (18 - 6 * index)));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// 最前面的一个 DER 元素：标签、内容与其后的字节。
fn element(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7F);
        // 超过 4 字节的长度不被接受。不定长的写法不占字节，因不是最短的写法而同样不被接受。
        if count > 4 {
            return None;
        }
        let digits = rest.get(..count)?;
        let length = digits
            .iter()
            .fold(0, |length, digit| length << 8 | usize::from(*digit));
        // 长度须采用最短的写法。
        if digits.first() == Some(&0) || length < 0x80 {
            return None;
        }
        (length, rest.get(count..)?)
    };
    Some((tag, rest.get(..length)?, rest.get(length..)?))
}

/// 带有指定标签的一个元素：内容与其后的字节。
fn tagged(bytes: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (found, content, rest) = element(bytes)?;
    (found == tag).then_some((content, rest))
}

/// 一个 DER 整数的数值：不为负，不含为表示正数而添加的前导零。写法不是最短的整数不被接受。
fn magnitude(integer: &[u8]) -> Option<&[u8]> {
    match integer {
        [0] => Some(integer),
        [0, next, ..] if *next >= 0x80 => integer.get(1..),
        [first, ..] if (1..0x80).contains(first) => Some(integer),
        _ => None,
    }
}

/// X.509 公钥结构中的 RSA 公钥。算法不是 RSA 加密，或结构不符时没有。
fn enclosed(der: &[u8]) -> Option<&[u8]> {
    let (whole, rest) = tagged(der, SEQUENCE)?;
    if !rest.is_empty() {
        return None;
    }
    let (algorithm, rest) = tagged(whole, SEQUENCE)?;
    let (identifier, parameters) = tagged(algorithm, OBJECT)?;
    // 算法的参数是一个空值，也可以省略。
    let absent = parameters.is_empty() || parameters == [NULL, 0];
    if identifier != RSA_ENCRYPTION || !absent {
        return None;
    }
    let (bits, rest) = tagged(rest, BIT_STRING)?;
    // 位串的第一个字节是末尾未使用的位数，此处须为零。
    match bits.split_first() {
        Some((0, key)) if rest.is_empty() => Some(key),
        _ => None,
    }
}

/// RSA 公钥中的模数与指数。
fn parts(der: &[u8]) -> Option<(&[u8], &[u8])> {
    let (whole, rest) = tagged(der, SEQUENCE)?;
    let (modulus, after) = tagged(whole, INTEGER)?;
    let (exponent, last) = tagged(after, INTEGER)?;
    if !rest.is_empty() || !last.is_empty() {
        return None;
    }
    Some((magnitude(modulus)?, magnitude(exponent)?))
}

/// 车机的 RSA 公钥。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    /// 模数，大端，最高的字节不为零。
    modulus: Vec<u8>,
    exponent: u64,
}

impl PublicKey {
    /// 读取以 base64 文本写出的公钥。
    pub fn from_text(text: &str) -> Result<Self, Unusable> {
        let der = decode(text, MOST_TEXT).ok_or(Unusable)?;
        PublicKey::from_der(&der)
    }

    /// 读取 DER 编码的公钥：X.509 的公钥结构，或其中的 RSA 公钥。
    pub fn from_der(der: &[u8]) -> Result<Self, Unusable> {
        let (modulus, exponent) = parts(enclosed(der).unwrap_or(der)).ok_or(Unusable)?;
        let sized = (LEAST_MODULUS..=MOST_MODULUS).contains(&modulus.len());
        let odd = |number: &[u8]| number.last().is_some_and(|byte| byte % 2 == 1);
        if !sized || !odd(modulus) || exponent.len() > MOST_EXPONENT {
            return Err(Unusable);
        }
        let exponent = exponent
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte));
        if exponent < 3 || exponent % 2 == 0 {
            return Err(Unusable);
        }
        Ok(PublicKey {
            modulus: modulus.to_vec(),
            exponent,
        })
    }

    /// 模数的字节数，即密文的字节数。
    pub fn size(&self) -> usize {
        self.modulus.len()
    }

    /// 可加密的明文的字节数上限。
    pub fn room(&self) -> usize {
        self.size().saturating_sub(LEAST_PADDING + 3)
    }

    /// 以该公钥加密 `plain`。明文超过 [`room`](PublicKey::room) 时没有结果。
    pub fn encrypt(&self, plain: &[u8], random: &mut dyn Random) -> Result<Vec<u8>, Unusable> {
        if plain.len() > self.room() {
            return Err(Unusable);
        }
        let mut padded = alloc::vec![0; self.size()];
        let split = self.size() - plain.len();
        let (head, tail) = padded.split_at_mut(split);
        tail.copy_from_slice(plain);
        if let [_, kind, padding @ .., _] = head {
            *kind = 2;
            random.fill(padding);
            // 填充中不得有零：为零的字节各自重新抽取。
            for byte in padding.iter_mut().filter(|byte| **byte == 0) {
                *byte = draw(&mut *random, |byte| byte != 0).unwrap_or(u8::MAX);
            }
        }
        self.raise(&padded)
    }

    /// `number` 的指数次幂对模数取余，写成与模数等长的字节。`number` 须小于模数。
    fn raise(&self, number: &[u8]) -> Result<Vec<u8>, Unusable> {
        let bits = u32::try_from(self.size() * 8).map_err(|_| Unusable)?;
        let modulus = BoxedUint::from_be_slice(&self.modulus, bits).map_err(|_| Unusable)?;
        let modulus = Odd::new(modulus).into_option().ok_or(Unusable)?;
        let params = BoxedMontyParams::new_vartime(modulus);
        let number =
            BoxedUint::from_be_slice(number, params.bits_precision()).map_err(|_| Unusable)?;
        let exponent = BoxedUint::from(self.exponent);
        let raised = BoxedMontyForm::new(number, &params)
            .pow(&exponent)
            .retrieve();
        // 结果按整数的字长写出，可能长于模数：多出的高位均为零。
        let bytes = raised.to_be_bytes();
        let surplus = bytes.len().saturating_sub(self.size());
        Ok(bytes.get(surplus..).unwrap_or_default().to_vec())
    }
}

/// 逐个抽取随机字节，直到抽得 `wanted` 认可的一个。
///
/// 连续 [`DRAWS`] 次均未抽得时没有结果：随机字节的来源失常时，不无休止地抽取。
fn draw(random: &mut dyn Random, wanted: impl Fn(u8) -> bool) -> Option<u8> {
    (0..DRAWS).find_map(|_| {
        let mut byte = 0;
        random.fill(core::slice::from_mut(&mut byte));
        wanted(byte).then_some(byte)
    })
}

/// 生成一把内容加密的密钥：16 个字母与数字。
pub fn generate(random: &mut dyn Random) -> [u8; KEY] {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    // 不超过该值的字节对 62 取余之后，各个字符出现的机会相等；其余的字节重新抽取。
    const EVEN: u8 = 62 * 4;
    let mut key = [0; KEY];
    for slot in &mut key {
        let byte = draw(&mut *random, |byte| byte < EVEN).unwrap_or_default();
        let index = usize::from(byte % 62);
        *slot = ALPHABET.get(index).copied().unwrap_or(b'A');
    }
    key
}

/// 密钥交换中手机的一步：读取车机以文本给出的公钥，生成内容加密的密钥，给出该密钥与交给车机的文本。
pub fn exchange(public: &str, random: &mut dyn Random) -> Result<([u8; KEY], String), Unusable> {
    let public = PublicKey::from_text(public)?;
    let key = generate(&mut *random);
    let sealed = public.encrypt(&key, random)?;
    Ok((key, encode(&sealed)))
}

/// 车机一侧 RSA 密钥的位数：交给手机的公钥是一把 2048 位的 RSA 公钥。
pub const MODULUS_BITS: usize = 2048;

/// 把随机字节的来源接入 RSA 密钥生成所要求的随机数接口。
struct Rng<'a>(&'a mut dyn Random);

impl Rng<'_> {
    fn word<const N: usize>(&mut self) -> [u8; N] {
        let mut word = [0; N];
        self.0.fill(&mut word);
        word
    }
}

impl TryRng for Rng<'_> {
    type Error = core::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok(u32::from_le_bytes(self.word()))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(u64::from_le_bytes(self.word()))
    }

    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Self::Error> {
        self.0.fill(out);
        Ok(())
    }
}

impl TryCryptoRng for Rng<'_> {}

/// 车机一侧内容加密的 RSA 私钥：向手机给出公钥，还原手机以该公钥加密之后交来的内容加密密钥。
///
/// 供转接盒对手机扮演车机时使用：密钥由手机生成，车机出示公钥、以私钥还原。
/// 私钥每次运行现生成，不写出、不落盘。
#[derive(Clone)]
pub struct Private(rsa::PrivateKey);

impl Private {
    /// 生成一把 [`MODULUS_BITS`] 位的 RSA 私钥。随机字节的来源失常、密钥无法生成时没有。
    pub fn generate(random: &mut dyn Random) -> Option<Private> {
        let key = rsa::PrivateKey::new(&mut Rng(random), MODULUS_BITS).ok()?;
        Some(Private(key))
    }

    /// 由一粒种子生成一把私钥（见 [`Private::generate`]）。`seed` 是取自操作系统的随机字节；
    /// 同一粒种子生成同一把私钥。
    pub fn from_seed(seed: [u8; 32]) -> Option<Private> {
        Private::generate(&mut Entropy::new(seed))
    }

    /// 交给手机的公钥文本：X.509 的公钥结构，DER 编码之后按 base64 写出，不折行。
    pub fn public_text(&self) -> Option<String> {
        let der = self.0.to_public_key().to_public_key_der().ok()?;
        Some(encode(der.as_bytes()))
    }

    /// 还原手机以本密钥的公钥加密、写成文本交来的内容加密密钥。车机把还原所得的字节当作一段文本保存，
    /// 使用时取该文本的字节。文本不是 base64、密文无法还原、或还原所得不是 [`KEY`] 个字符的文本时没有结果。
    pub fn unseal(&self, text: &str) -> Option<[u8; KEY]> {
        let sealed = decode(text, MOST_TEXT)?;
        let plain = self.0.decrypt(rsa::Pkcs1v15Encrypt, &sealed).ok()?;
        let text = core::str::from_utf8(&plain).ok()?;
        <[u8; KEY]>::try_from(text.as_bytes()).ok()
    }
}
